//! Streaming event processing: spinner, token rendering, tool output, thought extraction.

use io_runtime::AgentEvent;
use io_tui::render::{
    render_markdown_lines, render_tool_done, render_tool_start, tool_body_lines, tool_detail, Theme,
};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};

/// Shared plain-text line buffer used for in-session scrollback.
pub type LineBuf = Arc<Mutex<VecDeque<String>>>;

/// A pending permission request: the tool being verified plus the channel to
/// answer it. Rendered by the interactive arrow picker modal in the TUI.
pub struct PendingPerm {
    pub name: String,
    pub detail: String,
    /// For `bash`: what the command would touch (see `io_runtime::dry_run`),
    /// shown above the dialog.
    pub preview: Vec<String>,
    pub respond: tokio::sync::oneshot::Sender<io_runtime::PermissionReply>,
}

pub type PendingPermission = Arc<Mutex<Option<PendingPerm>>>;

pub const MAX_SCROLL_LINES: usize = 5000;
pub const SCROLL_STEP: usize = 3;

pub fn push_line(buf: &LineBuf, line: String) {
    let mut g = buf.lock().unwrap();
    g.push_back(line);
    while g.len() > MAX_SCROLL_LINES {
        g.pop_front();
    }
}

// ── Think-block parser ─────────────────────────────────────────────────────────

pub struct ThinkParser {
    pending: String,
    in_think: bool,
}

impl ThinkParser {
    pub fn new() -> Self {
        Self {
            pending: String::new(),
            in_think: false,
        }
    }

    pub fn feed(&mut self, delta: &str) -> (String, String) {
        self.pending.push_str(delta);
        let mut display = String::new();
        let mut thoughts = String::new();

        loop {
            if self.in_think {
                if let Some(end) = self.pending.find("</think>") {
                    thoughts.push_str(&self.pending[..end]);
                    self.pending = self.pending[end + "</think>".len()..].to_string();
                    self.in_think = false;
                } else {
                    let raw = self.pending.len().saturating_sub("</think>".len());
                    let safe = crate::input::char_floor(&self.pending, raw);
                    thoughts.push_str(&self.pending[..safe]);
                    self.pending = self.pending[safe..].to_string();
                    break;
                }
            } else if let Some(start) = self.pending.find("<think>") {
                display.push_str(&self.pending[..start]);
                self.pending = self.pending[start + "<think>".len()..].to_string();
                self.in_think = true;
            } else {
                let raw = self.pending.len().saturating_sub("<think>".len());
                let safe = crate::input::char_floor(&self.pending, raw);
                display.push_str(&self.pending[..safe]);
                self.pending = self.pending[safe..].to_string();
                break;
            }
        }

        (display, thoughts)
    }

    pub fn flush(&mut self) -> (String, String) {
        let text = std::mem::take(&mut self.pending);
        if self.in_think {
            (String::new(), text)
        } else {
            (text, String::new())
        }
    }
}

// ── Event processing ───────────────────────────────────────────────────────────

fn process_ev(
    ev: AgentEvent,
    text: &mut String,
    think: &mut String,
    parser: &mut ThinkParser,
    pending_perm: &PendingPermission,
    theme: Theme,
    line_buf: &LineBuf,
) {
    match &ev {
        AgentEvent::Text(d) | AgentEvent::Thinking(d) => {
            meter_update(|m| m.streamed_chars += d.len())
        }
        AgentEvent::Meter {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            cost,
            output_cost_per_1k,
        } => meter_update(|m| {
            *m = LiveMeter {
                input_tokens: *input_tokens + *cache_read_tokens + *cache_write_tokens,
                output_tokens: *output_tokens,
                cost: *cost,
                output_cost_per_1k: *output_cost_per_1k,
                streamed_chars: 0,
            }
        }),
        _ => {}
    }
    match ev {
        AgentEvent::Meter { .. } => {}
        AgentEvent::Text(delta) => {
            let (display, thought) = parser.feed(&delta);
            text.push_str(&display);
            think.push_str(&thought);
        }
        AgentEvent::Thinking(delta) => {
            think.push_str(&delta);
        }
        AgentEvent::ToolStart { name, input } => {
            render_tool_start(&name, &input, &theme);
            let detail = tool_detail(&name, &input);
            let entry = if detail.is_empty() {
                format!("  ╭ {name}")
            } else {
                format!("  ╭ {name}  {detail}")
            };
            push_line(line_buf, entry);
            // The live todo checklist / proposed plan under the header.
            for line in tool_body_lines(&name, &input, &theme) {
                push_line(line_buf, format!("\x01    {line}\x1b[0m"));
            }
        }
        AgentEvent::ToolDone {
            name,
            output,
            success,
            images,
        } => {
            render_tool_done(&name, &output, success, &theme);
            // Drawn inline where the terminal can (kitty, iTerm2, …); the
            // scrollback keeps a placeholder line.
            for image in &images {
                let label = io_tui::inline_image::show(&image.media_type, &image.data);
                push_line(line_buf, format!("    {label}"));
            }
            let icon = if success { "✓" } else { "✗" };
            push_line(line_buf, format!("  ╰ {name}  {icon}"));
        }
        AgentEvent::PermissionRequest {
            name,
            input,
            respond,
        } => {
            // The interactive TUI renders an arrow picker modal for this;
            // single-shot mode answers via `prompt_fn` instead. Nothing is
            // printed here — the picker draws its own title and options.
            let detail = tool_detail(&name, &input);
            let preview = bash_preview(&name, &input);
            *pending_perm.lock().unwrap() = Some(PendingPerm {
                name,
                detail,
                preview,
                respond,
            });
        }
        AgentEvent::Usage { .. } => {}
        AgentEvent::AutoCompact { turns_compacted } => {
            print!(
                "\r\n  [auto-compact] Compacted {turns_compacted} turn{} into a summary.\r\n",
                if turns_compacted == 1 { "" } else { "s" }
            );
            let _ = std::io::stdout().flush();
        }
    }
}

/// The turn's running token and cost totals for the status row: what the
/// model calls so far have billed, plus an estimate (4 characters a token)
/// for the response still streaming.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveMeter {
    /// Input including prompt-cache traffic.
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cost: Option<f64>,
    pub output_cost_per_1k: Option<f64>,
    /// Text and reasoning streamed since the last billed total.
    pub streamed_chars: usize,
}

impl LiveMeter {
    /// `↑12.3K ↓1.2K · $0.042`; a `~` marks numbers that include the
    /// estimate. Empty before anything is known.
    pub fn label(&self) -> String {
        let estimate = self.streamed_chars.div_ceil(4) as u32;
        if self.input_tokens == 0 && self.output_tokens == 0 && estimate == 0 {
            return String::new();
        }
        let approx = if estimate > 0 { "~" } else { "" };
        let mut s = format!(
            "↑{} ↓{approx}{}",
            short_count(self.input_tokens),
            short_count(self.output_tokens + estimate)
        );
        let extra = self
            .output_cost_per_1k
            .map(|r| estimate as f64 / 1000.0 * r);
        match (self.cost, extra) {
            (Some(c), Some(e)) => s.push_str(&format!(" · {approx}${:.3}", c + e)),
            (None, Some(e)) if self.input_tokens == 0 => s.push_str(&format!(" · ~${e:.3}")),
            (Some(c), None) => s.push_str(&format!(" · ${c:.3}")),
            _ => {}
        }
        s
    }
}

fn short_count(n: u32) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

static METER: std::sync::Mutex<Option<LiveMeter>> = std::sync::Mutex::new(None);

fn meter_update(f: impl FnOnce(&mut LiveMeter)) {
    let mut guard = METER.lock().unwrap_or_else(|e| e.into_inner());
    let m = guard.get_or_insert_with(LiveMeter::default);
    f(m);
    io_tui::render::set_live_meter(&m.label());
}

/// Start a new turn's meter (the last turn's stays shown until then).
pub fn reset_meter() {
    *METER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    io_tui::render::set_live_meter("");
}

/// The dry-run lines for a `bash` call: what it would delete, overwrite or
/// discard, judged in its `workdir` (else the current directory).
pub fn bash_preview(name: &str, input: &serde_json::Value) -> Vec<String> {
    if name != "bash" {
        return Vec::new();
    }
    let Some(command) = input.get("command").and_then(|v| v.as_str()) else {
        return Vec::new();
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let workdir = match input.get("workdir").and_then(|v| v.as_str()) {
        Some(w) => cwd.join(w),
        None => cwd,
    };
    io_runtime::dry_run::preview(command, &workdir)
}

/// Preview lines as printed above a permission prompt.
pub fn preview_lines(preview: &[String]) -> Vec<String> {
    preview.iter().map(|l| format!("    ⚠ {l}")).collect()
}

// ── Streaming print loop ───────────────────────────────────────────────────────

pub async fn blink_and_print(
    mut rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    pending_perm: PendingPermission,
    theme: Theme,
    line_buf: LineBuf,
) -> (Option<String>, u32) {
    const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let mut spinner_idx = 0;

    let first = loop {
        tokio::select! {
            ev = rx.recv() => break ev,
            _ = tokio::time::sleep(std::time::Duration::from_millis(80)) => {
                print!("\r{}", SPINNER[spinner_idx]);
                let _ = std::io::stdout().flush();
                spinner_idx = (spinner_idx + 1) % SPINNER.len();
            }
        }
    };

    print!("\r \r");
    let _ = std::io::stdout().flush();

    let mut text_buf = String::new();
    let mut think_buf = String::new();
    let mut parser = ThinkParser::new();
    let mut input_tokens: u32 = 0;

    if let Some(ev) = first {
        if let AgentEvent::Usage {
            input_tokens: n, ..
        } = &ev
        {
            input_tokens = *n;
        }
        process_ev(
            ev,
            &mut text_buf,
            &mut think_buf,
            &mut parser,
            &pending_perm,
            theme,
            &line_buf,
        );
        while let Some(ev) = rx.recv().await {
            if let AgentEvent::Usage {
                input_tokens: n, ..
            } = &ev
            {
                input_tokens = *n;
            }
            process_ev(
                ev,
                &mut text_buf,
                &mut think_buf,
                &mut parser,
                &pending_perm,
                theme,
                &line_buf,
            );
        }
    }

    let (rem_text, rem_think) = parser.flush();
    text_buf.push_str(&rem_text);
    think_buf.push_str(&rem_think);

    if !text_buf.is_empty() {
        print!("\r\n\r\n");
        let _ = std::io::stdout().flush();
        let ansi_lines = render_markdown_lines(&text_buf, &theme);
        {
            use crossterm::QueueableCommand;
            let mut out = std::io::stdout();
            for line in &ansi_lines {
                let _ = out.queue(crossterm::style::Print(line));
                let _ = out.queue(crossterm::style::Print("\r\n"));
            }
            let _ = out.flush();
        }
        push_line(&line_buf, String::new());
        for line in ansi_lines {
            push_line(&line_buf, format!("\x01{}", line));
        }
        push_line(&line_buf, String::new());
    }

    let thoughts = if think_buf.trim().is_empty() {
        None
    } else {
        Some(think_buf)
    };
    (thoughts, input_tokens)
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {

    #[test]
    fn the_meter_adds_an_estimate_for_text_still_streaming() {
        let mut m = super::LiveMeter::default();
        assert_eq!(m.label(), "");
        m.streamed_chars = 400;
        m.output_cost_per_1k = Some(0.015);
        assert_eq!(m.label(), "↑0 ↓~100 · ~$0.002");
        m = super::LiveMeter {
            input_tokens: 12_300,
            output_tokens: 1_000,
            cost: Some(0.05),
            output_cost_per_1k: Some(0.015),
            streamed_chars: 4_000,
        };
        assert_eq!(m.label(), "↑12.3K ↓~2.0K · ~$0.065");
        m.streamed_chars = 0;
        assert_eq!(m.label(), "↑12.3K ↓1.0K · $0.050");
        m.cost = None;
        m.output_cost_per_1k = None;
        assert_eq!(m.label(), "↑12.3K ↓1.0K");
    }

    use super::ThinkParser;

    fn feed_all(chunks: &[&str]) -> (String, String) {
        let mut p = ThinkParser::new();
        let (mut display, mut thoughts) = (String::new(), String::new());
        for c in chunks {
            let (d, t) = p.feed(c);
            display.push_str(&d);
            thoughts.push_str(&t);
        }
        let (d, t) = p.flush();
        display.push_str(&d);
        thoughts.push_str(&t);
        (display, thoughts)
    }

    #[test]
    fn passes_plain_text_through() {
        let (d, t) = feed_all(&["hello ", "world"]);
        assert_eq!(d, "hello world");
        assert!(t.is_empty());
    }

    #[test]
    fn extracts_think_block() {
        let (d, t) = feed_all(&["a<think>hidden</think>b"]);
        assert_eq!(d, "ab");
        assert_eq!(t, "hidden");
    }

    #[test]
    fn handles_tags_split_across_deltas() {
        let (d, t) = feed_all(&["before<th", "ink>inner", "</th", "ink>after"]);
        assert_eq!(d, "beforeafter");
        assert_eq!(t, "inner");
    }

    #[test]
    fn unterminated_think_flushes_as_thought() {
        let (d, t) = feed_all(&["<think>never closed"]);
        assert!(d.is_empty());
        assert_eq!(t, "never closed");
    }

    #[test]
    fn multibyte_text_survives_lookahead_boundary() {
        let (d, t) = feed_all(&["héllo wörld 日本語", "<think>思考", "</think> done"]);
        assert_eq!(d, "héllo wörld 日本語 done");
        assert_eq!(t, "思考");
    }
}
