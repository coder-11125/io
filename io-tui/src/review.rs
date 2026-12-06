//! The `/changes` review screen: every changed file's hunks, unified or side
//! by side (when the terminal is at least [`SIDE_BY_SIDE_MIN`] columns
//! wide), each one kept or reverted before anything is written.
//!
//! Keys: ↓ ↑ / j k move between hunks (across files), → ← / n p / Tab
//! switch files, Space toggles the hunk, `r` reverts and `a` keeps it, `R` /
//! `A` do the same for the whole file, `s` switches unified / side by side,
//! Enter applies, q / Esc leaves everything as it is.
//!
//! The screen only decides; the caller applies the choices (see
//! `io_runtime::review`).

use crate::render::Theme;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind},
    execute,
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
    terminal,
};
use std::io::Write;

/// Terminals at least this wide show hunks side by side.
pub const SIDE_BY_SIDE_MIN: usize = 140;

/// A hunk as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkView {
    pub header: String,
    /// `' '`, `'-'` or `'+'` and the line.
    pub lines: Vec<(char, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileView {
    pub path: String,
    /// "new file", "modified", "deleted".
    pub status: String,
    pub hunks: Vec<HunkView>,
}

/// How a piece of a screen line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Dim,
    Add,
    Del,
    /// A hunk header: selected or not, kept or reverted.
    Header {
        selected: bool,
        keep: bool,
    },
}

pub type Styled = Vec<(Tone, String)>;

/// One side-by-side row: the old line (left) and the new one (right).
pub type SidePair = (Option<(char, String)>, Option<(char, String)>);

/// Context lines go on both sides; each run of removed lines is paired with
/// the run of added lines that follows it.
pub fn side_by_side(lines: &[(char, String)]) -> Vec<SidePair> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].0 == ' ' {
            rows.push((Some(lines[i].clone()), Some(lines[i].clone())));
            i += 1;
            continue;
        }
        let dels: Vec<_> = lines[i..]
            .iter()
            .take_while(|(t, _)| *t == '-')
            .cloned()
            .collect();
        i += dels.len();
        let adds: Vec<_> = lines[i..]
            .iter()
            .take_while(|(t, _)| *t == '+')
            .cloned()
            .collect();
        i += adds.len();
        for k in 0..dels.len().max(adds.len()) {
            rows.push((dels.get(k).cloned(), adds.get(k).cloned()));
        }
    }
    rows
}

fn fit(s: &str, width: usize) -> String {
    let cut: String = s.chars().take(width).collect();
    let pad = width.saturating_sub(cut.chars().count());
    format!("{cut}{}", " ".repeat(pad))
}

fn tone_of(t: char) -> Tone {
    match t {
        '+' => Tone::Add,
        '-' => Tone::Del,
        _ => Tone::Plain,
    }
}

/// The lines for one file and where each hunk's header is.
pub fn body(
    file: &FileView,
    keep: &[bool],
    selected: usize,
    width: usize,
    split: bool,
) -> (Vec<Styled>, Vec<usize>) {
    let mut out: Vec<Styled> = Vec::new();
    let mut starts = Vec::new();
    for (i, h) in file.hunks.iter().enumerate() {
        let k = keep.get(i).copied().unwrap_or(true);
        starts.push(out.len());
        let mark = if k { "keep  " } else { "REVERT" };
        let pointer = if i == selected { "▶" } else { " " };
        out.push(vec![(
            Tone::Header {
                selected: i == selected,
                keep: k,
            },
            fit(
                &format!(
                    "{pointer} [{mark}] hunk {}/{} {}",
                    i + 1,
                    file.hunks.len(),
                    h.header
                ),
                width,
            ),
        )]);
        if split {
            let half = width.saturating_sub(3) / 2;
            for (l, r) in side_by_side(&h.lines) {
                let side = |s: &Option<(char, String)>| match s {
                    Some((t, text)) => (tone_of(*t), fit(&format!("{t} {text}"), half)),
                    None => (Tone::Dim, " ".repeat(half)),
                };
                out.push(vec![side(&l), (Tone::Dim, " │ ".into()), side(&r)]);
            }
        } else {
            for (t, text) in &h.lines {
                out.push(vec![(tone_of(*t), fit(&format!("{t} {text}"), width))]);
            }
        }
        out.push(vec![(Tone::Plain, String::new())]);
    }
    (out, starts)
}

/// Where the selection moves: next/previous hunk, crossing into the
/// next/previous file. Returns (file, hunk).
pub fn step(files: &[FileView], file: usize, hunk: usize, down: bool) -> (usize, usize) {
    if down {
        if hunk + 1 < files[file].hunks.len() {
            (file, hunk + 1)
        } else if file + 1 < files.len() {
            (file + 1, 0)
        } else {
            (file, hunk)
        }
    } else if hunk > 0 {
        (file, hunk - 1)
    } else if file > 0 {
        (file - 1, files[file - 1].hunks.len().saturating_sub(1))
    } else {
        (file, hunk)
    }
}

/// Show the review. Returns, per file, whether to keep each hunk, or `None`
/// if the user backs out. Expects raw mode and the alternate screen.
pub fn show(
    files: &[FileView],
    title: &str,
    theme: &Theme,
) -> std::io::Result<Option<Vec<Vec<bool>>>> {
    let mut keep: Vec<Vec<bool>> = files.iter().map(|f| vec![true; f.hunks.len()]).collect();
    let (mut file, mut hunk) = (0usize, 0usize);
    let mut scroll = 0usize;
    let mut split_pref: Option<bool> = None;
    loop {
        let (w, h) = terminal::size()?;
        let (w, h) = (w as usize, h as usize);
        let split = split_pref.unwrap_or(w >= SIDE_BY_SIDE_MIN);
        let rows = h.saturating_sub(3).max(1);
        let f = &files[file];
        let (lines, starts) = body(f, &keep[file], hunk, w, split);
        // Keep the selected hunk's header on screen, with its body if it fits.
        let start = starts.get(hunk).copied().unwrap_or(0);
        if start < scroll || start >= scroll + rows {
            scroll = start.saturating_sub(1);
        }
        let reverted: usize = keep.iter().flatten().filter(|k| !**k).count();
        let mut out = std::io::stdout();
        execute!(out, terminal::Clear(terminal::ClearType::All), cursor::Hide)?;
        let head = format!(
            "{title} · file {}/{} · {} ({}) · {} hunk(s) to revert",
            file + 1,
            files.len(),
            f.path,
            f.status,
            reverted
        );
        execute!(
            out,
            cursor::MoveTo(0, 0),
            SetAttribute(Attribute::Bold),
            Print(head.chars().take(w).collect::<String>()),
            SetAttribute(Attribute::Reset)
        )?;
        if f.hunks.is_empty() {
            execute!(out, cursor::MoveTo(2, 2), Print("(no text changes)"))?;
        }
        for (i, line) in lines.iter().enumerate().skip(scroll).take(rows) {
            execute!(out, cursor::MoveTo(0, (1 + i - scroll) as u16))?;
            for (tone, text) in line {
                match tone {
                    Tone::Plain => execute!(out, Print(text))?,
                    Tone::Dim => execute!(
                        out,
                        SetForegroundColor(theme.muted),
                        Print(text),
                        ResetColor
                    )?,
                    Tone::Add => execute!(
                        out,
                        SetForegroundColor(theme.diff_add_fg),
                        SetBackgroundColor(theme.diff_add_bg),
                        Print(text),
                        ResetColor
                    )?,
                    Tone::Del => execute!(
                        out,
                        SetForegroundColor(theme.diff_del_fg),
                        SetBackgroundColor(theme.diff_del_bg),
                        Print(text),
                        ResetColor
                    )?,
                    Tone::Header { selected, keep } => {
                        let color = if *keep { theme.accent } else { Color::Red };
                        if *selected {
                            execute!(
                                out,
                                SetForegroundColor(color),
                                SetAttribute(Attribute::Reverse),
                                Print(text),
                                SetAttribute(Attribute::Reset),
                                ResetColor
                            )?;
                        } else {
                            execute!(out, SetForegroundColor(color), Print(text), ResetColor)?;
                        }
                    }
                }
            }
        }
        let footer = " j/k hunk · n/p file · Space toggle · r/a revert/keep · R/A whole file · s layout · Enter apply · q cancel ";
        execute!(
            out,
            cursor::MoveTo(0, (h - 1) as u16),
            SetForegroundColor(theme.muted),
            Print(footer.chars().take(w).collect::<String>()),
            ResetColor
        )?;
        out.flush()?;

        let total_hunks = files[file].hunks.len();
        match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => match (k.code, k.modifiers) {
                (KeyCode::Char('q') | KeyCode::Esc, _)
                | (KeyCode::Char('c'), KeyModifiers::CONTROL) => return Ok(None),
                (KeyCode::Enter, _) => return Ok(Some(keep)),
                (KeyCode::Down | KeyCode::Char('j'), _) => {
                    (file, hunk) = step(files, file, hunk, true)
                }
                (KeyCode::Up | KeyCode::Char('k'), _) => {
                    (file, hunk) = step(files, file, hunk, false)
                }
                (KeyCode::Right | KeyCode::Tab | KeyCode::Char('n'), _)
                    if file + 1 < files.len() =>
                {
                    (file, hunk, scroll) = (file + 1, 0, 0)
                }
                (KeyCode::Left | KeyCode::BackTab | KeyCode::Char('p'), _) if file > 0 => {
                    (file, hunk, scroll) = (file - 1, 0, 0)
                }
                (KeyCode::Char(' '), _) if hunk < total_hunks => {
                    keep[file][hunk] = !keep[file][hunk]
                }
                (KeyCode::Char('r'), _) if hunk < total_hunks => keep[file][hunk] = false,
                (KeyCode::Char('a'), _) if hunk < total_hunks => keep[file][hunk] = true,
                (KeyCode::Char('R'), _) => keep[file].iter_mut().for_each(|k| *k = false),
                (KeyCode::Char('A'), _) => keep[file].iter_mut().for_each(|k| *k = true),
                (KeyCode::Char('s'), _) => split_pref = Some(!split),
                (KeyCode::PageDown, _) => {
                    scroll = (scroll + rows).min(lines.len().saturating_sub(1))
                }
                (KeyCode::PageUp, _) => scroll = scroll.saturating_sub(rows),
                _ => {}
            },
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => scroll = scroll.saturating_sub(3),
                MouseEventKind::ScrollDown => {
                    scroll = (scroll + 3).min(lines.len().saturating_sub(1))
                }
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(t: char, s: &str) -> (char, String) {
        (t, s.to_string())
    }

    fn file(hunks: usize) -> FileView {
        FileView {
            path: "a.rs".into(),
            status: "modified".into(),
            hunks: (0..hunks)
                .map(|i| HunkView {
                    header: format!("@@ -{i} +{i} @@"),
                    lines: vec![l(' ', "ctx"), l('-', "old"), l('+', "new")],
                })
                .collect(),
        }
    }

    #[test]
    fn side_by_side_pairs_removals_with_additions() {
        let rows = side_by_side(&[
            l(' ', "a"),
            l('-', "b"),
            l('-', "c"),
            l('+', "B"),
            l(' ', "d"),
            l('+', "e"),
        ]);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[1], (Some(l('-', "b")), Some(l('+', "B"))));
        assert_eq!(rows[2], (Some(l('-', "c")), None));
        assert_eq!(rows[4], (None, Some(l('+', "e"))));
    }

    #[test]
    fn the_body_marks_the_selection_and_reverted_hunks() {
        let (lines, starts) = body(&file(2), &[true, false], 1, 60, false);
        assert_eq!(starts, [0, 5]);
        let header = |i: usize| match &lines[i][0] {
            (Tone::Header { selected, keep }, text) => (*selected, *keep, text.clone()),
            other => panic!("{other:?}"),
        };
        let (sel, keep, text) = header(0);
        assert!(!sel && keep && text.starts_with("  [keep  ] hunk 1/2"));
        let (sel, keep, text) = header(5);
        assert!(sel && !keep && text.starts_with("▶ [REVERT] hunk 2/2"));
        assert_eq!(lines[2][0], (Tone::Del, format!("{:<60}", "- old")));
        // Side by side: three pieces per line, each half the width.
        let (split, _) = body(&file(1), &[true], 0, 63, true);
        assert_eq!(split[2].len(), 3);
        assert_eq!(split[2][0], (Tone::Del, format!("{:<30}", "- old")));
        assert_eq!(split[2][2], (Tone::Add, format!("{:<30}", "+ new")));
    }

    #[test]
    fn moving_crosses_files_and_stops_at_the_ends() {
        let files = vec![file(2), file(1)];
        assert_eq!(step(&files, 0, 0, true), (0, 1));
        assert_eq!(step(&files, 0, 1, true), (1, 0));
        assert_eq!(step(&files, 1, 0, true), (1, 0));
        assert_eq!(step(&files, 1, 0, false), (0, 1));
        assert_eq!(step(&files, 0, 0, false), (0, 0));
    }
}
