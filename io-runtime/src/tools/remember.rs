//! `remember`: the model saves a short, durable note for future sessions.
//!
//! Notes go to `.io/MEMORY.md` in the project (scope `project`, the default)
//! or `~/.io/MEMORY.md` (scope `user`, for preferences that hold everywhere).
//! Both files are memory files (see [`crate::instructions`]), so every later
//! session starts with them in context. The user can read and edit them with
//! `/memory`.
//!
//! Writing one is a permission-prompted action (it shapes every future
//! session) and is refused in plan mode.

use super::{Tool, ToolInput, ToolOutput};
use async_trait::async_trait;
use std::path::PathBuf;

/// Longest note accepted; memory is for short facts, not documents.
pub const MAX_NOTE_CHARS: usize = 500;

/// The agent-written memory file of a project.
pub fn project_file(root: &std::path::Path) -> PathBuf {
    root.join(".io").join("MEMORY.md")
}

/// The agent-written memory file that applies to every project.
pub fn user_file(home: &std::path::Path) -> PathBuf {
    home.join(".io").join("MEMORY.md")
}

pub struct RememberTool {
    project: PathBuf,
    user: Option<PathBuf>,
}

impl RememberTool {
    /// Notes for project `root`, and user-wide notes under `home` if given.
    pub fn new(root: &std::path::Path, home: Option<&std::path::Path>) -> Self {
        Self {
            project: project_file(root),
            user: home.map(user_file),
        }
    }
}

/// One line of note text, or why it can't be saved.
fn clean_note(raw: &str) -> Result<String, String> {
    let note = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let note = note.trim_start_matches(['-', '*', ' ']).to_string();
    if note.is_empty() {
        return Err("the note is empty".to_string());
    }
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err(format!(
            "the note is longer than {MAX_NOTE_CHARS} characters — memory is for short facts; \
             shorten it"
        ));
    }
    Ok(note)
}

#[async_trait]
impl Tool for RememberTool {
    fn name(&self) -> &str {
        "remember"
    }

    fn description(&self) -> &str {
        "Save a short fact to persistent memory so future sessions start with it: a \
         preference the user stated (\"always use pnpm\") or a project convention you had \
         to discover. One sentence. Use scope `user` only for preferences that hold in \
         every project. Do not save task progress, secrets, or things already in the \
         memory files. The user is asked before it is saved."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "note": {
                    "type": "string",
                    "description": "The fact to remember, as one short sentence."
                },
                "scope": {
                    "type": "string",
                    "enum": ["project", "user"],
                    "description": "project (default): this project only. user: every project."
                }
            },
            "required": ["note"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let Some(raw) = input.args.get("note").and_then(|v| v.as_str()) else {
            return ToolOutput::err("missing note");
        };
        let note = match clean_note(raw) {
            Ok(n) => n,
            Err(e) => return ToolOutput::err(e),
        };
        let path = match input.args.get("scope").and_then(|v| v.as_str()) {
            None | Some("project") => self.project.clone(),
            Some("user") => match &self.user {
                Some(p) => p.clone(),
                None => return ToolOutput::err("no home directory for user-wide memory"),
            },
            Some(other) => {
                return ToolOutput::err(format!("unknown scope '{other}' (use project or user)"))
            }
        };
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        if existing
            .lines()
            .any(|l| l.trim_start_matches(['-', ' ']).trim() == note)
        {
            return ToolOutput::ok(format!("Already in {}.", path.display()));
        }
        match crate::instructions::append_note(&path, &note) {
            Ok(()) => ToolOutput::ok(format!(
                "Saved to {} — future sessions start with it.",
                path.display()
            )),
            Err(e) => ToolOutput::err(format!("could not write {}: {e}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("io_remember_{}", uuid::Uuid::new_v4()))
    }

    fn call(args: serde_json::Value) -> ToolInput {
        ToolInput {
            name: "remember".into(),
            args: args
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    #[tokio::test]
    async fn notes_are_appended_to_the_project_file_once() {
        let dir = temp();
        let tool = RememberTool::new(&dir.join("proj"), Some(&dir.join("home")));
        let out = tool
            .execute(call(serde_json::json!({"note": "  Use pnpm,\n not npm "})))
            .await;
        assert!(out.success, "{}", out.data);
        let again = tool
            .execute(call(serde_json::json!({"note": "Use pnpm, not npm"})))
            .await;
        assert!(again.data.starts_with("Already in"));
        let text = std::fs::read_to_string(project_file(&dir.join("proj"))).unwrap();
        assert_eq!(text, "- Use pnpm, not npm\n");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn user_scope_writes_under_home() {
        let dir = temp();
        let tool = RememberTool::new(&dir.join("proj"), Some(&dir.join("home")));
        let out = tool
            .execute(call(
                serde_json::json!({"note": "prefers short answers", "scope": "user"}),
            ))
            .await;
        assert!(out.success);
        assert!(user_file(&dir.join("home")).exists());
        assert!(!project_file(&dir.join("proj")).exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn empty_long_and_unscoped_notes_are_refused() {
        let dir = temp();
        let tool = RememberTool::new(&dir, None);
        assert!(!tool.execute(call(serde_json::json!({}))).await.success);
        assert!(
            !tool
                .execute(call(serde_json::json!({"note": " - "})))
                .await
                .success
        );
        let long = "x".repeat(MAX_NOTE_CHARS + 1);
        assert!(
            !tool
                .execute(call(serde_json::json!({ "note": long })))
                .await
                .success
        );
        let out = tool
            .execute(call(serde_json::json!({"note": "n", "scope": "user"})))
            .await;
        assert!(!out.success && out.data.contains("no home directory"));
        let out = tool
            .execute(call(serde_json::json!({"note": "n", "scope": "team"})))
            .await;
        assert!(!out.success && out.data.contains("unknown scope"));
        assert!(!dir.exists(), "nothing written");
    }
}
