//! Notifications when io needs you: a long turn finished, or a tool call is
//! waiting for approval, while the terminal isn't in front of you.
//!
//! `[notifications]` in `~/.io/config.toml`:
//! - `desktop` (default on): a system notification — `osascript` on macOS,
//!   `notify-send` on Linux — falling back to the terminal's own (OSC 9)
//!   plus a bell.
//! - `webhook` (default off): a URL that gets a JSON `POST`
//!   (`{"event", "title", "message", "seconds", "cwd"}`), e.g. a Slack or
//!   ntfy endpoint. Fire-and-forget with a 10 s timeout.
//! - `min_seconds` (default 30): turns shorter than this never notify.
//!
//! Whether the terminal is focused comes from focus events
//! (`io_tui::render::terminal_focused`); a terminal that never reports focus
//! counts as unfocused, so long turns still notify there.

use io_runtime::config::NotificationsConfig;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    TurnFinished,
    TurnFailed,
    NeedsApproval,
}

impl Event {
    pub fn id(self) -> &'static str {
        match self {
            Event::TurnFinished => "turn_finished",
            Event::TurnFailed => "turn_failed",
            Event::NeedsApproval => "needs_approval",
        }
    }
}

/// Whether a turn of `seconds` should notify.
pub fn turn_worth_notifying(config: &NotificationsConfig, seconds: u64, focused: bool) -> bool {
    (config.desktop || config.webhook.is_some()) && !focused && seconds >= config.min_seconds
}

/// "Done in 2m 05s" and friends.
pub fn duration_label(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

/// The webhook body.
pub fn payload(event: Event, title: &str, message: &str, seconds: u64) -> serde_json::Value {
    serde_json::json!({
        "event": event.id(),
        "title": title,
        "message": message,
        "seconds": seconds,
        "cwd": std::env::current_dir().ok().map(|p| p.display().to_string()),
    })
}

/// The command that shows a desktop notification on this OS, if any. The
/// message travels as an argument, never inside a script.
pub fn desktop_command(title: &str, message: &str) -> Option<std::process::Command> {
    if cfg!(target_os = "macos") {
        let mut cmd = std::process::Command::new("osascript");
        cmd.args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            title,
            message,
        ]);
        Some(cmd)
    } else if cfg!(target_os = "linux") && which("notify-send") {
        let mut cmd = std::process::Command::new("notify-send");
        cmd.args(["--app-name=io", title, message]);
        Some(cmd)
    } else {
        None
    }
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
}

/// Send the notification on every configured channel. Never blocks and
/// never fails: problems are logged.
pub fn send(config: &NotificationsConfig, event: Event, title: &str, message: &str, seconds: u64) {
    if config.desktop {
        let shown = desktop_command(title, message)
            .map(|mut cmd| {
                cmd.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .is_ok()
            })
            .unwrap_or(false);
        if !shown {
            // The terminal's own notification, where it has one, and a bell.
            let text = io_tui::render::sanitize_status(&format!("{title}: {message}"));
            print!("\x1b]9;{text}\x07\x07");
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }
    }
    if let Some(url) = config.webhook.clone().filter(|u| !u.trim().is_empty()) {
        let body = payload(event, title, message, seconds);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build();
            let sent = match client {
                Ok(c) => c.post(&url).json(&body).send().await.map(|_| ()),
                Err(e) => Err(e),
            };
            if let Err(e) = sent {
                tracing::warn!("notification webhook failed: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(desktop: bool, webhook: Option<&str>) -> NotificationsConfig {
        NotificationsConfig {
            desktop,
            webhook: webhook.map(str::to_string),
            min_seconds: 30,
        }
    }

    #[test]
    fn only_long_turns_away_from_the_terminal_notify() {
        let on = config(true, None);
        assert!(turn_worth_notifying(&on, 45, false));
        assert!(!turn_worth_notifying(&on, 45, true));
        assert!(!turn_worth_notifying(&on, 10, false));
        assert!(turn_worth_notifying(
            &config(false, Some("https://x")),
            30,
            false
        ));
        assert!(!turn_worth_notifying(&config(false, None), 300, false));
    }

    #[test]
    fn labels_and_payloads() {
        assert_eq!(duration_label(42), "42s");
        assert_eq!(duration_label(125), "2m 05s");
        assert_eq!(duration_label(3720), "1h 02m");
        let body = payload(Event::TurnFinished, "io", "done", 42);
        assert_eq!(body["event"], "turn_finished");
        assert_eq!(body["seconds"], 42);
        assert_eq!(Event::NeedsApproval.id(), "needs_approval");
    }

    #[test]
    fn the_desktop_command_passes_text_as_arguments() {
        let Some(cmd) = desktop_command("io", "it's \"done\"; rm -rf /") else {
            return; // no notifier on this machine
        };
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "it's \"done\"; rm -rf /"));
        assert!(!args.iter().any(|a| a.contains("display notification \"")));
    }
}
