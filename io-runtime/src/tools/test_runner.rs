//! `test_runner` — run the project's tests and report the result as a
//! summary instead of pages of raw output.
//!
//! The runner is detected from the directory (`Cargo.toml` → cargo,
//! `go.mod` → go, `package.json` with a `test` script → npm / pnpm / yarn /
//! bun by lockfile, pytest markers → pytest) or named with `runner`. The
//! command is built from a fixed template; the only free text, `filter`, is
//! single-quoted, so the call is exactly as safe as typing that command into
//! `bash` — and the permission checker treats it as that command
//! ([`command_for`]). It runs through [`BashTool`], so the OS sandbox,
//! resource limits, timeout and Esc apply.
//!
//! The output is parsed per runner into passed / failed / skipped counts and
//! each failing test with an excerpt of its output; when nothing can be
//! parsed (a build error, an unknown reporter) the end of the output is shown.

use super::bash::{BashTool, CapturedRun};
use super::{Tool, ToolInput, ToolOutput};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

pub const DEFAULT_TIMEOUT_MS: u64 = 10 * 60 * 1000;
pub const MAX_TIMEOUT_MS: u64 = 30 * 60 * 1000;
const MAX_FAILURES_SHOWN: usize = 20;
const MAX_EXCERPT_LINES: usize = 30;
const TAIL_LINES: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runner {
    Cargo,
    Go,
    Pytest,
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl Runner {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "cargo" | "rust" => Runner::Cargo,
            "go" => Runner::Go,
            "pytest" | "python" => Runner::Pytest,
            "npm" | "node" | "jest" | "vitest" => Runner::Npm,
            "pnpm" => Runner::Pnpm,
            "yarn" => Runner::Yarn,
            "bun" => Runner::Bun,
            _ => return None,
        })
    }

    fn is_node(self) -> bool {
        matches!(
            self,
            Runner::Npm | Runner::Pnpm | Runner::Yarn | Runner::Bun
        )
    }
}

/// The runner for the project in `dir`, if one is recognised.
pub fn detect(dir: &Path) -> Option<Runner> {
    let has = |f: &str| dir.join(f).exists();
    if has("Cargo.toml") {
        return Some(Runner::Cargo);
    }
    if has("go.mod") {
        return Some(Runner::Go);
    }
    if let Ok(pkg) = std::fs::read_to_string(dir.join("package.json")) {
        let has_test = serde_json::from_str::<serde_json::Value>(&pkg)
            .ok()
            .and_then(|v| v.get("scripts")?.get("test")?.as_str().map(str::to_string))
            .is_some_and(|t| !t.contains("no test specified"));
        if has_test {
            return Some(if has("pnpm-lock.yaml") {
                Runner::Pnpm
            } else if has("yarn.lock") {
                Runner::Yarn
            } else if has("bun.lockb") || has("bun.lock") {
                Runner::Bun
            } else {
                Runner::Npm
            });
        }
    }
    let pytest_markers = ["pytest.ini", "conftest.py", "tox.ini", "setup.cfg"];
    if pytest_markers.iter().any(|f| has(f))
        || std::fs::read_to_string(dir.join("pyproject.toml")).is_ok_and(|t| t.contains("pytest"))
        || dir.join("tests").is_dir() && has("pyproject.toml")
    {
        return Some(Runner::Pytest);
    }
    None
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// The pytest command for `dir`: a virtualenv's pytest, pytest on PATH, or
/// `python3 -m pytest`.
fn pytest_command(dir: &Path) -> String {
    for venv in [".venv", "venv"] {
        if dir.join(venv).join("bin").join("pytest").is_file() {
            return format!("{venv}/bin/pytest");
        }
    }
    if on_path("pytest") {
        "pytest".into()
    } else {
        "python3 -m pytest".into()
    }
}

/// What a call will run: the runner, the shell command and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestPlan {
    pub runner: Runner,
    pub command: String,
    pub workdir: PathBuf,
}

/// The command a `test_runner` call with `input` would run, relative to
/// `base` (the working directory). Also used by the permission checker.
pub fn command_for(input: &serde_json::Value, base: &Path) -> Result<TestPlan, String> {
    let rel = input.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let workdir = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        base.join(rel)
    };
    if !workdir.is_dir() {
        return Err(format!("not a directory: {}", workdir.display()));
    }
    let runner = match input.get("runner").and_then(|v| v.as_str()) {
        Some(name) => Runner::parse(name).ok_or_else(|| {
            format!("unknown runner: {name} (cargo, go, pytest, npm, pnpm, yarn, bun)")
        })?,
        None => detect(&workdir).ok_or_else(|| {
            format!(
                "no test setup recognised in {} — pass `runner`, or use bash",
                workdir.display()
            )
        })?,
    };
    let filter = input
        .get("filter")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|f| !f.is_empty());
    if let Some(f) = filter {
        if f.contains('\n') || f.contains('\0') || f.len() > 300 {
            return Err("filter must be a single short line".into());
        }
    }
    let mut command = match runner {
        Runner::Cargo => "cargo test -q --color never".to_string(),
        Runner::Go => "go test ./...".to_string(),
        Runner::Pytest => format!("{} -q -rfE --tb=short --color=no", pytest_command(&workdir)),
        Runner::Npm => "CI=1 NO_COLOR=1 npm test --silent".to_string(),
        Runner::Pnpm => "CI=1 NO_COLOR=1 pnpm test".to_string(),
        Runner::Yarn => "CI=1 NO_COLOR=1 yarn test".to_string(),
        Runner::Bun => "CI=1 NO_COLOR=1 bun run test".to_string(),
    };
    if let Some(f) = filter {
        let q = quote(f);
        match runner {
            Runner::Cargo => command.push_str(&format!(" {q}")),
            Runner::Go => command.push_str(&format!(" -run {q}")),
            Runner::Pytest => command.push_str(&format!(" -k {q}")),
            Runner::Yarn => command.push_str(&format!(" -t {q}")),
            Runner::Npm | Runner::Pnpm | Runner::Bun => command.push_str(&format!(" -- -t {q}")),
        }
    }
    Ok(TestPlan {
        runner,
        command,
        workdir,
    })
}

/// What the output said.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    pub passed: Option<usize>,
    pub failed: usize,
    pub skipped: Option<usize>,
    /// Failing tests with an excerpt of their output.
    pub failures: Vec<(String, String)>,
    /// Whether the output was understood at all.
    pub parsed: bool,
}

fn strip_ansi(s: &str) -> String {
    let re = regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap();
    re.replace_all(s, "").into_owned()
}

fn excerpt(lines: &[&str]) -> String {
    let lines: Vec<&str> = lines
        .iter()
        .copied()
        .skip_while(|l| l.trim().is_empty())
        .collect();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let mut out: Vec<&str> = lines[..end]
        .iter()
        .copied()
        .take(MAX_EXCERPT_LINES)
        .collect();
    let more = end > MAX_EXCERPT_LINES;
    if more {
        out.push("…");
    }
    out.join("\n")
}

fn num(caps: &regex::Captures, i: usize) -> usize {
    caps.get(i)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0)
}

pub(crate) fn parse_cargo(out: &str) -> Report {
    let mut r = Report::default();
    let result =
        regex::Regex::new(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored").unwrap();
    let (mut passed, mut skipped) = (0, 0);
    for c in result.captures_iter(out) {
        r.parsed = true;
        passed += num(&c, 1);
        r.failed += num(&c, 2);
        skipped += num(&c, 3);
    }
    if r.parsed {
        r.passed = Some(passed);
        r.skipped = Some(skipped);
    }
    // "---- name stdout ----" sections hold each failure's output.
    let lines: Vec<&str> = out.lines().collect();
    let header = regex::Regex::new(r"^---- (.+?) stdout ----$").unwrap();
    let mut i = 0;
    while i < lines.len() {
        if let Some(c) = header.captures(lines[i]) {
            let name = c[1].to_string();
            let start = i + 1;
            let mut end = start;
            while end < lines.len() && !header.is_match(lines[end]) && lines[end] != "failures:" {
                end += 1;
            }
            r.failures.push((name, excerpt(&lines[start..end])));
            i = end;
        } else {
            i += 1;
        }
    }
    // Failures without captured output only appear in the "failures:" list.
    let mut in_list = false;
    for l in &lines {
        if *l == "failures:" {
            in_list = true;
            continue;
        }
        if in_list {
            match l.strip_prefix("    ") {
                Some(name) if !name.contains(' ') => {
                    if !r.failures.iter().any(|(n, _)| n == name) {
                        r.failures.push((name.to_string(), String::new()));
                    }
                }
                _ => in_list = false,
            }
        }
    }
    r
}

pub(crate) fn parse_go(out: &str) -> Report {
    let mut r = Report::default();
    let lines: Vec<&str> = out.lines().collect();
    let fail = regex::Regex::new(r"^\s*--- FAIL: (\S+)").unwrap();
    let skip = regex::Regex::new(r"^\s*--- SKIP: ").unwrap();
    let pkg = regex::Regex::new(r"^(ok|FAIL|\?)\s+\S+").unwrap();
    let mut skipped = 0;
    for (i, l) in lines.iter().enumerate() {
        if pkg.is_match(l) {
            r.parsed = true;
        }
        if skip.is_match(l) {
            skipped += 1;
        }
        if let Some(c) = fail.captures(l) {
            r.parsed = true;
            r.failed += 1;
            // The test's log lines precede its "--- FAIL" line, indented;
            // what follows (indented) belongs to it too.
            let mut start = i;
            while start > 0 && lines[start - 1].starts_with("    ") {
                start -= 1;
            }
            let mut end = i + 1;
            while end < lines.len() && lines[end].starts_with("    ") && !fail.is_match(lines[end])
            {
                end += 1;
            }
            let mut body: Vec<&str> = lines[start..i].to_vec();
            body.extend(&lines[i + 1..end]);
            r.failures.push((c[1].to_string(), excerpt(&body)));
        }
    }
    // Packages that failed to build have no "--- FAIL" lines.
    for l in &lines {
        if l.starts_with("FAIL") && (l.contains("[build failed]") || l.contains("[setup failed]")) {
            r.failed += 1;
            r.failures.push((
                l.split_whitespace().nth(1).unwrap_or("build").to_string(),
                String::new(),
            ));
        }
    }
    if skipped > 0 {
        r.skipped = Some(skipped);
    }
    r
}

pub(crate) fn parse_pytest(out: &str) -> Report {
    let mut r = Report::default();
    let summary = regex::Regex::new(
        r"(?m)^=*\s*((?:\d+ (?:passed|failed|skipped|errors?|xfailed|xpassed|deselected|warnings?)(?:, )?)+)(?: in [\d.]+s)?",
    )
    .unwrap();
    let item = regex::Regex::new(r"(\d+) (passed|failed|skipped|errors?)").unwrap();
    if let Some(line) = summary.captures_iter(out).last() {
        r.parsed = true;
        let mut passed = 0;
        let mut skipped = 0;
        for c in item.captures_iter(&line[1]) {
            match &c[2] {
                "passed" => passed += num(&c, 1),
                "skipped" => skipped += num(&c, 1),
                _ => r.failed += num(&c, 1),
            }
        }
        r.passed = Some(passed);
        r.skipped = Some(skipped);
    }
    // "____ test_name ____" sections (--tb=short) hold the tracebacks.
    let lines: Vec<&str> = out.lines().collect();
    let section = regex::Regex::new(r"^_{3,} (.+?) _{3,}$").unwrap();
    let mut details: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some(c) = section.captures(lines[i]) {
            let start = i + 1;
            let mut end = start;
            while end < lines.len()
                && !section.is_match(lines[end])
                && !lines[end].starts_with("===")
            {
                end += 1;
            }
            details.push((c[1].to_string(), excerpt(&lines[start..end])));
            i = end;
        } else {
            i += 1;
        }
    }
    let short = regex::Regex::new(r"^(FAILED|ERROR) (\S+)(?: - (.*))?$").unwrap();
    for l in &lines {
        if let Some(c) = short.captures(l) {
            let id = c[2].to_string();
            let test = id.rsplit("::").next().unwrap_or(&id).to_string();
            let body = details
                .iter()
                .find(|(n, _)| *n == test || n.ends_with(&format!(".{test}")))
                .map(|(_, b)| b.clone())
                .or_else(|| c.get(3).map(|m| m.as_str().to_string()))
                .unwrap_or_default();
            r.failures.push((id, body));
        }
    }
    r
}

pub(crate) fn parse_node(out: &str) -> Report {
    let mut r = Report::default();
    let lines: Vec<&str> = out.lines().collect();
    // Jest: "Tests:       1 failed, 2 skipped, 4 passed, 7 total"
    let jest = regex::Regex::new(r"^Tests:\s+(.*)\d+ total").unwrap();
    // Vitest: " Tests  1 failed | 4 passed (5)"
    let vitest = regex::Regex::new(r"^\s*Tests\s+(.*)\(\d+\)").unwrap();
    let item = regex::Regex::new(r"(\d+) (passed|failed|skipped|todo)").unwrap();
    let mocha = regex::Regex::new(r"^\s+(\d+) (passing|failing|pending)").unwrap();
    let (mut passed, mut skipped) = (0, 0);
    for l in &lines {
        let counts = jest.captures(l).or_else(|| vitest.captures(l));
        if let Some(c) = counts {
            r.parsed = true;
            for i in item.captures_iter(&c[1]) {
                match &i[2] {
                    "passed" => passed += num(&i, 1),
                    "failed" => r.failed += num(&i, 1),
                    _ => skipped += num(&i, 1),
                }
            }
        } else if let Some(c) = mocha.captures(l) {
            r.parsed = true;
            match &c[2] {
                "passing" => passed += num(&c, 1),
                "failing" => r.failed += num(&c, 1),
                _ => skipped += num(&c, 1),
            }
        }
    }
    if r.parsed {
        r.passed = Some(passed);
        r.skipped = Some(skipped);
    }
    // Jest "● Suite › test" blocks; Vitest "FAIL  file > suite > test" blocks.
    let head = regex::Regex::new(r"^\s*(?:● (.+)|(?:FAIL|×|✗)\s+(.+ > .+))$").unwrap();
    let mut i = 0;
    while i < lines.len() {
        if let Some(c) = head.captures(lines[i]) {
            let name = c
                .get(1)
                .or(c.get(2))
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default();
            let start = i + 1;
            let mut end = start;
            while end < lines.len()
                && !head.is_match(lines[end])
                && !lines[end].starts_with("Test Suites:")
                && !lines[end].contains("⎯⎯⎯")
            {
                end += 1;
            }
            if !name.starts_with("Console") && !r.failures.iter().any(|(n, _)| *n == name) {
                r.failures.push((name, excerpt(&lines[start..end])));
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    r
}

pub(crate) fn parse(runner: Runner, out: &str) -> Report {
    match runner {
        Runner::Cargo => parse_cargo(out),
        Runner::Go => parse_go(out),
        Runner::Pytest => parse_pytest(out),
        _ if runner.is_node() => parse_node(out),
        _ => Report::default(),
    }
}

/// The summary the model gets.
pub(crate) fn render(
    plan: &TestPlan,
    run: &CapturedRun,
    secs: f64,
    shown_dir: &str,
) -> (String, bool) {
    let all = strip_ansi(&format!("{}\n{}", run.stdout, run.stderr));
    let report = parse(plan.runner, &all);
    let ok = run.success && report.failed == 0;
    let status = if run.timed_out {
        "TIMED OUT"
    } else if run.cancelled {
        "CANCELLED"
    } else if ok {
        "PASSED"
    } else if report.parsed && report.failed > 0 {
        "FAILED"
    } else if report.parsed {
        "FAILED (non-zero exit)"
    } else {
        "FAILED (no test results — build error?)"
    };
    let mut counts = Vec::new();
    if let Some(p) = report.passed {
        counts.push(format!("{p} passed"));
    }
    if report.failed > 0 || report.parsed {
        counts.push(format!("{} failed", report.failed));
    }
    if let Some(s) = report.skipped.filter(|s| *s > 0) {
        counts.push(format!("{s} skipped"));
    }
    let mut out = format!(
        "{} (in {shown_dir}): {status}{} · {secs:.1}s · exit {}\n",
        plan.command,
        if counts.is_empty() {
            String::new()
        } else {
            format!(" — {}", counts.join(", "))
        },
        run.exit_code
    );
    if !report.failures.is_empty() {
        out.push_str(&format!("\nFailed ({}):\n", report.failures.len()));
        for (name, body) in report.failures.iter().take(MAX_FAILURES_SHOWN) {
            out.push_str(&format!("- {name}\n"));
            for l in body.lines() {
                out.push_str(&format!("    {l}\n"));
            }
        }
        if report.failures.len() > MAX_FAILURES_SHOWN {
            out.push_str(&format!(
                "… and {} more\n",
                report.failures.len() - MAX_FAILURES_SHOWN
            ));
        }
    }
    // Without a parsed failure list, the end of the output is what matters.
    if !ok && report.failures.is_empty() {
        let lines: Vec<&str> = all.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = &lines[lines.len().saturating_sub(TAIL_LINES)..];
        out.push_str("\nLast lines of output:\n");
        for l in tail {
            out.push_str(&format!("    {l}\n"));
        }
    }
    (out.trim_end().to_string(), ok)
}

pub struct TestRunnerTool {
    bash: BashTool,
}

impl TestRunnerTool {
    pub fn new() -> Self {
        Self {
            bash: BashTool::new(),
        }
    }

    /// Run tests inside the OS sandbox, like `bash`.
    pub fn with_sandbox(mut self, policy: crate::os_sandbox::SandboxPolicy) -> Self {
        self.bash = self.bash.with_sandbox(policy);
        self
    }
}

impl Default for TestRunnerTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl Tool for TestRunnerTool {
    fn name(&self) -> &str {
        "test_runner"
    }

    fn description(&self) -> &str {
        "Run the project's tests and get a summary: passed/failed/skipped counts and each failing \
         test with its output, instead of the raw log. The runner is detected (cargo, go, \
         pytest, npm/pnpm/yarn/bun) or given with `runner`; `filter` narrows to matching tests \
         (cargo test name, go -run, pytest -k, jest/vitest -t); `path` is the project directory. \
         Prefer this to bash for running tests."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Project directory (default: .)" },
                "runner": { "type": "string", "enum": ["cargo", "go", "pytest", "npm", "pnpm", "yarn", "bun"] },
                "filter": { "type": "string", "description": "Only tests matching this" },
                "timeout": { "type": "integer", "description": "Milliseconds (default 600000, max 1800000)" }
            },
            "required": []
        })
    }

    fn set_cancel(&self, cancel: Arc<AtomicBool>) {
        self.bash.set_cancel(cancel);
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let base = std::env::current_dir().unwrap_or_default();
        let value = serde_json::to_value(&input.args).unwrap_or_default();
        let plan = match command_for(&value, &base) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        let timeout = input
            .args
            .get("timeout")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1_000, MAX_TIMEOUT_MS);
        let started = Instant::now();
        let run = self
            .bash
            .run_captured(&plan.command, &plan.workdir.to_string_lossy(), timeout)
            .await;
        let shown = plan
            .workdir
            .strip_prefix(&base)
            .ok()
            .map(|p| {
                if p.as_os_str().is_empty() {
                    ".".to_string()
                } else {
                    p.display().to_string()
                }
            })
            .unwrap_or_else(|| plan.workdir.display().to_string());
        let (text, ok) = render(&plan, &run, started.elapsed().as_secs_f64(), &shown);
        if ok {
            ToolOutput::ok(text)
        } else {
            ToolOutput::err(text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("io_tests_{}", uuid::Uuid::new_v4()));
        for (f, text) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn runners_are_detected_from_project_files() {
        assert_eq!(
            detect(&dir_with(&[("Cargo.toml", "")])),
            Some(Runner::Cargo)
        );
        assert_eq!(detect(&dir_with(&[("go.mod", "")])), Some(Runner::Go));
        let pkg = r#"{"scripts": {"test": "vitest run"}}"#;
        assert_eq!(
            detect(&dir_with(&[("package.json", pkg)])),
            Some(Runner::Npm)
        );
        assert_eq!(
            detect(&dir_with(&[("package.json", pkg), ("pnpm-lock.yaml", "")])),
            Some(Runner::Pnpm)
        );
        let none = r#"{"scripts": {"test": "echo \"Error: no test specified\" && exit 1"}}"#;
        assert_eq!(detect(&dir_with(&[("package.json", none)])), None);
        assert_eq!(
            detect(&dir_with(&[("conftest.py", "")])),
            Some(Runner::Pytest)
        );
        assert_eq!(detect(&dir_with(&[("README.md", "")])), None);
    }

    #[test]
    fn filters_are_quoted_into_the_command() {
        let dir = dir_with(&[("Cargo.toml", "")]);
        let plan = command_for(&serde_json::json!({"filter": "it's; rm -rf /"}), &dir).unwrap();
        assert_eq!(
            plan.command,
            r"cargo test -q --color never 'it'\''s; rm -rf /'"
        );
        let go = dir_with(&[("go.mod", "")]);
        let plan = command_for(&serde_json::json!({"filter": "TestX"}), &go).unwrap();
        assert_eq!(plan.command, "go test ./... -run 'TestX'");
        assert!(command_for(&serde_json::json!({"filter": "a\nb"}), &dir).is_err());
        assert!(command_for(&serde_json::json!({"runner": "make"}), &dir).is_err());
        assert!(command_for(&serde_json::json!({}), &dir_with(&[])).is_err());
    }

    const CARGO: &str = "
running 3 tests
.F.
failures:

---- tests::adds stdout ----

thread 'tests::adds' panicked at src/lib.rs:9:9:
assertion `left == right` failed
  left: 3
 right: 4


failures:
    tests::adds
    tests::silent

test result: FAILED. 2 passed; 2 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s

running 2 tests
..
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

    #[test]
    fn cargo_output_is_summarised() {
        let r = parse_cargo(CARGO);
        assert_eq!((r.passed, r.failed, r.skipped), (Some(4), 2, Some(1)));
        assert_eq!(r.failures[0].0, "tests::adds");
        assert!(r.failures[0].1.starts_with("thread 'tests::adds' panicked"));
        assert!(r.failures[0].1.ends_with("right: 4"));
        assert_eq!(r.failures[1], ("tests::silent".to_string(), String::new()));
    }

    #[test]
    fn go_output_is_summarised() {
        let out = "    math_test.go:12: got 3, want 4\n--- FAIL: TestAdd (0.00s)\nFAIL\nFAIL\texample.com/m\t0.01s\nok  \texample.com/other\t0.02s\nFAIL\texample.com/broken [build failed]\n";
        let r = parse_go(out);
        assert!(r.parsed);
        assert_eq!(r.failed, 2);
        assert_eq!(
            r.failures[0],
            (
                "TestAdd".into(),
                "    math_test.go:12: got 3, want 4".into()
            )
        );
        assert_eq!(r.failures[1].0, "example.com/broken");
    }

    #[test]
    fn pytest_output_is_summarised() {
        let out = "F..s\n=================================== FAILURES ===================================\n___________________________________ test_add ___________________________________\ntests/test_m.py:4: in test_add\n    assert add(1, 2) == 4\nE   assert 3 == 4\n=========================== short test summary info ============================\nFAILED tests/test_m.py::test_add - assert 3 == 4\n1 failed, 2 passed, 1 skipped in 0.03s\n";
        let r = parse_pytest(out);
        assert_eq!((r.passed, r.failed, r.skipped), (Some(2), 1, Some(1)));
        assert_eq!(r.failures[0].0, "tests/test_m.py::test_add");
        assert!(r.failures[0].1.contains("E   assert 3 == 4"));
    }

    #[test]
    fn jest_and_vitest_output_is_summarised() {
        let jest = "  ● math › adds\n\n    expect(received).toBe(expected)\n\n    Expected: 4\n    Received: 3\n\nTest Suites: 1 failed, 1 total\nTests:       1 failed, 3 passed, 4 total\n";
        let r = parse_node(jest);
        assert_eq!((r.passed, r.failed), (Some(3), 1));
        assert_eq!(r.failures[0].0, "math › adds");
        assert!(r.failures[0].1.contains("Received: 3"));
        let vitest = " FAIL  src/m.test.ts > math > adds\nAssertionError: expected 3 to be 4\n⎯⎯⎯⎯⎯\n Test Files  1 failed (1)\n      Tests  1 failed | 5 passed (6)\n";
        let r = parse_node(vitest);
        assert_eq!((r.passed, r.failed), (Some(5), 1));
        assert_eq!(r.failures[0].0, "src/m.test.ts > math > adds");
    }

    #[test]
    fn unparsed_failures_show_the_end_of_the_output() {
        let plan = TestPlan {
            runner: Runner::Cargo,
            command: "cargo test".into(),
            workdir: PathBuf::from("."),
        };
        let run = CapturedRun {
            stderr: "error[E0425]: cannot find value `x`\n --> src/lib.rs:1:1".into(),
            exit_code: 101,
            ..Default::default()
        };
        let (text, ok) = render(&plan, &run, 1.0, ".");
        assert!(!ok);
        assert!(text.contains("FAILED (no test results"), "{text}");
        assert!(text.contains("error[E0425]"));
        let passing = CapturedRun {
            stdout: "test result: ok. 3 passed; 0 failed; 0 ignored;".into(),
            success: true,
            ..Default::default()
        };
        let (text, ok) = render(&plan, &passing, 2.0, ".");
        assert!(ok);
        assert!(
            text.starts_with("cargo test (in .): PASSED — 3 passed, 0 failed · 2.0s"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn runs_a_real_cargo_project() {
        if !on_path("cargo") {
            return;
        }
        let dir = dir_with(&[
            (
                "Cargo.toml",
                "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
            ),
            (
                "src/lib.rs",
                "#[test] fn ok() {}\n#[test] fn bad() { assert_eq!(1, 2); }\n",
            ),
        ]);
        let tool = TestRunnerTool::new();
        let out = tool
            .execute(ToolInput {
                name: "test_runner".into(),
                args: [("path".to_string(), serde_json::json!(dir.to_str().unwrap()))].into(),
            })
            .await;
        assert!(!out.success);
        assert!(out.data.contains("1 passed, 1 failed"), "{}", out.data);
        assert!(
            out.data.contains("- tests::bad") || out.data.contains("- bad"),
            "{}",
            out.data
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
