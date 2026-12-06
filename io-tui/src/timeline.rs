//! `/timeline`: the session as one row per turn (time, prompt, tool calls,
//! cost), with filters, tool calls folded in or out, and Enter to open the
//! transcript at the chosen turn.
//!
//! Keys: ↑↓ / j k move, PgUp PgDn g G jump, `t` shows or hides each turn's
//! tool calls, `f` cycles the filter (all turns → with tool calls → with
//! failed calls → with file edits), Enter opens the turn, q / Esc closes.

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind},
    execute,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal,
};
use std::io::Write;

/// One tool call under a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLine {
    pub ok: bool,
    /// Whether it changed a file.
    pub edit: bool,
    /// `name  detail`.
    pub text: String,
}

/// One turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// 0-based turn index.
    pub turn: usize,
    /// `HH:MM`, or a date for older turns.
    pub time: String,
    /// The prompt, on one line.
    pub prompt: String,
    /// Tokens / cost, if known.
    pub cost: String,
    pub tools: Vec<ToolLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    WithTools,
    Failures,
    Edits,
}

impl Filter {
    pub fn next(self) -> Self {
        match self {
            Filter::All => Filter::WithTools,
            Filter::WithTools => Filter::Failures,
            Filter::Failures => Filter::Edits,
            Filter::Edits => Filter::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "all turns",
            Filter::WithTools => "turns with tool calls",
            Filter::Failures => "turns with failed calls",
            Filter::Edits => "turns that edited files",
        }
    }

    pub fn keeps(self, row: &Row) -> bool {
        match self {
            Filter::All => true,
            Filter::WithTools => !row.tools.is_empty(),
            Filter::Failures => row.tools.iter().any(|t| !t.ok),
            Filter::Edits => row.tools.iter().any(|t| t.edit),
        }
    }
}

/// A screen line: the row it belongs to (index into `rows`), whether it is
/// the row's own line (selectable) and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub row: usize,
    pub head: bool,
    pub text: String,
}

/// The lines to draw for `rows` under `filter`, with tool calls when
/// `expand`.
pub fn lines(rows: &[Row], filter: Filter, expand: bool) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate().filter(|(_, r)| filter.keeps(r)) {
        let failed = row.tools.iter().filter(|t| !t.ok).count();
        let tools = match (row.tools.len(), failed) {
            (0, _) => String::new(),
            (n, 0) => format!("{n} tool{}", if n == 1 { "" } else { "s" }),
            (n, f) => format!("{n} tool{} ({f} failed)", if n == 1 { "" } else { "s" }),
        };
        out.push(Line {
            row: i,
            head: true,
            text: format!(
                "{:>4}  {:<12} {:<17} {:<14} {}",
                row.turn + 1,
                row.time,
                tools,
                row.cost,
                row.prompt
            ),
        });
        if expand {
            for t in &row.tools {
                out.push(Line {
                    row: i,
                    head: false,
                    text: format!(
                        "                  {} {}",
                        if t.ok { "✓" } else { "✗" },
                        t.text
                    ),
                });
            }
        }
    }
    out
}

/// Index into `lines` of the next (`down`) or previous selectable line from
/// `at`, staying put at either end.
pub fn step(lines: &[Line], at: usize, down: bool) -> usize {
    if down {
        (at + 1..lines.len()).find(|&i| lines[i].head).unwrap_or(at)
    } else {
        (0..at).rev().find(|&i| lines[i].head).unwrap_or(at)
    }
}

/// Show the timeline. Returns the chosen turn (0-based), or `None` when the
/// user closes it. Expects raw mode and the alternate screen.
pub fn show(rows: &[Row], title: &str) -> std::io::Result<Option<usize>> {
    let mut filter = Filter::All;
    let mut expand = false;
    // Start on the latest turn.
    let mut sel_row = rows.len().saturating_sub(1);
    let mut top = 0usize;
    loop {
        let view = lines(rows, filter, expand);
        // Keep the selection on a visible row: the same one, else the
        // nearest earlier, else the first.
        let mut sel = view
            .iter()
            .position(|l| l.head && l.row == sel_row)
            .or_else(|| view.iter().rposition(|l| l.head && l.row < sel_row))
            .or_else(|| view.iter().position(|l| l.head))
            .unwrap_or(0);
        let (w, h) = terminal::size()?;
        let (w, h) = (w as usize, h as usize);
        let body = h.saturating_sub(3).max(1);
        if sel < top {
            top = sel;
        } else if sel >= top + body {
            top = sel + 1 - body;
        }
        let mut out = std::io::stdout();
        execute!(out, terminal::Clear(terminal::ClearType::All), cursor::Hide)?;
        let header = format!(
            "{title} · {} · {} of {} turns",
            filter.label(),
            view.iter().filter(|l| l.head).count(),
            rows.len()
        );
        execute!(
            out,
            cursor::MoveTo(0, 0),
            SetAttribute(Attribute::Bold),
            Print(header.chars().take(w).collect::<String>()),
            SetAttribute(Attribute::Reset),
            cursor::MoveTo(0, 1),
            SetForegroundColor(Color::DarkGrey),
            Print(
                format!(
                    "{:>4}  {:<12} {:<17} {:<14} prompt",
                    "turn", "time", "tools", "cost"
                )
                .chars()
                .take(w)
                .collect::<String>()
            ),
            ResetColor
        )?;
        if view.is_empty() {
            let msg = if rows.is_empty() {
                "Nothing has been said in this session yet."
            } else {
                "No turns match this filter — press f for the next one."
            };
            execute!(out, cursor::MoveTo(2, 2), Print(msg))?;
        }
        for (i, line) in view.iter().enumerate().skip(top).take(body) {
            let y = (2 + i - top) as u16;
            let text: String = line.text.chars().take(w).collect();
            if i == sel {
                execute!(
                    out,
                    cursor::MoveTo(0, y),
                    SetAttribute(Attribute::Reverse),
                    Print(format!("{text:<w$}")),
                    SetAttribute(Attribute::Reset)
                )?;
            } else if line.head {
                execute!(out, cursor::MoveTo(0, y), Print(text))?;
            } else {
                execute!(
                    out,
                    cursor::MoveTo(0, y),
                    SetForegroundColor(Color::DarkGrey),
                    Print(text),
                    ResetColor
                )?;
            }
        }
        let footer = format!(
            " ↑↓ move · Enter open turn · t {} tool calls · f filter · q close ",
            if expand { "hide" } else { "show" }
        );
        execute!(
            out,
            cursor::MoveTo(0, (h - 1) as u16),
            SetForegroundColor(Color::DarkGrey),
            Print(footer.chars().take(w).collect::<String>()),
            ResetColor
        )?;
        out.flush()?;

        match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => match (k.code, k.modifiers) {
                (KeyCode::Char('q') | KeyCode::Esc, _)
                | (KeyCode::Char('c'), KeyModifiers::CONTROL) => return Ok(None),
                (KeyCode::Enter, _) => {
                    return Ok(view.get(sel).map(|l| rows[l.row].turn));
                }
                (KeyCode::Up | KeyCode::Char('k'), _) => sel = step(&view, sel, false),
                (KeyCode::Down | KeyCode::Char('j'), _) => sel = step(&view, sel, true),
                (KeyCode::PageUp, _) => {
                    for _ in 0..body {
                        sel = step(&view, sel, false);
                    }
                }
                (KeyCode::PageDown | KeyCode::Char(' '), _) => {
                    for _ in 0..body {
                        sel = step(&view, sel, true);
                    }
                }
                (KeyCode::Home | KeyCode::Char('g'), _) => {
                    sel = view.iter().position(|l| l.head).unwrap_or(0)
                }
                (KeyCode::End | KeyCode::Char('G'), _) => {
                    sel = view.iter().rposition(|l| l.head).unwrap_or(0)
                }
                (KeyCode::Char('t'), _) => expand = !expand,
                (KeyCode::Char('f'), _) => filter = filter.next(),
                _ => {}
            },
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => sel = step(&view, sel, false),
                MouseEventKind::ScrollDown => sel = step(&view, sel, true),
                _ => {}
            },
            _ => {}
        }
        if let Some(l) = view.get(sel) {
            sel_row = l.row;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(turn: usize, tools: &[(bool, bool)]) -> Row {
        Row {
            turn,
            time: "10:00".into(),
            prompt: format!("prompt {turn}"),
            cost: String::new(),
            tools: tools
                .iter()
                .map(|&(ok, edit)| ToolLine {
                    ok,
                    edit,
                    text: if edit {
                        "edit a.rs".into()
                    } else {
                        "read a.rs".into()
                    },
                })
                .collect(),
        }
    }

    fn rows() -> Vec<Row> {
        vec![
            row(0, &[]),
            row(1, &[(true, false), (true, true)]),
            row(2, &[(false, false)]),
        ]
    }

    #[test]
    fn filters_pick_turns() {
        let r = rows();
        let turns = |f: Filter| -> Vec<usize> {
            lines(&r, f, false).iter().map(|l| r[l.row].turn).collect()
        };
        assert_eq!(turns(Filter::All), [0, 1, 2]);
        assert_eq!(turns(Filter::WithTools), [1, 2]);
        assert_eq!(turns(Filter::Failures), [2]);
        assert_eq!(turns(Filter::Edits), [1]);
        assert_eq!(Filter::Edits.next(), Filter::All);
    }

    #[test]
    fn rows_summarise_and_expand_their_tool_calls() {
        let r = rows();
        let folded = lines(&r, Filter::All, false);
        assert_eq!(folded.len(), 3);
        assert!(folded[1].text.contains("2 tools"));
        assert!(folded[2].text.contains("1 tool (1 failed)"));
        assert!(folded[0].text.trim_start().starts_with("1  10:00"));
        let open = lines(&r, Filter::All, true);
        assert_eq!(open.len(), 6);
        assert!(!open[2].head && open[2].text.trim_start() == "✓ read a.rs");
        assert_eq!(open[3].text.trim_start(), "✓ edit a.rs");
        assert!(open[5].text.contains("✗ read a.rs"));
    }

    #[test]
    fn moving_skips_tool_lines_and_stops_at_the_ends() {
        let open = lines(&rows(), Filter::All, true);
        // 0: turn 1, 1: turn 2, 2-3: its tools, 4: turn 3, 5: its tool
        assert_eq!(step(&open, 1, true), 4);
        assert_eq!(step(&open, 4, false), 1);
        assert_eq!(step(&open, 4, true), 4);
        assert_eq!(step(&open, 0, false), 0);
    }
}
