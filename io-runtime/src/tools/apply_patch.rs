//! `apply_patch` — apply a unified diff to one file.
//!
//! Hunks are matched by their content, not trusted line numbers: each hunk's
//! context and removed lines are looked for nearest to the line the header
//! names (or anywhere when the header has no numbers, as in `@@` alone),
//! first exactly and then ignoring trailing whitespace. Every hunk must apply
//! or nothing is written. A patch whose only hunk adds to an empty side
//! (`@@ -0,0 +1,N @@`) creates the file.
//!
//! One file per call keeps the per-path machinery intact: permission
//! prompts and session approvals, the read-before-edit check and `/rewind`
//! snapshots all key off `path`.

use super::file_state::FileTracker;
use super::write::make_diff;
use super::{Tool, ToolInput, ToolOutput};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hunk {
    /// 1-based start line in the old file, when the header gave one.
    pub old_start: Option<usize>,
    /// Context and removed lines, in order (what must be found).
    pub before: Vec<String>,
    /// Context and added lines, in order (what replaces it).
    pub after: Vec<String>,
    /// Every line with its marker (' ', '-', '+'), to rebuild the block
    /// from the file's own context lines.
    pub ops: Vec<(char, String)>,
}

fn parse_header(line: &str) -> Option<usize> {
    // "@@ -12,5 +12,7 @@ fn x()" → 12; "@@ -0,0 +1 @@" → 0
    let rest = line.strip_prefix("@@")?.trim_start();
    let old = rest.strip_prefix('-')?;
    let num: String = old.chars().take_while(|c| c.is_ascii_digit()).collect();
    num.parse().ok()
}

/// Parse the hunks of a unified diff for one file. File headers (`diff`,
/// `index`, `---`, `+++`) before the first hunk are skipped.
pub(crate) fn parse_patch(patch: &str) -> Result<Vec<Hunk>, String> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut current: Option<Hunk> = None;
    let all: Vec<&str> = patch
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    for (idx, &line) in all.iter().enumerate() {
        if line.starts_with("@@") {
            hunks.extend(current.take());
            current = Some(Hunk {
                old_start: parse_header(line),
                before: Vec::new(),
                after: Vec::new(),
                ops: Vec::new(),
            });
            continue;
        }
        let Some(h) = current.as_mut() else {
            // Headers and commentary before the first hunk.
            continue;
        };
        // A second file's headers (`--- a/x` directly followed by `+++ b/x`,
        // or `diff --git`); a removed line that starts with "-- " is not one.
        let next_is_plus = all.get(idx + 1).is_some_and(|n| n.starts_with("+++ "));
        if (line.starts_with("--- ") && next_is_plus) || line.starts_with("diff --git") {
            // A second file's headers: patches are one file per call.
            return Err(
                "the patch touches more than one file — send one apply_patch call per file".into(),
            );
        }
        if line.starts_with('\\') {
            continue; // "\ No newline at end of file"
        }
        let (op, text) = match line.chars().next() {
            Some(c @ ('+' | '-' | ' ')) => (c, line[1..].to_string()),
            // Some writers drop the space of an empty context line.
            None => (' ', String::new()),
            Some(_) => return Err(format!("not a diff line: {line:?}")),
        };
        if op != '+' {
            h.before.push(text.clone());
        }
        if op != '-' {
            h.after.push(text.clone());
        }
        h.ops.push((op, text));
    }
    hunks.extend(current);
    if hunks.is_empty() {
        return Err("no hunks found — the patch needs @@ … @@ sections".into());
    }
    if hunks
        .iter()
        .any(|h| h.before.is_empty() && h.after.is_empty())
    {
        return Err("a hunk is empty".into());
    }
    Ok(hunks)
}

/// Where `needle` occurs in `lines` at or after `from`, nearest to `near`.
fn find_block(
    lines: &[String],
    needle: &[String],
    from: usize,
    near: usize,
    loose: bool,
) -> Option<usize> {
    if needle.is_empty() || needle.len() > lines.len() {
        return None;
    }
    let eq = |a: &str, b: &str| {
        if loose {
            a.trim_end() == b.trim_end()
        } else {
            a == b
        }
    };
    (from..=lines.len() - needle.len())
        .filter(|&i| needle.iter().enumerate().all(|(k, n)| eq(&lines[i + k], n)))
        .min_by_key(|&i| i.abs_diff(near))
}

/// Apply `hunks` to `content`. Errors name the hunk that did not fit.
pub(crate) fn apply_hunks(content: &str, hunks: &[Hunk]) -> Result<String, String> {
    let crlf = content.contains("\r\n");
    let trailing_newline = content.is_empty() || content.ends_with('\n');
    let mut lines: Vec<String> = content
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    let mut cursor = 0usize; // hunks apply in order, never overlapping
    let mut offset: isize = 0; // shift of later hunks caused by earlier ones
    for (i, h) in hunks.iter().enumerate() {
        let at = if h.before.is_empty() {
            // Pure insertion: at the header's line (0 = start of file).
            let line = h.old_start.unwrap_or(lines.len());
            let at = (line as isize + offset).clamp(cursor as isize, lines.len() as isize) as usize;
            // "-N,0" means "after line N".
            at
        } else {
            let near = h
                .old_start
                .map(|s| (s.saturating_sub(1) as isize + offset).max(0) as usize)
                .unwrap_or(cursor);
            find_block(&lines, &h.before, cursor, near, false)
                .or_else(|| find_block(&lines, &h.before, cursor, near, true))
                .ok_or_else(|| {
                    format!(
                        "hunk {} does not match the file — these lines were not found{}:\n{}",
                        i + 1,
                        if cursor > 0 {
                            " after the previous hunk"
                        } else {
                            ""
                        },
                        h.before
                            .iter()
                            .take(12)
                            .map(|l| format!("  {l}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                })?
        };
        // Context lines keep the file's own text (it may differ in trailing
        // whitespace from the patch's copy).
        let mut file_lines = lines[at..at + h.before.len()].iter();
        let replacement: Vec<String> = h
            .ops
            .iter()
            .filter_map(|(op, text)| match op {
                '+' => Some(text.clone()),
                '-' => {
                    file_lines.next();
                    None
                }
                _ => file_lines.next().cloned(),
            })
            .collect();
        lines.splice(at..at + h.before.len(), replacement);
        cursor = at + h.after.len();
        offset += h.after.len() as isize - h.before.len() as isize;
    }
    let sep = if crlf { "\r\n" } else { "\n" };
    let mut out = lines.join(sep);
    if trailing_newline && !lines.is_empty() {
        out.push_str(sep);
    }
    Ok(out)
}

pub struct ApplyPatchTool {
    tracker: Arc<FileTracker>,
}

impl ApplyPatchTool {
    pub fn new(tracker: Arc<FileTracker>) -> Self {
        Self { tracker }
    }
}

impl Default for ApplyPatchTool {
    fn default() -> Self {
        Self::new(FileTracker::shared())
    }
}

#[async_trait::async_trait]
impl Tool for ApplyPatchTool {
    fn name(&self) -> &str {
        "apply_patch"
    }

    fn description(&self) -> &str {
        "Apply a unified diff (the @@ hunks of `diff -u` / `git diff`) to one file. Hunks are \
         located by their context and removed lines, so line numbers may be off or missing \
         (`@@` alone is fine); include about three lines of context. All hunks apply or none \
         do. An existing file must have been read first; a patch of only `+` lines under \
         `@@ -0,0 +1,N @@` creates a new file. One file per call. Returns the resulting diff."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "The file the patch applies to" },
                "patch": { "type": "string", "description": "Unified diff hunks for that file" }
            },
            "required": ["path", "patch"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let Some(path_str) = input.args.get("path").and_then(|v| v.as_str()) else {
            return ToolOutput::err("missing required argument: path");
        };
        let Some(patch) = input.args.get("patch").and_then(|v| v.as_str()) else {
            return ToolOutput::err("missing required argument: patch");
        };
        let path = match super::resolve_safe_path(path_str) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        let hunks = match parse_patch(patch) {
            Ok(h) => h,
            Err(e) => return ToolOutput::err(e),
        };
        let old = if path.exists() {
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(e) => {
                    return ToolOutput::err(format!("failed to read {}: {e}", path.display()))
                }
            };
            if let Err(e) = self.tracker.check(&path, &content) {
                return ToolOutput::err(e);
            }
            Some(content)
        } else {
            if hunks.iter().any(|h| !h.before.is_empty()) {
                return ToolOutput::err(format!(
                    "{} does not exist, and the patch expects lines in it",
                    path.display()
                ));
            }
            None
        };
        let new = match apply_hunks(old.as_deref().unwrap_or(""), &hunks) {
            Ok(c) => c,
            Err(e) => {
                return ToolOutput::err(format!("{e}\n(nothing was changed in {})", path.display()))
            }
        };
        if old.as_deref() == Some(new.as_str()) {
            return ToolOutput::err("the patch changes nothing");
        }
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return ToolOutput::err(format!("failed to create {}: {e}", parent.display()));
            }
        }
        if let Err(e) = std::fs::write(&path, &new) {
            return ToolOutput::err(format!("failed to write {}: {e}", path.display()));
        }
        self.tracker.record(&path, &new);
        let shown = path.to_string_lossy().into_owned();
        ToolOutput::ok(make_diff(old.as_deref().unwrap_or(""), &new, &shown))
            .with_snapshot(shown, old)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "fn a() {\n    1\n}\n\nfn b() {\n    2\n}\n";

    #[test]
    fn hunks_apply_by_content_even_with_wrong_line_numbers() {
        let patch = "--- a/x.rs\n+++ b/x.rs\n@@ -40,3 +40,3 @@\n fn b() {\n-    2\n+    20\n }\n";
        let hunks = parse_patch(patch).unwrap();
        assert_eq!(
            apply_hunks(FILE, &hunks).unwrap(),
            FILE.replace("    2\n", "    20\n")
        );
    }

    #[test]
    fn several_hunks_and_bare_headers() {
        let patch = "@@\n fn a() {\n-    1\n+    10\n+    11\n }\n@@\n fn b() {\n-    2\n+    3\n";
        let out = apply_hunks(FILE, &parse_patch(patch).unwrap()).unwrap();
        assert_eq!(out, "fn a() {\n    10\n    11\n}\n\nfn b() {\n    3\n}\n");
    }

    #[test]
    fn trailing_whitespace_differences_are_tolerated_and_crlf_kept() {
        let file = "a  \r\nb\r\nc\r\n";
        let out =
            apply_hunks(file, &parse_patch("@@ -1,2 +1,2 @@\n a\n-b\n+B\n").unwrap()).unwrap();
        assert_eq!(out, "a  \r\nB\r\nc\r\n");
    }

    #[test]
    fn a_hunk_that_does_not_fit_is_an_error_naming_it() {
        let err =
            apply_hunks(FILE, &parse_patch("@@\n-fn c() {}\n+fn d() {}\n").unwrap()).unwrap_err();
        assert!(err.starts_with("hunk 1 does not match"), "{err}");
    }

    #[test]
    fn malformed_and_multi_file_patches_are_refused() {
        assert!(parse_patch("just text").is_err());
        assert!(parse_patch("@@\n*bad\n").is_err());
        let two = "--- a/x\n+++ b/x\n@@\n-a\n+b\n--- a/y\n+++ b/y\n@@\n-c\n+d\n";
        assert!(parse_patch(two).unwrap_err().contains("more than one file"));
        // Removing an SQL comment is not a file header.
        let sql = parse_patch("@@\n--- old comment\n+-- new comment\n").unwrap();
        assert_eq!(sql[0].before, ["-- old comment"]);
    }

    #[test]
    fn pure_insertions_go_where_the_header_says() {
        let out = apply_hunks("a\nb\n", &parse_patch("@@ -1,0 +2 @@\n+x\n").unwrap()).unwrap();
        assert_eq!(out, "a\nx\nb\n");
        let created =
            apply_hunks("", &parse_patch("@@ -0,0 +1,2 @@\n+one\n+two\n").unwrap()).unwrap();
        assert_eq!(created, "one\ntwo\n");
    }

    fn input(args: serde_json::Value) -> ToolInput {
        ToolInput {
            name: "apply_patch".into(),
            args: args
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    #[tokio::test]
    async fn the_tool_needs_a_read_and_snapshots_for_rewind() {
        let path = std::env::temp_dir().join(format!("io_patch_{}.rs", uuid::Uuid::new_v4()));
        std::fs::write(&path, FILE).unwrap();
        let tracker = FileTracker::shared();
        let tool = ApplyPatchTool::new(tracker.clone());
        let args = serde_json::json!({
            "path": path.to_str().unwrap(),
            "patch": "@@\n fn b() {\n-    2\n+    3\n"
        });
        let refused = tool.execute(input(args.clone())).await;
        assert!(!refused.success, "unread files are refused");

        tracker.record(&path, FILE);
        let out = tool.execute(input(args)).await;
        assert!(out.success, "{}", out.data);
        assert!(out.data.contains("+    3"));
        assert_eq!(
            out.pre_edit_snapshot.unwrap().prior_content.as_deref(),
            Some(FILE)
        );

        let new = path.with_extension("new.txt");
        let created = tool
            .execute(input(serde_json::json!({
                "path": new.to_str().unwrap(), "patch": "@@ -0,0 +1 @@\n+hello\n"
            })))
            .await;
        assert!(created.success, "{}", created.data);
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "hello\n");
        assert!(created.pre_edit_snapshot.unwrap().prior_content.is_none());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&new);
    }
}
