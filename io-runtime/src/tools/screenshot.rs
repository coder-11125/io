//! `screenshot` — render a web page in headless Chrome / Chromium and show
//! the model the picture.
//!
//! Meant for checking UI work: a local dev server (`http://localhost:3000`),
//! a deployed page, or an HTML file. Unlike `fetch` it may load localhost —
//! that is the point — so it always goes through the network permission
//! rules (it prompts unless network fetches are allowed). Each run uses a
//! throwaway browser profile, so no cookies or logins are involved.

use super::{Tool, ToolInput, ToolOutput};
use base64::Engine;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_WIDTH: u64 = 1280;
const DEFAULT_HEIGHT: u64 = 800;
const MAX_SIDE: u64 = 4000;
const DEFAULT_WAIT_MS: u64 = 2000;
const MAX_WAIT_MS: u64 = 20_000;
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Chrome, Chromium or Edge: `$IO_CHROME`, then the usual names on PATH,
/// then the usual install locations.
pub fn find_browser() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("IO_CHROME").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let names = [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "chrome",
        "microsoft-edge",
        "msedge",
    ];
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for n in names {
                let p = dir.join(n);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

/// Chrome writes the screenshot and then may linger (updater and crash
/// handler helpers), so the file is watched instead of the exit: once it
/// exists and stopped growing it is read.
async fn wait_for_png(child: &mut tokio::process::Child, shot: &Path) -> Result<Vec<u8>, String> {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let mut last_len = 0u64;
    loop {
        let len = std::fs::metadata(shot).map(|m| m.len()).unwrap_or(0);
        if len > 0 && len == last_len {
            break;
        }
        last_len = len;
        if let Ok(Some(status)) = child.try_wait() {
            if std::fs::metadata(shot).map(|m| m.len()).unwrap_or(0) == 0 {
                return Err(format!(
                    "the browser exited (code {}) without a screenshot — is the URL reachable?",
                    status.code().unwrap_or(-1)
                ));
            }
            break;
        }
        if tokio::time::Instant::now() > deadline {
            return Err(format!(
                "the browser did not finish within {}s",
                TIMEOUT.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let bytes = std::fs::read(shot).map_err(|e| format!("cannot read the screenshot: {e}"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("the screenshot is over 5 MB — use a smaller viewport".into());
    }
    Ok(bytes)
}

/// Stop the browser and every helper it started (its own process group).
async fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: signalling a process group we created; no memory involved.
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}

/// The URL to load: http(s) as given, or a local file as `file://`.
pub(crate) fn target_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return Ok(raw.to_string());
    }
    if let Some(rest) = raw.strip_prefix("file://") {
        return local_file_url(Path::new(rest));
    }
    if raw.contains("://") {
        return Err(format!(
            "unsupported URL scheme: {raw} (http, https or a local file)"
        ));
    }
    // "localhost:3000" or a path to an HTML file.
    if raw.starts_with("localhost") || raw.starts_with("127.0.0.1") {
        return Ok(format!("http://{raw}"));
    }
    local_file_url(&super::resolve_safe_path(raw)?)
}

fn local_file_url(path: &Path) -> Result<String, String> {
    let abs = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    const PATH: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'-')
        .remove(b'_')
        .remove(b'.');
    let encoded = percent_encoding::utf8_percent_encode(&abs.to_string_lossy(), PATH).to_string();
    Ok(format!("file://{encoded}"))
}

fn dims(input: &ToolInput, key: &str, default: u64) -> u64 {
    input
        .args
        .get(key)
        .and_then(|v| v.as_u64())
        .unwrap_or(default)
        .clamp(100, MAX_SIDE)
}

pub struct ScreenshotTool;

#[async_trait::async_trait]
impl Tool for ScreenshotTool {
    fn name(&self) -> &str {
        "screenshot"
    }

    fn description(&self) -> &str {
        "Render a web page in a headless browser (Chrome/Chromium) and look at it — for \
         checking UI work. `url` may be http(s), localhost (a dev server) or an HTML file path. \
         `width`/`height` set the viewport (default 1280×800); `wait_ms` lets scripts run \
         before the capture (default 2000). Uses a fresh profile: no cookies or logins."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "http(s) URL, localhost:PORT, or an HTML file" },
                "width": { "type": "integer", "description": "Viewport width in pixels (default 1280)" },
                "height": { "type": "integer", "description": "Viewport height in pixels (default 800)" },
                "wait_ms": { "type": "integer", "description": "Milliseconds to let the page settle (default 2000)" }
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let Some(raw) = input.args.get("url").and_then(|v| v.as_str()) else {
            return ToolOutput::err("missing required argument: url");
        };
        let url = match target_url(raw) {
            Ok(u) => u,
            Err(e) => return ToolOutput::err(e),
        };
        let Some(browser) = find_browser() else {
            return ToolOutput::err(
                "no Chrome or Chromium found — install one, or set IO_CHROME to its executable",
            );
        };
        let (w, h) = (
            dims(&input, "width", DEFAULT_WIDTH),
            dims(&input, "height", DEFAULT_HEIGHT),
        );
        let wait = input
            .args
            .get("wait_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_WAIT_MS)
            .min(MAX_WAIT_MS);
        let work = std::env::temp_dir().join(format!("io_screenshot_{}", uuid::Uuid::new_v4()));
        if let Err(e) = std::fs::create_dir_all(&work) {
            return ToolOutput::err(format!("cannot create a temp directory: {e}"));
        }
        let shot = work.join("shot.png");
        let mut cmd = tokio::process::Command::new(&browser);
        cmd.args([
            "--headless=new".to_string(),
            "--disable-gpu".into(),
            "--hide-scrollbars".into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "--disable-extensions".into(),
            "--mute-audio".into(),
            format!("--user-data-dir={}", work.join("profile").display()),
            format!("--window-size={w},{h}"),
            format!("--virtual-time-budget={wait}"),
            format!("--screenshot={}", shot.display()),
            url.clone(),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let outcome = match cmd.spawn() {
            Err(e) => Err(format!("failed to start {}: {e}", browser.display())),
            Ok(mut child) => {
                let r = wait_for_png(&mut child, &shot).await;
                kill_tree(&mut child).await;
                r
            }
        };
        let _ = std::fs::remove_dir_all(&work);
        match outcome {
            Ok(bytes) => {
                let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                ToolOutput::ok(format!(
                    "Screenshot of {url} at {w}×{h} ({} KB).",
                    bytes.len() / 1024
                ))
                .with_image("image/png", data)
            }
            Err(e) => ToolOutput::err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_normalised() {
        assert_eq!(target_url("https://x.dev/a").unwrap(), "https://x.dev/a");
        assert_eq!(
            target_url("localhost:3000/app").unwrap(),
            "http://localhost:3000/app"
        );
        assert!(target_url("ftp://x").is_err());
        assert!(target_url("javascript:alert(1)").is_err());
        let file = std::env::temp_dir().join(format!("io shot {}.html", uuid::Uuid::new_v4()));
        std::fs::write(&file, "<h1>hi</h1>").unwrap();
        let url = target_url(file.to_str().unwrap()).unwrap();
        assert!(
            url.starts_with("file:///") && url.contains("io%20shot"),
            "{url}"
        );
        let _ = std::fs::remove_file(&file);
        assert!(target_url("/definitely/not/here.html").is_err());
    }

    #[tokio::test]
    async fn renders_a_local_page_when_a_browser_is_installed() {
        if find_browser().is_none() || std::env::var_os("CI").is_some() {
            return;
        }
        let file = std::env::temp_dir().join(format!("io_shot_{}.html", uuid::Uuid::new_v4()));
        std::fs::write(&file, "<body style='background:red'><h1>hello</h1></body>").unwrap();
        let out = ScreenshotTool
            .execute(ToolInput {
                name: "screenshot".into(),
                args: [
                    ("url".to_string(), serde_json::json!(file.to_str().unwrap())),
                    ("width".to_string(), serde_json::json!(400)),
                    ("height".to_string(), serde_json::json!(300)),
                    ("wait_ms".to_string(), serde_json::json!(200)),
                ]
                .into(),
            })
            .await;
        assert!(out.success, "{}", out.data);
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.images[0].media_type, "image/png");
        let _ = std::fs::remove_file(&file);
    }
}
