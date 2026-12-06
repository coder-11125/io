//! Sessions from the user's side: listing, picking one to resume, short ids,
//! export file names, and replaying a resumed conversation into the scrollback.

use io_runtime::memory::{SessionStore, SessionSummary};
use io_runtime::types::{Session, SessionId, Turn};
use io_tui::picker;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Resolve a full session id or a unique prefix of one (as `io session list`
/// shows) against the stored sessions.
pub fn resolve_id(store: &SessionStore, text: &str) -> anyhow::Result<SessionId> {
    let text = text.trim();
    if let Ok(id) = SessionId::from_str(text) {
        return Ok(id);
    }
    if text.len() < 4 {
        anyhow::bail!("'{text}' is too short to identify a session (give at least 4 characters)");
    }
    let matches: Vec<SessionId> = store
        .list_sessions()?
        .into_iter()
        .map(|s| s.id)
        .filter(|id| id.to_string().starts_with(&text.to_lowercase()))
        .collect();
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => anyhow::bail!("no session starts with '{text}'"),
        _ => anyhow::bail!(
            "'{text}' matches {} sessions; give more characters",
            matches.len()
        ),
    }
}

/// Eight-character id for lists.
pub fn short_id(id: SessionId) -> String {
    id.to_string().chars().take(8).collect()
}

/// `2025-01-05 14:03` from an RFC 3339 timestamp.
pub fn short_time(rfc3339: &str) -> String {
    rfc3339
        .get(..16)
        .map(|t| t.replace('T', " "))
        .unwrap_or_else(|| rfc3339.to_string())
}

/// One line per session for `io session list`.
pub fn list_line(s: &SessionSummary) -> String {
    format!(
        "{}  {}  {}  {} turn{}  {}",
        short_id(s.id),
        short_time(&s.updated_at),
        s.title(),
        s.turns,
        if s.turns == 1 { "" } else { "s" },
        s.model.as_deref().unwrap_or("")
    )
    .trim_end()
    .to_string()
}

/// One session in the fork tree: how deep it sits and the line drawn for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub id: SessionId,
    pub depth: usize,
    /// `├─ ` / `└─ ` connectors (with the indentation of the levels above).
    pub prefix: String,
}

/// Lay `sessions` out as a forest: each session under the one it was forked
/// from (when that one is in the list), roots newest first and forks oldest
/// first, depth-first.
pub fn tree_rows(sessions: &[SessionSummary]) -> Vec<TreeRow> {
    let known = |id: &SessionId| sessions.iter().any(|s| s.id == *id);
    let children = |parent: SessionId| {
        let mut kids: Vec<&SessionSummary> = sessions
            .iter()
            .filter(|s| s.parent == Some(parent))
            .collect();
        kids.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        kids
    };
    let mut roots: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| s.parent.as_ref().is_none_or(|p| !known(p)))
        .collect();
    roots.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let mut rows = Vec::new();
    // (session, depth, indentation carried from ancestors, is last sibling)
    let mut stack: Vec<(&SessionSummary, usize, String, bool)> = roots
        .into_iter()
        .rev()
        .map(|s| (s, 0, String::new(), true))
        .collect();
    let mut seen = std::collections::HashSet::new();
    while let Some((s, depth, indent, last)) = stack.pop() {
        if !seen.insert(s.id) {
            continue; // a cycle in hand-edited data; never loop
        }
        let prefix = if depth == 0 {
            String::new()
        } else {
            format!("{indent}{}", if last { "└─ " } else { "├─ " })
        };
        rows.push(TreeRow {
            id: s.id,
            depth,
            prefix,
        });
        let child_indent = if depth == 0 {
            String::new()
        } else {
            format!("{indent}{}", if last { "   " } else { "│  " })
        };
        let kids = children(s.id);
        let n = kids.len();
        for (i, kid) in kids.into_iter().enumerate().rev() {
            stack.push((kid, depth + 1, child_indent.clone(), i + 1 == n));
        }
    }
    rows
}

/// The rows of the one tree that contains `current` (its root and every
/// fork below it), or nothing if `current` is not in the list.
pub fn family_rows(sessions: &[SessionSummary], current: SessionId) -> Vec<TreeRow> {
    let rows = tree_rows(sessions);
    let Some(at) = rows.iter().position(|r| r.id == current) else {
        return Vec::new();
    };
    let start = rows[..=at].iter().rposition(|r| r.depth == 0).unwrap_or(0);
    let end = rows[start + 1..]
        .iter()
        .position(|r| r.depth == 0)
        .map_or(rows.len(), |p| start + 1 + p);
    rows[start..end].to_vec()
}

/// `io session tree`: every stored session, forks under their parents.
pub fn tree_lines(sessions: &[SessionSummary], current: Option<SessionId>) -> Vec<String> {
    tree_rows(sessions)
        .iter()
        .filter_map(|row| {
            let s = sessions.iter().find(|s| s.id == row.id)?;
            let mark = if Some(row.id) == current { "● " } else { "" };
            let fork = s
                .forked_at
                .map(|n| format!(" · forked after turn {n}"))
                .unwrap_or_default();
            Some(format!(
                "{}{mark}{}  {} · {} turn{}{fork}",
                row.prefix,
                short_id(s.id),
                s.title(),
                s.turns,
                if s.turns == 1 { "" } else { "s" }
            ))
        })
        .collect()
}

/// A search hit's snippet with the matched words marked: «word» for plain
/// text, bold when `ansi`.
pub fn mark_snippet(snippet: &str, ansi: bool) -> String {
    let (open, close) = if ansi {
        ("\x1b[1m", "\x1b[22m")
    } else {
        ("«", "»")
    };
    snippet.replace('\u{1}', open).replace('\u{2}', close)
}

/// One line per search hit: session, turn, who said it, when, and the text
/// around the match.
pub fn search_line(hit: &io_runtime::memory::SearchHit, ansi: bool) -> String {
    format!(
        "{}  {}  turn {} ({})  {}  {}",
        short_id(hit.session_id),
        short_time(&hit.updated_at),
        hit.turn + 1,
        if hit.role == "user" { "you" } else { "reply" },
        hit.title(),
        mark_snippet(&hit.snippet, ansi)
    )
}

/// `/search <text>`: pick one of the matching turns. `Ok(None)` when nothing
/// matches; backing out is a [`picker::Dismissed`] error. Returns the session
/// and the (0-based) turn.
pub fn pick_search_hit(
    store: &SessionStore,
    query: &str,
) -> anyhow::Result<Option<(SessionId, usize)>> {
    let hits = store.search(query, 50)?;
    if hits.is_empty() {
        return Ok(None);
    }
    let labels: Vec<(String, String)> = hits
        .iter()
        .map(|h| {
            (
                mark_snippet(&h.snippet, false),
                format!(
                    "{} · turn {} ({}) · {} · {}",
                    h.title(),
                    h.turn + 1,
                    if h.role == "user" { "you" } else { "reply" },
                    short_time(&h.updated_at),
                    short_id(h.session_id)
                ),
            )
        })
        .collect();
    let items: Vec<(&str, &str)> = labels
        .iter()
        .map(|(l, h)| (l.as_str(), h.as_str()))
        .collect();
    println!();
    let i = picker::pick_with_hint(&items, Some(0))?;
    Ok(Some((hits[i].session_id, hits[i].turn)))
}

/// `/branches`: pick a session from the fork tree `current` belongs to.
/// `Ok(None)` when it has no forks (nothing to choose); backing out is a
/// [`picker::Dismissed`] error.
pub fn pick_branch(store: &SessionStore, current: SessionId) -> anyhow::Result<Option<SessionId>> {
    let sessions = store.list_sessions()?;
    let rows = family_rows(&sessions, current);
    if rows.len() < 2 {
        return Ok(None);
    }
    let labels: Vec<(String, String)> = rows
        .iter()
        .filter_map(|row| {
            let s = sessions.iter().find(|s| s.id == row.id)?;
            let mark = if row.id == current { "● " } else { "" };
            let fork = s
                .forked_at
                .map(|n| format!(" · forked after turn {n}"))
                .unwrap_or_default();
            Some((
                format!("{}{mark}{}", row.prefix, s.title()),
                format!(
                    "{} turn{}{fork} · {}",
                    s.turns,
                    if s.turns == 1 { "" } else { "s" },
                    short_id(s.id)
                ),
            ))
        })
        .collect();
    let items: Vec<(&str, &str)> = labels
        .iter()
        .map(|(l, h)| (l.as_str(), h.as_str()))
        .collect();
    let at = rows.iter().position(|r| r.id == current);
    println!();
    let i = picker::pick_with_hint(&items, at)?;
    Ok(Some(rows[i].id))
}

/// The prompt of an undone turn, as it goes back into the input box: the
/// text the user typed, without the `@file` contents and image notes that
/// were added to it before it was sent.
pub fn undo_seed(user_message: &str) -> String {
    let mut text = user_message;
    if text.ends_with(" image(s) were attached to this message]") {
        if let Some(at) = text.rfind("\n\n[") {
            text = &text[..at];
        }
    }
    if let Some(at) = text.find("\n\n<file path=\"") {
        text = &text[..at];
    }
    text.trim().to_string()
}

/// Let the user pick a stored session. `Ok(None)` if they back out or there
/// are none. The session `skip` (the current one) is left out.
pub fn pick_session(store: &SessionStore, skip: SessionId) -> anyhow::Result<Option<SessionId>> {
    let sessions: Vec<SessionSummary> = store
        .list_sessions()?
        .into_iter()
        .filter(|s| s.id != skip && s.turns > 0)
        .collect();
    if sessions.is_empty() {
        return Ok(None);
    }
    let labels: Vec<(String, String)> = sessions
        .iter()
        .map(|s| {
            (
                s.title(),
                format!(
                    "{} turn{} · {} · {}",
                    s.turns,
                    if s.turns == 1 { "" } else { "s" },
                    short_time(&s.updated_at),
                    short_id(s.id)
                ),
            )
        })
        .collect();
    let items: Vec<(&str, &str)> = labels
        .iter()
        .map(|(l, h)| (l.as_str(), h.as_str()))
        .collect();
    println!();
    match picker::pick_with_hint(&items, Some(0)) {
        Ok(i) => Ok(Some(sessions[i].id)),
        Err(e) if e.is::<picker::Dismissed>() => Ok(None),
        Err(e) => Err(e),
    }
}

/// Where `/export [file]` writes: the given path, else a file in `dir` named
/// after the session.
pub fn export_path(arg: &str, session: &Session, dir: &Path) -> PathBuf {
    let arg = arg.trim();
    if !arg.is_empty() {
        return dir.join(arg);
    }
    let stem = session
        .metadata
        .name
        .as_deref()
        .map(slug)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| short_id(session.id));
    dir.join(format!("io-session-{stem}.md"))
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(40).collect()
}

/// Every turn in full — prompts, each tool call with its (trimmed) result, and
/// replies — for the Ctrl+O transcript view.
pub fn transcript_lines(turns: &[Turn]) -> Vec<String> {
    transcript_with_starts(turns).0
}

/// [`transcript_lines`], and the line each turn starts on.
pub fn transcript_with_starts(turns: &[Turn]) -> (Vec<String>, Vec<usize>) {
    const MAX_RESULT_LINES: usize = 25;
    let mut lines = Vec::new();
    let mut starts = Vec::with_capacity(turns.len());
    if turns.is_empty() {
        lines.push("  (nothing has been said yet)".to_string());
    }
    for (i, turn) in turns.iter().enumerate() {
        starts.push(lines.len());
        lines.push(format!("── turn {} ─────────────────────────────", i + 1));
        for (n, l) in turn.user_message.lines().enumerate() {
            lines.push(if n == 0 {
                format!("> {l}")
            } else {
                format!("  {l}")
            });
        }
        for call in &turn.tool_calls {
            let mark = if call.success { "●" } else { "✗" };
            let args = call.input.to_string();
            let args: String = args.chars().take(200).collect();
            lines.push(format!("{mark} {} {args}", call.tool_name));
            let out: Vec<&str> = call.output.lines().collect();
            for l in out.iter().take(MAX_RESULT_LINES) {
                lines.push(format!("    {l}"));
            }
            if out.len() > MAX_RESULT_LINES {
                lines.push(format!(
                    "    … {} more line(s)",
                    out.len() - MAX_RESULT_LINES
                ));
            }
        }
        if let Some(reply) = &turn.assistant_message {
            lines.push(String::new());
            lines.extend(reply.trim().lines().map(|l| format!("  {l}")));
        }
        lines.push(String::new());
    }
    (lines, starts)
}

/// "1.2K" for token counts.
fn compact_count(n: u32) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// `/timeline` rows: one per turn, with its tool calls.
pub fn timeline_rows(turns: &[Turn]) -> Vec<io_tui::timeline::Row> {
    let today = chrono::Local::now().date_naive();
    turns
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let local = t.timestamp.with_timezone(&chrono::Local);
            let time = if local.date_naive() == today {
                local.format("%H:%M").to_string()
            } else {
                local.format("%b %d %H:%M").to_string()
            };
            let prompt = undo_seed(&t.user_message)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let cost = match &t.usage {
                Some(u) => {
                    let tokens = compact_count(
                        u.input_tokens
                            + u.cache_read_tokens
                            + u.cache_write_tokens
                            + u.output_tokens,
                    );
                    match u.cost {
                        Some(c) => format!("{tokens} ${c:.3}"),
                        None => tokens,
                    }
                }
                None => String::new(),
            };
            let tools = t
                .tool_calls
                .iter()
                .map(|c| {
                    let detail = io_tui::render::tool_detail(&c.tool_name, &c.input);
                    io_tui::timeline::ToolLine {
                        ok: c.success,
                        edit: c.success && io_runtime::sandbox::is_file_write_tool(&c.tool_name),
                        text: if detail.is_empty() {
                            c.tool_name.clone()
                        } else {
                            format!("{}  {}", c.tool_name, detail.replace('\n', " "))
                        },
                    }
                })
                .collect();
            io_tui::timeline::Row {
                turn: i,
                time,
                prompt,
                cost,
                tools,
            }
        })
        .collect()
}

/// Scrollback lines that show the last turns of a resumed conversation.
pub fn replay_lines(turns: &[Turn], max_turns: usize) -> Vec<String> {
    let start = turns.len().saturating_sub(max_turns);
    let mut lines = Vec::new();
    if start > 0 {
        lines.push(format!("  … {start} earlier turn(s) not shown"));
        lines.push(String::new());
    }
    for turn in &turns[start..] {
        for (i, l) in turn.user_message.lines().enumerate() {
            lines.push(if i == 0 {
                format!("  > {l}")
            } else {
                format!("    {l}")
            });
        }
        lines.push(String::new());
        if !turn.tool_calls.is_empty() {
            lines.push(format!("  ({} tool call(s))", turn.tool_calls.len()));
        }
        if let Some(reply) = &turn.assistant_message {
            for l in reply.trim().lines() {
                lines.push(format!("  {l}"));
            }
        }
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(user: &str, reply: &str, tools: usize) -> Turn {
        Turn {
            id: uuid::Uuid::new_v4(),
            timestamp: chrono::Utc::now(),
            user_message: user.into(),
            assistant_message: Some(reply.into()),
            tool_calls: (0..tools)
                .map(|_| io_runtime::types::ToolCallRecord {
                    tool_name: "bash".into(),
                    input: serde_json::json!({}),
                    output: String::new(),
                    success: true,
                    duration_ms: 0,
                    pre_edit_snapshot: None,
                })
                .collect(),
            usage: None,
        }
    }

    #[test]
    fn transcript_starts_point_at_each_turn_header() {
        let turns = vec![turn("one", "r1", 2), turn("two", "r2", 0)];
        let (lines, starts) = transcript_with_starts(&turns);
        assert_eq!(starts.len(), 2);
        assert!(lines[starts[0]].starts_with("── turn 1"));
        assert!(lines[starts[1]].starts_with("── turn 2"));
        assert_eq!(lines, transcript_lines(&turns));
    }

    #[test]
    fn timeline_rows_carry_prompts_tools_and_costs() {
        let mut t = turn("fix\nthe   bug\n\n<file path=\"a\">x</file>", "ok", 1);
        t.tool_calls[0].tool_name = "edit".into();
        t.tool_calls[0].input = serde_json::json!({"path": "src/a.rs"});
        t.usage = Some(io_runtime::types::TurnUsage {
            input_tokens: 1200,
            output_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost: Some(0.0123),
        });
        let mut failed = turn("run it", "no", 1);
        failed.tool_calls[0].success = false;
        let rows = timeline_rows(&[t, failed]);
        assert_eq!(rows[0].prompt, "fix the bug");
        assert_eq!(rows[0].cost, "1.5K $0.012");
        assert!(rows[0].tools[0].edit && rows[0].tools[0].text.starts_with("edit"));
        assert!(!rows[1].tools[0].ok && !rows[1].tools[0].edit);
        assert_eq!(rows[1].cost, "");
        assert_eq!(rows[1].turn, 1);
    }

    #[test]
    fn search_hits_mark_their_matches() {
        let hit = io_runtime::memory::SearchHit {
            session_id: SessionId::new(),
            turn: 2,
            role: "assistant".into(),
            snippet: "the \u{1}tokenizer\u{2} is fine".into(),
            updated_at: "2025-01-05T14:03:22+00:00".into(),
            session_name: Some("parser".into()),
            first_message: None,
        };
        assert_eq!(mark_snippet(&hit.snippet, false), "the «tokenizer» is fine");
        assert_eq!(
            mark_snippet(&hit.snippet, true),
            "the \x1b[1mtokenizer\x1b[22m is fine"
        );
        let line = search_line(&hit, false);
        assert!(
            line.contains("turn 3 (reply)  parser  the «tokenizer» is fine"),
            "{line}"
        );
    }

    #[test]
    fn short_times_and_ids() {
        assert_eq!(
            short_time("2025-01-05T14:03:22.123+00:00"),
            "2025-01-05 14:03"
        );
        assert_eq!(short_time("x"), "x");
        let id = SessionId::new();
        assert_eq!(short_id(id).len(), 8);
        assert!(id.to_string().starts_with(&short_id(id)));
    }

    #[test]
    fn export_names_come_from_the_argument_or_the_session() {
        let mut s = Session::new("m".into(), "p".into());
        let dir = Path::new("/work");
        assert_eq!(
            export_path("out.md", &s, dir),
            PathBuf::from("/work/out.md")
        );
        assert_eq!(
            export_path("", &s, dir),
            PathBuf::from(format!("/work/io-session-{}.md", short_id(s.id)))
        );
        s.metadata.name = Some("Fix the Login!! bug".into());
        assert_eq!(
            export_path("  ", &s, dir),
            PathBuf::from("/work/io-session-fix-the-login-bug.md")
        );
        s.metadata.name = Some("!!!".into());
        assert!(export_path("", &s, dir)
            .to_string_lossy()
            .contains(&short_id(s.id)));
    }

    #[test]
    fn the_transcript_includes_tool_calls_and_trims_long_results() {
        let mut t = turn("do it\nplease", "all done", 1);
        t.tool_calls[0].output = (0..40)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        t.tool_calls[0].success = false;
        let lines = transcript_lines(&[t]);
        assert!(lines[0].contains("turn 1"));
        assert_eq!(lines[1], "> do it");
        assert_eq!(lines[2], "  please");
        assert!(lines.iter().any(|l| l.starts_with("✗ bash")));
        assert!(lines.contains(&"    row 24".to_string()));
        assert!(!lines.contains(&"    row 25".to_string()));
        assert!(lines.contains(&"    … 15 more line(s)".to_string()));
        assert!(lines.contains(&"  all done".to_string()));
        assert!(transcript_lines(&[])[0].contains("nothing has been said"));
    }

    #[test]
    fn replay_shows_the_tail_of_the_conversation() {
        let turns: Vec<Turn> = (1..=4)
            .map(|i| turn(&format!("q{i}"), &format!("a{i}\nmore"), i % 2))
            .collect();
        let lines = replay_lines(&turns, 2);
        assert_eq!(lines[0], "  … 2 earlier turn(s) not shown");
        assert!(lines.contains(&"  > q3".to_string()));
        assert!(lines.contains(&"  (1 tool call(s))".to_string()));
        assert!(lines.contains(&"  more".to_string()));
        assert!(!lines.contains(&"  > q2".to_string()));
        assert!(replay_lines(&turns, 10)[0].starts_with("  > q1"));
        assert!(replay_lines(&[], 3).is_empty());
    }

    fn summary(id: SessionId, parent: Option<SessionId>, created: &str) -> SessionSummary {
        SessionSummary {
            id,
            created_at: created.into(),
            updated_at: created.into(),
            name: Some(format!("s{created}")),
            first_message: None,
            turns: 2,
            model: None,
            parent,
            forked_at: parent.map(|_| 1),
        }
    }

    #[test]
    fn forks_are_drawn_under_their_parents() {
        let (root, a, b, a1, other) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        let list = vec![
            summary(other, None, "1"),
            summary(b, Some(root), "4"),
            summary(a1, Some(a), "5"),
            summary(root, None, "2"),
            summary(a, Some(root), "3"),
        ];
        let rows = tree_rows(&list);
        let order: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        // Roots newest first; forks oldest first, depth-first.
        assert_eq!(order, vec![root, a, a1, b, other]);
        let prefixes: Vec<&str> = rows.iter().map(|r| r.prefix.as_str()).collect();
        assert_eq!(prefixes, ["", "├─ ", "│  └─ ", "└─ ", ""]);

        let family: Vec<SessionId> = family_rows(&list, a1).iter().map(|r| r.id).collect();
        assert_eq!(family, vec![root, a, a1, b]);
        assert_eq!(family_rows(&list, other).len(), 1);
        assert!(family_rows(&list, SessionId::new()).is_empty());

        let lines = tree_lines(&list, Some(a));
        assert!(lines[1].starts_with("├─ ● "), "{}", lines[1]);
        assert!(lines[1].contains("forked after turn 1"));
    }

    #[test]
    fn a_fork_whose_parent_is_gone_is_a_root() {
        let orphan = summary(SessionId::new(), Some(SessionId::new()), "1");
        let rows = tree_rows(&[orphan]);
        assert_eq!((rows.len(), rows[0].depth), (1, 0));
    }

    #[test]
    fn undo_puts_back_only_what_was_typed() {
        assert_eq!(undo_seed("fix it"), "fix it");
        assert_eq!(
            undo_seed("look at @a.rs\n\n<file path=\"a.rs\">\nfn x() {}\n</file>"),
            "look at @a.rs"
        );
        assert_eq!(
            undo_seed("what is this?\n\n[2 image(s) were attached to this message]"),
            "what is this?"
        );
        assert_eq!(undo_seed("keep\n\n[this] text"), "keep\n\n[this] text");
    }

    #[tokio::test]
    async fn ids_resolve_by_unique_prefix() {
        let path = std::env::temp_dir().join(format!("io_sess_{}.db", uuid::Uuid::new_v4()));
        let store = SessionStore::with_path(path).unwrap();
        let a = Session::new("m".into(), "p".into());
        store.save_session(&a).await.unwrap();
        let prefix: String = a.id.to_string().chars().take(6).collect();
        assert_eq!(resolve_id(&store, &prefix).unwrap(), a.id);
        assert_eq!(resolve_id(&store, &a.id.to_string()).unwrap(), a.id);
        assert!(resolve_id(&store, "zzzz").is_err());
        assert!(resolve_id(&store, "ab").is_err());
    }
}
