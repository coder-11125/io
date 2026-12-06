//! Audit log: one JSON line per tool call in `~/.io/audit.jsonl`.
//!
//! Every call the model makes is recorded, including those that never ran,
//! along with how it was decided. That covers calls that were denied,
//! blocked by a hook, allowed by the rules, or approved by the user. Inputs
//! and output previews go through [`crate::redact`] first, so the log never
//! holds a secret the model was shown hidden. Sub-agents' calls are logged
//! too, under their own session id.
//!
//! The file is rotated to `audit.jsonl.1` when it passes 20 MB.
//! `[security] audit_log = false` turns logging off. `/audit` in the TUI
//! shows the latest entries.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Rotate past this size.
const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Longest input string / output preview kept per entry.
const MAX_FIELD: usize = 2000;

/// The log file, when logging is on. Process-wide, so sub-agents (which are
/// agents too) write to the same place.
static PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Log to `path` from now on, or stop logging with `None`.
pub fn set_path(path: Option<PathBuf>) {
    *PATH.lock().unwrap() = path;
}

pub fn path() -> Option<PathBuf> {
    PATH.lock().unwrap().clone()
}

/// The default location, `~/.io/audit.jsonl`.
pub fn default_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".io").join("audit.jsonl"))
}

/// How a call was let through or stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Allowed without asking (mode, rules, read-only tool, session approval).
    Allowed,
    /// The user said yes to a prompt (once or for the session).
    Approved,
    /// Denied by the rules, the mode, or the user.
    Denied,
    /// Vetoed by a `pre_tool_use` hook.
    Blocked,
}

impl Decision {
    pub fn label(self) -> &'static str {
        match self {
            Decision::Allowed => "allowed",
            Decision::Approved => "approved",
            Decision::Denied => "denied",
            Decision::Blocked => "blocked",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub ts: String,
    pub session: String,
    pub cwd: String,
    pub tool: String,
    pub input: serde_json::Value,
    pub decision: Decision,
    pub success: bool,
    pub duration_ms: u64,
    /// The start of what the call returned (or why it was refused).
    pub output: String,
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_FIELD {
        return s.to_string();
    }
    let mut end = MAX_FIELD;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes)", &s[..end], s.len())
}

fn clip_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(clip(s)),
        serde_json::Value::Array(a) => a.iter().map(clip_json).collect(),
        serde_json::Value::Object(m) => m
            .iter()
            .map(|(k, v)| (k.clone(), clip_json(v)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

impl Entry {
    /// An entry for a call, with its input and output redacted and clipped.
    pub fn new(
        session: &str,
        tool: &str,
        input: &serde_json::Value,
        decision: Decision,
        success: bool,
        duration_ms: u64,
        output: &str,
    ) -> Self {
        Entry {
            ts: chrono::Local::now().to_rfc3339(),
            session: session.to_string(),
            cwd: std::env::current_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
            tool: tool.to_string(),
            input: clip_json(&crate::redact::redact_json(input)),
            decision,
            success,
            duration_ms,
            output: clip(&crate::redact::redact(output).0),
        }
    }
}

/// Append `entry` to the log at `path`, rotating it when it is too big.
pub fn append_to(path: &Path, entry: &Entry) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_BYTES {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        std::fs::rename(path, PathBuf::from(rotated))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    let line = serde_json::to_string(entry).map_err(std::io::Error::other)? + "\n";
    file.write_all(line.as_bytes())
}

/// Record `entry` in the process-wide log, if logging is on. Failures are
/// logged as warnings and otherwise ignored: auditing never stops a call.
pub fn record(entry: Entry) {
    let Some(path) = path() else { return };
    if let Err(e) = append_to(&path, &entry) {
        tracing::warn!("audit log {}: {e}", path.display());
    }
}

/// The last `limit` entries of the log at `path` (oldest first), skipping
/// lines that don't parse. `filter` keeps entries whose tool, decision or
/// input text contains it.
pub fn tail(path: &Path, limit: usize, filter: Option<&str>) -> std::io::Result<Vec<Entry>> {
    let text = std::fs::read_to_string(path)?;
    let filter = filter.map(str::to_lowercase);
    let mut out: Vec<Entry> = text
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
        .filter(|e| match &filter {
            None => true,
            Some(f) => {
                e.tool.to_lowercase().contains(f)
                    || e.decision.label() == f
                    || e.input.to_string().to_lowercase().contains(f)
            }
        })
        .take(limit)
        .collect();
    out.reverse();
    Ok(out)
}

/// One line for an entry: time, decision, tool, outcome, duration, detail.
pub fn summary_line(e: &Entry) -> String {
    let time = chrono::DateTime::parse_from_rfc3339(&e.ts)
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|_| e.ts.clone());
    let detail = [
        "command",
        "path",
        "file_path",
        "url",
        "pattern",
        "query",
        "operation",
    ]
    .iter()
    .find_map(|k| e.input.get(*k).and_then(|v| v.as_str()))
    .unwrap_or("");
    let detail: String = detail.replace('\n', " ⏎ ").chars().take(100).collect();
    let outcome = match (e.decision, e.success) {
        (Decision::Denied | Decision::Blocked, _) => "-",
        (_, true) => "ok",
        (_, false) => "failed",
    };
    format!(
        "{time}  {:<8} {:<12} {:<6} {:>7}  {detail}",
        e.decision.label(),
        e.tool,
        outcome,
        format!("{:.1}s", e.duration_ms as f64 / 1000.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        std::env::temp_dir().join(format!("io_audit_{}.jsonl", uuid::Uuid::new_v4()))
    }

    #[test]
    fn entries_round_trip_and_are_redacted() {
        let path = tmp();
        let input =
            serde_json::json!({"command": "echo sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123"});
        let e = Entry::new(
            "s1",
            "bash",
            &input,
            Decision::Approved,
            true,
            1500,
            "AKIAIOSFODNN7EXAMPLE",
        );
        append_to(&path, &e).unwrap();
        append_to(
            &path,
            &Entry::new(
                "s1",
                "write",
                &serde_json::json!({"path": "a.rs"}),
                Decision::Denied,
                false,
                0,
                "tool write denied by user",
            ),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("sk-ant-api03"));
        assert!(!text.contains("AKIAIOSFODNN7EXAMPLE"));
        let all = tail(&path, 10, None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].tool, "bash");
        assert_eq!(all[1].decision, Decision::Denied);
        assert_eq!(tail(&path, 10, Some("denied")).unwrap().len(), 1);
        assert_eq!(tail(&path, 10, Some("a.rs")).unwrap()[0].tool, "write");
        assert_eq!(tail(&path, 1, None).unwrap()[0].tool, "write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn long_fields_are_clipped_at_char_boundaries() {
        let long = "é".repeat(3000);
        let e = Entry::new(
            "s",
            "read",
            &serde_json::json!({"x": long}),
            Decision::Allowed,
            true,
            1,
            &long,
        );
        assert!(e.output.len() < 2100 && e.output.ends_with("(6000 bytes)"));
        assert!(e.input["x"].as_str().unwrap().ends_with("(6000 bytes)"));
    }

    #[test]
    fn big_logs_rotate() {
        let path = tmp();
        std::fs::write(&path, vec![b'x'; (MAX_BYTES + 1) as usize]).unwrap();
        let e = Entry::new(
            "s",
            "glob",
            &serde_json::json!({}),
            Decision::Allowed,
            true,
            1,
            "",
        );
        append_to(&path, &e).unwrap();
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let rotated = PathBuf::from(rotated);
        assert!(rotated.exists());
        assert_eq!(tail(&path, 5, None).unwrap().len(), 1);
        std::fs::remove_file(&path).ok();
        std::fs::remove_file(&rotated).ok();
    }

    #[test]
    fn summary_lines_show_the_decision_and_detail() {
        let e = Entry::new(
            "s",
            "bash",
            &serde_json::json!({"command": "cargo test\n--all"}),
            Decision::Denied,
            false,
            0,
            "",
        );
        let line = summary_line(&e);
        assert!(line.contains("denied   bash"), "{line}");
        assert!(line.ends_with("cargo test ⏎ --all"), "{line}");
    }
}
