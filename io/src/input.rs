//! TUI input: readline loops, popup helpers, @file resolution, text editing primitives.

use crate::stream::{LineBuf, SCROLL_STEP};
use io_runtime::tools::read::encode_image;
use io_runtime::tools::ToolImage;
use io_tui::render::{
    draw_prompt_bar, handle_resize_with_height, render_scroll_view, PROMPT_BAR_HEIGHT,
};
use io_tui::slash_commands;
use std::io::Write;

pub const MAX_AT_FILE_BYTES: usize = 100 * 1024;

/// Maximum number of popup rows to show above the prompt bar.
pub const MAX_POPUP_ROWS: u16 = 10;

/// Two bare Esc presses within this window (idle prompt or splash, no popup
/// open) dispatch the same rewind flow as typing `/rewind`.
const DOUBLE_ESC_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

// ── @file resolution ───────────────────────────────────────────────────────────

/// Expand `@path` mentions. Text files and directory listings are appended to
/// the prompt as `<file>` blocks; image files are returned separately so they
/// can be attached to the message as vision input. A path containing spaces
/// is written `@"path with spaces"`.
pub fn resolve_at_mentions_with_images(input: &str) -> (String, Vec<ToolImage>) {
    let mut blocks: Vec<String> = Vec::new();
    let mut images: Vec<ToolImage> = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '@' && (i == 0 || chars[i - 1].is_whitespace()) {
            let start = i + 1;
            let quoted_end = (chars.get(start) == Some(&'"'))
                .then(|| chars[start + 1..].iter().position(|c| *c == '"'))
                .flatten();
            let (path_str, end): (String, usize) = match quoted_end {
                Some(p) => (
                    chars[start + 1..start + 1 + p].iter().collect(),
                    start + 1 + p + 1,
                ),
                None => {
                    let end = chars[start..]
                        .iter()
                        .position(|c| c.is_whitespace())
                        .map(|p| start + p)
                        .unwrap_or(chars.len());
                    (chars[start..end].iter().collect(), end)
                }
            };
            if !path_str.is_empty() {
                if let Some(block) = read_at_path(&path_str, &mut images) {
                    blocks.push(block);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }

    if blocks.is_empty() {
        return (input.to_string(), images);
    }
    (format!("{}\n\n{}", input, blocks.join("\n\n")), images)
}

fn read_at_path(path: &str, images: &mut Vec<ToolImage>) -> Option<String> {
    let clean = path.trim_end_matches('/');
    let p = std::path::Path::new(clean);

    if p.is_dir() {
        let entries = match std::fs::read_dir(p) {
            Ok(e) => e,
            Err(err) => {
                return Some(format!(
                    "<file path=\"{path}\">\n[error reading directory: {err}]\n</file>"
                ))
            }
        };
        let mut lines: Vec<String> = entries
            .filter_map(|e| e.ok())
            .map(|e| {
                let name = e.file_name().into_string().unwrap_or_default();
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .collect();
        lines.sort_by(|a, b| b.ends_with('/').cmp(&a.ends_with('/')).then(a.cmp(b)));
        Some(format!(
            "<file path=\"{path}\">\n{}\n</file>",
            lines.join("\n")
        ))
    } else if p.is_file() {
        let raw = match std::fs::read(p) {
            Ok(r) => r,
            Err(err) => {
                return Some(format!(
                    "<file path=\"{path}\">\n[error reading file: {err}]\n</file>"
                ))
            }
        };
        // Images are attached to the message rather than inlined as text.
        match encode_image(&raw) {
            Ok(Some(image)) => {
                images.push(image);
                return Some(format!(
                    "<file path=\"{path}\">\n[image attached to this message]\n</file>"
                ));
            }
            Ok(None) => {}
            Err(why) => {
                return Some(format!(
                    "<file path=\"{path}\">\n[image not attached: {why}]\n</file>"
                ))
            }
        }
        if raw.len() > MAX_AT_FILE_BYTES {
            return Some(format!(
                "<file path=\"{path}\">\n[file too large to inline ({} bytes)]\n</file>",
                raw.len()
            ));
        }
        let text = String::from_utf8_lossy(&raw);
        Some(format!("<file path=\"{path}\">\n{text}\n</file>"))
    } else {
        Some(format!(
            "<file path=\"{path}\">\n[not found: '{path}']\n</file>"
        ))
    }
}

// ── Slash command filtering ────────────────────────────────────────────────────

pub fn filter_slash_commands(buf: &str) -> Vec<usize> {
    if buf.is_empty() || !buf.starts_with('/') {
        return vec![];
    }
    let lower = buf.to_ascii_lowercase();
    slash_commands()
        .iter()
        .enumerate()
        .filter(|(_, (name, _))| name.starts_with(&lower))
        .map(|(i, _)| i)
        .collect()
}

// ── Text editing helpers ───────────────────────────────────────────────────────

/// Round `idx` down to the nearest UTF-8 char boundary.
pub fn char_floor(s: &str, mut idx: usize) -> usize {
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn word_back(s: &str, mut pos: usize) -> usize {
    let b = s.as_bytes();
    while pos > 0 && b[pos - 1] == b' ' {
        pos -= 1;
    }
    while pos > 0 && b[pos - 1] != b' ' {
        pos -= 1;
    }
    pos
}

fn word_forward(s: &str, mut pos: usize) -> usize {
    let b = s.as_bytes();
    while pos < s.len() && b[pos] != b' ' {
        pos += 1;
    }
    while pos < s.len() && b[pos] == b' ' {
        pos += 1;
    }
    pos
}

// ── Popup helpers ──────────────────────────────────────────────────────────────

/// Clear `count` rows above the prompt bar.
pub fn clear_rows_above(count: u16) -> std::io::Result<()> {
    use crossterm::{cursor, execute, terminal};
    if count == 0 {
        return Ok(());
    }
    let (_, h) = crossterm::terminal::size()?;
    let top_row = h.saturating_sub(PROMPT_BAR_HEIGHT + 1);
    let start = top_row.saturating_sub(count.saturating_sub(1));
    for row in start..=top_row {
        execute!(
            std::io::stdout(),
            cursor::MoveTo(0, row),
            terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
        )?;
    }
    Ok(())
}

/// Clear rows drawn below the splash box for the slash-command popup.
pub fn clear_splash_popup_rows(start_row: u16, count: u16) -> std::io::Result<()> {
    use crossterm::{cursor, execute, terminal};
    for row in start_row..start_row + count {
        execute!(
            std::io::stdout(),
            cursor::MoveTo(0, row),
            terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
        )?;
    }
    Ok(())
}

/// Draw a file-completion popup above the prompt bar. Returns the number of rows drawn.
pub fn draw_file_popup(
    items: &[String],
    selected: Option<usize>,
    scroll: usize,
) -> std::io::Result<u16> {
    use crossterm::{
        cursor, execute,
        style::{Color, Print, ResetColor, SetForegroundColor},
    };
    if items.is_empty() {
        clear_rows_above(0)?;
        return Ok(0);
    }

    let total = items.len();
    let has_above = scroll > 0;
    let mut item_rows = (MAX_POPUP_ROWS as usize).saturating_sub(usize::from(has_above));
    let has_below = scroll + item_rows < total;
    if has_below {
        item_rows = item_rows.saturating_sub(1);
    }
    let window = &items[scroll..(scroll + item_rows).min(total)];
    let count = usize::from(has_above) + window.len() + usize::from(has_below);

    let (_, h) = crossterm::terminal::size()?;
    let top_row = h.saturating_sub(PROMPT_BAR_HEIGHT + 1);
    let start_row = top_row.saturating_sub(count.saturating_sub(1) as u16);

    clear_rows_above(count as u16)?;

    let mut render_idx = 0usize;
    for row in start_row..=top_row {
        execute!(std::io::stdout(), cursor::MoveTo(0, row))?;

        if render_idx == 0 && has_above {
            execute!(
                std::io::stdout(),
                SetForegroundColor(Color::DarkGrey),
                Print(format!("  \u{2191} {} above", scroll)),
                ResetColor,
            )?;
            render_idx += 1;
        } else {
            let item_i = render_idx.saturating_sub(usize::from(has_above));
            if item_i < window.len() {
                let item = &window[item_i];
                let abs_idx = scroll + item_i;
                let is_dir = item.ends_with('/');
                if selected == Some(abs_idx) {
                    execute!(
                        std::io::stdout(),
                        SetForegroundColor(Color::Cyan),
                        Print("\u{25b6} "),
                        ResetColor,
                        Print(item),
                    )?;
                } else if is_dir {
                    execute!(
                        std::io::stdout(),
                        SetForegroundColor(Color::Cyan),
                        Print(format!("  {item}")),
                        ResetColor,
                    )?;
                } else {
                    execute!(
                        std::io::stdout(),
                        SetForegroundColor(Color::DarkGrey),
                        Print(format!("  {item}")),
                        ResetColor,
                    )?;
                }
                render_idx += 1;
            } else if has_below && item_i == window.len() {
                let remaining = total.saturating_sub(scroll + window.len());
                execute!(
                    std::io::stdout(),
                    SetForegroundColor(Color::DarkGrey),
                    Print(format!("  \u{2193} {} below", remaining)),
                    ResetColor,
                )?;
                render_idx += 1;
            }
        }
    }
    std::io::stdout().flush()?;
    Ok(count as u16)
}

/// First visible match when `rows` of `total` fit and `selected` is highlighted:
/// the window follows the selection, which stays on the last row while it
/// scrolls down and on the first row when it scrolls back up to the top.
pub fn slash_window_start(total: usize, rows: usize, selected: Option<usize>) -> usize {
    let selected = selected.unwrap_or(0).min(total.saturating_sub(1));
    if selected >= rows {
        selected + 1 - rows
    } else {
        0
    }
}

/// Draw a bordered slash-command picker.
///
/// `splash_pos` — when `Some((col, top_row, box_w))` the popup is drawn below
/// the splash input box (splash mode); when `None` it is drawn above the prompt
/// bar at column 0 (REPL mode).
///
/// Returns the number of rows drawn (including border rows).
pub fn draw_slash_popup(
    matches: &[usize],
    selected: Option<usize>,
    splash_pos: Option<(u16, u16, u16)>,
) -> std::io::Result<u16> {
    use crossterm::{
        cursor, execute,
        style::{Color, Print, ResetColor, SetBackgroundColor, SetForegroundColor},
    };
    if matches.is_empty() {
        if splash_pos.is_none() {
            clear_rows_above(0)?;
        }
        return Ok(0);
    }

    let n = matches.len().min(MAX_POPUP_ROWS as usize);
    let (w, h) = crossterm::terminal::size()?;
    let commands = slash_commands();

    let name_w = matches
        .iter()
        .map(|&i| commands[i].0.len())
        .max()
        .unwrap_or(0);
    let desc_w = matches
        .iter()
        .map(|&i| commands[i].1.len())
        .max()
        .unwrap_or(0);
    let content_w = 1 + 1 + name_w + 2 + desc_w + 1;

    let (col, top_row, inner_w) = match splash_pos {
        Some((c, r, bw)) => {
            clear_splash_popup_rows(r, MAX_POPUP_ROWS + 2)?;
            (c, r, bw.saturating_sub(2) as usize)
        }
        None => {
            let iw = content_w.min(w as usize - 2);
            let total = n as u16 + 2;
            let tr = h.saturating_sub(PROMPT_BAR_HEIGHT + total);
            clear_rows_above(MAX_POPUP_ROWS + 2)?;
            (0u16, tr, iw)
        }
    };

    let box_w = (inner_w + 2) as u16;
    let total_rows = n as u16 + 2;

    execute!(
        std::io::stdout(),
        cursor::MoveTo(col, top_row),
        SetForegroundColor(Color::DarkGrey),
        Print(format!("╭{}╮", "─".repeat(inner_w))),
        ResetColor,
    )?;

    let start = slash_window_start(matches.len(), n, selected);
    for (i, &idx) in matches[start..start + n].iter().enumerate() {
        let row = top_row + 1 + i as u16;
        let (name, desc) = commands[idx];
        let is_sel = selected == Some(start + i);
        let indicator = if is_sel { "▶" } else { " " };
        let pad = " ".repeat(name_w - name.len() + 2);
        let content = format!("{indicator} {name}{pad}{desc}");
        let mut end = content.len().min(inner_w);
        while end > 0 && !content.is_char_boundary(end) {
            end -= 1;
        }
        let padded = format!("{:<width$}", &content[..end], width = inner_w);

        execute!(
            std::io::stdout(),
            cursor::MoveTo(col, row),
            SetForegroundColor(Color::DarkGrey),
            Print("│"),
            ResetColor,
        )?;
        if is_sel {
            execute!(
                std::io::stdout(),
                SetBackgroundColor(Color::DarkGrey),
                SetForegroundColor(Color::White),
                Print(&padded),
                ResetColor,
            )?;
        } else {
            let name_part = format!("{indicator} {name}{pad}");
            execute!(
                std::io::stdout(),
                Print(&name_part),
                SetForegroundColor(Color::DarkGrey),
                Print(desc),
                ResetColor,
            )?;
        }
        execute!(
            std::io::stdout(),
            cursor::MoveTo(col + box_w - 1, row),
            SetForegroundColor(Color::DarkGrey),
            Print("│"),
            ResetColor,
        )?;
    }

    // With more matches than rows, say where the selection is in the list.
    let position = if matches.len() > n {
        let at = selected.map_or(start + 1, |s| s + 1);
        let label = format!(" {at}/{} ", matches.len());
        format!(
            "{}{label}─",
            "─".repeat(inner_w.saturating_sub(label.len() + 1))
        )
    } else {
        "─".repeat(inner_w)
    };
    execute!(
        std::io::stdout(),
        cursor::MoveTo(col, top_row + n as u16 + 1),
        SetForegroundColor(Color::DarkGrey),
        Print(format!("╰{position}╯")),
        ResetColor,
    )?;

    std::io::stdout().flush()?;
    Ok(total_rows)
}

// ── Paste block ────────────────────────────────────────────────────────────────

/// A paste block: content is stored separately; `pos` is the byte offset in `buf`
/// where it logically sits, and `label` is shown inline (e.g. `[~45 lines pasted]`).
pub struct PasteBlock {
    pub pos: usize,
    pub content: String,
    pub label: String,
}

impl PasteBlock {
    pub fn new(pos: usize, content: String) -> Self {
        let label = {
            let lines = content.lines().count();
            if lines > 1 {
                format!("[~{} lines pasted]", lines)
            } else {
                format!("[~{} chars pasted]", content.chars().count())
            }
        };
        PasteBlock {
            pos,
            content,
            label,
        }
    }

    /// Adjust anchor after inserting `bytes` at `insert_pos` in buf.
    pub fn on_insert(&mut self, insert_pos: usize, bytes: usize) {
        if insert_pos <= self.pos {
            self.pos += bytes;
        }
    }

    /// Adjust anchor after removing `buf[remove_start..remove_end]`.
    /// Returns false if the removal covers the paste anchor (caller should clear it).
    pub fn on_remove(&mut self, remove_start: usize, remove_end: usize) -> bool {
        if remove_start <= self.pos && self.pos <= remove_end {
            return false;
        }
        if remove_end <= self.pos {
            self.pos -= remove_end - remove_start;
        }
        true
    }
}

/// Build the display string and display-cursor for the prompt bar,
/// inserting the paste label at its anchor position.
pub fn paste_display(buf: &str, cursor: usize, pb: Option<&PasteBlock>) -> (String, usize) {
    match pb {
        None => (buf.to_string(), cursor),
        Some(p) => {
            let display = format!("{}{}{}", &buf[..p.pos], p.label, &buf[p.pos..]);
            let dcursor = if cursor >= p.pos {
                p.pos + p.label.len() + (cursor - p.pos)
            } else {
                cursor
            };
            (display, dcursor)
        }
    }
}

/// Insert `text` into `buf` at `cursor` (typing it, as far as the paste-block
/// anchor and the cursor are concerned).
fn insert_text(buf: &mut String, cursor: &mut usize, paste: &mut Option<PasteBlock>, text: &str) {
    buf.insert_str(*cursor, text);
    if let Some(pb) = paste {
        pb.on_insert(*cursor, text.len());
    }
    *cursor += text.len();
}

/// Ctrl+V: if the clipboard holds an image, save it and return the `@path `
/// mention that attaches it to the prompt.
fn clipboard_image_mention() -> Option<String> {
    let (media_type, bytes) = crate::clipboard::read_image()?;
    let path = crate::clipboard::save_image(media_type, &bytes).ok()?;
    Some(crate::clipboard::mention_for(&path))
}

// ── REPL readline ──────────────────────────────────────────────────────────────

/// Read a line of input in TUI mode. Supports /slash completions, @file mentions,
/// paste blocks, cursor movement, and Tab agent cycling.
#[allow(clippy::too_many_arguments)]
/// Returned by the splash input when the user asked for a new line: the rest of
/// the string is the text typed so far, to continue in the full prompt.
pub const CONTINUE_MARKER: &str = "\u{1}continue:";

/// Returned by the full prompt when something in the background (a finished
/// CI watch) needs the REPL while the user is idle: the rest of the string
/// is the text typed so far, to put back in the input box.
pub const WAKE_MARKER: &str = "\u{1}wake:";

/// Ctrl+R: incremental search through earlier prompts. Typing narrows the
/// match, Ctrl+R steps to an older one, Enter takes it, Esc gives up.
fn history_search(
    history: &crate::history::History,
    redraw: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> anyhow::Result<Option<String>> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    let mut query = String::new();
    let mut found: Option<usize> = None;
    loop {
        let shown = found
            .and_then(|i| history.get(i))
            .map(|e| e.replace('\n', " ⏎ "))
            .unwrap_or_default();
        redraw(&format!("(search: {query}) {shown}"))?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) | (KeyCode::Char('g' | 'c'), KeyModifiers::CONTROL) => {
                return Ok(None)
            }
            (KeyCode::Enter, _) => {
                return Ok(found.and_then(|i| history.get(i)).map(str::to_string))
            }
            (KeyCode::Char('r'), KeyModifiers::CONTROL) => {
                if let Some(i) = history.search_back(&query, found.unwrap_or(history.len())) {
                    found = Some(i);
                }
            }
            (KeyCode::Backspace, _) => {
                query.pop();
                found = history.search_back(&query, history.len());
            }
            (KeyCode::Char(c), m) if !m.contains(KeyModifiers::CONTROL) => {
                query.push(c);
                found = history.search_back(&query, history.len());
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn tui_read_line(
    full_agents: &[io_agents::AgentConfig],
    tab_current: &mut usize,
    agent: &io_runtime::Agent,
    last_input_tokens: u32,
    context_window: u64,
    current_agent_id: &str,
    theme: &io_tui::render::Theme,
    line_buf: &LineBuf,
    history: &crate::history::History,
    initial: &str,
) -> anyhow::Result<Option<String>> {
    use crossterm::event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
        KeyModifiers, MouseEventKind,
    };

    let mut buf = initial.to_string();
    let mut cursor: usize = buf.len();
    let mut file_all: Option<Vec<String>> = None;
    let mut file_filtered: Vec<String> = vec![];
    let mut file_selected: Option<usize> = None;
    let mut file_scroll: usize = 0;

    let mut slash_matches: Vec<usize> = Vec::new();
    let mut slash_selected: Option<usize> = None;
    let mut popup_rows: u16 = 0;
    let mut scroll_offset: usize = 0;
    let mut last_esc: Option<std::time::Instant> = None;

    let bar = |input: &str,
               cursor_byte: usize,
               tc: usize,
               ps: Option<&PasteBlock>|
     -> std::io::Result<u16> {
        let name = full_agents
            .get(tc)
            .map(|a| a.name)
            .unwrap_or(current_agent_id);
        let (display, dcursor) = paste_display(input, cursor_byte, ps);
        let h = draw_prompt_bar(
            &display,
            name,
            agent.provider_id,
            &agent.model_id,
            last_input_tokens,
            context_window,
            theme,
        )?;
        handle_resize_with_height(h)?;
        io_tui::render::move_prompt_cursor(&display, dcursor)?;
        Ok(h)
    };

    let mut paste_block: Option<PasteBlock> = None;
    let mut browse = crate::history::Browse::default();
    let mut vim = crate::vim::Vim::new();
    let vim_on = crate::status::vim_enabled();
    if vim_on {
        crate::status::set_vim_label(agent, Some(vim.label()));
    }

    crossterm::execute!(std::io::stdout(), EnableBracketedPaste)?;
    let mut current_prompt_height = bar(&buf, cursor, *tab_current, None)?;
    crossterm::execute!(std::io::stdout(), crossterm::cursor::Show)?;

    loop {
        // Poll rather than block, so a finished background job can take
        // over the idle prompt.
        while !event::poll(std::time::Duration::from_millis(250))? {
            if crate::ci::take_wake() {
                crossterm::execute!(std::io::stdout(), DisableBracketedPaste)?;
                return Ok(Some(format!("{WAKE_MARKER}{buf}")));
            }
        }
        let ev = event::read()?;
        io_tui::render::track_focus(&ev);
        match ev {
            Event::Resize(_, _) => {
                handle_resize_with_height(current_prompt_height)?;
                if file_all.is_some() {
                    popup_rows = draw_file_popup(&file_filtered, file_selected, file_scroll)?;
                } else if !slash_matches.is_empty() {
                    popup_rows = draw_slash_popup(&slash_matches, slash_selected, None)?;
                } else {
                    popup_rows = 0;
                    render_scroll_view(
                        &line_buf.lock().unwrap(),
                        scroll_offset,
                        theme,
                        current_prompt_height,
                    )?;
                }
                current_prompt_height = bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
            }
            Event::Paste(text) => {
                // A dragged-in image file arrives as its path: attach it.
                if let Some(path) = crate::clipboard::pasted_image_path(&text) {
                    insert_text(
                        &mut buf,
                        &mut cursor,
                        &mut paste_block,
                        &crate::clipboard::mention_for(&path),
                    );
                    slash_matches.clear();
                    slash_selected = None;
                    file_all = None;
                    file_filtered.clear();
                    file_selected = None;
                    file_scroll = 0;
                    clear_rows_above(popup_rows)?;
                    popup_rows = 0;
                    current_prompt_height = bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    continue;
                }
                let content: String = text.chars().filter(|&c| c != '\r').collect();
                if !content.trim().is_empty() {
                    paste_block = Some(PasteBlock::new(cursor, content));
                    slash_matches.clear();
                    slash_selected = None;
                    file_all = None;
                    file_filtered.clear();
                    file_selected = None;
                    file_scroll = 0;
                    clear_rows_above(popup_rows)?;
                    popup_rows = 0;
                    current_prompt_height = bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                }
            }
            Event::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        let n = line_buf.lock().unwrap().len();
                        scroll_offset = scroll_offset.saturating_add(SCROLL_STEP).min(n);
                        render_scroll_view(
                            &line_buf.lock().unwrap(),
                            scroll_offset,
                            theme,
                            current_prompt_height,
                        )?;
                        crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide)?;
                    }
                    MouseEventKind::ScrollDown if scroll_offset > 0 => {
                        scroll_offset = scroll_offset.saturating_sub(SCROLL_STEP);
                        render_scroll_view(
                            &line_buf.lock().unwrap(),
                            scroll_offset,
                            theme,
                            current_prompt_height,
                        )?;
                        if scroll_offset == 0 {
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                            crossterm::execute!(std::io::stdout(), crossterm::cursor::Show)?;
                        } else {
                            crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide)?;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            Event::Key(key) => {
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                if scroll_offset > 0 {
                    scroll_offset = 0;
                    render_scroll_view(
                        &line_buf.lock().unwrap(),
                        scroll_offset,
                        theme,
                        current_prompt_height,
                    )?;
                    current_prompt_height = bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    crossterm::execute!(std::io::stdout(), crossterm::cursor::Show)?;
                }
                // Vim Normal mode: plain keys edit the line instead of typing.
                if vim_on
                    && vim.mode == crate::vim::Mode::Normal
                    && paste_block.is_none()
                    && file_all.is_none()
                    && slash_selected.is_none()
                {
                    if let (KeyCode::Char(c), m) = (key.code, key.modifiers) {
                        if !m.contains(KeyModifiers::CONTROL) && !m.contains(KeyModifiers::ALT) {
                            if vim.handle_normal(c, &mut buf, &mut cursor) {
                                slash_matches.clear();
                                if vim.mode == crate::vim::Mode::Insert {
                                    crate::status::set_vim_label(agent, Some(vim.label()));
                                }
                                current_prompt_height =
                                    bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                            }
                            continue;
                        }
                    }
                }
                match (key.code, key.modifiers) {
                    (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                        clear_rows_above(popup_rows)?;
                        crossterm::execute!(
                            std::io::stdout(),
                            DisableBracketedPaste,
                            crossterm::cursor::Hide
                        )?;
                        return Ok(None);
                    }
                    (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                        // Raw mode suppresses the terminal's own SIGINT, so
                        // this is the only interrupt signal the app gets:
                        // first press clears the line (mirrors a shell),
                        // second press on an already-empty line exits —
                        // giving Ctrl+C a way back to the terminal like
                        // Ctrl+D, without eating a single accidental press.
                        let was_empty = buf.is_empty() && paste_block.is_none();
                        clear_rows_above(popup_rows)?;
                        crossterm::execute!(std::io::stdout(), DisableBracketedPaste)?;
                        if was_empty {
                            crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide)?;
                            return Ok(None);
                        }
                        let _ = bar("", 0, *tab_current, None)?;
                        return Ok(Some(String::new()));
                    }

                    // Alt/Shift+Enter, Ctrl+J, or a trailing backslash: a new line
                    // in the message instead of sending it.
                    (KeyCode::Enter, m)
                        if m.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                            && file_all.is_none()
                            && slash_selected.is_none() =>
                    {
                        insert_text(&mut buf, &mut cursor, &mut paste_block, "\n");
                        slash_matches.clear();
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                        insert_text(&mut buf, &mut cursor, &mut paste_block, "\n");
                        slash_matches.clear();
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Enter, _)
                        if cursor == buf.len()
                            && buf.ends_with('\\')
                            && paste_block.is_none()
                            && file_all.is_none()
                            && slash_selected.is_none() =>
                    {
                        buf.pop();
                        buf.push('\n');
                        cursor = buf.len();
                        slash_matches.clear();
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // Ctrl+R: search earlier prompts.
                    (KeyCode::Char('r'), KeyModifiers::CONTROL) => {
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        let found = history_search(history, &mut |text: &str| {
                            bar(text, text.len(), *tab_current, None).map(|_| ())
                        })?;
                        if let Some(entry) = found {
                            buf = entry;
                            cursor = buf.len();
                            paste_block = None;
                            browse.reset();
                        }
                        slash_matches.clear();
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // Ctrl+O: the full transcript (tool calls and results).
                    (KeyCode::Char('o'), KeyModifiers::CONTROL) => {
                        clear_rows_above(popup_rows)?;
                        crossterm::execute!(std::io::stdout(), DisableBracketedPaste)?;
                        crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide)?;
                        return Ok(Some("/transcript".to_string()));
                    }

                    (KeyCode::Enter, _) => {
                        if file_all.is_some() {
                            if let Some(s) = file_selected {
                                if s < file_filtered.len() {
                                    if let Some((at_pos, _)) = io_tui::readline::at_prefix(&buf) {
                                        buf.truncate(at_pos);
                                        buf.push('@');
                                        buf.push_str(&file_filtered[s]);
                                        cursor = buf.len();
                                        file_all = None;
                                        file_filtered.clear();
                                        file_selected = None;
                                        file_scroll = 0;
                                        popup_rows = 0;
                                        current_prompt_height =
                                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                                        continue;
                                    }
                                }
                            }
                        }
                        if let Some(s) = slash_selected {
                            if s < slash_matches.len() {
                                buf = slash_commands()[slash_matches[s]].0.to_string();
                                cursor = buf.len();
                                paste_block = None;
                            }
                        }
                        let final_msg = if let Some(ref pb) = paste_block {
                            format!("{}{}{}", &buf[..pb.pos], pb.content, &buf[pb.pos..])
                        } else {
                            buf.clone()
                        };
                        clear_rows_above(popup_rows)?;
                        crossterm::execute!(std::io::stdout(), DisableBracketedPaste)?;
                        let _ = bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide)?;
                        return Ok(Some(final_msg));
                    }

                    (KeyCode::Backspace, KeyModifiers::ALT) if cursor > 0 => {
                        let start = word_back(&buf, cursor);
                        buf.drain(start..cursor);
                        if let Some(ref mut pb) = paste_block {
                            if !pb.on_remove(start, cursor) {
                                paste_block = None;
                            }
                        }
                        cursor = start;
                        let mut new_rows: u16 = 0;
                        slash_matches = filter_slash_commands(&buf);
                        slash_selected = None;
                        if !slash_matches.is_empty() {
                            new_rows = draw_slash_popup(&slash_matches, slash_selected, None)?;
                        } else {
                            clear_rows_above(popup_rows)?;
                        }
                        popup_rows = new_rows;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    (KeyCode::Backspace, _) => {
                        if cursor > 0 {
                            let prev = char_floor(&buf, cursor - 1);
                            buf.remove(prev);
                            if let Some(ref mut pb) = paste_block {
                                if !pb.on_remove(prev, cursor) {
                                    paste_block = None;
                                }
                            }
                            cursor = prev;
                        }
                        let mut new_rows: u16 = 0;
                        if let Some(ref all) = file_all {
                            let prefix = io_tui::readline::at_prefix(&buf)
                                .map(|(_, p)| p)
                                .unwrap_or("");
                            file_filtered = io_tui::readline::filter_files(all, prefix);
                            file_selected = if file_filtered.is_empty() {
                                None
                            } else {
                                Some(0)
                            };
                            file_scroll = 0;
                            new_rows = draw_file_popup(&file_filtered, file_selected, file_scroll)?;
                            slash_matches.clear();
                            slash_selected = None;
                        } else {
                            slash_matches = filter_slash_commands(&buf);
                            slash_selected = None;
                            if !slash_matches.is_empty() {
                                new_rows = draw_slash_popup(&slash_matches, slash_selected, None)?;
                            } else {
                                clear_rows_above(popup_rows)?;
                            }
                        }
                        popup_rows = new_rows;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // Shift+Tab: cycle default → accept edits → plan.
                    (KeyCode::BackTab, _) => {
                        crate::status::cycle_mode(agent);
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // Alt+T: toggle extended thinking.
                    (KeyCode::Char('t'), KeyModifiers::ALT) => {
                        let _ = crate::status::toggle_thinking(agent);
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // Ctrl+V: paste an image from the clipboard as an attachment.
                    (KeyCode::Char('v'), KeyModifiers::CONTROL) => {
                        if let Some(mention) = clipboard_image_mention() {
                            insert_text(&mut buf, &mut cursor, &mut paste_block, &mention);
                            file_all = None;
                            file_filtered.clear();
                            file_selected = None;
                            file_scroll = 0;
                            slash_matches.clear();
                            slash_selected = None;
                            clear_rows_above(popup_rows)?;
                            popup_rows = 0;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        }
                    }

                    (KeyCode::Tab, _) => {
                        if buf.is_empty() {
                            if !full_agents.is_empty() {
                                *tab_current = (*tab_current + 1) % full_agents.len();
                                file_all = None;
                                file_filtered.clear();
                                file_selected = None;
                                file_scroll = 0;
                                slash_matches.clear();
                                slash_selected = None;
                                paste_block = None;
                                clear_rows_above(popup_rows)?;
                                popup_rows = 0;
                                bar("", 0, *tab_current, None)?;
                            }
                        } else if file_all.is_some() && !file_filtered.is_empty() {
                            let next = file_selected
                                .map(|s| (s + 1) % file_filtered.len())
                                .unwrap_or(0);
                            file_selected = Some(next);
                            if next >= file_scroll + (MAX_POPUP_ROWS as usize).saturating_sub(2) {
                                file_scroll = next
                                    .saturating_add(1)
                                    .saturating_sub(MAX_POPUP_ROWS as usize)
                                    .saturating_sub(2);
                            } else if next < file_scroll {
                                file_scroll = next;
                            }
                            popup_rows =
                                draw_file_popup(&file_filtered, file_selected, file_scroll)?;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        } else if !slash_matches.is_empty() {
                            slash_selected = Some(match slash_selected {
                                None => 0,
                                Some(s) => (s + 1) % slash_matches.len(),
                            });
                            popup_rows = draw_slash_popup(&slash_matches, slash_selected, None)?;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        }
                    }

                    (KeyCode::Esc, _) if file_all.is_some() || slash_selected.is_some() => {
                        file_all = None;
                        file_filtered.clear();
                        file_selected = None;
                        file_scroll = 0;
                        slash_matches.clear();
                        slash_selected = None;
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // Vim mode: Esc leaves Insert for Normal.
                    (KeyCode::Esc, _)
                        if vim_on
                            && vim.mode == crate::vim::Mode::Insert
                            && paste_block.is_none() =>
                    {
                        vim.enter_normal(&buf, &mut cursor);
                        crate::status::set_vim_label(agent, Some(vim.label()));
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // Esc pressed twice within DOUBLE_ESC_WINDOW with no popup
                    // open dispatches the same rewind flow as typing /rewind.
                    (KeyCode::Esc, _) => {
                        let now = std::time::Instant::now();
                        let is_double =
                            last_esc.is_some_and(|t| now.duration_since(t) < DOUBLE_ESC_WINDOW);
                        last_esc = Some(now);
                        if is_double {
                            clear_rows_above(popup_rows)?;
                            crossterm::execute!(std::io::stdout(), DisableBracketedPaste)?;
                            crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide)?;
                            return Ok(Some("/rewind".to_string()));
                        }
                    }

                    (KeyCode::Down, _) => {
                        if file_all.is_some() && !file_filtered.is_empty() {
                            let next = file_selected
                                .map(|s| (s + 1) % file_filtered.len())
                                .unwrap_or(0);
                            file_selected = Some(next);
                            if next >= file_scroll + (MAX_POPUP_ROWS as usize).saturating_sub(2) {
                                file_scroll = next
                                    .saturating_add(1)
                                    .saturating_sub(MAX_POPUP_ROWS as usize)
                                    .saturating_sub(2);
                            } else if next < file_scroll {
                                file_scroll = next;
                            }
                            popup_rows =
                                draw_file_popup(&file_filtered, file_selected, file_scroll)?;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        } else if !slash_matches.is_empty() {
                            slash_selected = Some(match slash_selected {
                                None => 0,
                                Some(s) => (s + 1) % slash_matches.len(),
                            });
                            popup_rows = draw_slash_popup(&slash_matches, slash_selected, None)?;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        } else if browse.active() {
                            if let Some(entry) = browse.down(history) {
                                buf = entry;
                                cursor = buf.len();
                                paste_block = None;
                                current_prompt_height =
                                    bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                            }
                        }
                    }

                    (KeyCode::Up, _) => {
                        if file_all.is_some() && !file_filtered.is_empty() {
                            let prev = match file_selected {
                                None | Some(0) => file_filtered.len() - 1,
                                Some(s) => s - 1,
                            };
                            file_selected = Some(prev);
                            if prev < file_scroll {
                                file_scroll = prev;
                            } else if prev
                                >= file_scroll + (MAX_POPUP_ROWS as usize).saturating_sub(2)
                            {
                                file_scroll = prev
                                    .saturating_add(1)
                                    .saturating_sub(MAX_POPUP_ROWS as usize)
                                    .saturating_sub(2);
                            }
                            popup_rows =
                                draw_file_popup(&file_filtered, file_selected, file_scroll)?;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        } else if !slash_matches.is_empty() {
                            let prev = match slash_selected {
                                None | Some(0) => slash_matches.len() - 1,
                                Some(s) => s - 1,
                            };
                            slash_selected = Some(prev);
                            popup_rows = draw_slash_popup(&slash_matches, slash_selected, None)?;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        } else if !buf.contains('\n') || browse.active() {
                            if let Some(entry) = browse.up(history, &buf) {
                                buf = entry;
                                cursor = buf.len();
                                paste_block = None;
                                current_prompt_height =
                                    bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                            }
                        }
                    }

                    // ── Cursor movement ──────────────────────────────────────
                    (KeyCode::Left, KeyModifiers::CONTROL) | (KeyCode::Left, KeyModifiers::ALT) => {
                        cursor = word_back(&buf, cursor);
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Right, KeyModifiers::CONTROL)
                    | (KeyCode::Right, KeyModifiers::ALT) => {
                        cursor = word_forward(&buf, cursor);
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Left, _) if cursor > 0 => {
                        cursor = char_floor(&buf, cursor - 1);
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Right, _) if cursor < buf.len() => {
                        cursor += buf[cursor..].chars().next().map_or(0, |c| c.len_utf8());
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Home, _) => {
                        cursor = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::End, _) => {
                        cursor = buf.len();
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Delete, _) => {
                        if paste_block
                            .as_ref()
                            .map(|p| p.pos == cursor)
                            .unwrap_or(false)
                        {
                            paste_block = None;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        } else if cursor < buf.len() {
                            let next =
                                cursor + buf[cursor..].chars().next().map_or(0, |c| c.len_utf8());
                            buf.drain(cursor..next);
                            if let Some(ref mut pb) = paste_block {
                                if !pb.on_remove(cursor, next) {
                                    paste_block = None;
                                }
                            }
                            let mut new_rows: u16 = 0;
                            slash_matches = filter_slash_commands(&buf);
                            slash_selected = None;
                            if !slash_matches.is_empty() {
                                new_rows = draw_slash_popup(&slash_matches, slash_selected, None)?;
                            } else {
                                clear_rows_above(popup_rows)?;
                            }
                            popup_rows = new_rows;
                            current_prompt_height =
                                bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                        }
                    }
                    (KeyCode::Char('a'), KeyModifiers::CONTROL) => {
                        cursor = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Char('e'), KeyModifiers::CONTROL) => {
                        cursor = buf.len();
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                        let old_len = buf.len();
                        buf.truncate(cursor);
                        if paste_block
                            .as_ref()
                            .map(|p| p.pos >= cursor && p.pos <= old_len)
                            .unwrap_or(false)
                        {
                            paste_block = None;
                        }
                        file_all = None;
                        file_filtered.clear();
                        file_selected = None;
                        file_scroll = 0;
                        slash_matches.clear();
                        slash_selected = None;
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }
                    (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                        if paste_block
                            .as_ref()
                            .map(|p| p.pos <= cursor)
                            .unwrap_or(false)
                        {
                            paste_block = None;
                        } else if let Some(ref mut pb) = paste_block {
                            pb.pos = pb.pos.saturating_sub(cursor);
                        }
                        buf.drain(..cursor);
                        cursor = 0;
                        file_all = None;
                        file_filtered.clear();
                        file_selected = None;
                        file_scroll = 0;
                        slash_matches.clear();
                        slash_selected = None;
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    // ── Character insertion ──────────────────────────────────
                    (KeyCode::Char('@'), _) => {
                        buf.insert(cursor, '@');
                        if let Some(ref mut pb) = paste_block {
                            pb.on_insert(cursor, '@'.len_utf8());
                        }
                        cursor += '@'.len_utf8();
                        let all = io_tui::readline::list_files();
                        file_filtered = all.clone();
                        file_all = Some(all);
                        file_selected = if file_filtered.is_empty() {
                            None
                        } else {
                            Some(0)
                        };
                        file_scroll = 0;
                        slash_matches.clear();
                        slash_selected = None;
                        popup_rows = draw_file_popup(&file_filtered, file_selected, file_scroll)?;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    (KeyCode::Char(' '), _) if file_all.is_some() => {
                        buf.insert(cursor, ' ');
                        if let Some(ref mut pb) = paste_block {
                            pb.on_insert(cursor, ' '.len_utf8());
                        }
                        cursor += ' '.len_utf8();
                        file_all = None;
                        file_filtered.clear();
                        file_selected = None;
                        file_scroll = 0;
                        slash_matches.clear();
                        slash_selected = None;
                        clear_rows_above(popup_rows)?;
                        popup_rows = 0;
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    (KeyCode::Char(c), _) => {
                        buf.insert(cursor, c);
                        if let Some(ref mut pb) = paste_block {
                            pb.on_insert(cursor, c.len_utf8());
                        }
                        cursor += c.len_utf8();
                        if file_all.is_some() {
                            if let Some((_, prefix)) = io_tui::readline::at_prefix(&buf) {
                                if let Some(all) = &file_all {
                                    file_filtered = io_tui::readline::filter_files(all, prefix);
                                }
                            }
                            file_selected = if file_filtered.is_empty() {
                                None
                            } else {
                                Some(0)
                            };
                            file_scroll = 0;
                            popup_rows =
                                draw_file_popup(&file_filtered, file_selected, file_scroll)?;
                            slash_matches.clear();
                            slash_selected = None;
                        } else {
                            slash_matches = filter_slash_commands(&buf);
                            if slash_matches.is_empty() {
                                slash_selected = None;
                                if popup_rows > 0 {
                                    clear_rows_above(popup_rows)?;
                                    popup_rows = 0;
                                }
                            } else {
                                popup_rows =
                                    draw_slash_popup(&slash_matches, slash_selected, None)?;
                            }
                        }
                        current_prompt_height =
                            bar(&buf, cursor, *tab_current, paste_block.as_ref())?;
                    }

                    _ => {}
                }
            }
            _ => {}
        }
    }
}

// ── Splash readline ────────────────────────────────────────────────────────────

/// Redraw the splash input after `buf` changed. Cheap single-line redraw in
/// the common case; falls back to a full `draw_splash` (same as on terminal
/// resize) when `buf`'s length crosses a width the current box doesn't fit,
/// so the box grows/shrinks with the input instead of truncating it.
fn sync_splash_input(
    layout: &mut io_tui::render::SplashLayout,
    buf: &str,
    agent_name: &str,
    agent: &io_runtime::Agent,
    theme: &io_tui::render::Theme,
) -> std::io::Result<()> {
    let (w, _) = crossterm::terminal::size()?;
    if io_tui::render::splash_box_width(buf, w) != layout.box_w {
        *layout = io_tui::render::draw_splash(
            buf,
            agent_name,
            agent.provider_id,
            &agent.model_id,
            theme,
        )?;
    } else {
        io_tui::render::splash_update_input(layout, buf, theme)?;
    }
    Ok(())
}

/// Read the first message from the centered splash screen.
/// Returns `None` on Ctrl+D (exit), `Some(text)` on Enter with non-empty input.
pub fn splash_read_line(
    full_agents: &[io_agents::AgentConfig],
    tab_current: &mut usize,
    agent: &io_runtime::Agent,
    theme: &io_tui::render::Theme,
) -> anyhow::Result<Option<String>> {
    use crossterm::{
        cursor,
        event::{
            self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
            KeyModifiers,
        },
        execute,
    };
    crossterm::terminal::enable_raw_mode()?;
    execute!(std::io::stdout(), EnableBracketedPaste)?;

    let mut buf = String::new();
    let mut cursor: usize = 0;
    let mut slash_matches: Vec<usize> = Vec::new();
    let mut slash_selected: Option<usize> = None;
    let mut popup_rows: u16 = 0;
    let mut last_esc: Option<std::time::Instant> = None;

    let splash_name =
        |tc: usize| -> &str { full_agents.get(tc).map(|a| a.name).unwrap_or("build") };

    let mut layout = io_tui::render::draw_splash(
        &buf,
        splash_name(*tab_current),
        agent.provider_id,
        &agent.model_id,
        theme,
    )?;
    let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
    execute!(std::io::stdout(), cursor::MoveTo(cx, cy), cursor::Show)?;

    let popup_pos = |l: &io_tui::render::SplashLayout| Some((l.box_x, l.status_row + 2, l.box_w));
    let clear_popup = |l: &io_tui::render::SplashLayout, rows: u16| {
        clear_splash_popup_rows(l.status_row + 2, rows)
    };

    loop {
        let ev = event::read()?;
        io_tui::render::track_focus(&ev);
        match ev {
            Event::Resize(_, _) => {
                layout = io_tui::render::draw_splash(
                    &buf,
                    splash_name(*tab_current),
                    agent.provider_id,
                    &agent.model_id,
                    theme,
                )?;
                if !slash_matches.is_empty() {
                    popup_rows =
                        draw_slash_popup(&slash_matches, slash_selected, popup_pos(&layout))?;
                }
                let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                execute!(std::io::stdout(), cursor::MoveTo(cx, cy), cursor::Show)?;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                match (key.code, key.modifiers) {
                    (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                        clear_popup(&layout, popup_rows)?;
                        execute!(std::io::stdout(), DisableBracketedPaste, cursor::Hide)?;
                        return Ok(None);
                    }
                    (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                        // Same first-clears/second-exits pattern as the REPL
                        // prompt — raw mode suppresses the terminal's own
                        // SIGINT, so this is the app's only Ctrl+C handling.
                        if buf.is_empty() {
                            clear_popup(&layout, popup_rows)?;
                            execute!(std::io::stdout(), DisableBracketedPaste, cursor::Hide)?;
                            return Ok(None);
                        }
                        buf.clear();
                        cursor = 0;
                        slash_matches.clear();
                        slash_selected = None;
                        clear_popup(&layout, popup_rows)?;
                        popup_rows = 0;
                        sync_splash_input(
                            &mut layout,
                            &buf,
                            splash_name(*tab_current),
                            agent,
                            theme,
                        )?;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    // A new line: the splash box is one line, so carry what has
                    // been typed into the full prompt and continue there.
                    (KeyCode::Enter, m)
                        if m.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                            && slash_selected.is_none() =>
                    {
                        clear_popup(&layout, popup_rows)?;
                        execute!(std::io::stdout(), DisableBracketedPaste, cursor::Hide)?;
                        return Ok(Some(format!("{CONTINUE_MARKER}{buf}\n")));
                    }
                    (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                        clear_popup(&layout, popup_rows)?;
                        execute!(std::io::stdout(), DisableBracketedPaste, cursor::Hide)?;
                        return Ok(Some(format!("{CONTINUE_MARKER}{buf}\n")));
                    }
                    (KeyCode::Enter, _) => {
                        if let Some(s) = slash_selected {
                            if s < slash_matches.len() {
                                buf = slash_commands()[slash_matches[s]].0.to_string();
                                cursor = buf.len();
                            }
                        }
                        clear_popup(&layout, popup_rows)?;
                        if !buf.trim().is_empty() {
                            execute!(std::io::stdout(), DisableBracketedPaste, cursor::Hide)?;
                            return Ok(Some(buf));
                        }
                    }
                    (KeyCode::Esc, _) if !slash_matches.is_empty() => {
                        slash_matches.clear();
                        slash_selected = None;
                        clear_popup(&layout, popup_rows)?;
                        popup_rows = 0;
                        sync_splash_input(
                            &mut layout,
                            &buf,
                            splash_name(*tab_current),
                            agent,
                            theme,
                        )?;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    // Esc pressed twice within DOUBLE_ESC_WINDOW with no popup
                    // open dispatches the same rewind flow as typing /rewind.
                    (KeyCode::Esc, _) => {
                        let now = std::time::Instant::now();
                        let is_double =
                            last_esc.is_some_and(|t| now.duration_since(t) < DOUBLE_ESC_WINDOW);
                        last_esc = Some(now);
                        if is_double {
                            clear_popup(&layout, popup_rows)?;
                            execute!(std::io::stdout(), DisableBracketedPaste, cursor::Hide)?;
                            return Ok(Some("/rewind".to_string()));
                        }
                    }
                    (KeyCode::Backspace, KeyModifiers::ALT) if cursor > 0 => {
                        let start = word_back(&buf, cursor);
                        buf.drain(start..cursor);
                        cursor = start;
                        sync_splash_input(
                            &mut layout,
                            &buf,
                            splash_name(*tab_current),
                            agent,
                            theme,
                        )?;
                        slash_matches = filter_slash_commands(&buf);
                        slash_selected = None;
                        if !slash_matches.is_empty() {
                            popup_rows = draw_slash_popup(
                                &slash_matches,
                                slash_selected,
                                popup_pos(&layout),
                            )?;
                        } else {
                            clear_popup(&layout, popup_rows)?;
                            popup_rows = 0;
                        }
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Backspace, _) => {
                        if cursor > 0 {
                            let prev = char_floor(&buf, cursor - 1);
                            buf.remove(prev);
                            cursor = prev;
                        }
                        sync_splash_input(
                            &mut layout,
                            &buf,
                            splash_name(*tab_current),
                            agent,
                            theme,
                        )?;
                        slash_matches = filter_slash_commands(&buf);
                        slash_selected = None;
                        if !slash_matches.is_empty() {
                            popup_rows = draw_slash_popup(
                                &slash_matches,
                                slash_selected,
                                popup_pos(&layout),
                            )?;
                        } else {
                            clear_popup(&layout, popup_rows)?;
                            popup_rows = 0;
                        }
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Tab, _) | (KeyCode::Down, _) if !slash_matches.is_empty() => {
                        slash_selected = Some(match slash_selected {
                            None => 0,
                            Some(s) => (s + 1) % slash_matches.len(),
                        });
                        popup_rows =
                            draw_slash_popup(&slash_matches, slash_selected, popup_pos(&layout))?;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    // Shift+Tab / Alt+T: working mode and thinking, as in the REPL.
                    (KeyCode::BackTab, _) | (KeyCode::Char('t'), KeyModifiers::ALT) => {
                        if key.code == KeyCode::BackTab {
                            crate::status::cycle_mode(agent);
                        } else {
                            let _ = crate::status::toggle_thinking(agent);
                        }
                        io_tui::render::splash_update_status(
                            &layout,
                            splash_name(*tab_current),
                            agent.provider_id,
                            &agent.model_id,
                            theme,
                        )?;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    // Ctrl+V: attach an image from the clipboard.
                    (KeyCode::Char('v'), KeyModifiers::CONTROL) => {
                        if let Some(mention) = clipboard_image_mention() {
                            buf.insert_str(cursor, &mention);
                            cursor += mention.len();
                            sync_splash_input(
                                &mut layout,
                                &buf,
                                splash_name(*tab_current),
                                agent,
                                theme,
                            )?;
                            let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                            execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                        }
                    }
                    (KeyCode::Up, _) if !slash_matches.is_empty() => {
                        slash_selected = Some(match slash_selected {
                            None | Some(0) => slash_matches.len() - 1,
                            Some(s) => s - 1,
                        });
                        popup_rows =
                            draw_slash_popup(&slash_matches, slash_selected, popup_pos(&layout))?;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Tab, _) if buf.is_empty() && !full_agents.is_empty() => {
                        *tab_current = (*tab_current + 1) % full_agents.len();
                        io_tui::render::splash_update_status(
                            &layout,
                            splash_name(*tab_current),
                            agent.provider_id,
                            &agent.model_id,
                            theme,
                        )?;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    // ── Cursor movement ──────────────────────────────────────
                    (KeyCode::Left, KeyModifiers::CONTROL) | (KeyCode::Left, KeyModifiers::ALT) => {
                        cursor = word_back(&buf, cursor);
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Right, KeyModifiers::CONTROL)
                    | (KeyCode::Right, KeyModifiers::ALT) => {
                        cursor = word_forward(&buf, cursor);
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Left, _) if cursor > 0 => {
                        cursor = char_floor(&buf, cursor - 1);
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Right, _) if cursor < buf.len() => {
                        cursor += buf[cursor..].chars().next().map_or(0, |c| c.len_utf8());
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Home, _) => {
                        cursor = 0;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::End, _) => {
                        cursor = buf.len();
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Delete, _) if cursor < buf.len() => {
                        let next =
                            cursor + buf[cursor..].chars().next().map_or(0, |c| c.len_utf8());
                        buf.drain(cursor..next);
                        sync_splash_input(
                            &mut layout,
                            &buf,
                            splash_name(*tab_current),
                            agent,
                            theme,
                        )?;
                        slash_matches = filter_slash_commands(&buf);
                        slash_selected = None;
                        if !slash_matches.is_empty() {
                            popup_rows = draw_slash_popup(
                                &slash_matches,
                                slash_selected,
                                popup_pos(&layout),
                            )?;
                        } else {
                            clear_popup(&layout, popup_rows)?;
                            popup_rows = 0;
                        }
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Char('a'), KeyModifiers::CONTROL) => {
                        cursor = 0;
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    (KeyCode::Char('e'), KeyModifiers::CONTROL) => {
                        cursor = buf.len();
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    // ── Character insertion ──────────────────────────────────
                    (KeyCode::Char(c), _) => {
                        buf.insert(cursor, c);
                        cursor += c.len_utf8();
                        sync_splash_input(
                            &mut layout,
                            &buf,
                            splash_name(*tab_current),
                            agent,
                            theme,
                        )?;
                        slash_matches = filter_slash_commands(&buf);
                        slash_selected = None;
                        if !slash_matches.is_empty() {
                            popup_rows = draw_slash_popup(
                                &slash_matches,
                                slash_selected,
                                popup_pos(&layout),
                            )?;
                        } else {
                            clear_popup(&layout, popup_rows)?;
                            popup_rows = 0;
                        }
                        let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                        execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
                    }
                    _ => {}
                }
            }
            Event::Paste(text) => {
                let clean: String = match crate::clipboard::pasted_image_path(&text) {
                    Some(path) => crate::clipboard::mention_for(&path),
                    None => text.chars().filter(|&c| c != '\r' && c != '\n').collect(),
                };
                buf.insert_str(cursor, &clean);
                cursor += clean.len();
                sync_splash_input(&mut layout, &buf, splash_name(*tab_current), agent, theme)?;
                slash_matches = filter_slash_commands(&buf);
                slash_selected = None;
                if !slash_matches.is_empty() {
                    popup_rows =
                        draw_slash_popup(&slash_matches, slash_selected, popup_pos(&layout))?;
                } else {
                    clear_popup(&layout, popup_rows)?;
                    popup_rows = 0;
                }
                let (cx, cy) = io_tui::render::splash_cursor(&layout, &buf, cursor);
                execute!(std::io::stdout(), cursor::MoveTo(cx, cy))?;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1x1 transparent PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89,
    ];

    fn temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("io_at_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn text_files_are_inlined_and_images_are_attached() {
        let txt = temp("notes.txt", b"hello notes");
        let img = temp("shot.png", PNG);
        let prompt = format!("look at @{} and @{}", txt.display(), img.display());
        let (text, images) = resolve_at_mentions_with_images(&prompt);
        assert!(text.contains("hello notes"), "{text}");
        assert!(text.contains("[image attached to this message]"), "{text}");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].media_type, "image/png");
        // The image bytes are not pasted into the prompt as text.
        assert!(!text.contains(&images[0].data));
    }

    #[test]
    fn quoted_mentions_allow_spaces_in_paths() {
        let img = temp("my shot.png", PNG);
        let (text, images) =
            resolve_at_mentions_with_images(&format!("see @\"{}\" please", img.display()));
        assert_eq!(images.len(), 1, "{text}");
        assert!(text.contains("[image attached"));
    }

    #[test]
    fn missing_paths_and_plain_text_are_handled() {
        let (text, images) = resolve_at_mentions_with_images("no mentions here");
        assert_eq!(text, "no mentions here");
        assert!(images.is_empty());
        let (text, images) = resolve_at_mentions_with_images("see @/definitely/not/here.png");
        assert!(text.contains("[not found"));
        assert!(images.is_empty());
        // An email address is not a mention.
        let (text, _) = resolve_at_mentions_with_images("write to me@example.com");
        assert_eq!(text, "write to me@example.com");
    }

    #[test]
    fn the_slash_popup_window_follows_the_selection() {
        // Everything fits, or nothing is selected: start at the top.
        assert_eq!(slash_window_start(5, 10, Some(4)), 0);
        assert_eq!(slash_window_start(40, 10, None), 0);
        // Within the first screenful the window stays put.
        assert_eq!(slash_window_start(40, 10, Some(9)), 0);
        // Past it, the selection stays on the last visible row.
        assert_eq!(slash_window_start(40, 10, Some(10)), 1);
        assert_eq!(slash_window_start(40, 10, Some(39)), 30);
        // Wrapping to the end shows the last screenful; a stale index clamps.
        assert_eq!(slash_window_start(40, 10, Some(99)), 30);
    }

    #[test]
    fn insert_text_moves_the_cursor_and_the_paste_anchor() {
        let mut buf = "ab".to_string();
        let mut cursor = 1;
        let mut paste = Some(PasteBlock::new(2, "pasted".to_string()));
        insert_text(&mut buf, &mut cursor, &mut paste, "XY");
        assert_eq!(buf, "aXYb");
        assert_eq!(cursor, 3);
        assert_eq!(paste.unwrap().pos, 4);
    }
}
