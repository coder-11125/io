//! Dry run for `bash`: before asking about a command, say what it would
//! touch.
//!
//! [`preview`] reads the command without running it. It finds what each
//! deleting, moving, overwriting or permission-changing part targets, and
//! looks at those paths: what exists, directory sizes and file counts, and
//! files a redirection would overwrite. For git commands that throw work
//! away (`reset --hard`, `clean -f`, `checkout -- …`, `restore`,
//! `branch -D`, `stash drop/clear`, `push --force`) it asks git, read-only,
//! what would be lost. Globs in the last path component are expanded the
//! way the shell would. Anything that needs the shell to evaluate (`$X`,
//! `$(…)`, backticks) is reported as unknowable rather than guessed at.
//!
//! The TUI prints these lines above the permission dialog.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// At most this many lines; the rest are summarised.
const MAX_LINES: usize = 12;
/// Directory walks stop after this many entries or this long.
const WALK_LIMIT: usize = 200_000;
const WALK_TIME: Duration = Duration::from_millis(1500);

/// What `command`, run in `workdir`, would touch, one line per finding.
/// Empty when there is nothing worth saying (a read-only command).
pub fn preview(command: &str, workdir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for piece in crate::rules::bash_pieces(command, false) {
        preview_piece(&piece, workdir, &mut lines);
    }
    if lines.len() > MAX_LINES {
        let more = lines.len() - (MAX_LINES - 1);
        lines.truncate(MAX_LINES - 1);
        lines.push(format!("… and {more} more"));
    }
    lines
}

/// Shell words of one simple command, quotes removed. `None` when a word
/// needs the shell to evaluate it.
fn words(piece: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let (mut single, mut double) = (false, false);
    let mut chars = piece.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => {
                single = !single;
                started = true;
            }
            '"' if !single => {
                double = !double;
                started = true;
            }
            '$' | '`' if !single => return None,
            '\\' if !single => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    started = true;
                }
            }
            c if c.is_whitespace() && !single && !double => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    Some(out)
}

fn has_glob(word: &str) -> bool {
    word.contains(['*', '?', '['])
}

fn expand_home(word: &str) -> PathBuf {
    match word.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None if word == "~" => dirs::home_dir().unwrap_or_default(),
        None => PathBuf::from(word),
    }
}

/// The paths `word` names, globs in its last component expanded like the
/// shell (no dot files unless the pattern starts with a dot). `Err` with a
/// note when it can't be expanded here.
fn expand(word: &str, workdir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let path = expand_home(word);
    let full = if path.is_absolute() {
        path.clone()
    } else {
        workdir.join(&path)
    };
    if !has_glob(word) {
        return Ok(vec![(word.to_string(), full)]);
    }
    let (Some(parent), Some(pattern)) = (full.parent(), full.file_name().and_then(|n| n.to_str()))
    else {
        return Err(format!("{word}: can't expand"));
    };
    if has_glob(&parent.to_string_lossy()) {
        return Err(format!(
            "{word}: a glob in a directory name — can't preview"
        ));
    }
    let matcher = globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map_err(|e| format!("{word}: {e}"))?
        .compile_matcher();
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(parent)
        .map_err(|e| format!("{word}: {e}"))?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let hidden_ok = !name.starts_with('.') || pattern.starts_with('.');
            (hidden_ok && matcher.is_match(&name)).then(|| {
                let shown = match word.rfind('/') {
                    Some(i) => format!("{}{name}", &word[..=i]),
                    None => name.clone(),
                };
                (shown, e.path())
            })
        })
        .collect();
    found.sort();
    Ok(found)
}

pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Files and bytes under `dir` (not following links), and whether the
/// count stopped early.
fn dir_stats(dir: &Path) -> (usize, u64, bool) {
    let started = Instant::now();
    let (mut files, mut bytes, mut seen) = (0usize, 0u64, 0usize);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > WALK_LIMIT || started.elapsed() > WALK_TIME {
                return (files, bytes, true);
            }
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    (files, bytes, false)
}

/// What is at `path`: "a.txt (2.1 KB)", "build/ (directory · 1,204 files ·
/// 38.2 MB)", or `None` when nothing is there.
fn describe(shown: &str, path: &Path) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path)
            .map(|t| t.display().to_string())
            .unwrap_or_default();
        return Some(format!("{shown} (symlink → {target}; only the link)"));
    }
    if meta.is_dir() {
        let (files, bytes, partial) = dir_stats(path);
        let more = if partial { "+" } else { "" };
        return Some(format!(
            "{}/ (directory · {}{more} file{} · {}{more})",
            shown.trim_end_matches('/'),
            thousands(files),
            if files == 1 { "" } else { "s" },
            human_size(bytes)
        ));
    }
    Some(format!("{shown} ({})", human_size(meta.len())))
}

/// Short flags and long flags of `args`, and the rest (operands). `--`
/// ends the flags.
fn split_flags(args: &[String]) -> (String, Vec<String>, Vec<String>) {
    let mut short = String::new();
    let mut long = Vec::new();
    let mut operands = Vec::new();
    let mut flags_done = false;
    for a in args {
        if flags_done {
            operands.push(a.clone());
        } else if a == "--" {
            flags_done = true;
        } else if let Some(l) = a.strip_prefix("--") {
            long.push(l.to_string());
        } else if a.len() > 1 && a.starts_with('-') {
            short.push_str(&a[1..]);
        } else {
            operands.push(a.clone());
        }
    }
    (short, long, operands)
}

/// Strip redirections from `words`, reporting files they would overwrite
/// or append to.
fn take_redirections(words: Vec<String>, workdir: &Path, lines: &mut Vec<String>) -> Vec<String> {
    let mut rest = Vec::new();
    let mut it = words.into_iter().peekable();
    while let Some(w) = it.next() {
        let op_end = w
            .char_indices()
            .find(|(_, c)| !c.is_ascii_digit() && *c != '&')
            .map(|(i, _)| i)
            .unwrap_or(w.len());
        let after_fd = &w[op_end..];
        let (append, target) = if let Some(t) = after_fd.strip_prefix(">>") {
            (true, t.to_string())
        } else if let Some(t) = after_fd
            .strip_prefix(">|")
            .or_else(|| after_fd.strip_prefix('>'))
        {
            (false, t.to_string())
        } else {
            rest.push(w);
            continue;
        };
        let target = if target.is_empty() {
            match it.next() {
                Some(t) => t,
                None => continue,
            }
        } else {
            target
        };
        if target.starts_with('&') || target == "/dev/null" || target.starts_with("/dev/") {
            continue;
        }
        let path = if Path::new(&target).is_absolute() {
            PathBuf::from(&target)
        } else {
            workdir.join(&target)
        };
        match (append, describe(&target, &path)) {
            (true, Some(d)) => lines.push(format!("appends to {d}")),
            (true, None) | (false, None) => lines.push(format!("creates {target}")),
            (false, Some(d)) => lines.push(format!("overwrites {d}")),
        }
    }
    rest
}

fn preview_piece(piece: &str, workdir: &Path, lines: &mut Vec<String>) {
    let Some(words) = words(piece) else {
        if is_mutating(piece) {
            lines.push(format!(
                "{}: uses shell expansions, so what it touches can't be known in advance",
                first_word(piece)
            ));
        }
        return;
    };
    let words = take_redirections(words, workdir, lines);
    // Skip `VAR=x` prefixes and wrappers that just run the next command.
    let mut i = 0;
    while i < words.len()
        && (words[i].contains('=') && !words[i].starts_with('=')
            || matches!(
                words[i].as_str(),
                "sudo" | "command" | "nice" | "nohup" | "time" | "exec"
            ))
    {
        i += 1;
    }
    let Some(head) = words.get(i) else { return };
    let head = Path::new(head)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(head)
        .to_string();
    let args = &words[i + 1..];
    match head.as_str() {
        "rm" | "unlink" => rm(args, workdir, lines),
        "rmdir" => targets("removes", &split_flags(args).2, workdir, lines),
        "shred" => targets("shreds", &split_flags(args).2, workdir, lines),
        "truncate" => {
            let ops = operands_after_valued_flags(args, &["s", "r"], &["size", "reference"]);
            targets("truncates", &ops, workdir, lines);
        }
        "mv" | "cp" => copy_or_move(&head, args, workdir, lines),
        "chmod" | "chown" | "chgrp" => permissions(&head, args, workdir, lines),
        "sed" => sed(args, workdir, lines),
        "dd" => {
            if let Some(of) = args.iter().find_map(|a| a.strip_prefix("of=")) {
                let path = workdir.join(of);
                match describe(of, &path) {
                    Some(d) => lines.push(format!("dd: overwrites {d}")),
                    None => lines.push(format!("dd: writes {of}")),
                }
            }
        }
        "find"
            if args
                .iter()
                .any(|a| a == "-delete" || a == "-exec" || a == "-execdir") =>
        {
            lines.push(
                "find: deletes or runs a command on every match — run it without -delete/-exec \
                 first to see the list"
                    .to_string(),
            );
        }
        "git" => git(args, workdir, lines),
        _ => {}
    }
}

fn first_word(piece: &str) -> &str {
    piece.split_whitespace().next().unwrap_or(piece)
}

/// Whether a piece we can't tokenize is one that changes things (so the
/// "can't know" note is worth showing).
fn is_mutating(piece: &str) -> bool {
    let head = first_word(piece);
    let head = Path::new(head)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(head);
    matches!(
        head,
        "rm" | "mv" | "cp" | "chmod" | "chown" | "dd" | "truncate" | "shred" | "git" | "sed"
    ) || piece.contains('>')
}

fn operands_after_valued_flags(args: &[String], short: &[&str], long: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if let Some(l) = a.strip_prefix("--") {
            if !l.contains('=') && long.contains(&l) {
                skip = true;
            }
        } else if let Some(s) = a.strip_prefix('-') {
            if short.contains(&s) {
                skip = true;
            }
        } else {
            out.push(a.clone());
        }
    }
    out
}

fn expand_all(words: &[String], workdir: &Path, lines: &mut Vec<String>) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for w in words {
        match expand(w, workdir) {
            Ok(found) if found.is_empty() => lines.push(format!("{w}: matches nothing")),
            Ok(found) => out.extend(found),
            Err(note) => lines.push(note),
        }
    }
    out
}

fn targets(verb: &str, words: &[String], workdir: &Path, lines: &mut Vec<String>) {
    for (shown, path) in expand_all(words, workdir, lines) {
        match describe(&shown, &path) {
            Some(d) => lines.push(format!("{verb} {d}")),
            None => lines.push(format!("{shown}: not found")),
        }
    }
}

fn rm(args: &[String], workdir: &Path, lines: &mut Vec<String>) {
    let (short, long, operands) = split_flags(args);
    let recursive = short.contains(['r', 'R']) || long.iter().any(|l| l == "recursive");
    let dirs_ok = recursive || short.contains('d') || long.iter().any(|l| l == "dir");
    for (shown, path) in expand_all(&operands, workdir, lines) {
        let is_dir = path.symlink_metadata().map(|m| m.is_dir()).unwrap_or(false);
        match describe(&shown, &path) {
            None => lines.push(format!("{shown}: not found")),
            Some(d) if is_dir && !dirs_ok => {
                lines.push(format!("{d}: a directory — rm without -r will refuse it"))
            }
            Some(d) => lines.push(format!("deletes {d}")),
        }
    }
}

fn copy_or_move(head: &str, args: &[String], workdir: &Path, lines: &mut Vec<String>) {
    let (short, long, mut operands) = split_flags(args);
    // `-t DIR` puts the destination first.
    let target_dir = long
        .iter()
        .find_map(|l| l.strip_prefix("target-directory=").map(str::to_string));
    if operands.len() < 2 && target_dir.is_none() {
        return;
    }
    let dest = match target_dir {
        Some(d) => d,
        None => operands.pop().unwrap_or_default(),
    };
    let dest_path = workdir.join(expand_home(&dest));
    let dest_is_dir = dest_path.is_dir();
    let no_clobber = short.contains('n') || long.iter().any(|l| l == "no-clobber");
    let verb = if head == "mv" { "moves" } else { "copies" };
    for (shown, path) in expand_all(&operands, workdir, lines) {
        let Some(what) = describe(&shown, &path) else {
            lines.push(format!("{shown}: not found"));
            continue;
        };
        let landing = if dest_is_dir {
            dest_path.join(path.file_name().unwrap_or_default())
        } else {
            dest_path.clone()
        };
        let landing_shown = if dest_is_dir {
            format!(
                "{}/{}",
                dest.trim_end_matches('/'),
                path.file_name().unwrap_or_default().to_string_lossy()
            )
        } else {
            dest.clone()
        };
        match describe(&landing_shown, &landing) {
            Some(existing) if !no_clobber => {
                lines.push(format!("{verb} {what} → replaces {existing}"))
            }
            _ => lines.push(format!("{verb} {what} → {landing_shown}")),
        }
    }
}

fn permissions(head: &str, args: &[String], workdir: &Path, lines: &mut Vec<String>) {
    let (short, long, operands) = split_flags(args);
    let recursive = short.contains('R') || long.iter().any(|l| l == "recursive");
    let Some((spec, files)) = operands.split_first() else {
        return;
    };
    for (shown, path) in expand_all(files, workdir, lines) {
        match describe(&shown, &path) {
            None => lines.push(format!("{shown}: not found")),
            Some(d) if recursive && path.is_dir() => {
                lines.push(format!("{head} {spec} on everything in {d}"))
            }
            Some(d) => lines.push(format!("{head} {spec} on {d}")),
        }
    }
}

fn sed(args: &[String], workdir: &Path, lines: &mut Vec<String>) {
    let in_place = args
        .iter()
        .any(|a| a == "-i" || a.starts_with("-i") || a.starts_with("--in-place"));
    if !in_place {
        return;
    }
    // The script is the first operand unless given with -e / -f.
    let mut scripted = false;
    let mut files = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-e" || a == "-f" || a == "--expression" || a == "--file" {
            scripted = true;
            it.next();
        } else if a.starts_with('-') {
            // -i'' on macOS takes the suffix as the next word only when it
            // is empty, which words() already dropped.
        } else if !scripted {
            scripted = true;
        } else {
            files.push(a.clone());
        }
    }
    targets("edits in place", &files, workdir, lines);
}

fn git_output(workdir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "color.ui=false",
        ])
        .args(args)
        .current_dir(workdir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// "3 files: a.rs, b.rs, c.rs" (first few named).
fn list(items: &[String]) -> String {
    let shown: Vec<&str> = items.iter().take(5).map(String::as_str).collect();
    let more = items.len().saturating_sub(5);
    format!(
        "{} file{}: {}{}",
        items.len(),
        if items.len() == 1 { "" } else { "s" },
        shown.join(", "),
        if more > 0 {
            format!(", … {more} more")
        } else {
            String::new()
        }
    )
}

fn git(args: &[String], workdir: &Path, lines: &mut Vec<String>) {
    // Skip global options (`-C dir`, `-c k=v`) to the subcommand.
    let mut i = 0;
    let mut dir = workdir.to_path_buf();
    while i < args.len() && args[i].starts_with('-') {
        if (args[i] == "-C" || args[i] == "-c") && i + 1 < args.len() {
            if args[i] == "-C" {
                dir = workdir.join(&args[i + 1]);
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    let Some(sub) = args.get(i) else { return };
    let rest = &args[i + 1..];
    let (short, long, operands) = split_flags(rest);
    let has = |s: char, l: &str| short.contains(s) || long.iter().any(|x| x == l);
    let names = |text: String| -> Vec<String> {
        text.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    };
    match sub.as_str() {
        "reset" if long.iter().any(|l| l == "hard") => {
            let changed =
                names(git_output(&dir, &["diff", "--name-only", "HEAD"]).unwrap_or_default());
            if changed.is_empty() {
                lines.push("git reset --hard: no uncommitted changes to lose".to_string());
            } else {
                lines.push(format!(
                    "git reset --hard: discards changes to {}",
                    list(&changed)
                ));
            }
            if let Some(target) = operands.first() {
                if let Some(n) =
                    git_output(&dir, &["rev-list", "--count", &format!("{target}..HEAD")])
                {
                    let n = n.trim();
                    if n != "0" {
                        lines.push(format!(
                            "git reset --hard: moves the branch back past {n} commit(s)"
                        ));
                    }
                }
            }
        }
        "clean" if has('f', "force") => {
            let mut dry = vec!["clean".to_string(), "-n".to_string()];
            for flag in ['d', 'x', 'X'] {
                if short.contains(flag) {
                    dry.push(format!("-{flag}"));
                }
            }
            if !operands.is_empty() {
                dry.push("--".to_string());
                dry.extend(operands.iter().cloned());
            }
            let dry: Vec<&str> = dry.iter().map(String::as_str).collect();
            let removed: Vec<String> = git_output(&dir, &dry)
                .map(names)
                .unwrap_or_default()
                .into_iter()
                .map(|l| l.trim_start_matches("Would remove ").to_string())
                .collect();
            if removed.is_empty() {
                lines.push("git clean: nothing to remove".to_string());
            } else {
                lines.push(format!("git clean: deletes untracked {}", list(&removed)));
            }
        }
        "checkout" | "restore"
            if (sub == "restore" && !has('S', "staged")) || rest.iter().any(|a| a == "--") =>
        {
            let mut diff = vec!["diff", "--name-only", "--"];
            let paths: Vec<&str> = operands.iter().map(String::as_str).collect();
            diff.extend(paths);
            let changed = names(git_output(&dir, &diff).unwrap_or_default());
            if !changed.is_empty() {
                lines.push(format!(
                    "git {sub}: discards unstaged changes to {}",
                    list(&changed)
                ));
            }
        }
        "branch" if short.contains('D') || (short.contains('d') && has('f', "force")) => {
            for b in &operands {
                let exclude = format!("--exclude={b}");
                let unmerged = git_output(
                    &dir,
                    &[
                        "rev-list",
                        "--count",
                        b,
                        "--not",
                        &exclude,
                        "--branches",
                        "--remotes",
                    ],
                )
                .map(|n| n.trim().to_string());
                let tip = git_output(&dir, &["log", "-1", "--format=%h %s", b])
                    .map(|t| t.trim().to_string())
                    .unwrap_or_else(|| "not found".to_string());
                match unmerged.as_deref() {
                    Some(n) if n != "0" => lines.push(format!(
                        "git branch: deletes {b} ({tip}) with {n} commit(s) on no other branch"
                    )),
                    _ => lines.push(format!("git branch: deletes {b} ({tip})")),
                }
            }
        }
        "stash" => match operands.first().map(String::as_str) {
            Some("clear") => {
                let n = names(git_output(&dir, &["stash", "list"]).unwrap_or_default()).len();
                lines.push(format!(
                    "git stash clear: drops all {n} stash entr{}",
                    if n == 1 { "y" } else { "ies" }
                ));
            }
            Some("drop") => {
                let which = operands.get(1).map(String::as_str).unwrap_or("stash@{0}");
                let desc = git_output(&dir, &["log", "-1", "--format=%s", which])
                    .map(|t| t.trim().to_string())
                    .unwrap_or_default();
                lines.push(format!("git stash drop: drops {which} {desc}"));
            }
            _ => {}
        },
        "push" if has('f', "force") || long.iter().any(|l| l.starts_with("force-with-lease")) => {
            let branch = git_output(&dir, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map(|b| b.trim().to_string())
                .unwrap_or_default();
            let behind = git_output(&dir, &["rev-list", "--count", "HEAD..@{u}"])
                .map(|n| n.trim().to_string());
            let note = match behind.as_deref() {
                Some(n) if n != "0" => {
                    format!(", dropping {n} commit(s) the remote has that you don't")
                }
                _ => String::new(),
            };
            lines.push(format!(
                "git push --force: rewrites the remote's {branch}{note}"
            ));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("io_dry_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(std::fs::canonicalize(d).unwrap())
        }
        fn file(&self, rel: &str, bytes: usize) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![b'x'; bytes]).unwrap();
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn words_handle_quotes_escapes_and_expansions() {
        assert_eq!(
            words(r#"rm -f 'a b' "c d" e\ f"#).unwrap(),
            ["rm", "-f", "a b", "c d", "e f"]
        );
        assert_eq!(words("rm ''").unwrap(), ["rm", ""]);
        assert!(words("rm $X").is_none());
        assert!(words("rm `ls`").is_none());
        assert_eq!(words("echo '$X'").unwrap(), ["echo", "$X"]);
    }

    #[test]
    fn rm_lists_what_it_deletes() {
        let d = Dir::new();
        d.file("build/a.o", 1024);
        d.file("build/sub/b.o", 1024);
        d.file("notes.txt", 10);
        let lines = preview("rm -rf build notes.txt missing.txt", &d.0);
        assert_eq!(
            lines,
            [
                "deletes build/ (directory · 2 files · 2.0 KB)",
                "deletes notes.txt (10 B)",
                "missing.txt: not found"
            ]
        );
        assert_eq!(
            preview("rm build", &d.0),
            ["build/ (directory · 2 files · 2.0 KB): a directory — rm without -r will refuse it"]
        );
    }

    #[test]
    fn globs_expand_like_the_shell() {
        let d = Dir::new();
        d.file("a.log", 1);
        d.file("b.log", 1);
        d.file(".hidden.log", 1);
        d.file("c.txt", 1);
        assert_eq!(
            preview("rm *.log", &d.0),
            ["deletes a.log (1 B)", "deletes b.log (1 B)"]
        );
        assert_eq!(preview("rm *.md", &d.0), ["*.md: matches nothing"]);
        assert!(preview("rm */x", &d.0)[0].contains("can't preview"));
    }

    #[test]
    fn redirections_moves_and_copies_report_overwrites() {
        let d = Dir::new();
        d.file("out.txt", 2048);
        d.file("src.txt", 1);
        d.file("dir/src.txt", 5);
        assert_eq!(
            preview("echo hi > out.txt; echo x >> log.txt; ls 2>/dev/null", &d.0),
            ["overwrites out.txt (2.0 KB)", "creates log.txt"]
        );
        assert_eq!(
            preview("mv src.txt out.txt", &d.0),
            ["moves src.txt (1 B) → replaces out.txt (2.0 KB)"]
        );
        assert_eq!(
            preview("cp src.txt dir", &d.0),
            ["copies src.txt (1 B) → replaces dir/src.txt (5 B)"]
        );
        assert_eq!(
            preview("cp -n src.txt new.txt", &d.0),
            ["copies src.txt (1 B) → new.txt"]
        );
    }

    #[test]
    fn chmod_sed_and_unknowable_commands() {
        let d = Dir::new();
        d.file("bin/run.sh", 3);
        d.file("a.txt", 3);
        assert_eq!(
            preview("chmod -R 755 bin", &d.0),
            ["chmod 755 on everything in bin/ (directory · 1 file · 3 B)"]
        );
        assert_eq!(
            preview("sed -i 's/a/b/' a.txt", &d.0),
            ["edits in place a.txt (3 B)"]
        );
        assert!(preview("sed 's/a/b/' a.txt", &d.0).is_empty());
        assert_eq!(
            preview("rm -rf \"$TARGET\"", &d.0),
            ["rm: uses shell expansions, so what it touches can't be known in advance"]
        );
        assert!(preview("ls -la && cargo test", &d.0).is_empty());
        assert_eq!(preview("sudo rm a.txt", &d.0), ["deletes a.txt (3 B)"]);
    }

    #[test]
    fn git_commands_that_lose_work_say_what() {
        let d = Dir::new();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(&d.0)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@e")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@e")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            assert!(ok, "git {args:?}");
        };
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        git(&["init", "-q"]);
        d.file("a.rs", 3);
        git(&["add", "a.rs"]);
        git(&["commit", "-qm", "one"]);
        assert_eq!(
            preview("git reset --hard", &d.0),
            ["git reset --hard: no uncommitted changes to lose"]
        );
        std::fs::write(d.0.join("a.rs"), "changed").unwrap();
        d.file("junk.tmp", 1);
        assert_eq!(
            preview("git reset --hard", &d.0),
            ["git reset --hard: discards changes to 1 file: a.rs"]
        );
        assert_eq!(
            preview("git clean -fd", &d.0),
            ["git clean: deletes untracked 1 file: junk.tmp"]
        );
        assert_eq!(
            preview("git checkout -- .", &d.0),
            ["git checkout: discards unstaged changes to 1 file: a.rs"]
        );
        git(&["stash", "-q"]);
        assert_eq!(
            preview("git stash clear", &d.0),
            ["git stash clear: drops all 1 stash entry"]
        );
        git(&["checkout", "-qb", "side"]);
        d.file("b.rs", 1);
        git(&["add", "b.rs"]);
        git(&["commit", "-qm", "two"]);
        git(&["checkout", "-q", "-"]);
        let lines = preview("git branch -D side", &d.0);
        assert!(
            lines[0].starts_with("git branch: deletes side (")
                && lines[0].ends_with("with 1 commit(s) on no other branch"),
            "{lines:?}"
        );
    }

    #[test]
    fn long_previews_are_capped() {
        let d = Dir::new();
        let cmd = format!(
            "rm {}",
            (0..30)
                .map(|i| format!("f{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let lines = preview(&cmd, &d.0);
        assert_eq!(lines.len(), MAX_LINES);
        assert_eq!(lines.last().unwrap(), "… and 19 more");
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(thousands(1234567), "1,234,567");
    }
}
