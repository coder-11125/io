//! Repo map: a compact list of the symbols each source file defines, given
//! to the model as context so it can find code without a round of `grep`.
//!
//! Symbols come from line-based patterns per language (Rust, Python,
//! JavaScript/TypeScript, Go, Java/Kotlin, Ruby) — approximate, but cheap and
//! without a parser per language. Files are found with the same `.gitignore`
//! rules as `glob`/`grep`. The map is cut to a character budget: files with
//! more definitions come first, tests/examples/vendored code last.
//!
//! Turned on with `session.repo_map = true` in `~/.io/config.toml`; `/repomap`
//! shows it either way. It is rebuilt only when a source file changes
//! (path, size or modification time), so agent rebuilds reuse it.

use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// About 2K tokens.
pub const DEFAULT_BUDGET_CHARS: usize = 8_000;
const MAX_FILES: usize = 5_000;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_SYMBOLS_PER_FILE: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSymbols {
    /// Relative to the project root, `/`-separated.
    pub path: String,
    pub symbols: Vec<String>,
}

/// `(pattern, kind-group, name-group)`; a kind group of 0 means the kind is
/// given by the pattern's label instead.
struct Pattern {
    re: Regex,
    /// Fixed kind to print, when the pattern has no kind group.
    label: Option<&'static str>,
}

fn pattern(re: &str, label: Option<&'static str>) -> Pattern {
    Pattern {
        re: Regex::new(re).expect("repo map pattern compiles"),
        label,
    }
}

fn patterns_for(ext: &str) -> Option<&'static [Pattern]> {
    static RUST: OnceLock<Vec<Pattern>> = OnceLock::new();
    static PYTHON: OnceLock<Vec<Pattern>> = OnceLock::new();
    static JS: OnceLock<Vec<Pattern>> = OnceLock::new();
    static GO: OnceLock<Vec<Pattern>> = OnceLock::new();
    static JVM: OnceLock<Vec<Pattern>> = OnceLock::new();
    static RUBY: OnceLock<Vec<Pattern>> = OnceLock::new();
    let list = match ext {
        "rs" => RUST.get_or_init(|| {
            vec![pattern(
                r"^(?: {0,4})(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|const|unsafe)\s+)*(?P<kind>fn|struct|enum|trait|type|mod)\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)",
                None,
            )]
        }),
        "py" => PYTHON.get_or_init(|| {
            vec![pattern(
                r"^(?: {0,4})(?:async\s+)?(?P<kind>def|class)\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)",
                None,
            )]
        }),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => JS.get_or_init(|| {
            vec![
                pattern(
                    r"^\s{0,2}(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?P<kind>function|class|interface|type|enum)\*?\s+(?P<name>[A-Za-z_$][A-Za-z0-9_$]*)",
                    None,
                ),
                pattern(
                    r"^(?:export\s+)?const\s+(?P<name>[A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=]+)?=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][A-Za-z0-9_$]*)\s*=>",
                    Some("const"),
                ),
            ]
        }),
        "go" => GO.get_or_init(|| {
            vec![
                pattern(
                    r"^func\s+(?:\([^)]*\)\s*)?(?P<name>[A-Za-z_][A-Za-z0-9_]*)",
                    Some("func"),
                ),
                pattern(
                    r"^type\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s+(?P<kind>struct|interface)",
                    None,
                ),
            ]
        }),
        "java" | "kt" | "kts" | "scala" => JVM.get_or_init(|| {
            vec![pattern(
                r"^\s{0,4}(?:(?:public|private|protected|internal|abstract|final|sealed|open|data|static)\s+)*(?P<kind>class|interface|enum|record|object)\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)",
                None,
            )]
        }),
        "rb" => RUBY.get_or_init(|| {
            vec![pattern(
                r"^\s{0,4}(?P<kind>class|module|def)\s+(?P<name>[A-Za-z_][A-Za-z0-9_:.?!]*)",
                None,
            )]
        }),
        _ => return None,
    };
    Some(list.as_slice())
}

/// The symbols `text` (a file with extension `ext`) defines, in file order,
/// as `kind name`. Empty for languages without patterns.
pub fn extract(ext: &str, text: &str) -> Vec<String> {
    let Some(patterns) = patterns_for(ext) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        for p in patterns {
            if let Some(c) = p.re.captures(line) {
                let kind = c.name("kind").map(|m| m.as_str()).or(p.label).unwrap_or("");
                if let Some(name) = c.name("name") {
                    let entry = format!("{kind} {}", name.as_str());
                    if !out.contains(&entry) {
                        out.push(entry);
                    }
                }
                break;
            }
        }
    }
    out
}

/// Source files under `root` that have patterns, honouring `.gitignore`.
fn source_files(root: &Path) -> Vec<(PathBuf, std::fs::Metadata)> {
    let mut files = Vec::new();
    for entry in ignore::WalkBuilder::new(root).build().flatten() {
        if files.len() >= MAX_FILES {
            break;
        }
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if patterns_for(ext).is_none() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() && meta.len() <= MAX_FILE_BYTES {
            files.push((path.to_path_buf(), meta));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

/// Every source file under `root` with the symbols it defines.
pub fn scan(root: &Path) -> Vec<FileSymbols> {
    scan_files(root, &source_files(root))
}

fn scan_files(root: &Path, files: &[(PathBuf, std::fs::Metadata)]) -> Vec<FileSymbols> {
    files
        .iter()
        .filter_map(|(path, _)| {
            let text = std::fs::read_to_string(path).ok()?;
            let ext = path.extension()?.to_str()?;
            let symbols = extract(ext, &text);
            if symbols.is_empty() {
                return None;
            }
            let rel = path.strip_prefix(root).unwrap_or(path);
            Some(FileSymbols {
                path: rel.display().to_string().replace('\\', "/"),
                symbols,
            })
        })
        .collect()
}

/// Code that matters less for finding your way around.
fn is_secondary(path: &str) -> bool {
    path.split('/').any(|part| {
        matches!(
            part,
            "test" | "tests" | "spec" | "examples" | "example" | "fixtures" | "vendor" | "benches"
        )
    }) || path.contains("_test.")
        || path.contains(".test.")
        || path.contains(".spec.")
}

/// The map text for `files`, within `budget` characters.
pub fn render(files: &[FileSymbols], budget: usize) -> String {
    let mut ranked: Vec<&FileSymbols> = files.iter().collect();
    ranked.sort_by(|a, b| {
        is_secondary(&a.path)
            .cmp(&is_secondary(&b.path))
            .then(b.symbols.len().cmp(&a.symbols.len()))
            .then(a.path.cmp(&b.path))
    });
    let header = "<repo-map>\nWhat each source file defines (a map to find code — read the file \
                  for the details):\n";
    let mut out = String::from(header);
    let mut shown = 0;
    for f in &ranked {
        let mut symbols: Vec<&str> = f
            .symbols
            .iter()
            .take(MAX_SYMBOLS_PER_FILE)
            .map(String::as_str)
            .collect();
        if f.symbols.len() > MAX_SYMBOLS_PER_FILE {
            symbols.push("…");
        }
        let line = format!("{}: {}\n", f.path, symbols.join(", "));
        if out.len() + line.len() > budget {
            break;
        }
        out.push_str(&line);
        shown += 1;
    }
    if shown < ranked.len() {
        out.push_str(&format!(
            "… {} more file(s) not shown\n",
            ranked.len() - shown
        ));
    }
    out.push_str("</repo-map>");
    out
}

/// The last map built: root, file fingerprint, budget, rendered map.
type CachedMap = (PathBuf, u64, usize, String);

/// The repo map of `root`, or `None` if it has no recognised source files.
/// Cached until a source file is added, removed or changed.
pub fn build(root: &Path, budget: usize) -> Option<String> {
    static CACHE: OnceLock<Mutex<Option<CachedMap>>> = OnceLock::new();
    let files = source_files(root);
    let fingerprint = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for (path, meta) in &files {
            path.hash(&mut h);
            meta.len().hash(&mut h);
            meta.modified().ok().hash(&mut h);
        }
        h.finish()
    };
    let cache = CACHE.get_or_init(Default::default);
    if let Some((r, f, b, map)) = cache.lock().unwrap().as_ref() {
        if r == root && *f == fingerprint && *b == budget {
            return (!map.is_empty()).then(|| map.clone());
        }
    }
    let scanned = scan_files(root, &files);
    let map = if scanned.is_empty() {
        String::new()
    } else {
        render(&scanned, budget)
    };
    *cache.lock().unwrap() = Some((root.to_path_buf(), fingerprint, budget, map.clone()));
    (!map.is_empty()).then_some(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_items_and_methods_are_found() {
        let src = "pub struct Agent {\n}\nimpl Agent {\n    pub async fn run_turn(&self) {}\n        fn too_deep() {}\n}\npub(crate) enum Mode {}\nconst fn helper() {}\nmod tests;\n// fn in_a_comment\n";
        assert_eq!(
            extract("rs", src),
            [
                "struct Agent",
                "fn run_turn",
                "enum Mode",
                "fn helper",
                "mod tests"
            ]
        );
    }

    #[test]
    fn python_js_go_and_ruby_symbols() {
        assert_eq!(
            extract(
                "py",
                "class Store:\n    def save(self):\n        def inner(): pass\nasync def main():\n"
            ),
            ["class Store", "def save", "def main"]
        );
        assert_eq!(
            extract(
                "ts",
                "export default class App {}\nexport interface Props {}\nexport const useThing = async (x) => x\nconst plain = 3\nfunction* gen() {}\n"
            ),
            ["class App", "interface Props", "const useThing", "function gen"]
        );
        assert_eq!(
            extract(
                "go",
                "func (s *Server) Serve() {}\nfunc main() {}\ntype Config struct {\n"
            ),
            ["func Serve", "func main", "struct Config"]
        );
        assert_eq!(
            extract("rb", "module Api\n  class User\n    def save!\n"),
            ["module Api", "class User", "def save!"]
        );
        assert!(extract("txt", "fn nope()").is_empty());
    }

    #[test]
    fn the_map_ranks_files_and_respects_the_budget() {
        let files = vec![
            FileSymbols {
                path: "tests/big.rs".into(),
                symbols: (0..10).map(|i| format!("fn t{i}")).collect(),
            },
            FileSymbols {
                path: "src/small.rs".into(),
                symbols: vec!["fn a".into()],
            },
            FileSymbols {
                path: "src/main.rs".into(),
                symbols: vec!["fn main".into(), "struct Cli".into()],
            },
        ];
        let map = render(&files, 10_000);
        let main = map.find("src/main.rs").unwrap();
        let small = map.find("src/small.rs").unwrap();
        let tests = map.find("tests/big.rs").unwrap();
        assert!(main < small && small < tests, "{map}");
        assert!(map.starts_with("<repo-map>") && map.ends_with("</repo-map>"));

        let tight = render(&files, 150);
        assert!(tight.contains("src/main.rs"), "{tight}");
        assert!(tight.contains("more file(s) not shown"), "{tight}");
    }

    #[test]
    fn long_symbol_lists_are_cut() {
        let files = vec![FileSymbols {
            path: "a.rs".into(),
            symbols: (0..40).map(|i| format!("fn f{i}")).collect(),
        }];
        let map = render(&files, 10_000);
        assert!(map.contains("fn f29, …"), "{map}");
        assert!(!map.contains("fn f30"));
    }

    #[test]
    fn build_scans_the_tree_honours_gitignore_and_caches() {
        let dir = std::env::temp_dir().join(format!("io_repomap_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        // `ignore` only applies .gitignore inside a git repository.
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn visible() {}\n").unwrap();
        std::fs::write(dir.join("target/gen.rs"), "pub fn hidden() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "# fn not_code\n").unwrap();

        let map = build(&dir, DEFAULT_BUDGET_CHARS).unwrap();
        assert!(map.contains("src/lib.rs: fn visible"), "{map}");
        assert!(
            !map.contains("hidden") && !map.contains("not_code"),
            "{map}"
        );
        assert_eq!(build(&dir, DEFAULT_BUDGET_CHARS).unwrap(), map, "cached");

        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn visible() {}\npub fn added() {}\n",
        )
        .unwrap();
        assert!(build(&dir, DEFAULT_BUDGET_CHARS)
            .unwrap()
            .contains("fn added"));

        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(build(&empty, DEFAULT_BUDGET_CHARS).is_none());
        std::fs::remove_dir_all(dir).ok();
    }
}
