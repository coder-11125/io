//! Interactive TUI and single-shot runner: agent construction, the per-turn
//! streaming/cancellation/permission dance, and slash command dispatch.

use crate::cost::cost_lines;
use crate::input::{resolve_at_mentions_with_images, splash_read_line, tui_read_line};
use crate::stream::{
    blink_and_print, push_line, LineBuf, PendingPerm, PendingPermission, SCROLL_STEP,
};
use crate::{
    agent, connect, doctor, info_cmd, login, mcp_cmd, memory_cmd, model, permissions, status,
    statusline, style_cmd,
};
use io_runtime::types::SessionId;
use io_runtime::PermissionReply;
use io_tui::picker;
use io_tui::render::{
    clear_prompt_input, draw_prompt_bar, enter_tui, exit_tui, prepare_streaming,
    render_scroll_view, tool_detail, PROMPT_BAR_HEIGHT,
};
use std::io::Write;

// ── Session choice ─────────────────────────────────────────────────────────────

pub(crate) enum SessionChoice {
    New,
    Continue,
    Existing(SessionId),
}

/// Run a flow with mouse capture off. `/connect` and `/login` spend their
/// whole flow in text-entry popups where mouse tracking never contributes
/// anything — and on terminals that report mouse motion continuously, an
/// in-flight mouse-motion escape sequence can race a bare Esc keypress,
/// making Esc look unresponsive until the ambiguous bytes drain. No other
/// terminal state (raw mode, alternate screen) is touched.
async fn without_mouse_capture<T>(
    flow: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
    let result = flow.await;
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
    result
}

/// OAuth sign-in flow for `/login`: pick a provider, then run its login flow.
/// Renders entirely as in-TUI popups — never leaves the alternate screen.
async fn login_flow() -> anyhow::Result<String> {
    let providers = [
        (
            "openai",
            "OpenAI (ChatGPT) — sign in with your ChatGPT account",
        ),
        (
            "anthropic",
            "Anthropic (Claude) — sign in with a Claude subscription",
        ),
    ];
    let labels: Vec<&str> = providers.iter().map(|(_, l)| *l).collect();
    let idx = picker::pick_no_esc(&labels, None)?;
    login::run(providers[idx].0).await
}

// ── Project root detection ─────────────────────────────────────────────────────

pub(crate) fn detect_project_root() -> std::path::PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let mut dir = cwd.clone();
    loop {
        if dir.join(".git").exists() || dir.join(".io").exists() {
            return dir;
        }
        match dir.parent() {
            Some(p) => dir = p.to_path_buf(),
            None => return cwd,
        }
    }
}

// ── Config helpers ─────────────────────────────────────────────────────────────

fn apply_model_spec(config: &mut io_runtime::config::Config, spec: &str) {
    config.apply_model_spec(spec);
}

// ── Agent construction ─────────────────────────────────────────────────────────

/// "`session_start` hooks already fired" for the current session, shared by
/// every agent built for it: `/model`, `/agent` and friends rebuild the agent
/// but must not re-announce the session. `/new` resets it.
/// Read `settings.json` once at startup: report anything unusable and start in
/// `permissions.defaultMode`.
pub(crate) fn apply_startup_settings(root: &std::path::Path) -> Vec<String> {
    let settings = io_runtime::settings::Settings::load(root);
    status::set_vim_enabled(settings.editor_mode.as_deref() == Some("vim"));
    if let (Some(mode), false) = (settings.default_mode, crate::run_opts::get().explicit_mode) {
        status::set_initial_mode(mode);
    }
    settings
        .problems
        .iter()
        .map(|p| format!("settings: {p}"))
        .collect()
}

fn session_gate() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    static GATE: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
        std::sync::OnceLock::new();
    GATE.get_or_init(Default::default).clone()
}

pub(crate) async fn build_agent(
    session: SessionChoice,
    agent_config: &io_agents::AgentConfig,
    model_override: Option<&str>,
) -> anyhow::Result<io_runtime::Agent> {
    let mut config = io_runtime::config::Config::load()?;
    // A `[router.agents]` entry for this (full) agent picks its model; an
    // explicit --model beats it.
    if let Some(spec) = config.router.agents.get(agent_config.id).cloned() {
        apply_model_spec(&mut config, &spec);
    }
    if let Some(spec) = model_override {
        apply_model_spec(&mut config, spec);
    }
    let run_opts = crate::run_opts::get();
    if run_opts.bypass_permissions {
        config.permissions.default = "allow".to_string();
    }
    // Redaction and the audit log are process-wide (sub-agents included).
    config.security.apply();
    let keys = io_runtime::config::KeyStore::load();
    let model_id = config.provider.active_model();
    let pricing_override = config
        .provider
        .pricing_override_for(&config.provider.default);
    let provider = io_runtime::provider::create_provider(&config, &keys)?;
    let router = std::sync::Arc::new(io_runtime::router::Router::new(&config, keys.clone()));
    let memory = io_runtime::memory::SessionStore::new()?;
    let project_root = detect_project_root();
    let cwd = std::env::current_dir().unwrap_or_else(|_| project_root.clone());
    let home = dirs::home_dir();
    let (project_context, memory_files) = io_runtime::instructions::load(&project_root, &cwd);
    // The repo map rides along with the memory files (and so reaches
    // sub-agents too).
    let project_context = match (
        project_context,
        config
            .session
            .repo_map
            .then(|| {
                io_runtime::repomap::build(&project_root, io_runtime::repomap::DEFAULT_BUDGET_CHARS)
            })
            .flatten(),
    ) {
        (Some(ctx), Some(map)) => Some(format!("{ctx}\n\n{map}")),
        (ctx, map) => ctx.or(map),
    };
    // Hooks come from the global config only (see `io_runtime::hooks`) and
    // run in the project root.
    let hooks = io_runtime::Hooks::new(config.hooks.clone(), project_root.clone())
        .with_session_gate(session_gate());
    let settings = io_runtime::settings::Settings::load(&project_root);
    let sandbox = match settings.sandbox.enabled {
        false => None,
        true => {
            let policy = io_runtime::os_sandbox::SandboxPolicy::new(
                project_root.clone(),
                settings.sandbox.network,
                settings.sandbox.writable_paths.clone(),
            );
            if settings.sandbox.allowed_domains.is_empty() {
                Some(policy)
            } else {
                // Only these domains, through io's proxy. The Linux sandbox
                // reaches it through this binary run as a bridge.
                let route = io_runtime::netproxy::start(
                    &settings.sandbox.allowed_domains,
                    std::env::current_exe().ok(),
                )
                .map_err(|e| anyhow::anyhow!("sandbox network proxy: {e}"))?;
                Some(policy.with_proxy(route))
            }
        }
    };
    let mut checker = permissions::apply(
        io_runtime::sandbox::PermissionChecker::from(&config.permissions)
            .with_project_root(project_root.clone())
            .with_interaction_mode(status::current_mode()),
        &settings,
        &project_root,
    );
    if agent_config.auto_allow_writes {
        checker = checker.with_allowed_tools(io_runtime::sandbox::FILE_WRITE_TOOLS);
    }
    let permissions = std::sync::Arc::new(checker);

    let session_id = match session {
        SessionChoice::New => None,
        SessionChoice::Continue => {
            let sessions = memory.list_sessions()?;
            sessions.first().map(|s| s.id)
        }
        SessionChoice::Existing(id) => Some(id),
    };

    let mut tools = io_runtime::tools::default_registry();
    // `fetch` answers a `prompt` about a page by running a one-shot
    // completion with the session's own model.
    let fetch_model = router
        .for_job(io_runtime::router::Job::Fetch)
        .map(|r| r.provider)
        .unwrap_or_else(|| provider.clone());
    tools.register(Box::new(
        io_runtime::tools::FetchTool::new().with_extractor(fetch_model),
    ));
    let spawn_tool = io_runtime::SpawnAgentTool::new(
        provider.clone(),
        model_id.clone(),
        config.session.max_tokens,
        permissions.clone(),
        project_context.clone(),
    )
    .with_agents(io_agents::custom::catalog(&project_root, home.as_deref()))
    .with_hooks(&hooks)
    .with_sandbox(sandbox.clone())
    .with_router(Some(router.clone()));
    tools.register(Box::new(spawn_tool));
    tools.register(Box::new(io_runtime::tools::RememberTool::new(
        &project_root,
        home.as_deref(),
    )));
    if let Some(policy) = sandbox {
        tools.register(Box::new(
            io_runtime::tools::BashTool::new().with_sandbox(policy.clone()),
        ));
        tools.register(Box::new(
            io_runtime::tools::TestRunnerTool::new().with_sandbox(policy),
        ));
    }
    // Language servers and git run in the project root, wherever io was
    // started from.
    tools.register(Box::new(io_runtime::tools::LspTool::new(Some(
        project_root.clone(),
    ))));
    tools.register(Box::new(io_runtime::tools::GitTool::new(Some(
        project_root.clone(),
    ))));
    let mcp = mcp_cmd::manager();
    for tool in mcp.tools() {
        tools.register(tool);
    }
    permissions.mark_read_only(&mcp.read_only_tool_names());

    status::update_badge(status::current_mode(), &config.thinking);

    Ok(io_runtime::Agent::new(
        provider,
        tools,
        memory,
        permissions,
        format!(
            "{}{}{}",
            agent_config.full_system_prompt(),
            run_opts
                .append_system_prompt
                .as_deref()
                .map(|extra| format!("\n\n{extra}"))
                .unwrap_or_default(),
            io_runtime::output_style::prompt_for(
                settings.output_style.as_deref(),
                &io_runtime::output_style::discover(&project_root, home.as_deref()),
            )
        ),
        project_context,
        session_id,
        model_id,
        config.session.max_tokens,
        config.session.auto_compact,
        pricing_override,
    )
    .with_hooks(hooks)
    .with_max_iterations(run_opts.max_turns.unwrap_or(0))
    .with_nested_memory(
        project_root,
        io_runtime::instructions::loaded_set(&memory_files),
    )
    .with_thinking(config.thinking.clone())
    .with_compact_model(
        router
            .for_job(io_runtime::router::Job::Compact)
            .map(|r| r.provider),
    ))
}

// ── Permission dialogs ─────────────────────────────────────────────────────────

/// One option in a permission dialog: its label and hint, the reply it
/// stands for, and what to echo after it is chosen.
struct Choice {
    label: &'static str,
    hint: &'static str,
    reply: PermissionReply,
    echo: &'static str,
}

struct PermissionDialog {
    title: String,
    choices: Vec<Choice>,
    /// The option preselected when the dialog opens (always the safe one).
    initial: usize,
}

fn permission_dialog(pending: &PendingPerm) -> PermissionDialog {
    if pending.name == "exit_plan_mode" {
        // The plan itself was printed above when the call started.
        return PermissionDialog {
            title: "Ready to leave plan mode and start on this plan?".to_string(),
            choices: vec![
                Choice {
                    label: "Yes, and accept edits",
                    hint: "approve the plan; file edits run without asking",
                    reply: PermissionReply::AllowSession,
                    echo: "plan approved — accepting edits",
                },
                Choice {
                    label: "Yes, and approve edits manually",
                    hint: "approve the plan; keep the usual edit prompts",
                    reply: PermissionReply::AllowOnce,
                    echo: "plan approved",
                },
                Choice {
                    label: "No, keep planning",
                    hint: "stay in plan mode and revise",
                    reply: PermissionReply::Deny,
                    echo: "plan not approved — still planning",
                },
            ],
            initial: 2,
        };
    }
    let title = if pending.detail.is_empty() {
        format!("allow \"{}\"?", pending.name)
    } else {
        format!("allow \"{}\" ({})?", pending.name, pending.detail)
    };
    PermissionDialog {
        title,
        choices: vec![
            Choice {
                label: "Yes, once",
                hint: "allow this one call",
                reply: PermissionReply::AllowOnce,
                echo: "yes",
            },
            Choice {
                label: "Always",
                hint: "allow for the rest of the session",
                reply: PermissionReply::AllowSession,
                echo: "always",
            },
            Choice {
                label: "No",
                hint: "deny",
                reply: PermissionReply::Deny,
                echo: "no",
            },
        ],
        // Default to "No" (deny) — the safe choice.
        initial: 2,
    }
}

/// Show `dialog` and return the reply plus what to echo. Esc, `q`, Ctrl+C or
/// a picker failure all count as the last option, which is always a denial.
fn ask_permission(dialog: &PermissionDialog) -> (PermissionReply, &'static str) {
    let items: Vec<(&str, &str)> = dialog.choices.iter().map(|c| (c.label, c.hint)).collect();
    let chosen = picker::pick_permission(&dialog.title, &items, dialog.initial)
        .ok()
        .and_then(|i| dialog.choices.get(i))
        .unwrap_or_else(|| dialog.choices.last().expect("dialogs have options"));
    (chosen.reply, chosen.echo)
}

// ── Single-shot ────────────────────────────────────────────────────────────────

fn prompt_on_stdin(name: &str, input: &serde_json::Value) -> io_runtime::PermissionReply {
    for line in crate::stream::preview_lines(&crate::stream::bash_preview(name, input)) {
        println!("{line}");
    }
    let detail = tool_detail(name, input);
    if detail.is_empty() {
        print!("  allow tool \"{name}\"? [y]es / [a]lways / [N]o: ");
    } else {
        print!("  allow tool \"{name}\" ({detail})? [y]es / [a]lways / [N]o: ");
    }
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return io_runtime::PermissionReply::Deny;
    }
    match line.trim().to_lowercase().as_str() {
        "y" | "yes" => io_runtime::PermissionReply::AllowOnce,
        "a" | "always" => io_runtime::PermissionReply::AllowSession,
        _ => io_runtime::PermissionReply::Deny,
    }
}

pub async fn run_single_shot(prompt: &str, model_override: Option<&str>) -> anyhow::Result<()> {
    let mut config = io_runtime::config::Config::load()?;
    if let Some(spec) = model_override {
        apply_model_spec(&mut config, spec);
    }
    let keys = io_runtime::config::KeyStore::load();
    if let Some(env) = io_runtime::provider::missing_api_key(&config, &keys) {
        anyhow::bail!(
            "no API key found for provider \"{}\".\nExport {env}, or run `io` and use /connect to set one up.",
            config.provider.default
        );
    }

    for note in apply_startup_settings(&detect_project_root()) {
        eprintln!("{note}");
    }
    for note in mcp_cmd::start(false, &detect_project_root()).await {
        eprintln!("{note}");
    }
    let build_config = io_agents::builtin::by_id("build").expect("build agent must exist");
    let agent = build_agent(SessionChoice::New, &build_config, model_override).await?;
    agent.set_prompt_fn(std::sync::Arc::new(prompt_on_stdin));
    let (prompt, images) = resolve_at_mentions_with_images(prompt);
    let response = agent.run_turn_with_images(&prompt, images).await;
    agent.end_session("single_shot").await;
    println!("{}", response?);
    Ok(())
}

// ── Interactive REPL ───────────────────────────────────────────────────────────

/// Show the tail of a resumed conversation in the scrollback.
/// The `/changes` screen for `changes`; applies what the user chose and
/// returns a summary. Reverted hunks are recorded in `revert_note` for the
/// model.
fn review_changes(
    changes: &[io_runtime::review::FileChange],
    theme: &io_tui::render::Theme,
    revert_note: &mut Option<String>,
) -> String {
    use io_runtime::review::Outcome;
    let cwd = std::env::current_dir().unwrap_or_default();
    let shown = |p: &str| {
        std::path::Path::new(p)
            .strip_prefix(&cwd)
            .map(|r| r.display().to_string())
            .unwrap_or_else(|_| p.to_string())
    };
    let views: Vec<io_tui::review::FileView> = changes
        .iter()
        .map(|c| io_tui::review::FileView {
            path: shown(&c.path),
            status: match (&c.before, &c.after) {
                (None, _) => "new file",
                (_, None) => "deleted",
                _ => "modified",
            }
            .to_string(),
            hunks: c
                .hunks()
                .into_iter()
                .map(|h| io_tui::review::HunkView {
                    header: h.header(),
                    lines: h.lines,
                })
                .collect(),
        })
        .collect();
    let choices = match io_tui::review::show(&views, "Review changes", theme) {
        Ok(Some(c)) => c,
        Ok(None) => return "Review closed — nothing was changed.".to_string(),
        Err(e) => return format!("error: {e}"),
    };
    let mut done = Vec::new();
    let mut errors = Vec::new();
    for (change, keep) in changes.iter().zip(&choices) {
        // A deleted file has no text to put hunks back into; leave it.
        if change.after.is_none() {
            continue;
        }
        match io_runtime::review::apply(change, keep) {
            Ok(Outcome::Unchanged) => {}
            Ok(Outcome::Deleted) => done.push(format!("{} (removed again)", shown(&change.path))),
            Ok(Outcome::Written { reverted, total }) => done.push(format!(
                "{} ({reverted} of {total} hunks)",
                shown(&change.path)
            )),
            Err(e) => errors.push(format!("{}: {e}", shown(&change.path))),
        }
    }
    if done.is_empty() && errors.is_empty() {
        return "Kept every change.".to_string();
    }
    if !done.is_empty() {
        let note = format!(
            "[Note from io: the user reviewed your file changes and reverted some of them: {}. \
             Those parts of the files are back to how they were; read a file again before \
             editing it.]",
            done.join(", ")
        );
        *revert_note = Some(match revert_note.take() {
            Some(prev) => format!("{prev}\n{note}"),
            None => note,
        });
    }
    let mut msg = if done.is_empty() {
        String::new()
    } else {
        format!("Reverted: {}", done.join(", "))
    };
    if !errors.is_empty() {
        if !msg.is_empty() {
            msg.push_str(" · ");
        }
        msg.push_str(&format!("failed: {}", errors.join(", ")));
    }
    msg
}

/// The transcript in the pager, opened at `turn` (0-based).
fn open_transcript_at(turns: &[io_runtime::types::Turn], turn: usize) {
    let (lines, starts) = crate::session_cmd::transcript_with_starts(turns);
    let top = starts.get(turn).copied().unwrap_or(0);
    let _ = io_tui::pager::show_at(&lines, &format!("transcript · turn {}", turn + 1), top);
}

fn show_replay(
    turns: &[io_runtime::types::Turn],
    line_buf: &LineBuf,
    theme: &io_tui::render::Theme,
) -> anyhow::Result<()> {
    line_buf.lock().unwrap().clear();
    for line in crate::session_cmd::replay_lines(turns, 6) {
        push_line(line_buf, line);
    }
    crossterm::execute!(
        std::io::stdout(),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
    )?;
    render_scroll_view(&line_buf.lock().unwrap(), 0, theme, PROMPT_BAR_HEIGHT)?;
    Ok(())
}

pub async fn run_interactive(
    new_session: bool,
    continue_session: bool,
    resume: Option<&str>,
    model: Option<&str>,
) -> anyhow::Result<()> {
    let mut config = io_runtime::config::Config::load()?;
    if let Some(spec) = model {
        apply_model_spec(&mut config, spec);
    }
    // Best-effort, non-blocking: fills in context window / pricing from the
    // models.dev catalog if either is missing for the active provider's
    // model. Never awaited, never surfaces errors — see its doc comment.
    // Takes effect on the next agent (re)build, not the one below.
    tokio::spawn(model::auto_fill_missing_model_info());
    let mut theme = io_tui::render::get_theme(&config.theme);
    let line_buf: LineBuf = std::sync::Arc::new(std::sync::Mutex::new(
        std::collections::VecDeque::with_capacity(512),
    ));
    let keys = io_runtime::config::KeyStore::load();
    if let Some(env) = io_runtime::provider::missing_api_key(&config, &keys) {
        use crossterm::style::Stylize;
        println!(
            "{}",
            format!(
                "warning: no API key found for provider \"{}\" — requests will fail.\n         run /connect to set one up, or export {env}.",
                config.provider.default
            )
            .yellow()
        );
        println!();
    }

    // Before the TUI takes the screen: project servers may need a y/n.
    for note in apply_startup_settings(&detect_project_root()) {
        println!("{note}");
    }
    for note in mcp_cmd::start(true, &detect_project_root()).await {
        println!("{note}");
    }

    let mut current_agent = io_agents::builtin::by_id("build").expect("build agent must exist");
    let startup_session = if let Some(id) = resume {
        SessionChoice::Existing(crate::session_cmd::resolve_id(
            &io_runtime::memory::SessionStore::new()?,
            id,
        )?)
    } else if continue_session && !new_session {
        SessionChoice::Continue
    } else {
        SessionChoice::New
    };
    let resuming = resume.is_some() || (continue_session && !new_session);
    let mut agent = build_agent(startup_session, &current_agent, model).await?;

    enter_tui()?;

    let mut last_input_tokens: u32 = 0;
    // What /changes reverted, told to the model with the next prompt so it
    // doesn't assume its edits are still there.
    let mut revert_note: Option<String> = None;
    let mut is_splash = true;
    let mut history = crate::history::History::load();
    // Messages typed while the model was busy, in the order they were sent.
    let mut pending_inputs: std::collections::VecDeque<String> = Default::default();
    // Text carried from the splash box into the full prompt (Alt+Enter).
    let mut seed = String::new();
    if resuming {
        let turns = agent.session_turns().await;
        if !turns.is_empty() {
            show_replay(&turns, &line_buf, &theme)?;
            is_splash = false;
        }
    }

    loop {
        {
            let root = detect_project_root();
            let cwd = std::env::current_dir().unwrap_or_else(|_| root.clone());
            let session_id = agent.session_id().await.to_string();
            statusline::refresh(
                &root,
                &statusline::Snapshot {
                    session_id: &session_id,
                    agent: current_agent.id,
                    provider: agent.provider_id,
                    model: &agent.model_id,
                    mode: agent.interaction_mode().label(),
                    cwd: &cwd,
                    project_dir: &root,
                    context_tokens: last_input_tokens,
                    context_window: agent.context_window(),
                },
            )
            .await;
        }
        // Custom agents and commands are re-read every prompt, so a new or
        // edited file in .io/agents or .io/commands is picked up right away.
        let home = dirs::home_dir();
        let root = detect_project_root();
        let all_agents = io_agents::custom::catalog(&root, home.as_deref());
        let full_agents: Vec<io_agents::AgentConfig> = all_agents
            .iter()
            .filter(|a| a.tool_access == io_agents::ToolAccess::All)
            .cloned()
            .collect();
        let builtin_names: Vec<&str> = io_tui::SLASH_COMMANDS.iter().map(|(n, _)| *n).collect();
        let custom_commands =
            io_runtime::commands::discover(&root, home.as_deref(), &builtin_names);
        io_tui::set_extra_slash_commands(
            &custom_commands
                .iter()
                .map(|c| (format!("/{}", c.name), c.summary()))
                .collect::<Vec<_>>(),
        );
        let mut tab_current = full_agents
            .iter()
            .position(|a| a.id == current_agent.id)
            .unwrap_or(0);

        // A CI watch that finished: report it, and offer (or send) the fix.
        if let Some(outcome) = crate::ci::take_outcome() {
            let mut lines = outcome.lines.clone();
            if outcome.fix_prompt.is_some() {
                if outcome.auto_fix {
                    lines.push("Sending the failures to the agent (ci.auto_fix).".to_string());
                    pending_inputs.push_back("/ci fix".to_string());
                } else if seed.trim().is_empty() {
                    lines.push(
                        "Press Enter to have the agent fix it (the prompt carries the failing logs)."
                            .to_string(),
                    );
                    seed = "/ci fix".to_string();
                } else {
                    lines.push("Type /ci fix to have the agent fix it.".to_string());
                }
            }
            if is_splash {
                is_splash = false;
                crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                )?;
            }
            let _ = notice(&line_buf, &theme, &lines.join("\n"));
        }

        let from_splash = is_splash;
        NOTICE_SHOWN.store(false, std::sync::atomic::Ordering::Relaxed);
        let input = if let Some(next) = pending_inputs.pop_front() {
            next
        } else if is_splash {
            match splash_read_line(&full_agents, &mut tab_current, &agent, &theme) {
                Ok(Some(s)) => {
                    is_splash = false;
                    crossterm::execute!(
                        std::io::stdout(),
                        crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                    )?;
                    if let Some(typed) = s.strip_prefix(crate::input::CONTINUE_MARKER) {
                        // Alt+Enter on the splash: keep typing in the full prompt.
                        seed = typed.to_string();
                        continue;
                    }
                    s
                }
                Ok(None) => break,
                Err(e) => {
                    eprintln!("error: {e}");
                    break;
                }
            }
        } else {
            match tui_read_line(
                &full_agents,
                &mut tab_current,
                &agent,
                last_input_tokens,
                agent.context_window(),
                current_agent.id,
                &theme,
                &line_buf,
                &history,
                &std::mem::take(&mut seed),
            ) {
                Ok(Some(s)) => match s.strip_prefix(crate::input::WAKE_MARKER) {
                    // Woken by a background job: keep what was typed.
                    Some(typed) => {
                        seed = typed.to_string();
                        continue;
                    }
                    None => s,
                },
                Ok(None) => break,
                Err(e) => {
                    let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    continue;
                }
            }
        };

        if tab_current
            != full_agents
                .iter()
                .position(|a| a.id == current_agent.id)
                .unwrap_or(0)
        {
            if let Some(picked) = full_agents.get(tab_current).cloned() {
                current_agent = picked;
                let sid = agent.session_id().await;
                match build_agent(SessionChoice::Existing(sid), &current_agent, None).await {
                    Ok(new_agent) => agent = new_agent,
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error switching agent: {e}"));
                        continue;
                    }
                }
            }
        }

        let input = input.trim().to_string();
        if input.is_empty() {
            continue;
        }
        history.push(&input);

        // `/ci fix` stands for the prompt the last failed CI watch built.
        let mut ci_fix_prompt = if input == "/ci fix" {
            crate::ci::take_fix_prompt()
        } else {
            None
        };

        match input.as_str() {
            "/exit" | "/quit" | "/q" => break,
            "/help" => {
                let mut lines: Vec<String> = [
                    "Commands:",
                    "  /exit, /quit   Exit",
                    "  /help          Show this help",
                    "  /new, /clear   Start a new session",
                    "  /resume        Go back to an earlier session",
                    "  /rename <n>    Name this session",
                    "  /fork          Branch this session into a copy",
                    "  /branches      This session's forks as a tree; pick one to switch",
                    "  /undo          Undo the last turn (files back, prompt back in the box)",
                    "  /export [f]    Write this session to a Markdown file",
                    "  /agent         Switch agent mode",
                    "  /connect       Set up a provider interactively",
                    "  /login         Sign in with OAuth (ChatGPT / Claude)",
                    "  /model         Switch between configured providers",
                    "  /theme         Switch UI theme",
                    "  /config        Toggle session & permission settings",
                    "  /cost          Show API cost summary for current session",
                    "  /context       Fetch real context window, pricing, and tool support",
                    "  /compact [N]   Summarize the conversation, keeping the last N turns as is",
                    "  /pin [n]       Keep turn n (default: the last) word for word through /compact",
                    "  /repomap       The symbol map of the source files (session.repo_map)",
                    "  /output-style  Change how the agent talks (concise, explanatory, …)",
                    "  /status        Version, model, mode, settings, rules, memory, MCP",
                    "  /context       Where the context window is going (/context refresh: re-fetch limits)",
                    "  /todos         The model's current task list",
                    "  /hooks         Configured hooks",
                    "  /agents        Available agents and sub-agents",
                    "  /doctor        Check the installation and environment",
                    "  /add-dir <d>   Let file tools reach another directory this session",
                    "  /logout [p]    Sign out of an OAuth login",
                    "  /usage         API usage and cost (same as /cost)",
                    "  /terminal-setup  Multi-line input and image paste setup",
                    "  /bug           How to report a problem",
                    "  /review [t]    Review uncommitted changes, a PR number or a branch",
                    "  /commit [note] Commit the current changes in this repo's style",
                    "  /pr [note]     Open a pull request for this branch",
                    "  /vim           Toggle Vim-style editing in the prompt",
                    "  Ctrl+R         Search earlier prompts · Up/Down browse them",
                    "  Alt+Enter      New line (also Shift+Enter, Ctrl+J, or end a line with \\)",
                    "  Ctrl+O         Show the full transcript with tool calls",
                    "  /init          Have the agent write a CLAUDE.md for this project",
                    "  /memory        Open a memory file (CLAUDE.md) in your editor",
                    "  #<note>        Save a note to memory (a '#', a space, then the note)",
                    "  /permissions   Show or edit allow/ask/deny rules",
                    "  /mcp           List MCP servers (/mcp reconnect restarts them)",
                    "  /rewind        Restore files to an earlier point in the chat (or Esc Esc)",
                    "  /plan          Enter or leave plan mode (read-only research, then approve a plan)",
                    "  /think [x]     Extended thinking: on|off|low|medium|high|<tokens> (or Alt+T)",
                    "  !<cmd>         Run a shell command",
                    "  Shift+Tab      Cycle mode: default → accept edits → plan",
                    "  Ctrl+V         Attach an image from the clipboard (or @image.png)",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect();
                if !custom_commands.is_empty() {
                    lines.push(String::new());
                    lines.push("Custom commands (.io/commands/*.md, ~/.io/commands/*.md):".into());
                    for c in &custom_commands {
                        lines.push(format!("  /{:<13} {}", c.name, c.summary()));
                    }
                }
                report(
                    "/help",
                    &lines,
                    from_splash,
                    &line_buf,
                    &theme,
                    current_agent.name,
                    &agent,
                )?;
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/cost" => {
                match cost_lines(&agent).await {
                    Ok(lines) => report(
                        &input,
                        &lines,
                        from_splash,
                        &line_buf,
                        &theme,
                        current_agent.name,
                        &agent,
                    )?,
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/context refresh" => {
                match model::refresh_context_window().await {
                    Ok(msg) => {
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => {
                                agent = new_agent;
                                let _ = notice(&line_buf, &theme, &msg);
                            }
                            Err(e) => {
                                let _ = notice(
                                    &line_buf,
                                    &theme,
                                    &format!("error reloading provider: {e}"),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/compact" || input.starts_with("/compact ") => {
                let arg = input["/compact".len()..].trim();
                let msg = match arg.parse::<usize>() {
                    _ if arg.is_empty() => compact_message(agent.compact().await),
                    Ok(keep) => compact_message(agent.compact_keeping(keep).await),
                    Err(_) => "usage: /compact [number of recent turns to keep]".to_string(),
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/audit" || input.starts_with("/audit ") => {
                let arg = input["/audit".len()..].trim();
                let lines = info_cmd::audit_lines(io_runtime::audit::path().as_deref(), arg);
                let _ = io_tui::pager::show(&lines, "audit log");
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                );
                let _ = render_scroll_view(&line_buf.lock().unwrap(), 0, &theme, PROMPT_BAR_HEIGHT);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/pin" || input.starts_with("/pin ") => {
                let arg = input["/pin".len()..].trim();
                let turns = agent.session_turns().await.len();
                let index = if arg.is_empty() {
                    turns
                        .checked_sub(1)
                        .ok_or("Nothing to pin — the session has no turns.")
                } else {
                    match arg.parse::<usize>() {
                        Ok(n) if n >= 1 => Ok(n - 1),
                        _ => Err("usage: /pin [turn number]"),
                    }
                };
                let msg = match index {
                    Ok(i) => match agent.toggle_pin(i).await {
                        Ok(true) => {
                            format!("Pinned turn {} — /compact keeps it word for word.", i + 1)
                        }
                        Ok(false) => format!("Unpinned turn {}.", i + 1),
                        Err(e) => format!("error: {e}"),
                    },
                    Err(usage) => usage.to_string(),
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/undo" => {
                let turns = agent.session_turns().await;
                let msg = match turns.last() {
                    None => "Nothing to undo — the session has no turns.".to_string(),
                    Some(last) => match agent.rewind_to(turns.len() - 1).await {
                        Ok(result) => {
                            seed = crate::session_cmd::undo_seed(&last.user_message);
                            let mut msg = format!(
                                "Undid the last turn: restored {} file(s).",
                                result.files_restored.len()
                            );
                            if !result.files_skipped.is_empty() {
                                msg.push_str(&format!(
                                    " {} file(s) had no snapshot and were left as they are.",
                                    result.files_skipped.len()
                                ));
                            }
                            if last.tool_calls.iter().any(|c| c.tool_name == "bash") {
                                msg.push_str(" Changes made by shell commands are not undone.");
                            }
                            if !seed.is_empty() {
                                msg.push_str(" Its prompt is back in the input box.");
                            }
                            msg
                        }
                        Err(e) => format!("error: {e}"),
                    },
                };
                let _ = notice(&line_buf, &theme, &msg);
                // The prompt goes back into the full view's input box.
                is_splash = false;
                continue;
            }
            "/branches" => {
                let current = agent.session_id().await;
                let picked = io_runtime::memory::SessionStore::new()
                    .and_then(|store| crate::session_cmd::pick_branch(&store, current));
                let msg = match picked {
                    Ok(Some(id)) if id == current => String::new(),
                    Ok(Some(id)) => {
                        agent.end_session("resume").await;
                        session_gate().store(false, std::sync::atomic::Ordering::SeqCst);
                        match build_agent(SessionChoice::Existing(id), &current_agent, None).await {
                            Ok(new_agent) => {
                                agent = new_agent;
                                last_input_tokens = 0;
                                let turns = agent.session_turns().await;
                                show_replay(&turns, &line_buf, &theme)?;
                                is_splash = false;
                                format!("Switched to session {}", crate::session_cmd::short_id(id))
                            }
                            Err(e) => format!("error: {e}"),
                        }
                    }
                    Ok(None) => "This session has no forks yet — /fork makes one.".to_string(),
                    Err(e) if e.is::<picker::Dismissed>() => String::new(),
                    Err(e) => format!("error: {e}"),
                };
                if !msg.is_empty() {
                    let _ = notice(&line_buf, &theme, &msg);
                }
                if from_splash && is_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/repomap" => {
                let enabled = io_runtime::config::Config::load()
                    .map(|c| c.session.repo_map)
                    .unwrap_or(false);
                let mut lines = vec![if enabled {
                    "The model gets this map with the memory files (session.repo_map = true)."
                        .to_string()
                } else {
                    "Not sent to the model — turn it on with /config or \
                     `io config set session.repo_map true`."
                        .to_string()
                }];
                lines.push(String::new());
                match io_runtime::repomap::build(&root, io_runtime::repomap::DEFAULT_BUDGET_CHARS) {
                    Some(map) => lines.extend(map.lines().map(str::to_string)),
                    None => lines.push("No source files with recognised symbols here.".into()),
                }
                let _ = io_tui::pager::show(&lines, "repo map");
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                );
                let _ = render_scroll_view(&line_buf.lock().unwrap(), 0, &theme, PROMPT_BAR_HEIGHT);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/rewind" => {
                let turns = agent.session_turns().await;
                if turns.is_empty() {
                    let _ = notice(
                        &line_buf,
                        &theme,
                        "Nothing to rewind — session has no turns.",
                    );
                    if from_splash && !notice_shown() {
                        is_splash = true;
                    }
                    continue;
                }

                let labels: Vec<(String, String)> = turns
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let msg: String = t.user_message.chars().take(60).collect();
                        let msg = msg.replace('\n', " ");
                        (
                            format!("{}. {msg}", i + 1),
                            format!("{} tool call(s)", t.tool_calls.len()),
                        )
                    })
                    .collect();
                let items: Vec<(&str, &str)> = labels
                    .iter()
                    .map(|(l, h)| (l.as_str(), h.as_str()))
                    .collect();

                println!();
                match picker::pick_with_hint(&items, None) {
                    Ok(turn_index) => {
                        let confirm_label = format!(
                            "Rewind — discard {} turn(s), restore file(s) written since",
                            turns.len() - turn_index
                        );
                        println!();
                        match picker::pick(&["Cancel", &confirm_label], None) {
                            Ok(1) => match agent.rewind_to(turn_index).await {
                                Ok(result) => {
                                    let msg = if result.files_skipped.is_empty() {
                                        format!(
                                            "Rewound {} turn(s), restored {} file(s).",
                                            result.turns_dropped,
                                            result.files_restored.len()
                                        )
                                    } else {
                                        format!(
                                            "Rewound {} turn(s), restored {} file(s) — {} file(s) had no snapshot and were left unchanged.",
                                            result.turns_dropped,
                                            result.files_restored.len(),
                                            result.files_skipped.len()
                                        )
                                    };
                                    let _ = notice(&line_buf, &theme, &msg);
                                }
                                Err(e) => {
                                    let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                                }
                            },
                            Err(e) if !e.is::<picker::Dismissed>() => {
                                let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                            }
                            _ => {}
                        }
                    }
                    Err(e) if !e.is::<picker::Dismissed>() => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                    _ => {}
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/agent" => {
                match agent::run(current_agent.id, full_agents.clone()) {
                    Ok(new_config) => {
                        current_agent = new_config;
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => agent = new_agent,
                            Err(e) => {
                                let _ = notice(
                                    &line_buf,
                                    &theme,
                                    &format!("error reloading agent: {e}"),
                                );
                            }
                        }
                    }
                    Err(e) if !e.is::<picker::Dismissed>() => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                    _ => {}
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/connect" => {
                match without_mouse_capture(connect::run()).await {
                    Ok(msg) => {
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => {
                                agent = new_agent;
                                let _ = notice(&line_buf, &theme, &msg);
                            }
                            Err(e) => {
                                let _ = notice(
                                    &line_buf,
                                    &theme,
                                    &format!("error reloading provider: {e}"),
                                );
                            }
                        }
                    }
                    Err(e) if !e.is::<picker::Dismissed>() => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                    _ => {}
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/login" => {
                match without_mouse_capture(login_flow()).await {
                    Ok(msg) => {
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => {
                                agent = new_agent;
                                let _ = notice(&line_buf, &theme, &msg);
                            }
                            Err(e) => {
                                let _ = notice(
                                    &line_buf,
                                    &theme,
                                    &format!("error reloading provider: {e}"),
                                );
                            }
                        }
                    }
                    Err(e) if !e.is::<picker::Dismissed>() => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                    _ => {}
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/model" => {
                match model::run().await {
                    Ok(()) => {
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => {
                                agent = new_agent;
                                // A router entry for this agent outranks the
                                // default model just picked: say so.
                                if let Some(spec) = io_runtime::config::Config::load()
                                    .ok()
                                    .and_then(|c| c.router.agents.get(current_agent.id).cloned())
                                {
                                    let _ = notice(
                                        &line_buf,
                                        &theme,
                                        &format!(
                                            "The {} agent stays on {spec} ([router.agents] in config.toml); the new model applies to the other agents.",
                                            current_agent.id
                                        ),
                                    );
                                }
                            }
                            Err(e) => {
                                let _ = notice(
                                    &line_buf,
                                    &theme,
                                    &format!("error reloading provider: {e}"),
                                );
                            }
                        }
                    }
                    Err(e) if !e.is::<picker::Dismissed>() => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                    _ => {}
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/new" | "/clear" => {
                agent.end_session("new").await;
                session_gate().store(false, std::sync::atomic::Ordering::SeqCst);
                match build_agent(SessionChoice::New, &current_agent, None).await {
                    Ok(new_agent) => {
                        agent = new_agent;
                        last_input_tokens = 0;
                        line_buf.lock().unwrap().clear();
                        is_splash = true;
                    }
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                        if from_splash && !notice_shown() {
                            is_splash = true;
                        }
                    }
                }
                continue;
            }
            "/config" => {
                match io_tui::settings::run() {
                    Ok(true) => {
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => agent = new_agent,
                            Err(e) => {
                                let _ = notice(
                                    &line_buf,
                                    &theme,
                                    &format!("error reloading agent: {e}"),
                                );
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/theme" => {
                match io_tui::theme::run(theme.name) {
                    Ok(name) => {
                        theme = io_tui::render::get_theme(name);
                        is_splash = true;
                    }
                    Err(e) if !e.is::<picker::Dismissed>() => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                    _ => {
                        if from_splash && !notice_shown() {
                            is_splash = true;
                        }
                    }
                }
                continue;
            }
            _ if input == "/mcp" || input == "/mcp reconnect" => {
                let mut lines = Vec::new();
                if input == "/mcp reconnect" {
                    lines.extend(mcp_cmd::start(false, &detect_project_root()).await);
                    let sid = agent.session_id().await;
                    match build_agent(SessionChoice::Existing(sid), &current_agent, None).await {
                        Ok(new_agent) => agent = new_agent,
                        Err(e) => lines.push(format!("error reloading agent: {e}")),
                    }
                }
                let states = mcp_cmd::manager().states().to_vec();
                if states.is_empty() {
                    lines.push("No MCP servers configured — add one with `io mcp add`.".into());
                }
                lines.extend(mcp_cmd::state_lines(&states));
                report(
                    &input,
                    &lines,
                    from_splash,
                    &line_buf,
                    &theme,
                    current_agent.name,
                    &agent,
                )?;
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/output-style" || input.starts_with("/output-style ") => {
                let result =
                    style_cmd::run(&input["/output-style".len()..], &detect_project_root());
                let msg = match result {
                    Ok(Some(msg)) => {
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => {
                                agent = new_agent;
                                msg
                            }
                            Err(e) => format!("error reloading agent: {e}"),
                        }
                    }
                    Ok(None) => String::new(),
                    Err(e) => format!("error: {e}"),
                };
                if !msg.is_empty() {
                    let _ = notice(&line_buf, &theme, &msg);
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/resume" => {
                let current = agent.session_id().await;
                let picked = io_runtime::memory::SessionStore::new()
                    .and_then(|store| crate::session_cmd::pick_session(&store, current));
                let msg = match picked {
                    Ok(Some(id)) => {
                        agent.end_session("resume").await;
                        session_gate().store(false, std::sync::atomic::Ordering::SeqCst);
                        match build_agent(SessionChoice::Existing(id), &current_agent, None).await {
                            Ok(new_agent) => {
                                agent = new_agent;
                                last_input_tokens = 0;
                                let turns = agent.session_turns().await;
                                show_replay(&turns, &line_buf, &theme)?;
                                is_splash = false;
                                format!("Resumed session {}", crate::session_cmd::short_id(id))
                            }
                            Err(e) => format!("error: {e}"),
                        }
                    }
                    Ok(None) => "No other sessions to resume.".to_string(),
                    Err(e) if e.is::<picker::Dismissed>() => String::new(),
                    Err(e) => format!("error: {e}"),
                };
                if !msg.is_empty() {
                    let _ = notice(&line_buf, &theme, &msg);
                }
                if from_splash && is_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/export" || input.starts_with("/export ") => {
                let session = agent.session_snapshot().await;
                let cwd = std::env::current_dir().unwrap_or_default();
                let path =
                    crate::session_cmd::export_path(&input["/export".len()..], &session, &cwd);
                let msg = match std::fs::write(&path, io_runtime::export::to_markdown(&session)) {
                    Ok(()) => format!("Exported to {}", path.display()),
                    Err(e) => format!("error: {}: {e}", path.display()),
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/rename" || input.starts_with("/rename ") => {
                let name = input["/rename".len()..].trim().to_string();
                let msg = if name.is_empty() {
                    "usage: /rename <name>".to_string()
                } else {
                    match agent.rename_session(&name).await {
                        Ok(()) => format!("Session renamed to \"{name}\""),
                        Err(e) => format!("error: {e}"),
                    }
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/fork" => {
                let original = agent.session_id().await;
                let msg = match agent.fork_session().await {
                    Ok(id) => {
                        match build_agent(SessionChoice::Existing(id), &current_agent, None).await {
                            Ok(new_agent) => {
                                agent = new_agent;
                                format!(
                                    "Forked: now on {} (the original is {})",
                                    crate::session_cmd::short_id(id),
                                    crate::session_cmd::short_id(original)
                                )
                            }
                            Err(e) => format!("error: {e}"),
                        }
                    }
                    Err(e) => format!("error: {e}"),
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/status" | "/context" | "/hooks" | "/agents" | "/todos" | "/bug"
            | "/terminal-setup" | "/doctor" => {
                let root = detect_project_root();
                let lines = match input.as_str() {
                    "/status" => status_report(&agent, &current_agent, &root).await,
                    "/context" => info_cmd::context_lines(
                        &agent.context_breakdown().await,
                        agent.context_window(),
                        last_input_tokens,
                    ),
                    "/hooks" => info_cmd::hooks_lines(
                        &io_runtime::config::Config::load()
                            .map(|c| c.hooks)
                            .unwrap_or_default(),
                    ),
                    "/agents" => info_cmd::agents_lines(current_agent.id, &all_agents),
                    "/todos" => info_cmd::todos_lines(&agent.session_turns().await),
                    "/bug" => info_cmd::bug_lines(
                        env!("CARGO_PKG_VERSION"),
                        agent.provider_id,
                        &agent.model_id,
                    ),
                    "/terminal-setup" => info_cmd::terminal_setup_lines(),
                    _ => doctor::render(&doctor::run_checks(&root)),
                };
                report(
                    &input,
                    &lines,
                    from_splash,
                    &line_buf,
                    &theme,
                    current_agent.name,
                    &agent,
                )?;
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/usage" => {
                match cost_lines(&agent).await {
                    Ok(lines) => report(
                        &input,
                        &lines,
                        from_splash,
                        &line_buf,
                        &theme,
                        current_agent.name,
                        &agent,
                    )?,
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/logout" || input.starts_with("/logout ") => {
                let arg = input["/logout".len()..].trim();
                let msg = match login::logout((!arg.is_empty()).then_some(arg)) {
                    Ok(msg) => {
                        let sid = agent.session_id().await;
                        if let Ok(new_agent) =
                            build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            agent = new_agent;
                        }
                        msg
                    }
                    Err(e) => format!("error: {e}"),
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/add-dir" || input.starts_with("/add-dir ") => {
                let arg = input["/add-dir".len()..].trim();
                let msg = if arg.is_empty() {
                    "usage: /add-dir <directory>".to_string()
                } else {
                    match permissions::add_dir(std::path::Path::new(arg)) {
                        Ok(dir) => {
                            let sid = agent.session_id().await;
                            if let Ok(new_agent) =
                                build_agent(SessionChoice::Existing(sid), &current_agent, None)
                                    .await
                            {
                                agent = new_agent;
                            }
                            format!("Added {} for this session", dir.display())
                        }
                        Err(e) => format!("error: {e}"),
                    }
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/vim" => {
                let on = !status::vim_enabled();
                status::set_vim_enabled(on);
                status::set_vim_label(&agent, None);
                let paths =
                    io_runtime::settings::SettingsPaths::for_project(&detect_project_root());
                let saved = io_runtime::settings::set_value(
                    &paths.user,
                    "editorMode",
                    serde_json::json!(if on { "vim" } else { "normal" }),
                );
                let msg = match saved {
                    Ok(()) if on => "Vim mode on — Esc for Normal mode, i to insert",
                    Ok(()) => "Vim mode off",
                    Err(_) if on => "Vim mode on (could not save the setting)",
                    Err(_) => "Vim mode off (could not save the setting)",
                };
                let _ = notice(&line_buf, &theme, msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/changes" || input.starts_with("/changes ") => {
                let arg = input["/changes".len()..].trim();
                let turns = agent.session_turns().await;
                let (from, scope) = match arg {
                    "all" => (0, "this session"),
                    "" => (turns.len().saturating_sub(1), "the last turn"),
                    n => match n.parse::<usize>() {
                        Ok(n) if n >= 1 => (turns.len().saturating_sub(n), "the last turns"),
                        _ => (usize::MAX, ""),
                    },
                };
                let msg = if from == usize::MAX {
                    "usage: /changes [all | N] — review the last turn's (or N turns', or all) file changes".to_string()
                } else {
                    let changes = io_runtime::review::changes_since(&turns, from);
                    if changes.is_empty() {
                        format!(
                            "No file changes to review from {scope}. (Edits made with bash aren't tracked; /changes all covers the whole session.)"
                        )
                    } else {
                        review_changes(&changes, &theme, &mut revert_note)
                    }
                };
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                );
                let _ = render_scroll_view(&line_buf.lock().unwrap(), 0, &theme, PROMPT_BAR_HEIGHT);
                if !msg.is_empty() {
                    let _ = notice(&line_buf, &theme, &msg);
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if (input == "/ci" || input.starts_with("/ci ")) && ci_fix_prompt.is_none() => {
                let arg = input["/ci".len()..].trim();
                let msg = match arg {
                    "status" => format!("CI watch: {}", crate::ci::status()),
                    "stop" => {
                        if crate::ci::stop() {
                            "Stopped watching CI.".to_string()
                        } else {
                            "No CI watch is running.".to_string()
                        }
                    }
                    "fix" => {
                        "No CI failure to fix — /ci watches the branch's pull request.".to_string()
                    }
                    _ => {
                        let config = io_runtime::config::Config::load().unwrap_or_default();
                        let target = (!arg.is_empty()).then_some(arg);
                        match crate::ci::start(target, config.ci, config.notifications).await {
                            Ok(m) => m,
                            Err(e) => format!("Can't watch CI: {e}"),
                        }
                    }
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/timeline" => {
                let turns = agent.session_turns().await;
                let rows = crate::session_cmd::timeline_rows(&turns);
                // Timeline → a turn's transcript → back to the timeline,
                // until the user closes the timeline.
                while let Ok(Some(turn)) = io_tui::timeline::show(&rows, "timeline") {
                    open_transcript_at(&turns, turn);
                }
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                );
                let _ = render_scroll_view(&line_buf.lock().unwrap(), 0, &theme, PROMPT_BAR_HEIGHT);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/search" || input.starts_with("/search ") => {
                let query = input["/search".len()..].trim().to_string();
                if query.is_empty() {
                    let _ = notice(
                        &line_buf,
                        &theme,
                        "usage: /search <words> — searches every session's prompts and replies",
                    );
                    if from_splash && !notice_shown() {
                        is_splash = true;
                    }
                    continue;
                }
                let current = agent.session_id().await;
                let picked = io_runtime::memory::SessionStore::new()
                    .and_then(|store| crate::session_cmd::pick_search_hit(&store, &query));
                let msg = match picked {
                    Ok(Some((id, turn))) => {
                        let switched = if id == current {
                            Ok(false)
                        } else {
                            agent.end_session("resume").await;
                            session_gate().store(false, std::sync::atomic::Ordering::SeqCst);
                            match build_agent(SessionChoice::Existing(id), &current_agent, None)
                                .await
                            {
                                Ok(new_agent) => {
                                    agent = new_agent;
                                    last_input_tokens = 0;
                                    show_replay(&agent.session_turns().await, &line_buf, &theme)?;
                                    is_splash = false;
                                    Ok(true)
                                }
                                Err(e) => Err(e),
                            }
                        };
                        match switched {
                            Ok(switched) => {
                                open_transcript_at(&agent.session_turns().await, turn);
                                let _ = crossterm::execute!(
                                    std::io::stdout(),
                                    crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                                );
                                let _ = render_scroll_view(
                                    &line_buf.lock().unwrap(),
                                    0,
                                    &theme,
                                    PROMPT_BAR_HEIGHT,
                                );
                                if switched {
                                    format!(
                                        "Switched to session {} (the match is in turn {})",
                                        crate::session_cmd::short_id(id),
                                        turn + 1
                                    )
                                } else {
                                    String::new()
                                }
                            }
                            Err(e) => format!("error: {e}"),
                        }
                    }
                    Ok(None) => format!("No session mentions \"{query}\"."),
                    Err(e) if e.is::<picker::Dismissed>() => String::new(),
                    Err(e) => format!("error: {e}"),
                };
                if !msg.is_empty() {
                    let _ = notice(&line_buf, &theme, &msg);
                }
                if from_splash && is_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/transcript" => {
                let lines = crate::session_cmd::transcript_lines(&agent.session_turns().await);
                let _ = io_tui::pager::show(&lines, "transcript");
                // The pager used the whole screen: bring the REPL back.
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                );
                let _ = render_scroll_view(&line_buf.lock().unwrap(), 0, &theme, PROMPT_BAR_HEIGHT);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/memory" => {
                match memory_cmd::edit_menu(&detect_project_root()) {
                    Ok(Some(msg)) => {
                        // Rebuild so edits to memory files take effect now.
                        let sid = agent.session_id().await;
                        match build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            Ok(new_agent) => agent = new_agent,
                            Err(e) => {
                                let _ = notice(
                                    &line_buf,
                                    &theme,
                                    &format!("error reloading agent: {e}"),
                                );
                            }
                        }
                        let _ = notice(&line_buf, &theme, &msg);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                }
                // The editor used the whole screen: repaint, unless there is
                // a message to keep on screen.
                is_splash = !notice_shown();
                continue;
            }
            _ if memory_cmd::is_quick_add(&input) => {
                match memory_cmd::quick_add(&input, &detect_project_root()) {
                    Ok(Some(msg)) => {
                        let sid = agent.session_id().await;
                        if let Ok(new_agent) =
                            build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                        {
                            agent = new_agent;
                        }
                        let _ = notice(&line_buf, &theme, &msg);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                }
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/permissions" || input.starts_with("/permissions ") => {
                let root = detect_project_root();
                let paths = io_runtime::settings::SettingsPaths::for_project(&root);
                let lines =
                    match permissions::command(&input["/permissions".len()..], &paths, &root) {
                        Ok(lines) => lines,
                        Err(e) => vec![format!("error: {e}")],
                    };
                // Rebuild so new rules take effect now.
                let sid = agent.session_id().await;
                if let Ok(new_agent) =
                    build_agent(SessionChoice::Existing(sid), &current_agent, None).await
                {
                    agent = new_agent;
                }
                report(
                    &input,
                    &lines,
                    from_splash,
                    &line_buf,
                    &theme,
                    current_agent.name,
                    &agent,
                )?;
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            "/plan" => {
                let target = if agent.interaction_mode() == io_runtime::InteractionMode::Plan {
                    io_runtime::InteractionMode::Default
                } else {
                    io_runtime::InteractionMode::Plan
                };
                status::set_mode(&agent, target);
                let msg = match target {
                    io_runtime::InteractionMode::Plan => {
                        "Plan mode on — read-only until you approve a plan (Shift+Tab to cycle)."
                    }
                    _ => "Plan mode off.",
                };
                let _ = notice(&line_buf, &theme, msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input == "/think" || input.starts_with("/think ") => {
                let msg = match status::apply_think_command(&agent, &input["/think".len()..]) {
                    Ok(msg) => msg,
                    Err(e) => format!("error: {e}"),
                };
                let _ = notice(&line_buf, &theme, &msg);
                if from_splash && !notice_shown() {
                    is_splash = true;
                }
                continue;
            }
            _ if input.starts_with('!') => {
                let cmd = input[1..].trim();
                let output = run_bash(cmd).await;
                prepare_streaming()?;
                {
                    use crossterm::{
                        execute,
                        style::{Color, Print, ResetColor, SetForegroundColor},
                    };
                    const MAX_LINES: usize = 50;
                    const MAX_CHARS: usize = 200;
                    let lines: Vec<&str> = output.lines().collect();
                    let truncated = lines.len() > MAX_LINES;
                    for line in lines.iter().take(MAX_LINES) {
                        let s: String = line
                            .trim_end_matches('\r')
                            .chars()
                            .take(MAX_CHARS)
                            .collect();
                        execute!(
                            std::io::stdout(),
                            SetForegroundColor(Color::DarkGrey),
                            Print(format!("  {s}\r\n")),
                            ResetColor,
                        )?;
                        push_line(&line_buf, format!("  {s}"));
                    }
                    if truncated {
                        let remaining = lines.len() - MAX_LINES;
                        let msg = format!(
                            "  … {} more line{}",
                            remaining,
                            if remaining == 1 { "" } else { "s" }
                        );
                        execute!(
                            std::io::stdout(),
                            SetForegroundColor(Color::DarkGrey),
                            Print(format!("{msg}\r\n")),
                            ResetColor,
                        )?;
                        push_line(&line_buf, msg);
                    }
                    std::io::stdout().flush()?;
                }
                render_scroll_view(&line_buf.lock().unwrap(), 0, &theme, PROMPT_BAR_HEIGHT)?;
                continue;
            }
            _ => {}
        }

        // A custom command stands for its prompt; `@file` mentions in the
        // expanded text are resolved like typed ones.
        let source = match io_runtime::commands::find(&input, &custom_commands) {
            Some((command, args)) => io_runtime::commands::expand(command, args),
            None => input.clone(),
        };
        let (mut prompt, images) = resolve_at_mentions_with_images(&source);
        if let Some(fix) = ci_fix_prompt.take() {
            // Not through @file resolution: CI logs are full of `@` tokens.
            prompt = fix;
        } else if input == "/init" {
            prompt = io_runtime::instructions::INIT_PROMPT.to_string();
        } else if let Some(expanded) = crate::git_prompts::expand(&input) {
            prompt = expanded;
        }
        if let Some(note) = revert_note.take() {
            prompt = format!("{note}\n\n{prompt}");
        }
        let image_count = images.len();
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        agent.set_cancel(cancel_flag.clone());

        let (token_tx, token_rx) = tokio::sync::mpsc::channel::<io_runtime::AgentEvent>(64);
        let pending_perm: PendingPermission = std::sync::Arc::new(std::sync::Mutex::new(None));

        clear_prompt_input()?;
        prepare_streaming()?;

        {
            use crossterm::{
                execute,
                style::{Print, ResetColor, SetForegroundColor},
            };
            execute!(
                std::io::stdout(),
                SetForegroundColor(theme.muted),
                Print(format!("  {}\r\n\r\n", input)),
                ResetColor,
            )?;
        }
        push_line(&line_buf, format!("  > {}", input));
        if image_count > 0 {
            let note = format!(
                "  + {image_count} image{} attached",
                if image_count == 1 { "" } else { "s" }
            );
            print!("{note}\r\n\r\n");
            let _ = std::io::stdout().flush();
            push_line(&line_buf, note);
        }
        push_line(&line_buf, String::new());

        crate::stream::reset_meter();
        let turn_started = std::time::Instant::now();
        let turn_config = io_runtime::config::Config::load().unwrap_or_default();
        let notifications = turn_config.notifications.clone();
        let notifications_after = notifications.clone();
        let mut turn_failed = false;
        let print_task = tokio::spawn(blink_and_print(
            token_rx,
            pending_perm.clone(),
            theme,
            line_buf.clone(),
        ));

        let cancel_for_listener = cancel_flag.clone();
        let pending_for_listener = pending_perm.clone();
        let streaming_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let streaming_done2 = streaming_done.clone();
        let (esc_tx, esc_rx) = tokio::sync::oneshot::channel::<()>();
        let stream_scroll = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stream_scroll2 = stream_scroll.clone();
        let line_buf_scroll = line_buf.clone();
        // Ctrl+B moves a running `bash` command to the background; anything
        // typed while the model works is queued and sent when it finishes.
        let background = agent.background_handle();
        let bar_agent = current_agent.name;
        let bar_provider = agent.provider_id;
        let bar_model = agent.model_id.clone();
        let bar_tokens = last_input_tokens;
        let bar_window = agent.context_window();
        let key_listener = tokio::task::spawn_blocking(move || {
            use crossterm::event;
            let mut typed = String::new();
            let mut queue: Vec<String> = Vec::new();
            let mut meter_tick = std::time::Instant::now();
            let mut meter_shown = String::new();
            // Show the typed text in the prompt bar without disturbing the
            // output being streamed above it: hold the terminal for the whole
            // redraw and put the cursor back afterwards.
            let show = |typed: &str, queued: usize| {
                let text = if queued > 0 {
                    format!("(+{queued} queued) {typed}")
                } else {
                    typed.to_string()
                };
                let _guard = std::io::stdout().lock();
                let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::SavePosition);
                let _ = draw_prompt_bar(
                    &text,
                    bar_agent,
                    bar_provider,
                    &bar_model,
                    bar_tokens,
                    bar_window,
                    &theme,
                );
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::cursor::RestorePosition,
                    crossterm::cursor::Hide
                );
            };
            loop {
                if streaming_done2.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }

                // A permission request pauses the stream until answered. Open
                // the arrow picker modal as soon as one is pending — no key
                // press is required to trigger it.
                let pending = pending_for_listener.lock().unwrap().take();
                if let Some(pending) = pending {
                    // What the command would touch, above the question.
                    for line in crate::stream::preview_lines(&pending.preview) {
                        print!(
                            "\r\n\x1b[33m{}\x1b[0m",
                            io_tui::render::sanitize_status(&line)
                        );
                    }
                    if !pending.preview.is_empty() {
                        print!("\r\n");
                    }
                    if !io_tui::render::terminal_focused() {
                        let what = if pending.detail.is_empty() {
                            pending.name.clone()
                        } else {
                            format!("{} {}", pending.name, pending.detail)
                        };
                        crate::notify::send(
                            &notifications,
                            crate::notify::Event::NeedsApproval,
                            "io needs approval",
                            &what.chars().take(120).collect::<String>(),
                            turn_started.elapsed().as_secs(),
                        );
                    }
                    let dialog = permission_dialog(&pending);
                    let (reply, echo) = ask_permission(&dialog);
                    print!("  → {echo}\r\n");
                    let _ = std::io::stdout().flush();
                    let _ = pending.respond.send(reply);
                    continue;
                }

                // Keep the live token/cost meter current (at most twice a
                // second, and only when it changed).
                if meter_tick.elapsed() >= std::time::Duration::from_millis(500) {
                    meter_tick = std::time::Instant::now();
                    let now = io_tui::render::live_meter();
                    if now != meter_shown {
                        meter_shown = now;
                        show(&typed, queue.len());
                    }
                }

                if event::poll(std::time::Duration::from_millis(50)).unwrap_or(false) {
                    let read = event::read();
                    if let Ok(ev) = &read {
                        io_tui::render::track_focus(ev);
                    }
                    match read {
                        Ok(crossterm::event::Event::Key(k))
                            if k.code == crossterm::event::KeyCode::Esc =>
                        {
                            cancel_for_listener.store(true, std::sync::atomic::Ordering::Relaxed);
                            let _ = esc_tx.send(());
                            break;
                        }
                        Ok(crossterm::event::Event::Key(k))
                            if k.kind != crossterm::event::KeyEventKind::Release =>
                        {
                            use crossterm::event::{KeyCode, KeyModifiers};
                            let plain = !k
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
                            match k.code {
                                KeyCode::Char('b')
                                    if k.modifiers.contains(KeyModifiers::CONTROL) =>
                                {
                                    if let Some(flag) = &background {
                                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                    }
                                }
                                KeyCode::Char(c) if plain => {
                                    typed.push(c);
                                    show(&typed, queue.len());
                                }
                                KeyCode::Backspace => {
                                    typed.pop();
                                    show(&typed, queue.len());
                                }
                                KeyCode::Enter if !typed.trim().is_empty() => {
                                    queue.push(std::mem::take(&mut typed));
                                    show(&typed, queue.len());
                                }
                                _ => {}
                            }
                        }
                        Ok(crossterm::event::Event::Mouse(m)) => {
                            let cur = stream_scroll2.load(std::sync::atomic::Ordering::Relaxed);
                            let n = line_buf_scroll.lock().unwrap().len();
                            let next = match m.kind {
                                crossterm::event::MouseEventKind::ScrollUp => {
                                    (cur + SCROLL_STEP).min(n)
                                }
                                crossterm::event::MouseEventKind::ScrollDown if cur > 0 => {
                                    cur.saturating_sub(SCROLL_STEP)
                                }
                                _ => cur,
                            };
                            if next != cur {
                                stream_scroll2.store(next, std::sync::atomic::Ordering::Relaxed);
                                let _ = io_tui::render::render_scroll_view(
                                    &line_buf_scroll.lock().unwrap(),
                                    next,
                                    &theme,
                                    PROMPT_BAR_HEIGHT,
                                );
                                let _ =
                                    crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide);
                            }
                        }
                        Ok(crossterm::event::Event::Resize(_, _)) => {
                            let _ = io_tui::render::handle_resize();
                        }
                        _ => {}
                    }
                }
            }
            (queue, typed)
        });

        tokio::select! {
            result = agent.run_turn_streaming_with_images(&prompt, images, token_tx) => {
                if let Err(e) = result {
                    if !e.is::<io_runtime::Cancelled>() {
                        turn_failed = true;
                        let _ = notice(&line_buf, &theme, &format!("error: {e}"));
                    }
                }
            }
            _ = esc_rx => {}
        }
        // After `/pr`, watch the new pull request's checks.
        if (input == "/pr" || input.starts_with("/pr "))
            && turn_config.ci.watch_after_pr
            && !turn_failed
            && !cancel_flag.load(std::sync::atomic::Ordering::Relaxed)
        {
            let msg =
                match crate::ci::start(None, turn_config.ci.clone(), notifications_after.clone())
                    .await
                {
                    Ok(m) => m,
                    Err(e) => format!("CI watch not started: {e}"),
                };
            push_line(&line_buf, format!("  {msg}"));
        }
        // A long turn that ended while the user was elsewhere.
        let took = turn_started.elapsed().as_secs();
        if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed)
            && crate::notify::turn_worth_notifying(
                &notifications_after,
                took,
                io_tui::render::terminal_focused(),
            )
        {
            let (event, title) = if turn_failed {
                (crate::notify::Event::TurnFailed, "io: the turn failed")
            } else {
                (crate::notify::Event::TurnFinished, "io is done")
            };
            let prompt_preview: String = input.chars().take(80).collect();
            crate::notify::send(
                &notifications_after,
                event,
                title,
                &format!("{prompt_preview} — {}", crate::notify::duration_label(took)),
                took,
            );
        }
        streaming_done.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Ok((queued, unfinished)) = key_listener.await {
            // Cancelling (Esc) drops what was queued; otherwise it goes next.
            if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                pending_inputs.extend(queued);
            }
            seed = unfinished;
        }

        // Approving a plan switches modes inside the agent; follow it.
        status::sync_from_agent(&agent);

        let (agent_thoughts, turn_input_tokens) = print_task.await.unwrap_or((None, 0));
        if turn_input_tokens > last_input_tokens {
            last_input_tokens = turn_input_tokens;
        }
        if let Some(ref t) = agent_thoughts {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                push_line(&line_buf, String::new());
                let prefix = "(thought): ";
                let indent = " ".repeat(prefix.len());
                let ac = io_tui::render::ansi_fg(theme.accent);
                let mu = io_tui::render::ansi_fg(theme.muted);
                let mut thought_lines = trimmed.lines();
                if let Some(first) = thought_lines.next() {
                    push_line(
                        &line_buf,
                        format!("\x01{ac}{prefix}\x1b[0m{mu}{first}\x1b[0m"),
                    );
                    for line in thought_lines {
                        push_line(&line_buf, format!("\x01{indent}{mu}{line}\x1b[0m"));
                    }
                }
                push_line(&line_buf, String::new());
            }
        }
        render_scroll_view(&line_buf.lock().unwrap(), 0, &theme, PROMPT_BAR_HEIGHT)?;
        draw_prompt_bar(
            "",
            current_agent.name,
            agent.provider_id,
            &agent.model_id,
            last_input_tokens,
            agent.context_window(),
            &theme,
        )?;
    }

    agent.end_session("exit").await;
    exit_tui()?;
    Ok(())
}

/// The `/status` report.
async fn status_report(
    agent: &io_runtime::Agent,
    current_agent: &io_agents::AgentConfig,
    root: &std::path::Path,
) -> Vec<String> {
    let settings = io_runtime::settings::Settings::load(root);
    let config = io_runtime::config::Config::load().ok();
    let cwd = std::env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    let home = dirs::home_dir();
    let styles = io_runtime::output_style::discover(root, home.as_deref());
    let style = settings
        .output_style
        .clone()
        .filter(|n| styles.iter().any(|s| &s.name == n))
        .unwrap_or_else(|| "default".to_string());
    let session = agent.session_snapshot().await;
    let mcp = mcp_cmd::manager();
    let thinking = agent.thinking();
    let sandbox = if !settings.sandbox.enabled {
        "off".to_string()
    } else if !settings.sandbox.allowed_domains.is_empty() {
        format!(
            "on (network only to {})",
            settings.sandbox.allowed_domains.join(", ")
        )
    } else if settings.sandbox.network {
        "on (network allowed)".to_string()
    } else {
        "on (no network)".to_string()
    };
    let count = |list| settings.rules_in(list).len();
    info_cmd::status_lines(&info_cmd::Status {
        version: env!("CARGO_PKG_VERSION"),
        cwd: &cwd.display().to_string(),
        project_root: &root.display().to_string(),
        session_id: &session.id.to_string()[..8],
        session_name: session.metadata.name.as_deref(),
        turns: session.turns.len(),
        provider: agent.provider_id,
        model: &agent.model_id,
        agent: current_agent.id,
        mode: agent.interaction_mode().label(),
        permissions: config
            .as_ref()
            .map(|c| c.permissions.default.as_str())
            .unwrap_or("?"),
        thinking: &if thinking.enabled {
            format!("on ({} tokens)", thinking.budget_tokens)
        } else {
            "off".to_string()
        },
        output_style: &style,
        settings_files: settings
            .files
            .iter()
            .map(|(scope, _)| scope.label().to_string())
            .collect(),
        rule_counts: (
            count(io_runtime::settings::RuleList::Allow),
            count(io_runtime::settings::RuleList::Ask),
            count(io_runtime::settings::RuleList::Deny),
        ),
        mcp: (mcp.states().len(), mcp.tool_count()),
        sandbox: &sandbox,
        routes: config
            .as_ref()
            .map(|c| {
                io_runtime::router::Router::new(c, io_runtime::config::KeyStore::load()).describe()
            })
            .unwrap_or_default(),
        ci: crate::ci::status(),
        memory_files: io_runtime::instructions::discover(root, &cwd, home.as_deref())
            .into_iter()
            .map(|f| f.label)
            .collect(),
    })
}

/// What `/compact` reports.
fn compact_message(result: anyhow::Result<io_runtime::CompactResult>) -> String {
    match result {
        Ok(r) if r.turns_compacted == 0 && r.turns_kept == 0 => {
            "Nothing to compact — session has no turns.".to_string()
        }
        Ok(r) if r.turns_compacted == 0 => format!(
            "Nothing to compact — all {} turn(s) are pinned or among the ones to keep.",
            r.turns_kept
        ),
        Ok(r) => {
            let mut msg = format!(
                "Compacted {} turn{} into a summary.",
                r.turns_compacted,
                if r.turns_compacted == 1 { "" } else { "s" }
            );
            if r.turns_kept > 0 {
                msg.push_str(&format!(" Kept {} as they were.", r.turns_kept));
            }
            msg
        }
        Err(e) => format!("error: {e}"),
    }
}

/// Set once a command has put text on screen this iteration. A command run
/// from the splash screen then stays in the full view; otherwise the splash
/// would repaint over its output.
static NOTICE_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn notice_shown() -> bool {
    NOTICE_SHOWN.load(std::sync::atomic::Ordering::Relaxed)
}

/// Report the outcome of a command (one message, possibly several lines).
fn notice(line_buf: &LineBuf, theme: &io_tui::render::Theme, msg: &str) -> anyhow::Result<()> {
    let lines: Vec<&str> = msg.lines().collect();
    print_info_lines(line_buf, theme, &lines)
}

/// Show a read-only command's output. From the splash screen it opens in a
/// popup over the dimmed splash (Esc returns to the splash); in the full view
/// it goes into the scrollback so it stays in the conversation's history.
fn report<S: AsRef<str>>(
    title: &str,
    lines: &[S],
    from_splash: bool,
    line_buf: &LineBuf,
    theme: &io_tui::render::Theme,
    agent_name: &str,
    agent: &io_runtime::Agent,
) -> anyhow::Result<()> {
    if !from_splash {
        return print_info_lines(line_buf, theme, lines);
    }
    let lines: Vec<String> = lines
        .iter()
        .map(|l| l.as_ref().replace('\t', "    "))
        .collect();
    io_tui::popup::show(title, &lines, &mut || {
        io_tui::popup::draw_dimmed_splash(agent_name, agent.provider_id, &agent.model_id, theme)
    })?;
    Ok(())
}

/// Scrollback lines for an info block: control characters dropped, each line
/// cut to the terminal width, a blank line after. `\x01` marks a pre-rendered
/// line (no muted colour, no width cut by the renderer).
fn info_block<S: AsRef<str>>(lines: &[S], width: usize) -> Vec<String> {
    let mut out: Vec<String> = lines
        .iter()
        .map(|line| {
            let text: String = line
                .as_ref()
                .chars()
                .filter(|c| !c.is_control())
                .take(width.saturating_sub(1))
                .collect();
            format!("\x01{text}")
        })
        .collect();
    out.push(String::new());
    out
}

/// Add `lines` to the scrollback and show them (used by /help, /status,
/// command results, …). They go through `line_buf` like model output: text
/// drawn straight onto the rows above the prompt bar is erased by the bar's
/// next redraw, which clears everything below `MAX_INPUT_LINES + 2` rows from
/// the bottom.
fn print_info_lines<S: AsRef<str>>(
    line_buf: &LineBuf,
    theme: &io_tui::render::Theme,
    lines: &[S],
) -> anyhow::Result<()> {
    NOTICE_SHOWN.store(true, std::sync::atomic::Ordering::Relaxed);
    let w = crossterm::terminal::size().map_or(80, |(w, _)| w);
    for line in info_block(lines, w as usize) {
        push_line(line_buf, line);
    }
    render_scroll_view(&line_buf.lock().unwrap(), 0, theme, PROMPT_BAR_HEIGHT)?;
    Ok(())
}

// ── Shell passthrough ──────────────────────────────────────────────────────────

async fn run_bash(cmd: &str) -> String {
    const ALLOWED_SHELLS: &[&str] = &[
        "/bin/sh",
        "/bin/bash",
        "/usr/bin/bash",
        "/bin/zsh",
        "/usr/bin/zsh",
        "/usr/local/bin/bash",
        "/usr/local/bin/zsh",
        "/usr/local/bin/sh",
    ];
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| ALLOWED_SHELLS.contains(&s.as_str()))
        .unwrap_or_else(|| "/bin/sh".to_string());
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::process::Command::new(&shell)
            .arg("-lc")
            .arg(cmd)
            .output(),
    )
    .await;

    match output {
        Ok(Ok(out)) => {
            let mut text = String::from_utf8_lossy(&out.stdout).to_string();
            if !out.status.success() {
                text.push_str(&String::from_utf8_lossy(&out.stderr));
                text.push_str(&format!("\nexit code: {}", out.status.code().unwrap_or(-1)));
            }
            text
        }
        Ok(Err(e)) => format!("error: {e}"),
        Err(_) => "command timed out".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(name: &str, detail: &str) -> PendingPerm {
        let (respond, _rx) = tokio::sync::oneshot::channel();
        PendingPerm {
            name: name.to_string(),
            detail: detail.to_string(),
            preview: Vec::new(),
            respond,
        }
    }

    #[test]
    fn info_blocks_are_prerendered_width_capped_and_followed_by_a_blank_line() {
        let block = info_block(&["  Session: abc", "a\u{1b}[31mred\tb", "0123456789"], 6);
        assert_eq!(block, vec!["\u{1}  Ses", "\u{1}a[31m", "\u{1}01234", ""]);
    }

    #[test]
    fn notice_splits_multi_line_messages() {
        let buf: LineBuf = Default::default();
        let theme = io_tui::render::get_theme("default");
        // Without a terminal the render step fails, but the lines are already
        // in the scrollback by then.
        let _ = notice(&buf, &theme, "one\ntwo");
        let lines: Vec<String> = buf.lock().unwrap().iter().cloned().collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].ends_with("one") && lines[1].ends_with("two"));
        assert!(notice_shown());
    }

    #[test]
    fn ordinary_permission_dialogs_default_to_no() {
        let d = permission_dialog(&pending("bash", "rm -r build"));
        assert_eq!(d.title, "allow \"bash\" (rm -r build)?");
        assert_eq!(d.choices.len(), 3);
        assert_eq!(d.choices[d.initial].reply, PermissionReply::Deny);
        assert_eq!(d.choices[0].reply, PermissionReply::AllowOnce);
        assert_eq!(d.choices[1].reply, PermissionReply::AllowSession);
        assert_eq!(
            permission_dialog(&pending("bash", "")).title,
            "allow \"bash\"?"
        );
    }

    #[test]
    fn the_plan_dialog_maps_onto_the_replies_the_agent_expects() {
        let d = permission_dialog(&pending("exit_plan_mode", ""));
        // "AllowSession" accepts edits, "AllowOnce" leaves edit prompts on.
        let replies: Vec<_> = d.choices.iter().map(|c| c.reply).collect();
        assert_eq!(
            replies,
            [
                PermissionReply::AllowSession,
                PermissionReply::AllowOnce,
                PermissionReply::Deny
            ]
        );
        // Dismissing never approves a plan.
        assert_eq!(d.choices[d.initial].reply, PermissionReply::Deny);
        assert_eq!(d.choices.last().unwrap().reply, PermissionReply::Deny);
    }
}
