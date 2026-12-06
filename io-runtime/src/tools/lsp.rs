//! `lsp` — ask a language server about the code: diagnostics, definitions,
//! references, hover, symbols.
//!
//! A small Language Server Protocol client: the server is started on first
//! use (`rust-analyzer`, `pyright-langserver`, `typescript-language-server`,
//! `gopls`, `clangd`, … — whichever is installed; `IO_LSP_<LANGUAGE>`
//! overrides the command, e.g. `IO_LSP_PYTHON="pylsp"`), spoken to over stdio
//! with `Content-Length` framing, and kept in a process-wide pool keyed by
//! project root and command, so agent rebuilds and sub-agents reuse one
//! indexed server. Files are sent to the server as they are on disk before
//! each call (`didOpen`, then `didChange` when they changed).
//!
//! Servers index in the background; a query that comes back empty while the
//! server reports work in progress (`$/progress`) or "content modified" is
//! retried until the timeout (`IO_LSP_TIMEOUT_MS`, default 30 s).
//! Diagnostics are pushed by the server: a call waits until they have
//! settled (no new ones for a moment and no work in progress).
//!
//! Language servers may run project code while analysing (build scripts,
//! proc macros, plugins), like `cargo check` does; the permission checker
//! treats `lsp` like such a read-only build command.

use super::{Tool, ToolInput, ToolOutput};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{oneshot, Mutex};

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const INIT_TIMEOUT: Duration = Duration::from_secs(60);
const SETTLE: Duration = Duration::from_millis(1500);
const MAX_LOCATIONS: usize = 200;
const MAX_SYMBOL_LINES: usize = 400;
const MAX_HOVER_CHARS: usize = 6000;

/// A language and the servers that can serve it, first installed wins.
pub struct ServerSpec {
    pub language: &'static str,
    pub extensions: &'static [&'static str],
    pub candidates: &'static [&'static [&'static str]],
}

pub const SERVERS: &[ServerSpec] = &[
    ServerSpec {
        language: "rust",
        extensions: &["rs"],
        candidates: &[&["rust-analyzer"]],
    },
    ServerSpec {
        language: "python",
        extensions: &["py", "pyi"],
        candidates: &[
            &["pyright-langserver", "--stdio"],
            &["basedpyright-langserver", "--stdio"],
            &["pylsp"],
            &["jedi-language-server"],
        ],
    },
    ServerSpec {
        language: "typescript",
        extensions: &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"],
        candidates: &[&["typescript-language-server", "--stdio"]],
    },
    ServerSpec {
        language: "go",
        extensions: &["go"],
        candidates: &[&["gopls"]],
    },
    ServerSpec {
        language: "c",
        extensions: &["c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx"],
        candidates: &[&["clangd"]],
    },
    ServerSpec {
        language: "ruby",
        extensions: &["rb"],
        candidates: &[&["ruby-lsp"], &["solargraph", "stdio"]],
    },
];

/// The LSP `languageId` of a file.
pub(crate) fn language_id(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "rs" => "rust",
        "py" | "pyi" => "python",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "rb" => "ruby",
        _ => "plaintext",
    }
}

fn spec_for_path(path: &Path) -> Option<&'static ServerSpec> {
    let ext = path.extension()?.to_str()?;
    SERVERS.iter().find(|s| s.extensions.contains(&ext))
}

fn spec_for_language(lang: &str) -> Option<&'static ServerSpec> {
    let lang = match lang {
        "javascript" | "js" | "ts" | "tsx" => "typescript",
        "py" => "python",
        "rs" => "rust",
        "cpp" | "c++" => "c",
        other => other,
    };
    SERVERS.iter().find(|s| s.language == lang)
}

/// The project's main language, from its marker files.
fn spec_for_root(root: &Path) -> Option<&'static ServerSpec> {
    let lang = if root.join("Cargo.toml").exists() {
        "rust"
    } else if root.join("go.mod").exists() {
        "go"
    } else if root.join("tsconfig.json").exists() || root.join("package.json").exists() {
        "typescript"
    } else if root.join("pyproject.toml").exists() || root.join("setup.py").exists() {
        "python"
    } else {
        return None;
    };
    spec_for_language(lang)
}

fn on_path(bin: &str) -> bool {
    if bin.contains('/') {
        return Path::new(bin).is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

// ── Protocol ────────────────────────────────────────────────────────────

pub(crate) fn encode(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend(body);
    out
}

/// One framed message; `None` at end of stream. A body that isn't JSON is
/// `Value::Null` (skipped by the caller).
pub(crate) async fn read_message<R: AsyncBufRead + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<Value>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let t = line.trim_end();
        if t.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok();
            }
        }
    }
    let mut body = vec![0u8; len.unwrap_or(0)];
    r.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

const PATH_SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(crate) fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = if s.starts_with('/') {
        s
    } else {
        format!("/{s}")
    };
    format!(
        "file://{}",
        percent_encoding::utf8_percent_encode(&s, PATH_SET)
    )
}

pub(crate) fn uri_to_path(uri: &str) -> PathBuf {
    let raw = uri.strip_prefix("file://").unwrap_or(uri);
    PathBuf::from(
        percent_encoding::percent_decode_str(raw)
            .decode_utf8_lossy()
            .into_owned(),
    )
}

/// UTF-16 offset of character `col` (0-based) in `line`.
pub(crate) fn utf16_col(line: &str, col: usize) -> usize {
    line.chars().take(col).map(char::len_utf16).sum()
}

/// Character index of UTF-16 offset `units` in `line`.
pub(crate) fn char_col(line: &str, units: usize) -> usize {
    let mut seen = 0;
    for (i, c) in line.chars().enumerate() {
        if seen >= units {
            return i;
        }
        seen += c.len_utf16();
    }
    line.chars().count()
}

#[derive(Debug)]
enum LspError {
    Rpc { code: i64, message: String },
    Other(String),
}

impl std::fmt::Display for LspError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LspError::Rpc { code, message } => write!(f, "{message} (code {code})"),
            LspError::Other(m) => f.write_str(m),
        }
    }
}

/// Diagnostics by document uri: (generation they arrived in, items).
type DiagMap = Arc<StdMutex<HashMap<String, (u64, Vec<Value>)>>>;

type Pending = Arc<StdMutex<HashMap<i64, oneshot::Sender<Result<Value, LspError>>>>>;

/// Marks the client dead when the reader task ends — or is dropped with its
/// runtime.
struct AliveGuard(Arc<AtomicBool>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct Client {
    name: String,
    root: PathBuf,
    writer: Arc<Mutex<tokio::process::ChildStdin>>,
    pending: Pending,
    next_id: AtomicI64,
    /// uri → (generation it arrived in, diagnostics)
    diags: DiagMap,
    diag_gen: Arc<AtomicU64>,
    /// Work-done progress tokens currently running.
    progress: Arc<StdMutex<HashSet<String>>>,
    /// uri → (version, text) of the documents sent.
    docs: Mutex<HashMap<String, (i64, String)>>,
    alive: Arc<AtomicBool>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    capabilities: StdMutex<Value>,
    _child: StdMutex<tokio::process::Child>,
}

async fn write_frame(
    writer: &Mutex<tokio::process::ChildStdin>,
    msg: &Value,
) -> Result<(), LspError> {
    let mut w = writer.lock().await;
    w.write_all(&encode(msg))
        .await
        .map_err(|e| LspError::Other(format!("language server closed its input: {e}")))?;
    w.flush().await.map_err(|e| LspError::Other(e.to_string()))
}

impl Client {
    async fn start(command: &[String], root: &Path) -> Result<Arc<Self>, String> {
        let mut cmd = tokio::process::Command::new(&command[0]);
        cmd.args(&command[1..])
            .current_dir(root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", command.join(" ")))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stderr = child.stderr.take().ok_or("no stderr")?;

        let writer = Arc::new(Mutex::new(stdin));
        let pending: Pending = Arc::default();
        let diags: DiagMap = Arc::default();
        let diag_gen = Arc::new(AtomicU64::new(0));
        let progress: Arc<StdMutex<HashSet<String>>> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let stderr_tail: Arc<StdMutex<VecDeque<String>>> = Arc::default();

        {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let mut t = tail.lock().unwrap();
                    if t.len() == 20 {
                        t.pop_front();
                    }
                    t.push_back(l);
                }
            });
        }
        {
            let (writer, pending, diags, diag_gen, progress) = (
                writer.clone(),
                pending.clone(),
                diags.clone(),
                diag_gen.clone(),
                progress.clone(),
            );
            let guard = AliveGuard(alive.clone());
            tokio::spawn(async move {
                let _guard = guard;
                let mut reader = BufReader::new(stdout);
                while let Ok(Some(msg)) = read_message(&mut reader).await {
                    let method = msg.get("method").and_then(|m| m.as_str());
                    let id = msg.get("id").cloned();
                    match (method, id) {
                        // A response to one of our requests.
                        (None, Some(id)) => {
                            let Some(id) = id.as_i64() else { continue };
                            let tx = pending.lock().unwrap().remove(&id);
                            if let Some(tx) = tx {
                                let res = match msg.get("error") {
                                    Some(e) => Err(LspError::Rpc {
                                        code: e.get("code").and_then(|c| c.as_i64()).unwrap_or(0),
                                        message: e
                                            .get("message")
                                            .and_then(|m| m.as_str())
                                            .unwrap_or("error")
                                            .to_string(),
                                    }),
                                    None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                                };
                                let _ = tx.send(res);
                            }
                        }
                        // A request from the server: answer so it doesn't wait.
                        (Some(m), Some(id)) => {
                            let result = match m {
                                "workspace/configuration" => {
                                    let n = msg["params"]["items"].as_array().map_or(0, Vec::len);
                                    Value::Array(vec![Value::Null; n])
                                }
                                _ => Value::Null,
                            };
                            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                            let _ = write_frame(&writer, &reply).await;
                        }
                        (Some("textDocument/publishDiagnostics"), None) => {
                            let uri = msg["params"]["uri"].as_str().unwrap_or("").to_string();
                            let items = msg["params"]["diagnostics"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default();
                            let g = diag_gen.fetch_add(1, Ordering::SeqCst) + 1;
                            diags.lock().unwrap().insert(uri, (g, items));
                        }
                        (Some("$/progress"), None) => {
                            let token = msg["params"]["token"].to_string();
                            match msg["params"]["value"]["kind"].as_str() {
                                Some("begin") => {
                                    progress.lock().unwrap().insert(token);
                                }
                                Some("end") => {
                                    progress.lock().unwrap().remove(&token);
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
                // The server is gone: fail whatever still waits.
                for (_, tx) in pending.lock().unwrap().drain() {
                    let _ = tx.send(Err(LspError::Other("the language server exited".into())));
                }
            });
        }

        let client = Arc::new(Client {
            name: command.join(" "),
            root: root.to_path_buf(),
            writer,
            pending,
            next_id: AtomicI64::new(1),
            diags,
            diag_gen,
            progress,
            docs: Mutex::new(HashMap::new()),
            alive,
            stderr_tail,
            capabilities: StdMutex::new(Value::Null),
            _child: StdMutex::new(child),
        });

        let root_uri = path_to_uri(root);
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": {"name": "io"},
            "rootUri": root_uri,
            "rootPath": root.to_string_lossy(),
            "workspaceFolders": [{
                "uri": root_uri,
                "name": root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            }],
            "capabilities": {
                "general": {"positionEncodings": ["utf-16"]},
                "window": {"workDoneProgress": true},
                "workspace": {"configuration": true, "workspaceFolders": true, "symbol": {}},
                "textDocument": {
                    "synchronization": {"dynamicRegistration": false, "didSave": false},
                    "definition": {"linkSupport": true},
                    "typeDefinition": {"linkSupport": true},
                    "implementation": {"linkSupport": true},
                    "references": {},
                    "hover": {"contentFormat": ["markdown", "plaintext"]},
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                    "publishDiagnostics": {"relatedInformation": false, "versionSupport": true}
                }
            }
        });
        let init = client
            .request("initialize", params, INIT_TIMEOUT)
            .await
            .map_err(|e| {
                format!(
                    "{} failed to initialize: {e}{}",
                    client.name,
                    client.stderr_note()
                )
            })?;
        *client.capabilities.lock().unwrap() =
            init.get("capabilities").cloned().unwrap_or(Value::Null);
        client
            .notify("initialized", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        Ok(client)
    }

    fn stderr_note(&self) -> String {
        let t = self.stderr_tail.lock().unwrap();
        if t.is_empty() {
            String::new()
        } else {
            format!(
                "\nserver stderr:\n{}",
                t.iter().cloned().collect::<Vec<_>>().join("\n")
            )
        }
    }

    fn busy(&self) -> bool {
        !self.progress.lock().unwrap().is_empty()
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), LspError> {
        write_frame(
            &self.writer,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
        .await
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, LspError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(LspError::Other("the language server exited".into()));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let sent = write_frame(
            &self.writer,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .await;
        if let Err(e) = sent {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(LspError::Other("the language server exited".into())),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                let _ = self.notify("$/cancelRequest", json!({"id": id})).await;
                Err(LspError::Other(format!(
                    "{method} timed out after {}s",
                    timeout.as_secs()
                )))
            }
        }
    }

    /// A request retried while the server is still busy (indexing) and has
    /// nothing yet, or reports that the content was modified underneath it.
    async fn query(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let res = self
                .request(method, params.clone(), left.max(Duration::from_millis(100)))
                .await;
            let retry = match &res {
                Ok(v) => is_empty_result(v) && self.busy(),
                Err(LspError::Rpc { code, .. }) => matches!(code, -32802..=-32800),
                Err(_) => false,
            };
            if !retry || Instant::now() + Duration::from_millis(500) >= deadline {
                return res.map_err(|e| e.to_string());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Send `path` as it is on disk. Returns its uri, its text, and whether
    /// the server got new content (so fresh diagnostics are due).
    async fn sync(&self, path: &Path) -> Result<(String, String, bool), String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let uri = path_to_uri(path);
        let mut docs = self.docs.lock().await;
        let changed = match docs.get_mut(&uri) {
            None => {
                self.notify(
                    "textDocument/didOpen",
                    json!({"textDocument": {
                        "uri": uri, "languageId": language_id(path), "version": 1, "text": text
                    }}),
                )
                .await
                .map_err(|e| e.to_string())?;
                docs.insert(uri.clone(), (1, text.clone()));
                true
            }
            Some((version, old)) if *old != text => {
                *version += 1;
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {"uri": uri, "version": *version},
                        "contentChanges": [{"text": text}]
                    }),
                )
                .await
                .map_err(|e| e.to_string())?;
                *old = text.clone();
                true
            }
            Some(_) => false,
        };
        Ok((uri, text, changed))
    }

    /// Diagnostics for `uri`: newer than `since` when the file was just
    /// sent, once they stop changing and the server is idle.
    async fn diagnostics(
        &self,
        uri: &str,
        since: Option<u64>,
        wait: Duration,
    ) -> Option<Vec<Value>> {
        let deadline = Instant::now() + wait;
        let mut last: Option<(u64, Instant)> = None;
        loop {
            let current = self.diags.lock().unwrap().get(uri).cloned();
            if let Some((g, items)) = current {
                let fresh = since.is_none_or(|s| g > s);
                if fresh {
                    let changed_at = match last {
                        Some((lg, at)) if lg == g => at,
                        _ => Instant::now(),
                    };
                    last = Some((g, changed_at));
                    if changed_at.elapsed() >= SETTLE && !self.busy() {
                        return Some(items);
                    }
                }
            }
            if Instant::now() >= deadline {
                return self.diags.lock().unwrap().get(uri).map(|(_, d)| d.clone());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn is_empty_result(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

type PoolKey = (PathBuf, Vec<String>);

fn pool() -> &'static Mutex<HashMap<PoolKey, Arc<Client>>> {
    static POOL: OnceLock<Mutex<HashMap<PoolKey, Arc<Client>>>> = OnceLock::new();
    POOL.get_or_init(Default::default)
}

async fn client_for(root: &Path, command: Vec<String>) -> Result<Arc<Client>, String> {
    let mut pool = pool().lock().await;
    let key = (root.to_path_buf(), command.clone());
    if let Some(c) = pool.get(&key) {
        if c.alive.load(Ordering::SeqCst) {
            return Ok(c.clone());
        }
    }
    let client = Client::start(&command, root).await?;
    pool.insert(key, client.clone());
    Ok(client)
}

// ── Output ──────────────────────────────────────────────────────────────

const SYMBOL_KINDS: &[&str] = &[
    "",
    "file",
    "module",
    "namespace",
    "package",
    "class",
    "method",
    "property",
    "field",
    "constructor",
    "enum",
    "interface",
    "function",
    "variable",
    "constant",
    "string",
    "number",
    "boolean",
    "array",
    "object",
    "key",
    "null",
    "enum member",
    "struct",
    "event",
    "operator",
    "type parameter",
];

fn kind_name(v: &Value) -> &'static str {
    v.as_u64()
        .and_then(|k| SYMBOL_KINDS.get(k as usize))
        .copied()
        .unwrap_or("symbol")
}

/// Reads files once per call to show the source line of each location.
struct Lines {
    root: PathBuf,
    cache: HashMap<PathBuf, Vec<String>>,
}

impl Lines {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            cache: HashMap::new(),
        }
    }

    fn line(&mut self, path: &Path, n: usize) -> Option<String> {
        let lines = self.cache.entry(path.to_path_buf()).or_insert_with(|| {
            std::fs::read_to_string(path)
                .map(|t| t.lines().map(str::to_string).collect())
                .unwrap_or_default()
        });
        lines.get(n).cloned()
    }

    fn shown(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .display()
            .to_string()
    }

    /// `path:line:col: source line` for an LSP position (0-based, UTF-16).
    fn at(&mut self, uri: &str, pos: &Value) -> String {
        let path = uri_to_path(uri);
        let line = pos["line"].as_u64().unwrap_or(0) as usize;
        let units = pos["character"].as_u64().unwrap_or(0) as usize;
        let text = self.line(&path, line);
        let col = text.as_deref().map_or(units, |t| char_col(t, units));
        let src = text.map(|t| format!(": {}", t.trim())).unwrap_or_default();
        format!("{}:{}:{}{src}", self.shown(&path), line + 1, col + 1)
    }
}

/// Location | Location[] | LocationLink[] → lines.
pub(crate) fn format_locations(result: &Value, root: &Path) -> Vec<String> {
    let items: Vec<&Value> = match result {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        v => vec![v],
    };
    let mut lines = Lines::new(root);
    let mut out: Vec<String> = items
        .iter()
        .filter_map(|l| {
            let uri = l.get("uri").or_else(|| l.get("targetUri"))?.as_str()?;
            let range = l
                .get("range")
                .or_else(|| l.get("targetSelectionRange"))
                .or_else(|| l.get("targetRange"))?;
            Some(lines.at(uri, &range["start"]))
        })
        .collect();
    out.dedup();
    out
}

pub(crate) fn format_hover(result: &Value) -> String {
    fn text(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Array(a) => a
                .iter()
                .map(text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n"),
            Value::Object(o) => match (o.get("language"), o.get("value")) {
                (Some(lang), Some(val)) => format!(
                    "```{}\n{}\n```",
                    lang.as_str().unwrap_or(""),
                    val.as_str().unwrap_or("")
                ),
                (_, Some(val)) => val.as_str().unwrap_or("").to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        }
    }
    let mut s = text(&result["contents"]).trim().to_string();
    if let Some((at, _)) = s.char_indices().nth(MAX_HOVER_CHARS) {
        s.truncate(at);
        s.push('…');
    }
    s
}

/// DocumentSymbol[] (a tree) or SymbolInformation[] → indented lines.
pub(crate) fn format_symbols(result: &Value, root: &Path) -> Vec<String> {
    fn walk(items: &[Value], depth: usize, out: &mut Vec<String>) {
        for s in items {
            let line = s["selectionRange"]["start"]["line"]
                .as_u64()
                .or_else(|| s["range"]["start"]["line"].as_u64())
                .unwrap_or(0);
            let detail = s["detail"]
                .as_str()
                .filter(|d| !d.is_empty())
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            out.push(format!(
                "{}{} {}{detail} (line {})",
                "  ".repeat(depth),
                kind_name(&s["kind"]),
                s["name"].as_str().unwrap_or("?"),
                line + 1
            ));
            if let Some(children) = s["children"].as_array() {
                walk(children, depth + 1, out);
            }
        }
    }
    let Some(items) = result.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if items.first().is_some_and(|s| s.get("location").is_some()) {
        let mut lines = Lines::new(root);
        for s in items {
            let container = s["containerName"]
                .as_str()
                .filter(|c| !c.is_empty())
                .map(|c| format!(" (in {c})"))
                .unwrap_or_default();
            let loc = s["location"]["uri"]
                .as_str()
                .map(|uri| match s["location"].get("range") {
                    Some(r) => lines.at(uri, &r["start"]),
                    None => lines.shown(&uri_to_path(uri)),
                })
                .unwrap_or_default();
            let loc = loc.split(": ").next().unwrap_or("").to_string();
            out.push(format!(
                "{} {}{container} — {loc}",
                kind_name(&s["kind"]),
                s["name"].as_str().unwrap_or("?")
            ));
        }
    } else {
        walk(items, 0, &mut out);
    }
    out
}

pub(crate) fn format_diagnostics(items: &[Value]) -> Vec<String> {
    let mut sorted: Vec<&Value> = items.iter().collect();
    sorted.sort_by_key(|d| {
        (
            d["severity"].as_u64().unwrap_or(1),
            d["range"]["start"]["line"].as_u64().unwrap_or(0),
        )
    });
    sorted
        .iter()
        .map(|d| {
            let sev = match d["severity"].as_u64() {
                Some(2) => "warning",
                Some(3) => "info",
                Some(4) => "hint",
                _ => "error",
            };
            let code = match &d["code"] {
                Value::String(s) => format!(" [{s}]"),
                Value::Number(n) => format!(" [{n}]"),
                _ => String::new(),
            };
            let source = d["source"]
                .as_str()
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            format!(
                "{}:{} {sev}{code}: {}{source}",
                d["range"]["start"]["line"].as_u64().unwrap_or(0) + 1,
                d["range"]["start"]["character"].as_u64().unwrap_or(0) + 1,
                d["message"].as_str().unwrap_or("").replace('\n', " · ")
            )
        })
        .collect()
}

fn cap(mut lines: Vec<String>, max: usize, what: &str) -> String {
    let n = lines.len();
    if n > max {
        lines.truncate(max);
        lines.push(format!("… {} more {what}", n - max));
    }
    lines.join("\n")
}

// ── The tool ────────────────────────────────────────────────────────────

pub struct LspTool {
    root: Option<PathBuf>,
    /// Commands by language, ahead of `SERVERS` and `IO_LSP_*` (tests).
    overrides: HashMap<String, Vec<String>>,
}

impl LspTool {
    /// Serve the project at `root` (default: the current directory).
    pub fn new(root: Option<PathBuf>) -> Self {
        Self {
            root,
            overrides: HashMap::new(),
        }
    }

    /// Use `command` as the server for `language` (as in [`SERVERS`]).
    pub fn with_server(mut self, language: &str, command: Vec<String>) -> Self {
        self.overrides.insert(language.to_string(), command);
        self
    }

    fn root(&self) -> PathBuf {
        let root = self
            .root
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        std::fs::canonicalize(&root).unwrap_or(root)
    }

    fn command(&self, spec: &ServerSpec) -> Result<Vec<String>, String> {
        if let Some(c) = self.overrides.get(spec.language) {
            return Ok(c.clone());
        }
        let var = format!("IO_LSP_{}", spec.language.to_ascii_uppercase());
        if let Some(cmd) = std::env::var(&var).ok().filter(|c| !c.trim().is_empty()) {
            return Ok(cmd.split_whitespace().map(str::to_string).collect());
        }
        spec.candidates
            .iter()
            .find(|c| on_path(c[0]))
            .map(|c| c.iter().map(|s| s.to_string()).collect())
            .ok_or_else(|| {
                format!(
                    "no {} language server found — install one of: {} (or set {var})",
                    spec.language,
                    spec.candidates
                        .iter()
                        .map(|c| c[0])
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
    }
}

impl Default for LspTool {
    fn default() -> Self {
        Self::new(None)
    }
}

fn timeout() -> Duration {
    Duration::from_millis(
        std::env::var("IO_LSP_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_TIMEOUT_MS),
    )
}

/// The 0-based LSP position for a 1-based `line` and either a 1-based
/// `column` or the first occurrence of `symbol` on that line.
pub(crate) fn position(
    text: &str,
    line: usize,
    column: Option<usize>,
    symbol: Option<&str>,
) -> Result<(usize, usize), String> {
    let lines: Vec<&str> = text.lines().collect();
    if line == 0 || line > lines.len().max(1) {
        return Err(format!(
            "line {line} is out of range (the file has {} lines)",
            lines.len()
        ));
    }
    let l = lines.get(line - 1).copied().unwrap_or("");
    let col = match (symbol, column) {
        (Some(sym), _) => {
            let byte = l
                .find(sym)
                .ok_or_else(|| format!("`{sym}` is not on line {line}: {}", l.trim()))?;
            l[..byte].chars().count()
        }
        (None, Some(c)) if c >= 1 => c - 1,
        _ => l.chars().take_while(|c| c.is_whitespace()).count(),
    };
    Ok((line - 1, utf16_col(l, col)))
}

#[async_trait::async_trait]
impl Tool for LspTool {
    fn name(&self) -> &str {
        "lsp"
    }

    fn description(&self) -> &str {
        "Ask the project's language server (rust-analyzer, pyright, typescript-language-server, \
         gopls, clangd, …). Operations: `diagnostics` (compiler errors and warnings for `path`), \
         `definition`, `type_definition`, `implementation`, `references`, `hover` (type and docs) \
         — these take `path`, a 1-based `line`, and the `symbol` text on that line (or a \
         1-based `column`) — `symbols` (outline of `path`) and `workspace_symbols` (search the \
         project by `query`). More precise than grep for code navigation; the first call may \
         wait while the server indexes."
    }

    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "operation": {
                    "type": "string",
                    "enum": ["diagnostics", "definition", "type_definition", "implementation", "references", "hover", "symbols", "workspace_symbols"]
                },
                "path": { "type": "string", "description": "The file" },
                "line": { "type": "integer", "description": "1-based line" },
                "symbol": { "type": "string", "description": "The identifier on that line to ask about" },
                "column": { "type": "integer", "description": "1-based column, instead of symbol" },
                "query": { "type": "string", "description": "workspace_symbols: name to search for" },
                "language": { "type": "string", "description": "workspace_symbols without path: rust, python, typescript, go, c, ruby" },
                "wait_ms": { "type": "integer", "description": "diagnostics: how long to wait for them (default 30000)" }
            },
            "required": ["operation"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        match self.run(&input).await {
            Ok(text) => ToolOutput::ok(text),
            Err(e) => ToolOutput::err(e),
        }
    }
}

impl LspTool {
    async fn run(&self, input: &ToolInput) -> Result<String, String> {
        let arg = |k: &str| {
            input
                .args
                .get(k)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let op = arg("operation").ok_or("missing required argument: operation")?;
        let root = self.root();
        let timeout = timeout();

        let path = match arg("path") {
            Some(p) => {
                let p = super::resolve_safe_path(p)?;
                let p = std::fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                if !p.is_file() {
                    return Err(format!("not a file: {}", p.display()));
                }
                Some(p)
            }
            None => None,
        };
        let spec = match (&path, arg("language")) {
            (Some(p), _) => spec_for_path(p)
                .ok_or_else(|| format!("no language server is known for {}", p.display()))?,
            (None, Some(l)) => {
                spec_for_language(l).ok_or_else(|| format!("unknown language: {l}"))?
            }
            (None, None) => {
                spec_for_root(&root).ok_or("pass `path` (or `language` for workspace_symbols)")?
            }
        };
        let client = client_for(&root, self.command(spec)?).await?;

        if op == "workspace_symbols" {
            let query = arg("query").ok_or("workspace_symbols needs a `query`")?;
            let res = client
                .query("workspace/symbol", json!({"query": query}), timeout)
                .await?;
            let lines = format_symbols(&res, &root);
            return Ok(if lines.is_empty() {
                format!("no symbols matching `{query}`{}", busy_note(&client))
            } else {
                cap(lines, MAX_LOCATIONS, "symbols")
            });
        }

        let path = path.ok_or_else(|| format!("{op} needs a `path`"))?;
        let since = client.diag_gen.load(Ordering::SeqCst);
        let (uri, text, changed) = client.sync(&path).await?;
        let shown = path
            .strip_prefix(&client.root)
            .unwrap_or(&path)
            .display()
            .to_string();

        match op {
            "diagnostics" => {
                let wait = input
                    .args
                    .get("wait_ms")
                    .and_then(|v| v.as_u64())
                    .map_or(timeout, Duration::from_millis)
                    .min(Duration::from_secs(300));
                let items = client.diagnostics(&uri, changed.then_some(since), wait).await;
                Ok(match items {
                    None => format!("{shown}: the server reported no diagnostics within {}s{}", wait.as_secs(), busy_note(&client)),
                    Some(d) if d.is_empty() => format!("{shown}: no problems"),
                    Some(d) => format!("{shown}: {} problem(s)\n{}", d.len(), cap(format_diagnostics(&d), MAX_LOCATIONS, "diagnostics")),
                })
            }
            "symbols" => {
                let res = client
                    .query("textDocument/documentSymbol", json!({"textDocument": {"uri": uri}}), timeout)
                    .await?;
                let lines = format_symbols(&res, &root);
                Ok(if lines.is_empty() {
                    format!("{shown}: no symbols{}", busy_note(&client))
                } else {
                    format!("{shown}:\n{}", cap(lines, MAX_SYMBOL_LINES, "symbols"))
                })
            }
            "definition" | "type_definition" | "implementation" | "references" | "hover" => {
                let line = input.args.get("line").and_then(|v| v.as_u64()).ok_or(format!("{op} needs a 1-based `line`"))? as usize;
                let column = input.args.get("column").and_then(|v| v.as_u64()).map(|c| c as usize);
                let (l, c) = position(&text, line, column, arg("symbol"))?;
                let mut params = json!({"textDocument": {"uri": uri}, "position": {"line": l, "character": c}});
                let method = match op {
                    "definition" => "textDocument/definition",
                    "type_definition" => "textDocument/typeDefinition",
                    "implementation" => "textDocument/implementation",
                    "references" => {
                        params["context"] = json!({"includeDeclaration": true});
                        "textDocument/references"
                    }
                    _ => "textDocument/hover",
                };
                let res = client.query(method, params, timeout).await?;
                let what = arg("symbol").map(|s| format!("`{s}`")).unwrap_or_else(|| format!("{shown}:{line}"));
                if op == "hover" {
                    let h = format_hover(&res);
                    return Ok(if h.is_empty() { format!("no hover information for {what}{}", busy_note(&client)) } else { h });
                }
                let locs = format_locations(&res, &root);
                Ok(if locs.is_empty() {
                    format!("no {} found for {what}{}", op.replace('_', " "), busy_note(&client))
                } else {
                    format!("{} for {what} ({}):\n{}", op.replace('_', " "), locs.len(), cap(locs, MAX_LOCATIONS, "locations"))
                })
            }
            other => Err(format!(
                "unknown operation: {other} (diagnostics, definition, type_definition, implementation, references, hover, symbols, workspace_symbols)"
            )),
        }
    }
}

fn busy_note(client: &Client) -> &'static str {
    if client.busy() {
        " (the server is still indexing — try again shortly)"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip() {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "result": {"ü": "é"}});
        let mut bytes = encode(&msg);
        bytes.extend(b"Content-Length: 2\r\nContent-Type: x\r\n\r\n{}");
        let mut r = BufReader::new(&bytes[..]);
        assert_eq!(read_message(&mut r).await.unwrap(), Some(msg));
        assert_eq!(read_message(&mut r).await.unwrap(), Some(json!({})));
        assert_eq!(read_message(&mut r).await.unwrap(), None);
    }

    #[test]
    fn uris_and_utf16_columns() {
        let p = Path::new("/tmp/a b/ü.rs");
        let uri = path_to_uri(p);
        assert_eq!(uri, "file:///tmp/a%20b/%C3%BC.rs");
        assert_eq!(uri_to_path(&uri), p);
        let line = "let 😀 = x;";
        assert_eq!(utf16_col(line, 6), 7); // the emoji is two UTF-16 units
        assert_eq!(char_col(line, 7), 6);
        assert_eq!(char_col("ab", 10), 2);
    }

    #[test]
    fn positions_from_a_symbol_or_column() {
        let text = "fn main() {\n    let total = add(1, 2);\n}\n";
        assert_eq!(position(text, 2, None, Some("add")).unwrap(), (1, 16));
        assert_eq!(position(text, 2, Some(9), None).unwrap(), (1, 8));
        assert_eq!(position(text, 2, None, None).unwrap(), (1, 4));
        assert!(position(text, 2, None, Some("nope")).is_err());
        assert!(position(text, 9, None, None).is_err());
    }

    #[test]
    fn results_are_formatted() {
        let dir = std::env::temp_dir().join(format!("io_lsp_fmt_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.rs");
        std::fs::write(&file, "fn one() {}\nfn two() { one() }\n").unwrap();
        let uri = path_to_uri(&file);
        let loc = json!([{"uri": uri, "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}},
                         {"targetUri": uri, "targetSelectionRange": {"start": {"line": 1, "character": 11}}}]);
        assert_eq!(
            format_locations(&loc, &dir),
            ["a.rs:1:4: fn one() {}", "a.rs:2:12: fn two() { one() }"]
        );

        let tree = json!([{"name": "S", "kind": 23, "selectionRange": {"start": {"line": 4}},
                           "children": [{"name": "f", "kind": 6, "detail": "fn(&self)", "selectionRange": {"start": {"line": 5}}}]}]);
        assert_eq!(
            format_symbols(&tree, &dir),
            ["struct S (line 5)", "  method f — fn(&self) (line 6)"]
        );
        let flat = json!([{"name": "one", "kind": 12, "containerName": "m", "location": {"uri": uri, "range": {"start": {"line": 0, "character": 3}}}}]);
        assert_eq!(
            format_symbols(&flat, &dir),
            ["function one (in m) — a.rs:1:4"]
        );

        assert_eq!(
            format_hover(
                &json!({"contents": {"kind": "markdown", "value": "```rust\nfn one()\n```"}})
            ),
            "```rust\nfn one()\n```"
        );
        assert_eq!(
            format_hover(&json!({"contents": [{"language": "py", "value": "x: int"}, "doc"]})),
            "```py\nx: int\n```\n\ndoc"
        );

        let diags = vec![
            json!({"range": {"start": {"line": 3, "character": 0}}, "severity": 2, "message": "unused", "source": "rustc"}),
            json!({"range": {"start": {"line": 1, "character": 4}}, "severity": 1, "code": "E0425", "message": "cannot find\nvalue"}),
        ];
        assert_eq!(
            format_diagnostics(&diags),
            [
                "2:5 error [E0425]: cannot find · value",
                "4:1 warning: unused (rustc)"
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn servers_are_chosen_by_extension_and_override() {
        assert_eq!(
            spec_for_path(Path::new("a.tsx")).unwrap().language,
            "typescript"
        );
        assert_eq!(spec_for_path(Path::new("a.py")).unwrap().language, "python");
        assert!(spec_for_path(Path::new("a.txt")).is_none());
        assert_eq!(language_id(Path::new("x.jsx")), "javascriptreact");
        let tool = LspTool::new(None).with_server("rust", vec!["my-ra".into()]);
        assert_eq!(
            tool.command(spec_for_language("rs").unwrap()).unwrap(),
            ["my-ra"]
        );
    }
}
