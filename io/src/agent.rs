use io_agents::AgentConfig;

/// Show an interactive picker of `agents` (the full agents, custom ones
/// included). Returns the chosen config.
pub fn run(current_id: &str, agents: Vec<AgentConfig>) -> anyhow::Result<AgentConfig> {
    let items: Vec<(&str, &str)> = agents.iter().map(|a| (a.name, a.description)).collect();
    let current = agents.iter().position(|a| a.id == current_id);

    println!();
    let picked = io_tui::picker::pick_with_hint(&items, current)?;
    println!();

    agents
        .into_iter()
        .nth(picked)
        .ok_or_else(|| anyhow::anyhow!("picker returned out-of-range index {picked}"))
}
