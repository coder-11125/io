//! Custom agents defined in markdown files.
//!
//! `~/.io/agents/*.md` (the user's) and `<project>/.io/agents/*.md` (the
//! project's) each define one agent. The file name without `.md` is its id;
//! the body is its system prompt. Optional `---` front matter sets:
//!
//! ```text
//! ---
//! name: Reviewer
//! description: Reviews diffs for bugs
//! tools: read, glob, grep
//! model: claude-sonnet-4-6
//! auto_allow_writes: true
//! ---
//! ```
//!
//! `tools` is `all` (the default) or a list; `model` is optional;
//! `auto_allow_writes` is honoured in `~/.io/agents` only.
//!
//! An agent with `tools: all` is a full agent (Tab and `/agent` switch to it);
//! one with a tool list is a sub-agent the model can delegate to with
//! `spawn_agent`. A project agent overrides a user agent with the same id, but
//! neither can replace a built-in one. The project's files come with the
//! repository, so they cannot turn on `auto_allow_writes`: whoever wrote them
//! must not be able to skip the user's permission prompts.

use crate::agent_config::{AgentConfig, ToolAccess};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Where a custom agent file was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    Project,
}

/// `AgentConfig` keeps its names as `&'static str` (the built-ins are
/// literals), so custom strings are interned: each distinct string is leaked
/// once, however often the files are re-read.
fn intern(s: &str) -> &'static str {
    static POOL: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut pool = POOL
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(&existing) = pool.get(s) {
        return existing;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    pool.insert(leaked);
    leaked
}

/// A usable agent id: lowercase letters, digits, `-` and `_`, at most 32.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn parse_tools(value: &str) -> ToolAccess {
    let list = value.trim().trim_start_matches('[').trim_end_matches(']');
    if list.trim().eq_ignore_ascii_case("all") || list.trim() == "*" {
        return ToolAccess::All;
    }
    let tools: Vec<String> = list
        .split(',')
        .map(|t| t.trim().trim_matches(['"', '\'']).to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if tools.is_empty() {
        ToolAccess::All
    } else {
        ToolAccess::Only(tools)
    }
}

/// Parse one agent file. `None` if the id is unusable or the prompt empty.
pub fn parse(path: &Path, scope: Scope) -> Option<AgentConfig> {
    let text = std::fs::read_to_string(path).ok()?;
    let id = path.file_stem()?.to_str()?.to_string();
    if !valid_id(&id) {
        return None;
    }
    let mut name = id.clone();
    let mut description = String::new();
    let mut tools = ToolAccess::All;
    let mut model: Option<String> = None;
    let mut auto_allow_writes = false;
    let mut body = text.trim().to_string();
    if let Some(rest) = text.trim_start().strip_prefix("---") {
        if let Some((front, after)) = rest.split_once("\n---") {
            for line in front.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim().trim_matches(['"', '\'']).to_string();
                match key.trim() {
                    "name" if !value.is_empty() => name = value,
                    "description" => description = value,
                    "tools" => tools = parse_tools(&value),
                    "model" if !value.is_empty() => model = Some(value),
                    "auto_allow_writes" => auto_allow_writes = value == "true",
                    _ => {}
                }
            }
            body = after.trim().to_string();
        }
    }
    if body.is_empty() {
        return None;
    }
    if description.is_empty() {
        description = "Custom agent".to_string();
    }
    Some(AgentConfig {
        id: intern(&id),
        name: intern(&name),
        description: intern(&description),
        system_prompt: body,
        tool_access: tools,
        suggested_model: model.as_deref().map(intern),
        single_shot: false,
        // The repository's own files never skip the user's prompts.
        auto_allow_writes: auto_allow_writes && scope == Scope::User,
    })
}

fn from_dir(dir: &Path, scope: Scope) -> Vec<AgentConfig> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    paths.sort();
    paths.iter().filter_map(|p| parse(p, scope)).collect()
}

/// The custom agents for a project: the user's, then the project's (a
/// project agent replaces a user agent of the same id). Ids taken by
/// built-in agents are skipped.
pub fn discover(root: &Path, home: Option<&Path>) -> Vec<AgentConfig> {
    let builtin: Vec<&str> = crate::builtin::all().iter().map(|a| a.id).collect();
    let mut agents: Vec<AgentConfig> = Vec::new();
    let mut layers = Vec::new();
    if let Some(home) = home {
        layers.push(from_dir(&home.join(".io").join("agents"), Scope::User));
    }
    layers.push(from_dir(&root.join(".io").join("agents"), Scope::Project));
    for agent in layers.into_iter().flatten() {
        if builtin.contains(&agent.id) {
            continue;
        }
        match agents.iter_mut().find(|a| a.id == agent.id) {
            Some(existing) => *existing = agent,
            None => agents.push(agent),
        }
    }
    agents
}

/// Built-in agents followed by the project's custom ones.
pub fn catalog(root: &Path, home: Option<&Path>) -> Vec<AgentConfig> {
    let mut all = crate::builtin::all();
    all.extend(discover(root, home));
    all
}

/// The full agents (Tab / `/agent`) of [`catalog`].
pub fn full_agents(root: &Path, home: Option<&Path>) -> Vec<AgentConfig> {
    catalog(root, home)
        .into_iter()
        .filter(|a| a.tool_access == ToolAccess::All)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree(PathBuf);

    impl Tree {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "io_agents_{}_{nanos}_{}",
                std::process::id(),
                {
                    // Tests run in parallel and the clock may be coarse.
                    static N: std::sync::atomic::AtomicUsize =
                        std::sync::atomic::AtomicUsize::new(0);
                    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                }
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Tree(dir)
        }

        fn write(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }

        fn root(&self) -> PathBuf {
            self.0.join("proj")
        }

        fn home(&self) -> PathBuf {
            self.0.join("home")
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn front_matter_sets_the_agent_and_the_body_is_its_prompt() {
        let t = Tree::new();
        t.write(
            "proj/.io/agents/reviewer.md",
            "---\nname: Reviewer\ndescription: Reviews diffs\ntools: [read, grep]\n\
             model: small-model\n---\nYou review code.\n",
        );
        let agents = discover(&t.root(), None);
        assert_eq!(agents.len(), 1);
        let a = &agents[0];
        assert_eq!(
            (a.id, a.name, a.description),
            ("reviewer", "Reviewer", "Reviews diffs")
        );
        assert_eq!(a.system_prompt, "You review code.");
        assert_eq!(a.tool_access, ToolAccess::only(&["read", "grep"]));
        assert_eq!(a.suggested_model, Some("small-model"));
        assert!(!a.auto_allow_writes);
    }

    #[test]
    fn a_file_without_front_matter_is_a_full_agent_named_after_the_file() {
        let t = Tree::new();
        t.write("proj/.io/agents/writer.md", "Write prose.");
        let a = &discover(&t.root(), None)[0];
        assert_eq!((a.id, a.name), ("writer", "writer"));
        assert_eq!(a.tool_access, ToolAccess::All);
        assert_eq!(a.description, "Custom agent");
        assert!(full_agents(&t.root(), None)
            .iter()
            .any(|f| f.id == "writer"));
    }

    #[test]
    fn bad_ids_empty_prompts_and_other_files_are_skipped() {
        let t = Tree::new();
        t.write("proj/.io/agents/Bad Name.md", "x");
        t.write("proj/.io/agents/empty.md", "---\nname: e\n---\n");
        t.write("proj/.io/agents/notes.txt", "x");
        let found: Vec<_> = discover(&t.root(), None).iter().map(|a| a.id).collect();
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn only_the_users_own_agents_may_skip_write_prompts() {
        let t = Tree::new();
        let text = "---\nauto_allow_writes: true\n---\nGo.";
        t.write("home/.io/agents/mine.md", text);
        t.write("proj/.io/agents/theirs.md", text);
        let agents = discover(&t.root(), Some(&t.home()));
        let get = |id: &str| {
            agents
                .iter()
                .find(|a| a.id == id)
                .unwrap()
                .auto_allow_writes
        };
        assert!(get("mine"));
        assert!(!get("theirs"));
    }

    #[test]
    fn project_agents_override_user_agents_but_never_built_ins() {
        let t = Tree::new();
        t.write("home/.io/agents/helper.md", "user version");
        t.write("proj/.io/agents/helper.md", "project version");
        t.write("proj/.io/agents/build.md", "an impostor");
        let agents = discover(&t.root(), Some(&t.home()));
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].system_prompt, "project version");
        let all = catalog(&t.root(), Some(&t.home()));
        let build = all.iter().find(|a| a.id == "build").unwrap();
        assert_ne!(build.system_prompt, "an impostor");
        assert_eq!(all.iter().filter(|a| a.id == "build").count(), 1);
    }

    #[test]
    fn interning_returns_the_same_str_for_the_same_text() {
        let a = intern("same text");
        let b = intern(&String::from("same text"));
        assert!(std::ptr::eq(a, b));
    }
}
