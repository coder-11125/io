//! End-to-end tests for the `lsp` tool against a mock language server
//! (`tests/fixtures/mock_lsp_server.py`, needs `python3`).

use io_runtime::tools::lsp::LspTool;
use io_runtime::tools::{Tool, ToolInput};
use std::path::PathBuf;

const SOURCE: &str = "def total(xs):\n    return add(xs)\n\ndef add(xs):\n    # TODO: overflow\n    return sum(xs)\n";

fn server(slow: bool) -> Vec<String> {
    let script = format!(
        "{}/tests/fixtures/mock_lsp_server.py",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut cmd = vec!["env".to_string()];
    if slow {
        cmd.push("MOCK_LSP_SLOW_INDEX=1".into());
    }
    cmd.extend(["python3".to_string(), script]);
    cmd
}

/// A project directory with one Python file; removed when dropped.
struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("io_lsp_it_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.py"), SOURCE).unwrap();
        Project(std::fs::canonicalize(&dir).unwrap())
    }

    fn file(&self) -> String {
        self.0.join("m.py").to_string_lossy().into_owned()
    }

    fn tool(&self, slow: bool) -> LspTool {
        LspTool::new(Some(self.0.clone())).with_server("python", server(slow))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn call(args: serde_json::Value) -> ToolInput {
    ToolInput {
        name: "lsp".into(),
        args: args
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}

fn have_python() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok()
}

#[tokio::test]
async fn navigation_requests_name_the_file_line_and_source() {
    if !have_python() {
        return;
    }
    let p = Project::new();
    let tool = p.tool(false);
    let def = tool
        .execute(call(serde_json::json!({
            "operation": "definition", "path": p.file(), "line": 2, "symbol": "add"
        })))
        .await;
    assert!(def.success, "{}", def.data);
    assert_eq!(
        def.data,
        "definition for `add` (1):\nm.py:2:12: return add(xs)"
    );

    let refs = tool
        .execute(call(serde_json::json!({
            "operation": "references", "path": p.file(), "line": 4, "symbol": "add"
        })))
        .await;
    assert!(
        refs.data.starts_with("references for `add` (2):"),
        "{}",
        refs.data
    );
    assert!(refs.data.contains("m.py:4:5: def add(xs):"));

    let hover = tool
        .execute(call(serde_json::json!({
            "operation": "hover", "path": p.file(), "line": 1, "column": 6
        })))
        .await;
    assert_eq!(hover.data, "symbol `total`");

    let symbols = tool
        .execute(call(
            serde_json::json!({"operation": "symbols", "path": p.file()}),
        ))
        .await;
    assert_eq!(
        symbols.data,
        "m.py:\nfunction total (line 1)\nfunction add (line 4)"
    );

    let ws = tool
        .execute(call(serde_json::json!({
            "operation": "workspace_symbols", "query": "tot", "language": "python"
        })))
        .await;
    assert_eq!(ws.data, "function total — m.py:1:5");

    let missing = tool
        .execute(call(serde_json::json!({
            "operation": "definition", "path": p.file(), "line": 2, "symbol": "nothere"
        })))
        .await;
    assert!(!missing.success);
}

#[tokio::test]
async fn diagnostics_follow_the_file_on_disk() {
    if !have_python() {
        return;
    }
    let p = Project::new();
    let tool = p.tool(false);
    let first = tool
        .execute(call(
            serde_json::json!({"operation": "diagnostics", "path": p.file()}),
        ))
        .await;
    assert_eq!(
        first.data,
        "m.py: 1 problem(s)\n5:7 warning: unfinished work (mock)"
    );

    // The file changes on disk: the server gets the new text and the
    // diagnostics are the new ones, not the cached ones.
    std::fs::write(p.file(), SOURCE.replace("TODO", "NOTE")).unwrap();
    let second = tool
        .execute(call(
            serde_json::json!({"operation": "diagnostics", "path": p.file()}),
        ))
        .await;
    assert_eq!(second.data, "m.py: no problems");
}

#[tokio::test]
async fn queries_wait_while_the_server_indexes() {
    if !have_python() {
        return;
    }
    let p = Project::new();
    let started = std::time::Instant::now();
    let def = p
        .tool(true)
        .execute(call(serde_json::json!({
            "operation": "definition", "path": p.file(), "line": 2, "symbol": "add"
        })))
        .await;
    assert!(def.success, "{}", def.data);
    assert!(def.data.contains("m.py:2:12"), "{}", def.data);
    assert!(started.elapsed() >= std::time::Duration::from_millis(1000));
}

#[tokio::test]
async fn a_missing_server_is_explained() {
    let p = Project::new();
    let tool =
        LspTool::new(Some(p.0.clone())).with_server("python", vec!["/nonexistent/server".into()]);
    let out = tool
        .execute(call(
            serde_json::json!({"operation": "symbols", "path": p.file()}),
        ))
        .await;
    assert!(!out.success);
    assert!(
        out.data.contains("cannot start /nonexistent/server"),
        "{}",
        out.data
    );
}

/// Against the real rust-analyzer on this repository (slow: it indexes the
/// workspace). Run with `cargo test -p io-runtime --test lsp -- --ignored`.
#[tokio::test]
#[ignore]
async fn real_rust_analyzer_on_this_repository() {
    std::env::set_var("IO_LSP_TIMEOUT_MS", "180000");
    let root = std::fs::canonicalize(format!("{}/..", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let file = root
        .join("io-runtime/src/tools/lsp.rs")
        .to_string_lossy()
        .into_owned();
    let tool = LspTool::new(Some(root));
    let line = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .position(|l| l.contains("let mut bytes = encode(&msg);"))
        .unwrap()
        + 1;
    let def = tool
        .execute(call(serde_json::json!({
            "operation": "definition", "path": file, "line": line, "symbol": "encode"
        })))
        .await;
    println!("{}", def.data);
    assert!(def.data.contains("pub(crate) fn encode"), "{}", def.data);
    let diags = tool
        .execute(call(
            serde_json::json!({"operation": "diagnostics", "path": file, "wait_ms": 120000}),
        ))
        .await;
    println!("{}", diags.data);
    assert!(diags.success);
}

/// Against the real pyright-langserver, when installed.
#[tokio::test]
#[ignore]
async fn real_pyright() {
    let p = Project::new();
    std::fs::write(
        p.file(),
        "def add(a: int) -> int:\n    return a\n\nx: str = add(1)\n",
    )
    .unwrap();
    let tool = LspTool::new(Some(p.0.clone()));
    let diags = tool
        .execute(call(
            serde_json::json!({"operation": "diagnostics", "path": p.file()}),
        ))
        .await;
    println!("{}", diags.data);
    assert!(diags.data.contains("4:"), "{}", diags.data);
    let hover = tool
        .execute(call(
            serde_json::json!({"operation": "hover", "path": p.file(), "line": 4, "symbol": "add"}),
        ))
        .await;
    println!("{}", hover.data);
    assert!(hover.data.contains("int"), "{}", hover.data);
}
