//! `/changes`: review what the file tools changed and revert hunks.
//!
//! The "before" side of each file comes from the pre-edit snapshots `/rewind`
//! uses: the first snapshot of a path within the reviewed turns is the file
//! as it was before they began (`None` = it didn't exist). The "after" side
//! is the file on disk now. [`hunks`] splits the difference into hunks with
//! three lines of context, and [`apply_choices`] rebuilds a file keeping the
//! new text for accepted hunks and the old text for reverted ones.
//!
//! Like `/rewind`, this only sees changes made through the file tools
//! (`write`, `edit`, `multi_edit`, `notebook_edit`, `apply_patch`,
//! `ast_replace`); edits made with `bash` have no snapshot. Files too large
//! to snapshot (over 2 MB) are skipped.

use crate::sandbox::is_file_write_tool;
use crate::types::Turn;
use similar::{DiffTag, TextDiff};

/// One file's change over the reviewed turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    /// The content before the turns; `None` if the file was created.
    pub before: Option<String>,
    /// The content on disk now; `None` if it no longer exists.
    pub after: Option<String>,
}

impl FileChange {
    pub fn hunks(&self) -> Vec<Hunk> {
        hunks(
            self.before.as_deref().unwrap_or(""),
            self.after.as_deref().unwrap_or(""),
        )
    }
}

/// Files changed by `turns[from..]`, in the order they were first changed,
/// leaving out any whose content is back to where it started.
pub fn changes_since(turns: &[Turn], from: usize) -> Vec<FileChange> {
    let mut seen: Vec<(String, Option<String>)> = Vec::new();
    for turn in turns.iter().skip(from) {
        for call in &turn.tool_calls {
            if !call.success || !is_file_write_tool(&call.tool_name) {
                continue;
            }
            let Some(snap) = &call.pre_edit_snapshot else {
                continue;
            };
            if !seen.iter().any(|(p, _)| *p == snap.path) {
                seen.push((snap.path.clone(), snap.prior_content.clone()));
            }
        }
    }
    seen.into_iter()
        .filter_map(|(path, before)| {
            let after = std::fs::read_to_string(&path).ok();
            (after != before).then_some(FileChange {
                path,
                before,
                after,
            })
        })
        .collect()
}

/// A run of changed lines with up to three lines of context around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// 1-based first line in the old and new text (0 when empty).
    pub old_start: usize,
    pub new_start: usize,
    pub old_len: usize,
    pub new_len: usize,
    /// `' '`, `'-'` or `'+'` and the line, without its line ending.
    pub lines: Vec<(char, String)>,
}

impl Hunk {
    pub fn header(&self) -> String {
        format!(
            "@@ -{},{} +{},{} @@",
            self.old_start, self.old_len, self.new_start, self.new_len
        )
    }

    pub fn added(&self) -> usize {
        self.lines.iter().filter(|(t, _)| *t == '+').count()
    }

    pub fn removed(&self) -> usize {
        self.lines.iter().filter(|(t, _)| *t == '-').count()
    }
}

fn strip_eol(s: &str) -> String {
    s.trim_end_matches('\n').trim_end_matches('\r').to_string()
}

pub fn hunks(before: &str, after: &str) -> Vec<Hunk> {
    let diff = TextDiff::from_lines(before, after);
    let old = diff.old_slices();
    let new = diff.new_slices();
    diff.grouped_ops(3)
        .iter()
        .map(|group| {
            let first = group.first().expect("groups are never empty");
            let last = group.last().expect("groups are never empty");
            let old_range = first.old_range().start..last.old_range().end;
            let new_range = first.new_range().start..last.new_range().end;
            let mut lines = Vec::new();
            for op in group {
                match op.tag() {
                    DiffTag::Equal => {
                        lines.extend(old[op.old_range()].iter().map(|l| (' ', strip_eol(l))))
                    }
                    DiffTag::Delete => {
                        lines.extend(old[op.old_range()].iter().map(|l| ('-', strip_eol(l))))
                    }
                    DiffTag::Insert => {
                        lines.extend(new[op.new_range()].iter().map(|l| ('+', strip_eol(l))))
                    }
                    DiffTag::Replace => {
                        lines.extend(old[op.old_range()].iter().map(|l| ('-', strip_eol(l))));
                        lines.extend(new[op.new_range()].iter().map(|l| ('+', strip_eol(l))));
                    }
                }
            }
            let start =
                |r: &std::ops::Range<usize>| if r.is_empty() { r.start } else { r.start + 1 };
            Hunk {
                old_start: start(&old_range),
                new_start: start(&new_range),
                old_len: old_range.len(),
                new_len: new_range.len(),
                lines,
            }
        })
        .collect()
}

/// The text with each hunk's change kept (`keep[i]`) or reverted to
/// `before`. Hunks are numbered as [`hunks`] returns them; missing entries
/// count as kept.
pub fn apply_choices(before: &str, after: &str, keep: &[bool]) -> String {
    let diff = TextDiff::from_lines(before, after);
    let old = diff.old_slices();
    let new = diff.new_slices();
    // Which hunk each change op belongs to, by its position.
    let mut owner: Vec<((usize, usize), usize)> = Vec::new();
    for (i, group) in diff.grouped_ops(3).iter().enumerate() {
        for op in group.iter().filter(|op| op.tag() != DiffTag::Equal) {
            owner.push(((op.old_range().start, op.new_range().start), i));
        }
    }
    let mut out = String::with_capacity(after.len().max(before.len()));
    for op in diff.ops() {
        if op.tag() == DiffTag::Equal {
            out.extend(old[op.old_range()].iter().copied());
            continue;
        }
        let key = (op.old_range().start, op.new_range().start);
        let hunk = owner.iter().find(|(k, _)| *k == key).map(|(_, h)| *h);
        let kept = hunk.is_none_or(|h| keep.get(h).copied().unwrap_or(true));
        if kept {
            out.extend(new[op.new_range()].iter().copied());
        } else {
            out.extend(old[op.old_range()].iter().copied());
        }
    }
    out
}

/// What reverting some hunks of `change` does to the file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing reverted.
    Unchanged,
    /// Written with some hunks reverted (`reverted` of `total`).
    Written { reverted: usize, total: usize },
    /// A file the turns created, with every hunk reverted: deleted.
    Deleted,
}

/// Revert the hunks of `change` whose `keep` entry is false.
pub fn apply(change: &FileChange, keep: &[bool]) -> std::io::Result<Outcome> {
    let total = change.hunks().len();
    let reverted = (0..total)
        .filter(|&i| !keep.get(i).copied().unwrap_or(true))
        .count();
    if reverted == 0 {
        return Ok(Outcome::Unchanged);
    }
    if change.before.is_none() && reverted == total {
        std::fs::remove_file(&change.path)?;
        return Ok(Outcome::Deleted);
    }
    let text = apply_choices(
        change.before.as_deref().unwrap_or(""),
        change.after.as_deref().unwrap_or(""),
        keep,
    );
    std::fs::write(&change.path, text)?;
    Ok(Outcome::Written { reverted, total })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::FileSnapshot;
    use crate::types::ToolCallRecord;

    const BEFORE: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
    const AFTER: &str = "a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nK\nl\nm\n";

    #[test]
    fn hunks_split_distant_changes_and_carry_context() {
        let h = hunks(BEFORE, AFTER);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].header(), "@@ -1,5 +1,5 @@");
        assert_eq!(
            h[0].lines,
            [
                (' ', "a"),
                ('-', "b"),
                ('+', "B"),
                (' ', "c"),
                (' ', "d"),
                (' ', "e")
            ]
            .map(|(t, l)| (t, l.to_string()))
        );
        assert_eq!((h[1].removed(), h[1].added()), (1, 2));
        assert!(hunks("same\n", "same\n").is_empty());
        let created = hunks("", "new\nfile\n");
        assert_eq!(created[0].header(), "@@ -0,0 +1,2 @@");
    }

    #[test]
    fn choices_keep_or_revert_each_hunk() {
        assert_eq!(apply_choices(BEFORE, AFTER, &[true, true]), AFTER);
        assert_eq!(apply_choices(BEFORE, AFTER, &[false, false]), BEFORE);
        assert_eq!(
            apply_choices(BEFORE, AFTER, &[false, true]),
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nK\nl\nm\n"
        );
        assert_eq!(
            apply_choices(BEFORE, AFTER, &[true, false]),
            "a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n"
        );
        // Missing choices count as kept.
        assert_eq!(apply_choices(BEFORE, AFTER, &[]), AFTER);
        // CRLF files stay CRLF.
        let crlf = apply_choices("x\r\ny\r\n", "x\r\nY\r\n", &[false]);
        assert_eq!(crlf, "x\r\ny\r\n");
    }

    fn write_call(path: &str, prior: Option<&str>) -> ToolCallRecord {
        ToolCallRecord {
            tool_name: "edit".into(),
            input: serde_json::json!({"path": path}),
            output: String::new(),
            success: true,
            duration_ms: 0,
            pre_edit_snapshot: Some(FileSnapshot {
                path: path.into(),
                prior_content: prior.map(str::to_string),
            }),
        }
    }

    fn turn(calls: Vec<ToolCallRecord>) -> Turn {
        Turn {
            id: uuid::Uuid::new_v4(),
            timestamp: chrono::Utc::now(),
            user_message: String::new(),
            assistant_message: None,
            tool_calls: calls,
            usage: None,
        }
    }

    #[test]
    fn changes_start_from_the_first_snapshot_in_range() {
        let dir = std::env::temp_dir().join(format!("io_review_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt").to_string_lossy().into_owned();
        let b = dir.join("b.txt").to_string_lossy().into_owned();
        let c = dir.join("c.txt").to_string_lossy().into_owned();
        std::fs::write(&a, "v3\n").unwrap();
        std::fs::write(&b, "new\n").unwrap();
        std::fs::write(&c, "same\n").unwrap();
        let turns = vec![
            turn(vec![write_call(&a, Some("v1\n"))]),
            turn(vec![write_call(&a, Some("v2\n")), write_call(&b, None)]),
            turn(vec![write_call(&c, Some("same\n"))]),
        ];
        let all = changes_since(&turns, 0);
        assert_eq!(all.len(), 2, "c is unchanged, so it's left out");
        assert_eq!(all[0].before.as_deref(), Some("v1\n"));
        assert_eq!(all[1].before, None);
        let last_two = changes_since(&turns, 1);
        assert_eq!(last_two[0].before.as_deref(), Some("v2\n"));

        // Reverting the created file's only hunk deletes it; reverting a.txt
        // restores where the range began.
        assert_eq!(apply(&all[1], &[false]).unwrap(), Outcome::Deleted);
        assert!(!std::path::Path::new(&b).exists());
        assert_eq!(
            apply(&all[0], &[false]).unwrap(),
            Outcome::Written {
                reverted: 1,
                total: 1
            }
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "v1\n");
        assert_eq!(apply(&all[0], &[true]).unwrap(), Outcome::Unchanged);
        std::fs::remove_dir_all(&dir).ok();
    }
}
