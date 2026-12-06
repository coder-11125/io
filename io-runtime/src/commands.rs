//! Custom slash commands: markdown files that turn `/name args` into a prompt.
//!
//! `~/.io/commands/*.md` (the user's) and `<project>/.io/commands/*.md` (the
//! project's) each define one command named after the file: `review-api.md`
//! is `/review-api`. The body is the prompt sent to the agent; optional `---`
//! front matter holds `description:` (shown in the slash popup and `/help`)
//! and `argument-hint:`. In the body, `$ARGUMENTS` stands for everything typed
//! after the command and `$1` … `$9` for its whitespace-separated words; if
//! the body uses neither, the arguments are appended under it.
//!
//! A project command replaces a user command of the same name; neither can
//! replace a built-in command. The expanded prompt runs as an ordinary turn,
//! so whatever it leads to goes through the normal permission checks.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCommand {
    /// Without the leading `/`.
    pub name: String,
    pub description: String,
    pub argument_hint: Option<String>,
    pub body: String,
    pub source: PathBuf,
}

impl CustomCommand {
    /// What the slash popup shows next to the name.
    pub fn summary(&self) -> String {
        match &self.argument_hint {
            Some(hint) => format!("{} · /{} {hint}", self.description, self.name),
            None => self.description.clone(),
        }
    }
}

/// A usable command name: lowercase letters, digits, `-`, `_` and `:`.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == ':'
        })
}

fn parse_file(path: &Path) -> Option<CustomCommand> {
    let text = std::fs::read_to_string(path).ok()?;
    let name = path.file_stem()?.to_str()?.to_string();
    if !valid_name(&name) {
        return None;
    }
    let (mut description, mut argument_hint, mut body) = (String::new(), None, text.trim());
    if let Some(rest) = text.trim_start().strip_prefix("---") {
        if let Some((front, after)) = rest.split_once("\n---") {
            for line in front.lines() {
                if let Some((key, value)) = line.split_once(':') {
                    let value = value.trim().trim_matches(['"', '\'']).to_string();
                    match key.trim() {
                        "description" => description = value,
                        "argument-hint" | "argument_hint" if !value.is_empty() => {
                            argument_hint = Some(value)
                        }
                        _ => {}
                    }
                }
            }
            body = after.trim();
        }
    }
    if body.is_empty() {
        return None;
    }
    if description.is_empty() {
        // The first line of the prompt says what it does well enough.
        description = body.lines().next().unwrap_or("").chars().take(60).collect();
    }
    Some(CustomCommand {
        name,
        description,
        argument_hint,
        body: body.to_string(),
        source: path.to_path_buf(),
    })
}

fn from_dir(dir: &Path) -> Vec<CustomCommand> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    paths.sort();
    paths.iter().filter_map(|p| parse_file(p)).collect()
}

/// The custom commands of a project, sorted by name. `reserved` holds the
/// built-in command names (with or without the `/`), which can't be replaced.
pub fn discover(root: &Path, home: Option<&Path>, reserved: &[&str]) -> Vec<CustomCommand> {
    let mut commands: Vec<CustomCommand> = Vec::new();
    let mut layers = Vec::new();
    if let Some(home) = home {
        layers.push(from_dir(&home.join(".io").join("commands")));
    }
    layers.push(from_dir(&root.join(".io").join("commands")));
    for cmd in layers.into_iter().flatten() {
        if reserved
            .iter()
            .any(|r| r.trim_start_matches('/') == cmd.name)
        {
            continue;
        }
        match commands.iter_mut().find(|c| c.name == cmd.name) {
            Some(existing) => *existing = cmd,
            None => commands.push(cmd),
        }
    }
    commands.sort_by(|a, b| a.name.cmp(&b.name));
    commands
}

/// The command `input` invokes, with the text after it.
pub fn find<'a, 'b>(
    input: &'b str,
    commands: &'a [CustomCommand],
) -> Option<(&'a CustomCommand, &'b str)> {
    let rest = input.strip_prefix('/')?;
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (rest, ""),
    };
    commands.iter().find(|c| c.name == name).map(|c| (c, args))
}

/// The prompt `command` stands for, given what was typed after it.
pub fn expand(command: &CustomCommand, args: &str) -> String {
    let words: Vec<&str> = args.split_whitespace().collect();
    let uses_args = command.body.contains("$ARGUMENTS")
        || (1..=9).any(|i| command.body.contains(&format!("${i}")));
    // Positional words first, so a `$2` typed in the arguments themselves is
    // not substituted again when `$ARGUMENTS` is filled in.
    let mut text = command.body.clone();
    for i in 1..=9 {
        text = text.replace(&format!("${i}"), words.get(i - 1).copied().unwrap_or(""));
    }
    let mut text = text.replace("$ARGUMENTS", args);
    if !uses_args && !args.is_empty() {
        text.push_str(&format!("\n\nArguments: {args}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree(PathBuf);

    impl Tree {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("io_cmds_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Tree(dir)
        }

        fn write(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn command(body: &str) -> CustomCommand {
        CustomCommand {
            name: "c".into(),
            description: "d".into(),
            argument_hint: None,
            body: body.into(),
            source: PathBuf::new(),
        }
    }

    #[test]
    fn files_become_commands_with_front_matter() {
        let t = Tree::new();
        t.write(
            "proj/.io/commands/fix-issue.md",
            "---\ndescription: Fix a GitHub issue\nargument-hint: <number>\n---\nFix issue #$1.\n",
        );
        t.write(
            "proj/.io/commands/plain.md",
            "Summarize the README.\nThen stop.",
        );
        t.write("proj/.io/commands/Bad Name.md", "x");
        t.write("proj/.io/commands/empty.md", "---\ndescription: e\n---\n");
        let cmds = discover(&t.0.join("proj"), None, &[]);
        let names: Vec<_> = cmds.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["fix-issue", "plain"]);
        assert_eq!(
            cmds[0].summary(),
            "Fix a GitHub issue · /fix-issue <number>"
        );
        assert_eq!(cmds[1].description, "Summarize the README.");
    }

    #[test]
    fn project_commands_override_user_ones_but_not_built_ins() {
        let t = Tree::new();
        t.write("home/.io/commands/deploy.md", "user deploy");
        t.write("proj/.io/commands/deploy.md", "project deploy");
        t.write("proj/.io/commands/help.md", "not the real help");
        let cmds = discover(&t.0.join("proj"), Some(&t.0.join("home")), &["/help"]);
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].body, "project deploy");
    }

    #[test]
    fn arguments_fill_placeholders_or_are_appended() {
        assert_eq!(
            expand(&command("Review $ARGUMENTS carefully"), "src/a.rs src/b.rs"),
            "Review src/a.rs src/b.rs carefully"
        );
        assert_eq!(
            expand(&command("Compare $1 with $2 ($3)"), "main dev"),
            "Compare main with dev ()"
        );
        assert_eq!(
            expand(&command("Write the changelog."), "since v1.2"),
            "Write the changelog.\n\nArguments: since v1.2"
        );
        assert_eq!(expand(&command("No args."), ""), "No args.");
    }

    #[test]
    fn find_matches_the_whole_command_name() {
        let cmds = vec![CustomCommand {
            name: "deploy".into(),
            ..command("x")
        }];
        let (c, args) = find("/deploy staging now", &cmds).unwrap();
        assert_eq!((c.name.as_str(), args), ("deploy", "staging now"));
        assert_eq!(find("/deploy", &cmds).unwrap().1, "");
        assert!(find("/deployx", &cmds).is_none());
        assert!(find("deploy", &cmds).is_none());
    }
}
