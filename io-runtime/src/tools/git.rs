//! `git` — read-only repository history without a shell.
//!
//! Typed operations (`status`, `diff`, `log`, `show`, `blame`, `branches`)
//! run `git` directly with an argument vector, so nothing the model passes is
//! ever interpreted by a shell. Revisions and paths are validated (a value
//! starting with `-` could smuggle in an option), paths always follow `--`,
//! and external diff / textconv drivers and fsmonitor hooks are switched off,
//! so a call can only read.

use super::{Tool, ToolInput, ToolOutput};
use std::path::PathBuf;
use std::time::Duration;

/// Output beyond this is cut (with a note).
pub const MAX_OUTPUT_BYTES: usize = 100 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_LOG_COUNT: u64 = 20;
const MAX_LOG_COUNT: u64 = 500;

pub struct GitTool {
    root: Option<PathBuf>,
}

impl GitTool {
    /// Run git in `root` (default: the current directory).
    pub fn new(root: Option<PathBuf>) -> Self {
        Self { root }
    }
}

impl Default for GitTool {
    fn default() -> Self {
        Self::new(None)
    }
}

/// A revision the model may name: `HEAD~2`, `main..feature`, `v1.0^{}`,
/// `stash@{0}`, a hash. Never an option.
pub(crate) fn valid_rev(rev: &str) -> bool {
    !rev.is_empty()
        && rev.len() <= 200
        && !rev.starts_with('-')
        && rev.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '.' | '/' | '~' | '^' | '@' | '{' | '}' | '-' | ':')
        })
}

fn valid_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('-') && !path.contains('\0')
}

fn str_arg<'a>(input: &'a ToolInput, key: &str) -> Option<&'a str> {
    input
        .args
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The `git` arguments for a call (after the global options), or why the
/// call is invalid.
pub(crate) fn git_args(input: &ToolInput) -> Result<Vec<String>, String> {
    let op = str_arg(input, "operation").ok_or("missing required argument: operation")?;
    let rev = str_arg(input, "rev");
    let path = str_arg(input, "path");
    if let Some(r) = rev {
        if !valid_rev(r) {
            return Err(format!("not a valid revision: {r}"));
        }
    }
    if let Some(p) = path {
        if !valid_path(p) {
            return Err(format!("not a valid path: {p}"));
        }
    }
    let s = |x: &str| x.to_string();
    let mut args: Vec<String> = match op {
        "status" => vec![s("status"), s("--short"), s("--branch")],
        "diff" => {
            let mut a = vec![
                s("diff"),
                s("--no-ext-diff"),
                s("--no-textconv"),
                s("--no-color"),
            ];
            if input.args.get("staged").and_then(|v| v.as_bool()) == Some(true) {
                a.push(s("--cached"));
            }
            if input.args.get("stat").and_then(|v| v.as_bool()) == Some(true) {
                a.push(s("--stat"));
            }
            a.extend(rev.map(s));
            a
        }
        "log" => {
            let n = input
                .args
                .get("max_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_LOG_COUNT)
                .clamp(1, MAX_LOG_COUNT);
            let mut a = vec![
                s("log"),
                format!("--max-count={n}"),
                s("--no-color"),
                s("--date=short"),
                s("--format=%h %ad %an%d%n    %s"),
            ];
            if input.args.get("patch").and_then(|v| v.as_bool()) == Some(true) {
                a.extend([s("-p"), s("--no-ext-diff"), s("--no-textconv")]);
            }
            a.extend(rev.map(s));
            a
        }
        "show" => {
            let rev = rev.unwrap_or("HEAD");
            match path {
                // `rev:path` shows the file as it was at that revision.
                Some(p) if input.args.get("file").and_then(|v| v.as_bool()) == Some(true) => {
                    return Ok(vec![s("show"), s("--no-color"), format!("{rev}:{p}")]);
                }
                _ => vec![
                    s("show"),
                    s("--no-color"),
                    s("--no-ext-diff"),
                    s("--no-textconv"),
                    s("--stat"),
                    s("-p"),
                    s(rev),
                ],
            }
        }
        "blame" => {
            let p = path.ok_or("blame needs a path")?;
            let mut a = vec![s("blame"), s("--date=short")];
            let start = input.args.get("start_line").and_then(|v| v.as_u64());
            let end = input.args.get("end_line").and_then(|v| v.as_u64());
            match (start, end) {
                (Some(a1), Some(b)) if a1 >= 1 && b >= a1 => a.push(format!("-L{a1},{b}")),
                (Some(a1), None) if a1 >= 1 => a.push(format!("-L{a1},+40")),
                (None, None) => {}
                _ => return Err("start_line/end_line must be 1-based with end ≥ start".into()),
            }
            a.extend(rev.map(s));
            a.push(s("--"));
            a.push(s(p));
            return Ok(a);
        }
        "branches" => vec![
            s("branch"),
            s("--all"),
            s("--no-color"),
            s("--sort=-committerdate"),
            s("--format=%(refname:short) %(committerdate:short) %(subject)"),
        ],
        other => {
            return Err(format!(
                "unknown operation: {other} (status, diff, log, show, blame, branches)"
            ))
        }
    };
    if let Some(p) = path {
        if op != "branches" {
            args.push(s("--"));
            args.push(s(p));
        }
    }
    Ok(args)
}

#[async_trait::async_trait]
impl Tool for GitTool {
    fn name(&self) -> &str {
        "git"
    }

    fn description(&self) -> &str {
        "Read the git repository without a shell: `status`, `diff` (working tree; `staged` for \
         the index; `rev` such as `main..HEAD`; `stat` for a summary), `log` (`max_count`, \
         `rev`, `path`, `patch`), `show` (a commit; with `path` and `file: true`, the file as it \
         was at `rev`), `blame` (`path`, optional `start_line`/`end_line`) and `branches`. \
         Read-only: use bash for commits, checkouts and pushes."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "operation": { "type": "string", "enum": ["status", "diff", "log", "show", "blame", "branches"] },
                "rev": { "type": "string", "description": "Revision or range: HEAD~3, main..feature, a commit hash" },
                "path": { "type": "string", "description": "Limit to this file or directory" },
                "staged": { "type": "boolean", "description": "diff: the staged changes" },
                "stat": { "type": "boolean", "description": "diff: a per-file summary instead of the patch" },
                "max_count": { "type": "integer", "description": "log: how many commits (default 20)" },
                "patch": { "type": "boolean", "description": "log: include each commit's diff" },
                "file": { "type": "boolean", "description": "show: print `path` as of `rev`" },
                "start_line": { "type": "integer", "description": "blame: first line (1-based)" },
                "end_line": { "type": "integer", "description": "blame: last line" }
            },
            "required": ["operation"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let args = match git_args(&input) {
            Ok(a) => a,
            Err(e) => return ToolOutput::err(e),
        };
        let mut cmd = tokio::process::Command::new("git");
        cmd.args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotepath=off",
            "-c",
            "color.ui=false",
        ])
        .args(&args)
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
        if let Some(root) = &self.root {
            cmd.current_dir(root);
        }
        let out = match tokio::time::timeout(TIMEOUT, cmd.output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => return ToolOutput::err(format!("failed to run git: {e}")),
            Err(_) => return ToolOutput::err("git timed out after 30s"),
        };
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return ToolOutput::err(format!("git {}: {}", args[0], err.trim()));
        }
        if text.len() > MAX_OUTPUT_BYTES {
            let mut cut = MAX_OUTPUT_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str("\n[output truncated — narrow it with path, rev or max_count]");
        }
        if text.trim().is_empty() {
            text = match args[0].as_str() {
                "diff" => "no differences".into(),
                _ => "(no output)".into(),
            };
        }
        ToolOutput::ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(args: serde_json::Value) -> ToolInput {
        ToolInput {
            name: "git".into(),
            args: args
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    #[test]
    fn options_can_not_be_smuggled_in() {
        assert!(valid_rev("HEAD~2"));
        assert!(valid_rev("main..feature"));
        assert!(valid_rev("stash@{0}"));
        assert!(!valid_rev("--output=/tmp/x"));
        assert!(!valid_rev("HEAD; rm -rf /"));
        assert!(git_args(&input(serde_json::json!({"operation": "log", "rev": "-p"}))).is_err());
        assert!(git_args(&input(
            serde_json::json!({"operation": "diff", "path": "--output=x"})
        ))
        .is_err());
        assert!(git_args(&input(serde_json::json!({"operation": "push"}))).is_err());
    }

    #[test]
    fn paths_follow_a_double_dash() {
        let a = git_args(&input(serde_json::json!({
            "operation": "diff", "staged": true, "rev": "HEAD~1", "path": "src/a.rs"
        })))
        .unwrap();
        assert_eq!(
            a,
            [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--cached",
                "HEAD~1",
                "--",
                "src/a.rs"
            ]
        );
        let b = git_args(&input(serde_json::json!({
            "operation": "blame", "path": "a.rs", "start_line": 3, "end_line": 9
        })))
        .unwrap();
        assert_eq!(b, ["blame", "--date=short", "-L3,9", "--", "a.rs"]);
        let show = git_args(&input(serde_json::json!({
            "operation": "show", "rev": "v1", "path": "a.rs", "file": true
        })))
        .unwrap();
        assert_eq!(show, ["show", "--no-color", "v1:a.rs"]);
    }

    #[test]
    fn log_counts_are_clamped() {
        let a = git_args(&input(
            serde_json::json!({"operation": "log", "max_count": 99999}),
        ))
        .unwrap();
        assert!(a.contains(&"--max-count=500".to_string()));
    }

    #[tokio::test]
    async fn reads_a_real_repository() {
        let dir = std::env::temp_dir().join(format!("io_git_tool_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap()
        };
        if !git(&["init", "-q"]).status.success() {
            return; // no git here
        }
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "first commit"]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();

        let tool = GitTool::new(Some(dir.clone()));
        let log = tool
            .execute(input(serde_json::json!({"operation": "log"})))
            .await;
        assert!(
            log.success && log.data.contains("first commit"),
            "{}",
            log.data
        );
        let diff = tool
            .execute(input(
                serde_json::json!({"operation": "diff", "path": "a.txt"}),
            ))
            .await;
        assert!(
            diff.data.contains("-one") && diff.data.contains("+two"),
            "{}",
            diff.data
        );
        let bad = tool
            .execute(input(
                serde_json::json!({"operation": "show", "rev": "nope123"}),
            ))
            .await;
        assert!(!bad.success);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
