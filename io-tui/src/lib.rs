pub mod inline_image;
pub mod modal;
pub mod pager;
pub mod picker;
pub mod popup;
pub mod raw;
pub mod readline;
pub mod render;
pub mod review;
pub mod settings;
pub mod theme;
pub mod timeline;

/// Canonical slash-command list shared by the splash screen and the active-session popup.
pub const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/help", "Show available commands"),
    ("/new", "Start a new session"),
    ("/clear", "Start a new session (clears the conversation)"),
    ("/resume", "Go back to an earlier session"),
    ("/rename", "Name this session: /rename <name>"),
    ("/fork", "Branch this session into a copy"),
    (
        "/branches",
        "This session's forks as a tree; pick one to switch to it",
    ),
    (
        "/export",
        "Write this session to a Markdown file: /export [file]",
    ),
    ("/agent", "Switch agent mode"),
    ("/connect", "Set up a provider"),
    ("/login", "Sign in with OAuth (ChatGPT / Claude)"),
    ("/model", "Switch model"),
    ("/theme", "Switch UI theme"),
    ("/config", "Toggle session & permission settings"),
    ("/cost", "Show API cost for current session"),
    (
        "/context",
        "Where the context window is going (/context refresh re-fetches model limits)",
    ),
    (
        "/compact",
        "Summarize the conversation (/compact N keeps the last N turns as they are)",
    ),
    (
        "/pin",
        "Keep a turn word for word through /compact: /pin [turn number]",
    ),
    (
        "/repomap",
        "The map of symbols per source file (session.repo_map sends it to the model)",
    ),
    (
        "/status",
        "Version, model, mode, settings, rules, memory, MCP",
    ),
    ("/todos", "The model's current task list"),
    ("/hooks", "Configured hooks"),
    (
        "/changes",
        "Review file changes hunk by hunk and revert some: /changes [all | N turns]",
    ),
    (
        "/ci",
        "Watch this branch's pull request checks; /ci fix hands failures to the agent: /ci [PR | stop | status | fix]",
    ),
    (
        "/timeline",
        "This session turn by turn: tool calls, failures, edits; Enter opens a turn",
    ),
    (
        "/search",
        "Search every session's prompts and replies: /search <words>",
    ),
    (
        "/audit",
        "Recent tool calls from the audit log: /audit [N | text]",
    ),
    ("/agents", "Available agents and sub-agents"),
    ("/doctor", "Check the installation and environment"),
    (
        "/add-dir",
        "Let file tools reach another directory: /add-dir <dir>",
    ),
    ("/logout", "Sign out of an OAuth login"),
    ("/usage", "API usage and cost (same as /cost)"),
    ("/terminal-setup", "Multi-line input and image paste setup"),
    ("/bug", "How to report a problem"),
    (
        "/plan",
        "Enter plan mode: read-only research, then a plan to approve (or Shift+Tab)",
    ),
    (
        "/output-style",
        "Change how the agent talks: /output-style [name]",
    ),
    (
        "/init",
        "Have the agent analyze the project and write a CLAUDE.md",
    ),
    ("/memory", "Open a memory file (CLAUDE.md) in your editor"),
    (
        "/permissions",
        "Show or edit allow/ask/deny rules: /permissions allow Bash(npm test:*)",
    ),
    (
        "/mcp",
        "Show MCP servers and their status (/mcp reconnect to restart them)",
    ),
    (
        "/think",
        "Extended thinking: /think [on|off|low|medium|high|<tokens>] (or Alt+T)",
    ),
    (
        "/rewind",
        "Restore files to an earlier point in the chat (or press Esc twice)",
    ),
    (
        "/undo",
        "Undo the last turn: restore its files and put its prompt back",
    ),
    ("/exit", "Exit"),
    ("/quit", "Exit"),
    ("/q", "Exit"),
];

/// Custom commands (from `.io/commands/*.md`), shown after the built-ins.
static EXTRA_SLASH_COMMANDS: std::sync::RwLock<Vec<(&'static str, &'static str)>> =
    std::sync::RwLock::new(Vec::new());

/// The popup keeps `&'static str`s, so custom names and descriptions are
/// interned: each distinct string is leaked once however often it is set.
fn intern(s: &str) -> &'static str {
    static POOL: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<&'static str>>> =
        std::sync::OnceLock::new();
    let mut pool = POOL
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(&s) = pool.get(s) {
        return s;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    pool.insert(leaked);
    leaked
}

/// Replace the custom commands offered in the slash popup. Names must
/// include the leading `/`; names that clash with a built-in are dropped.
pub fn set_extra_slash_commands(commands: &[(String, String)]) {
    let list: Vec<(&'static str, &'static str)> = commands
        .iter()
        .filter(|(name, _)| !SLASH_COMMANDS.iter().any(|(b, _)| b == name))
        .map(|(name, desc)| (intern(name), intern(desc)))
        .collect();
    *EXTRA_SLASH_COMMANDS
        .write()
        .unwrap_or_else(|e| e.into_inner()) = list;
}

/// Every slash command for the popup: the built-ins, then the custom ones.
pub fn slash_commands() -> Vec<(&'static str, &'static str)> {
    let mut all = SLASH_COMMANDS.to_vec();
    all.extend(
        EXTRA_SLASH_COMMANDS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter(),
    );
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_commands_follow_the_built_ins_and_cannot_shadow_them() {
        set_extra_slash_commands(&[
            ("/deploy".into(), "Ship it".into()),
            ("/help".into(), "fake help".into()),
        ]);
        let all = slash_commands();
        assert_eq!(all.len(), SLASH_COMMANDS.len() + 1);
        assert_eq!(all.last(), Some(&("/deploy", "Ship it")));
        assert_eq!(all.iter().filter(|(n, _)| *n == "/help").count(), 1);
        set_extra_slash_commands(&[]);
        assert_eq!(slash_commands().len(), SLASH_COMMANDS.len());
    }
}
