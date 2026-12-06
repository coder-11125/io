//! `ast_search` / `ast_replace` — structural code search and rewrite.
//!
//! Patterns are code with metavariables, matched against the syntax tree
//! (ast-grep): `$X` matches one node, `$$$ARGS` any number of them, so
//! `foo($A, $$$REST)` finds every call to `foo` however it is formatted, and
//! a rewrite such as `bar($A, $$$REST)` reuses what the metavariables caught.
//! Comments and strings never match code patterns, unlike grep.
//!
//! `ast_search` walks a file or directory (honouring `.gitignore`);
//! `ast_replace` rewrites one file, under the same read-before-edit,
//! snapshot and per-path permission rules as `edit`.

use super::file_state::FileTracker;
use super::write::make_diff;
use super::{Tool, ToolInput, ToolOutput};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_core::{Language, Pattern};
use ast_grep_language::SupportLang;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const DEFAULT_MAX_RESULTS: usize = 100;
const MAX_FILES: usize = 20_000;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const SNIPPET_LINES: usize = 3;

/// The languages compiled in, by the names the tool accepts.
pub const LANGUAGES: &str =
    "bash, c, cpp, css, go, html, java, javascript, json, kotlin, python, ruby, rust, tsx, typescript, yaml";

/// `lang` by name or alias (`rs`, `py`, `ts`, …), or from `path`'s extension.
pub(crate) fn language(lang: Option<&str>, path: &Path) -> Result<SupportLang, String> {
    match lang {
        Some(l) => l
            .parse::<SupportLang>()
            .map_err(|_| format!("unsupported language: {l} (supported: {LANGUAGES})")),
        None => SupportLang::from_path(path).ok_or_else(|| {
            format!(
                "can't tell the language of {} — pass `lang` (one of: {LANGUAGES})",
                path.display()
            )
        }),
    }
}

fn pattern(src: &str, lang: SupportLang) -> Result<Pattern, String> {
    Pattern::try_new(src, lang).map_err(|e| format!("invalid pattern for {lang}: {e}"))
}

/// One match: 1-based line and the first lines of the matched code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hit {
    pub line: usize,
    pub snippet: String,
}

/// Every match of `pat` in `source`.
pub(crate) fn search_source(source: &str, lang: SupportLang, pat: &Pattern) -> Vec<Hit> {
    let root = lang.ast_grep(source);
    root.root()
        .find_all(pat)
        .map(|m| {
            let text = m.text();
            let mut lines: Vec<&str> = text.lines().take(SNIPPET_LINES + 1).collect();
            let more = lines.len() > SNIPPET_LINES;
            lines.truncate(SNIPPET_LINES);
            let mut snippet = lines.join("\n");
            if more {
                snippet.push_str(" …");
            }
            Hit {
                line: m.start_pos().line() + 1,
                snippet,
            }
        })
        .collect()
}

/// `source` with every match of `pat` rewritten to `rewrite`, and how many.
pub(crate) fn replace_source(
    source: &str,
    lang: SupportLang,
    pat: &Pattern,
    rewrite: &str,
) -> (String, usize) {
    let root = lang.ast_grep(source);
    let mut edits = root.root().replace_all(pat, rewrite);
    let n = edits.len();
    // Apply back to front so earlier offsets stay valid.
    edits.sort_by_key(|e| std::cmp::Reverse(e.position));
    let mut bytes = source.as_bytes().to_vec();
    for e in edits {
        bytes.splice(e.position..e.position + e.deleted_length, e.inserted_text);
    }
    (String::from_utf8_lossy(&bytes).into_owned(), n)
}

fn files_under(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_path_buf()];
    }
    ignore::WalkBuilder::new(path)
        .hidden(true)
        .build()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter(|e| e.metadata().is_ok_and(|m| m.len() <= MAX_FILE_BYTES))
        .map(|e| e.into_path())
        .take(MAX_FILES)
        .collect()
}

fn str_arg<'a>(input: &'a ToolInput, key: &str) -> Option<&'a str> {
    input
        .args
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
}

pub struct AstSearchTool;

#[async_trait::async_trait]
impl Tool for AstSearchTool {
    fn name(&self) -> &str {
        "ast_search"
    }

    fn description(&self) -> &str {
        "Structural code search: find code by its syntax tree rather than its text. The pattern \
         is code with metavariables — `$X` matches one expression/identifier/node, `$$$ARGS` any \
         number — e.g. `unwrap($E)`, `$OBJ.unwrap()`, `fn $NAME($$$P) -> Result<$T>`, \
         `console.log($$$)`. Formatting, comments and strings don't get in the way. Searches a \
         file or a directory (gitignore honoured); `lang` picks the language (default: by file \
         extension; required for a directory with mixed languages)."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Code pattern with $METAVARS" },
                "path": { "type": "string", "description": "File or directory to search (default: .)" },
                "lang": { "type": "string", "description": format!("Language: {LANGUAGES}") },
                "max_results": { "type": "integer", "description": "Most matches to return (default 100)" }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let Some(pat_src) = str_arg(&input, "pattern").map(str::to_string) else {
            return ToolOutput::err("missing required argument: pattern");
        };
        let path = match super::resolve_safe_path(str_arg(&input, "path").unwrap_or(".")) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        if !path.exists() {
            return ToolOutput::err(format!("no such file or directory: {}", path.display()));
        }
        let lang_arg = str_arg(&input, "lang").map(str::to_string);
        let max = input
            .args
            .get("max_results")
            .and_then(|v| v.as_u64())
            .map_or(DEFAULT_MAX_RESULTS, |n| (n as usize).clamp(1, 1000));
        let res =
            tokio::task::spawn_blocking(move || search(&path, lang_arg.as_deref(), &pat_src, max))
                .await;
        match res {
            Ok(Ok(text)) => ToolOutput::ok(text),
            Ok(Err(e)) => ToolOutput::err(e),
            Err(e) => ToolOutput::err(format!("search failed: {e}")),
        }
    }
}

fn search(
    path: &Path,
    lang_arg: Option<&str>,
    pat_src: &str,
    max: usize,
) -> Result<String, String> {
    let fixed = match lang_arg {
        Some(l) => Some(language(Some(l), path)?),
        None if path.is_file() => Some(language(None, path)?),
        None => None,
    };
    // Patterns are compiled per language, once.
    let mut compiled: Vec<(SupportLang, Result<Pattern, String>)> = Vec::new();
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut out = String::new();
    let (mut hits, mut files_hit, mut scanned) = (0usize, 0usize, 0usize);
    let mut first_error: Option<String> = None;
    for file in files_under(path) {
        let Some(file_lang) = SupportLang::from_path(&file) else {
            continue;
        };
        // With a fixed language only its files (tsx counts as typescript).
        if let Some(l) = fixed {
            let same = file_lang == l
                || matches!((l, file_lang), (SupportLang::TypeScript, SupportLang::Tsx));
            if !same {
                continue;
            }
        }
        let lang = file_lang;
        let pat = match compiled.iter().find(|(l, _)| *l == lang) {
            Some((_, p)) => p,
            None => {
                compiled.push((lang, pattern(pat_src, lang)));
                &compiled.last().unwrap().1
            }
        };
        let pat = match pat {
            Ok(p) => p,
            Err(e) => {
                first_error.get_or_insert_with(|| e.clone());
                continue;
            }
        };
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        scanned += 1;
        let found = search_source(&source, lang, pat);
        if found.is_empty() {
            continue;
        }
        files_hit += 1;
        let shown = file
            .strip_prefix(&cwd)
            .unwrap_or(&file)
            .display()
            .to_string();
        for h in found {
            if hits == max {
                out.push_str(&format!(
                    "… stopped at {max} matches — narrow the path or pattern\n"
                ));
                return Ok(out);
            }
            let mut lines = h.snippet.lines();
            out.push_str(&format!(
                "{shown}:{}: {}\n",
                h.line,
                lines.next().unwrap_or("")
            ));
            for l in lines {
                out.push_str(&format!("    {l}\n"));
            }
            hits += 1;
        }
    }
    if hits == 0 {
        if let (0, Some(e)) = (scanned, first_error) {
            return Err(e);
        }
        return Ok(format!("no matches ({scanned} file(s) searched)"));
    }
    out.push_str(&format!(
        "({hits} match{} in {files_hit} file(s))",
        if hits == 1 { "" } else { "es" }
    ));
    Ok(out)
}

pub struct AstReplaceTool {
    tracker: Arc<FileTracker>,
}

impl AstReplaceTool {
    pub fn new(tracker: Arc<FileTracker>) -> Self {
        Self { tracker }
    }
}

impl Default for AstReplaceTool {
    fn default() -> Self {
        Self::new(FileTracker::shared())
    }
}

#[async_trait::async_trait]
impl Tool for AstReplaceTool {
    fn name(&self) -> &str {
        "ast_replace"
    }

    fn description(&self) -> &str {
        "Structural rewrite of one file: every match of `pattern` (code with $METAVARS, as in \
         ast_search) becomes `rewrite`, where the same $METAVARS insert what they matched — \
         e.g. pattern `$X.unwrap()` with rewrite `$X.expect(\"TODO\")`. The file must have \
         been read first. Check the pattern with ast_search before rewriting. Returns a diff."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "The file to rewrite" },
                "pattern": { "type": "string", "description": "Code pattern with $METAVARS" },
                "rewrite": { "type": "string", "description": "Replacement, using the pattern's $METAVARS" },
                "lang": { "type": "string", "description": "Language (default: from the extension)" }
            },
            "required": ["path", "pattern", "rewrite"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let Some(path_str) = str_arg(&input, "path") else {
            return ToolOutput::err("missing required argument: path");
        };
        let Some(pat_src) = str_arg(&input, "pattern") else {
            return ToolOutput::err("missing required argument: pattern");
        };
        let Some(rewrite) = input.args.get("rewrite").and_then(|v| v.as_str()) else {
            return ToolOutput::err("missing required argument: rewrite");
        };
        let path = match super::resolve_safe_path(path_str) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        let lang = match language(str_arg(&input, "lang"), &path) {
            Ok(l) => l,
            Err(e) => return ToolOutput::err(e),
        };
        let pat = match pattern(pat_src, lang) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        let old = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => return ToolOutput::err(format!("failed to read {}: {e}", path.display())),
        };
        if let Err(e) = self.tracker.check(&path, &old) {
            return ToolOutput::err(e);
        }
        let (new, n) = replace_source(&old, lang, &pat, rewrite);
        if n == 0 {
            return ToolOutput::err(format!("the pattern matched nothing in {}", path.display()));
        }
        if new == old {
            return ToolOutput::err("the rewrite changes nothing");
        }
        if let Err(e) = std::fs::write(&path, &new) {
            return ToolOutput::err(format!("failed to write {}: {e}", path.display()));
        }
        self.tracker.record(&path, &new);
        let shown = path.to_string_lossy().into_owned();
        let diff = make_diff(&old, &new, &shown);
        ToolOutput::ok(format!(
            "{n} match{} rewritten\n{diff}",
            if n == 1 { "" } else { "es" }
        ))
        .with_snapshot(shown, Some(old))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUST: &str = "fn main() {\n    let a = foo(1, 2);\n    // foo(3)\n    let s = \"foo(4)\";\n    bar(foo(5));\n}\n";

    #[test]
    fn patterns_match_code_not_comments_or_strings() {
        let lang = SupportLang::Rust;
        let pat = pattern("foo($$$A)", lang).unwrap();
        let hits = search_source(RUST, lang, &pat);
        let lines: Vec<usize> = hits.iter().map(|h| h.line).collect();
        assert_eq!(lines, [2, 5]);
        assert_eq!(hits[0].snippet, "foo(1, 2)");
    }

    #[test]
    fn rewrites_reuse_metavariables() {
        let lang = SupportLang::Rust;
        let pat = pattern("foo($A, $B)", lang).unwrap();
        let (out, n) = replace_source(RUST, lang, &pat, "foo($B, $A)");
        assert_eq!(n, 1);
        assert!(out.contains("foo(2, 1)") && out.contains("foo(5)") && out.contains("// foo(3)"));
        let py = SupportLang::Python;
        let p = pattern("print($X)", py).unwrap();
        let (out, n) = replace_source("print(1)\nx = print('a')\n", py, &p, "log($X)");
        assert_eq!((out.as_str(), n), ("log(1)\nx = log('a')\n", 2));
    }

    #[test]
    fn languages_by_name_alias_or_extension() {
        assert_eq!(
            language(Some("rs"), Path::new("x")).unwrap(),
            SupportLang::Rust
        );
        assert_eq!(
            language(None, Path::new("a/b.py")).unwrap(),
            SupportLang::Python
        );
        assert_eq!(
            language(None, Path::new("c.tsx")).unwrap(),
            SupportLang::Tsx
        );
        assert!(language(Some("cobol"), Path::new("x")).is_err());
        assert!(language(None, Path::new("README")).is_err());
    }

    fn input(name: &str, args: serde_json::Value) -> ToolInput {
        ToolInput {
            name: name.into(),
            args: args
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    #[tokio::test]
    async fn search_a_directory_and_rewrite_a_file() {
        let dir = std::env::temp_dir().join(format!("io_ast_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.rs");
        std::fs::write(&file, RUST).unwrap();
        std::fs::write(dir.join("b.py"), "foo(9)\n").unwrap();

        let out = AstSearchTool
            .execute(input(
                "ast_search",
                serde_json::json!({
                    "pattern": "foo($$$A)", "path": dir.to_str().unwrap(), "lang": "rust"
                }),
            ))
            .await;
        assert!(out.success, "{}", out.data);
        assert!(out.data.contains("a.rs:2: foo(1, 2)"), "{}", out.data);
        assert!(!out.data.contains("b.py"));
        assert!(out.data.ends_with("(2 matches in 1 file(s))"));

        // Without a language each file uses its own.
        let all = AstSearchTool
            .execute(input(
                "ast_search",
                serde_json::json!({
                    "pattern": "foo($$$A)", "path": dir.to_str().unwrap()
                }),
            ))
            .await;
        assert!(all.data.contains("b.py:1: foo(9)"), "{}", all.data);

        let tracker = FileTracker::shared();
        let tool = AstReplaceTool::new(tracker.clone());
        let args = serde_json::json!({
            "path": file.to_str().unwrap(), "pattern": "foo($$$A)", "rewrite": "baz($$$A)"
        });
        assert!(
            !tool
                .execute(input("ast_replace", args.clone()))
                .await
                .success
        );
        tracker.record(&file, RUST);
        let done = tool.execute(input("ast_replace", args)).await;
        assert!(done.success, "{}", done.data);
        assert!(done.data.starts_with("2 matches rewritten"));
        let now = std::fs::read_to_string(&file).unwrap();
        assert!(
            now.contains("baz(1, 2)") && now.contains("bar(baz(5))") && now.contains("\"foo(4)\"")
        );
        assert!(done.pre_edit_snapshot.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
