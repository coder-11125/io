use crate::agent::Agent;
use crate::hooks::Hooks;
use crate::memory::SessionStore;
use crate::provider::CompletionModel;
use crate::sandbox::PermissionChecker;
use crate::tools::{filtered_registry, Tool, ToolInput, ToolOutput};
use async_trait::async_trait;
use io_agents::agent_config::{AgentConfig, ToolAccess};
use std::sync::Arc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

/// Most sub-agents one `spawn_agent` call may run at once.
pub const MAX_PARALLEL: usize = 4;

/// Tools that change things or run project code. A sub-agent with any of
/// them runs alone: two of them working on the same tree at once could undo
/// each other's edits (or fight over a build directory).
const MUTATING_TOOLS: &[&str] = &[
    "write",
    "edit",
    "multi_edit",
    "notebook_edit",
    "apply_patch",
    "ast_replace",
    "bash",
    "test_runner",
];

/// A tool that lets a full agent delegate a scoped task to a sub-agent.
///
/// Sub-agents run with their own restricted tool set, a fresh ephemeral
/// session, and no interactive permission prompts. They cannot spawn further
/// agents, preventing infinite recursion.
///
/// Sub-agents inherit the parent session's `PermissionChecker`, so the
/// user's deny/allow lists and "always allow" approvals apply to them too.
/// Because they have no way to prompt, any tool call that would require
/// asking the user is denied (fails closed).
///
/// One call can also start several read-only sub-agents at once (`tasks`):
/// they run concurrently and their answers come back together.
///
/// Holds a shared cancellation flag — when set (e.g. by Esc in the UI),
/// the spawned agent aborts early and returns a cancellation message.
pub struct SpawnAgentTool {
    provider: Arc<dyn CompletionModel>,
    model_id: String,
    max_tokens: u32,
    permissions: Arc<PermissionChecker>,
    description: String,
    project_context: Option<String>,
    cancel: Mutex<Arc<AtomicBool>>,
    /// Tool hooks inherited by spawned sub-agents (see [`Hooks::for_sub_agent`]).
    hooks: Hooks,
    /// OS sandbox for sub-agents' `bash`, matching the parent's.
    sandbox: Option<crate::os_sandbox::SandboxPolicy>,
    /// The agents that can be spawned: built-ins plus any custom ones.
    agents: Vec<AgentConfig>,
    /// Picks each sub-agent's model (`[router]`); the parent's when unset.
    router: Option<Arc<crate::router::Router>>,
}

/// The tool description: what it does and which sub-agents exist.
fn describe(agents: &[AgentConfig]) -> String {
    let sub_agents: Vec<String> = agents
        .iter()
        .filter(|a| a.tool_access != ToolAccess::All)
        .map(|a| {
            let parallel = if can_run_in_parallel(a) {
                ""
            } else {
                " (runs alone)"
            };
            format!("  - {} — {}{parallel}", a.id, a.description)
        })
        .collect();
    format!(
        "Spawn a sub-agent to handle a focused, scoped task and return its output.\n\
         Use this when a part of the current task is best handled by a specialist.\n\
         Sub-agents run read-only or with restricted tools — they cannot spawn\n\
         further agents.\n\n\
         Give `agent_id` and `task` for one sub-agent, or `tasks` (a list of\n\
         {{agent_id, task}}, at most {MAX_PARALLEL}) to run several read-only sub-agents at\n\
         the same time — useful for independent questions such as exploring\n\
         different parts of the codebase. Sub-agents that can change files or run\n\
         commands always run alone.\n\n\
         Available sub-agents:\n{}",
        sub_agents.join("\n")
    )
}

/// Whether `agent` may run next to others: it can't change anything.
fn can_run_in_parallel(agent: &AgentConfig) -> bool {
    match &agent.tool_access {
        ToolAccess::All => false,
        ToolAccess::Only(tools) => !tools.iter().any(|t| MUTATING_TOOLS.contains(&t.as_str())),
    }
}

/// The (agent_id, task) pairs a call asks for: `tasks`, or the single pair.
fn requested(input: &ToolInput) -> Result<Vec<(String, String)>, String> {
    if let Some(tasks) = input.args.get("tasks") {
        let list = tasks
            .as_array()
            .ok_or("`tasks` must be a list of {agent_id, task} objects")?;
        if list.is_empty() {
            return Err("`tasks` is empty".to_string());
        }
        if list.len() > MAX_PARALLEL {
            return Err(format!(
                "at most {MAX_PARALLEL} sub-agents can run at once; got {}",
                list.len()
            ));
        }
        return list
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let field = |k: &str| {
                    t.get(k)
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .ok_or(format!("tasks[{i}] is missing {k}"))
                };
                Ok((field("agent_id")?, field("task")?))
            })
            .collect();
    }
    let agent_id = input
        .args
        .get("agent_id")
        .and_then(|v| v.as_str())
        .ok_or("missing agent_id")?;
    let task = input
        .args
        .get("task")
        .and_then(|v| v.as_str())
        .ok_or("missing task")?;
    Ok(vec![(agent_id.to_string(), task.to_string())])
}

/// The first line of `task`, cut to a readable length, for result headings.
fn preview(task: &str) -> String {
    let line = task.lines().next().unwrap_or("").trim();
    match line.char_indices().nth(70) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}

impl SpawnAgentTool {
    pub fn new(
        provider: Arc<dyn CompletionModel>,
        model_id: String,
        max_tokens: u32,
        permissions: Arc<PermissionChecker>,
        project_context: Option<String>,
    ) -> Self {
        let agents = io_agents::builtin::all();
        Self {
            provider,
            model_id,
            max_tokens,
            permissions,
            description: describe(&agents),
            project_context,
            cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            hooks: Hooks::default(),
            sandbox: None,
            agents,
            router: None,
        }
    }

    /// Choose sub-agents' models with `router` (see [`crate::router`]).
    pub fn with_router(mut self, router: Option<Arc<crate::router::Router>>) -> Self {
        self.router = router;
        self
    }

    /// Offer these agents (e.g. built-ins plus the project's custom ones,
    /// see `io_agents::custom::catalog`) instead of the built-ins alone.
    pub fn with_agents(mut self, agents: Vec<AgentConfig>) -> Self {
        self.description = describe(&agents);
        self.agents = agents;
        self
    }

    /// Run sub-agents' `bash` inside the same OS sandbox as the parent's.
    pub fn with_sandbox(mut self, policy: Option<crate::os_sandbox::SandboxPolicy>) -> Self {
        self.sandbox = policy;
        self
    }

    /// Give spawned sub-agents the parent's tool hooks, so a `pre_tool_use`
    /// guard can't be sidestepped by delegating the work. Prompt and stop
    /// hooks are not inherited: sub-agents aren't driven by the user's
    /// prompts.
    pub fn with_hooks(mut self, hooks: &Hooks) -> Self {
        self.hooks = hooks.for_sub_agent();
        self
    }

    fn cancelled(&self) -> bool {
        self.cancel.lock().unwrap().load(Ordering::Relaxed)
    }

    /// Look up a spawnable sub-agent.
    fn sub_agent(&self, agent_id: &str) -> Result<&AgentConfig, String> {
        let config = self
            .agents
            .iter()
            .find(|a| a.id == agent_id)
            .ok_or(format!(
            "unknown agent_id '{agent_id}' — check available sub-agents in the tool description"
        ))?;
        // Block full agents from being spawned to prevent recursive loops.
        if config.tool_access == ToolAccess::All {
            return Err(format!(
                "'{agent_id}' is a full agent and cannot be spawned as a sub-agent"
            ));
        }
        Ok(config)
    }

    /// Run one sub-agent on `task` to completion and return its answer.
    async fn run_one(
        &self,
        config: &AgentConfig,
        task: &str,
        store: &SessionStore,
    ) -> Result<String, String> {
        if self.cancelled() {
            return Err("cancelled".to_string());
        }
        let mut tools = match &config.tool_access {
            ToolAccess::Only(names) => {
                let name_refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
                filtered_registry(&name_refs)
            }
            ToolAccess::All => unreachable!("full agents are refused by sub_agent()"),
        };
        if let Some(policy) = &self.sandbox {
            if tools.get("bash").is_some() {
                tools.register(Box::new(
                    crate::tools::BashTool::new().with_sandbox(policy.clone()),
                ));
            }
            if tools.get("test_runner").is_some() {
                tools.register(Box::new(
                    crate::tools::TestRunnerTool::new().with_sandbox(policy.clone()),
                ));
            }
        }

        // `[router]` or the agent file's `model:` may pick another model;
        // otherwise the sub-agent runs on the parent's.
        let (provider, model_id) = match self
            .router
            .as_ref()
            .and_then(|r| r.for_sub_agent(config.id, config.suggested_model))
        {
            Some(route) => (route.provider, route.model_id),
            None => (self.provider.clone(), self.model_id.clone()),
        };

        let cancel = self.cancel.lock().unwrap().clone();
        let agent = Agent::new(
            provider,
            tools,
            store.clone(),
            // Inherit the parent's permission policy. Sub-agents cannot
            // prompt, so anything that would ask the user is denied.
            self.permissions.clone(),
            config.system_prompt.clone(),
            self.project_context.clone(),
            None,
            model_id,
            self.max_tokens,
            false,
            // Sub-agents don't carry the parent's Config, so no discovered
            // pricing override — turn cost falls back to the static table.
            None,
        )
        .with_hooks(self.hooks.clone());
        agent.set_cancel(cancel);

        let session_id = agent.session_id().await;
        let result = agent.run_turn(task).await;

        // Remove the ephemeral session — it's single-use and would accumulate in the DB.
        let _ = store.delete_session(session_id);

        result.map_err(|e| format!("sub-agent '{}' failed: {e}", config.id))
    }
}

#[async_trait]
impl Tool for SpawnAgentTool {
    fn name(&self) -> &str {
        "spawn_agent"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "agent_id": {
                    "type": "string",
                    "description": "ID of the sub-agent to spawn (e.g. explore, review, test, security, docs, git, general)"
                },
                "task": {
                    "type": "string",
                    "description": "The full task or question to pass to the sub-agent. Be specific — the sub-agent has no prior context."
                },
                "tasks": {
                    "type": "array",
                    "description": format!("Instead of agent_id/task: up to {MAX_PARALLEL} read-only sub-agents to run at the same time."),
                    "maxItems": MAX_PARALLEL,
                    "items": {
                        "type": "object",
                        "properties": {
                            "agent_id": { "type": "string" },
                            "task": { "type": "string" }
                        },
                        "required": ["agent_id", "task"]
                    }
                }
            }
        })
    }

    fn set_cancel(&self, cancel: Arc<AtomicBool>) {
        *self.cancel.lock().unwrap() = cancel;
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        if self.cancelled() {
            return ToolOutput::err("cancelled");
        }
        let requests = match requested(&input) {
            Ok(r) => r,
            Err(e) => return ToolOutput::err(e),
        };
        let mut configs = Vec::with_capacity(requests.len());
        for (agent_id, _) in &requests {
            match self.sub_agent(agent_id) {
                Ok(c) => configs.push(c),
                Err(e) => return ToolOutput::err(e),
            }
        }
        if requests.len() > 1 {
            if let Some(c) = configs.iter().find(|c| !can_run_in_parallel(c)) {
                return ToolOutput::err(format!(
                    "'{}' can change files or run commands, so it can't run alongside other \
                     sub-agents — spawn it on its own",
                    c.id
                ));
            }
        }

        // One store (one connection) shared by every sub-agent of this call.
        let store = match SessionStore::new() {
            Ok(m) => m,
            Err(e) => return ToolOutput::err(format!("failed to init session store: {e}")),
        };

        if let [config] = configs.as_slice() {
            return match self.run_one(config, &requests[0].1, &store).await {
                Ok(r) => ToolOutput::ok(r),
                Err(e) => ToolOutput::err(e),
            };
        }

        let results = futures::future::join_all(
            configs
                .iter()
                .zip(&requests)
                .map(|(config, (_, task))| self.run_one(config, task, &store)),
        )
        .await;
        if self.cancelled() {
            return ToolOutput::err("cancelled");
        }
        let succeeded = results.iter().filter(|r| r.is_ok()).count();
        let mut out = format!("{succeeded} of {} sub-agents finished.", results.len());
        for (i, ((agent_id, task), result)) in requests.iter().zip(&results).enumerate() {
            out.push_str(&format!(
                "\n\n## [{}] {agent_id}: {}\n\n",
                i + 1,
                preview(task)
            ));
            match result {
                Ok(text) => out.push_str(text.trim()),
                Err(e) => out.push_str(&format!("(failed) {e}")),
            }
        }
        if succeeded == 0 {
            ToolOutput::err(out)
        } else {
            ToolOutput::ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(args: serde_json::Value) -> ToolInput {
        ToolInput {
            name: "spawn_agent".into(),
            args: args
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    #[test]
    fn a_call_names_one_agent_or_a_list_of_tasks() {
        let one = requested(&input(
            serde_json::json!({"agent_id": "explore", "task": "x"}),
        ));
        assert_eq!(one.unwrap(), vec![("explore".into(), "x".into())]);
        let many = requested(&input(serde_json::json!({"tasks": [
            {"agent_id": "explore", "task": "a"},
            {"agent_id": "review", "task": "b"}
        ]})))
        .unwrap();
        assert_eq!(many.len(), 2);
        assert_eq!(many[1], ("review".into(), "b".into()));
    }

    #[test]
    fn malformed_and_oversized_task_lists_are_refused() {
        assert!(requested(&input(serde_json::json!({}))).is_err());
        assert!(requested(&input(serde_json::json!({"tasks": []}))).is_err());
        assert!(requested(&input(serde_json::json!({"tasks": "explore"}))).is_err());
        let missing = requested(&input(serde_json::json!({"tasks": [{"agent_id": "x"}]})));
        assert!(missing.unwrap_err().contains("tasks[0] is missing task"));
        let five: Vec<_> = (0..5)
            .map(|_| serde_json::json!({"agent_id": "explore", "task": "t"}))
            .collect();
        let err = requested(&input(serde_json::json!({ "tasks": five }))).unwrap_err();
        assert!(err.contains("at most 4"), "{err}");
    }

    #[test]
    fn only_agents_that_change_nothing_run_in_parallel() {
        let explore = io_agents::builtin::by_id("explore").unwrap();
        assert!(can_run_in_parallel(&explore));
        let build = io_agents::builtin::by_id("build").unwrap();
        assert!(!can_run_in_parallel(&build));
        let writer = AgentConfig {
            tool_access: ToolAccess::only(&["read", "edit"]),
            ..explore.clone()
        };
        assert!(!can_run_in_parallel(&writer));
        let runner = AgentConfig {
            tool_access: ToolAccess::only(&["read", "bash"]),
            ..explore
        };
        assert!(!can_run_in_parallel(&runner));
    }

    #[test]
    fn the_description_lists_custom_sub_agents_and_which_run_alone() {
        let mut agents = io_agents::builtin::all();
        agents.push(AgentConfig {
            id: "linter",
            name: "Linter",
            description: "Checks style",
            system_prompt: "lint".into(),
            tool_access: ToolAccess::only(&["read", "bash"]),
            suggested_model: None,
            single_shot: false,
            auto_allow_writes: false,
        });
        let text = describe(&agents);
        assert!(
            text.contains("  - linter — Checks style (runs alone)"),
            "{text}"
        );
        assert!(text.contains("  - explore — "));
        assert!(
            !text.contains("  - build — "),
            "full agents are not offered"
        );
    }

    #[test]
    fn task_previews_are_one_short_line() {
        assert_eq!(preview("find the parser\nand more"), "find the parser");
        let long = "x".repeat(100);
        assert_eq!(preview(&long).chars().count(), 71);
    }
}
