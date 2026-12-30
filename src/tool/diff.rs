//! Side-effect-free previews of file changes (M40).
//!
//! `edit`, `write` and `delete` build a [`FileChange`] from the same preflight they run
//! when executing, so the preview equals the file afterwards. [`FileChange::to_diff`]
//! renders it as the [`FileDiff`] carried by `approval_request` and `diff` events.

use crate::events::{ChangeKind, FileDiff};
use similar::{ChangeTag, TextDiff};
use std::path::PathBuf;
use std::time::Duration;

/// Unified diff lines kept in a [`FileDiff`]; counts stay exact and the cut is noted.
pub const MAX_DIFF_LINES: usize = 2000;

/// Longest time spent diffing one file before falling back to a coarser diff.
const DIFF_TIMEOUT: Duration = Duration::from_millis(500);

/// One side of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Snapshot {
    /// The path does not exist (before a create, after a delete).
    Absent,
    /// UTF-8 text, line endings normalised to `\n`.
    Text(String),
    /// Content that cannot be shown as a diff, with a description (binary, directory, too large).
    Opaque(String),
}

/// What an `edit`, `write` or `delete` call would do to one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    pub kind: ChangeKind,
    pub before: Snapshot,
    pub after: Snapshot,
    /// Set when the preflight fails; the call would fail with this message.
    pub error: Option<String>,
}

impl FileChange {
    /// A change from `before` to `after`; the kind follows from which side is absent.
    pub fn new(path: impl Into<PathBuf>, before: Snapshot, after: Snapshot) -> Self {
        let kind = match (&before, &after) {
            (Snapshot::Absent, _) => ChangeKind::Create,
            (_, Snapshot::Absent) => ChangeKind::Delete,
            _ => ChangeKind::Modify,
        };
        Self {
            path: path.into(),
            kind,
            before,
            after,
            error: None,
        }
    }

    /// A call whose preflight failed.
    pub fn failed(path: impl Into<PathBuf>, kind: ChangeKind, error: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind,
            before: Snapshot::Absent,
            after: Snapshot::Absent,
            error: Some(error.into()),
        }
    }

    /// Render as the event payload.
    pub fn to_diff(&self) -> FileDiff {
        let mut diff = FileDiff {
            path: self.path.display().to_string(),
            change: self.kind,
            added: 0,
            removed: 0,
            unified: String::new(),
            note: None,
            error: self.error.clone(),
        };
        if diff.error.is_some() {
            return diff;
        }
        fn side(s: &Snapshot) -> Result<&str, String> {
            match s {
                Snapshot::Absent => Ok(""),
                Snapshot::Text(t) => Ok(t.as_str()),
                Snapshot::Opaque(why) => Err(why.clone()),
            }
        }
        let (old, new) = match (side(&self.before), side(&self.after)) {
            (Ok(old), Ok(new)) => (old, new),
            (Err(why), _) | (_, Err(why)) => {
                diff.note = Some(why);
                return diff;
            }
        };

        let text_diff = TextDiff::configure()
            .timeout(DIFF_TIMEOUT)
            .diff_lines(old, new);
        for change in text_diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Insert => diff.added += 1,
                ChangeTag::Delete => diff.removed += 1,
                ChangeTag::Equal => {}
            }
        }
        if diff.added == 0 && diff.removed == 0 {
            if self.kind == ChangeKind::Modify {
                diff.note = Some("no changes".to_string());
            } else {
                diff.note = Some("empty file".to_string());
            }
            return diff;
        }

        let mut writer = LineCapWriter::default();
        let _ = std::fmt::Write::write_fmt(
            &mut writer,
            format_args!("{}", text_diff.unified_diff().context_radius(3)),
        );
        let total = writer.newlines + usize::from(writer.tail);
        if total > MAX_DIFF_LINES {
            diff.unified = writer
                .kept
                .lines()
                .take(MAX_DIFF_LINES)
                .collect::<Vec<_>>()
                .join("\n");
            diff.unified.push('\n');
            diff.note = Some(format!(
                "diff truncated: showing the first {MAX_DIFF_LINES} of {total} lines"
            ));
        } else {
            diff.unified = writer.kept;
        }
        diff
    }
}

/// Keeps the first [`MAX_DIFF_LINES`] lines written to it and counts the rest,
/// so a huge diff is never materialised in full.
#[derive(Default)]
struct LineCapWriter {
    kept: String,
    newlines: usize,
    /// Text follows the last newline.
    tail: bool,
}

impl std::fmt::Write for LineCapWriter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for piece in s.split_inclusive('\n') {
            if self.newlines < MAX_DIFF_LINES {
                self.kept.push_str(piece);
            }
            self.tail = !piece.ends_with('\n');
            if !self.tail {
                self.newlines += 1;
            }
        }
        Ok(())
    }
}

/// Kind of a line in a parsed unified diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
    /// `\ No newline at end of file`.
    Marker,
}

/// One line of a hunk with its line number in the new file (old file for removals).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkLine {
    pub kind: LineKind,
    pub number: Option<usize>,
    pub text: String,
}

/// A parsed `@@ -a,b +c,d @@` hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<HunkLine>,
}

/// Parse the hunks of a unified diff without file headers, numbering every line.
pub fn parse_unified(unified: &str) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let (mut old_ln, mut new_ln) = (0usize, 0usize);
    for line in unified.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            (old_ln, new_ln) = parse_starts(header);
            hunks.push(Hunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(hunk) = hunks.last_mut() else {
            continue;
        };
        let mut chars = line.chars();
        let (kind, number) = match chars.next() {
            Some('+') => {
                new_ln += 1;
                (LineKind::Added, Some(new_ln - 1))
            }
            Some('-') => {
                old_ln += 1;
                (LineKind::Removed, Some(old_ln - 1))
            }
            Some('\\') => (LineKind::Marker, None),
            _ => {
                old_ln += 1;
                new_ln += 1;
                (LineKind::Context, Some(new_ln - 1))
            }
        };
        hunk.lines.push(HunkLine {
            kind,
            number,
            text: chars.as_str().to_string(),
        });
    }
    hunks
}

/// Starting line numbers (old, new) from the text after `@@ `, e.g. `-3,5 +3,6 @@`.
fn parse_starts(header: &str) -> (usize, usize) {
    let mut starts = header.split_whitespace().filter_map(|part| {
        let part = part.strip_prefix(['-', '+'])?;
        part.split(',').next()?.parse::<usize>().ok()
    });
    (starts.next().unwrap_or(1), starts.next().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Snapshot {
        Snapshot::Text(s.to_string())
    }

    #[test]
    fn modify_counts_lines_and_emits_hunks() {
        let change = FileChange::new("a.txt", text("a\nb\nc\n"), text("a\nB\nc\nd\n"));
        let diff = change.to_diff();
        assert_eq!(diff.change, ChangeKind::Modify);
        assert_eq!((diff.added, diff.removed), (2, 1));
        assert!(diff.unified.starts_with("@@ -1,3 +1,4 @@"));
        assert!(diff.unified.contains("-b\n+B\n"));
        assert!(diff.error.is_none() && diff.note.is_none());
    }

    #[test]
    fn create_and_delete_kinds() {
        let created = FileChange::new("n.txt", Snapshot::Absent, text("x\ny\n")).to_diff();
        assert_eq!(created.change, ChangeKind::Create);
        assert_eq!((created.added, created.removed), (2, 0));

        let deleted = FileChange::new("n.txt", text("x\ny\n"), Snapshot::Absent).to_diff();
        assert_eq!(deleted.change, ChangeKind::Delete);
        assert_eq!((deleted.added, deleted.removed), (0, 2));
    }

    #[test]
    fn identical_content_is_noted_not_blank() {
        let diff = FileChange::new("a", text("same\n"), text("same\n")).to_diff();
        assert!(diff.unified.is_empty());
        assert_eq!(diff.note.as_deref(), Some("no changes"));
    }

    #[test]
    fn opaque_and_failed_changes_carry_a_reason() {
        let opaque = FileChange::new(
            "d",
            Snapshot::Opaque("directory, 3 files".into()),
            Snapshot::Absent,
        )
        .to_diff();
        assert_eq!(opaque.change, ChangeKind::Delete);
        assert_eq!(opaque.note.as_deref(), Some("directory, 3 files"));
        assert!(opaque.unified.is_empty());

        let failed = FileChange::failed("f", ChangeKind::Modify, "context mismatch").to_diff();
        assert_eq!(failed.error.as_deref(), Some("context mismatch"));
        assert!(failed.unified.is_empty());
    }

    #[test]
    fn huge_diffs_are_cut_with_exact_counts_and_a_note() {
        let new: String = (0..MAX_DIFF_LINES + 500)
            .map(|i| format!("line {i}\n"))
            .collect();
        let diff = FileChange::new("big", Snapshot::Absent, text(&new)).to_diff();
        assert_eq!(diff.added, MAX_DIFF_LINES + 500);
        assert_eq!(diff.unified.lines().count(), MAX_DIFF_LINES);
        assert!(diff.note.as_deref().unwrap().contains("truncated"));
    }

    #[test]
    fn bounded_formatting_matches_full_formatting() {
        let big: String = (0..MAX_DIFF_LINES + 7).map(|i| format!("{i}\n")).collect();
        for (old, new) in [("a\nb", "a\nc"), ("x\n", big.as_str())] {
            let full = TextDiff::from_lines(old, new)
                .unified_diff()
                .context_radius(3)
                .to_string();
            let expected = if full.lines().count() > MAX_DIFF_LINES {
                full.lines()
                    .take(MAX_DIFF_LINES)
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n"
            } else {
                full
            };
            let diff = FileChange::new("f", text(old), text(new)).to_diff();
            assert_eq!(diff.unified, expected);
        }
    }

    #[test]
    fn parse_numbers_lines_per_side() {
        let diff = FileChange::new("a", text("a\nb\nc\n"), text("a\nB\nc\nd\n")).to_diff();
        let hunks = parse_unified(&diff.unified);
        assert_eq!(hunks.len(), 1);
        let lines: Vec<_> = hunks[0]
            .lines
            .iter()
            .map(|l| (l.kind, l.number, l.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            [
                (LineKind::Context, Some(1), "a"),
                (LineKind::Removed, Some(2), "b"),
                (LineKind::Added, Some(2), "B"),
                (LineKind::Context, Some(3), "c"),
                (LineKind::Added, Some(4), "d"),
            ]
        );
    }

    #[test]
    fn missing_newline_marker_is_kept_unnumbered() {
        let diff = FileChange::new("a", text("a"), text("b")).to_diff();
        let hunks = parse_unified(&diff.unified);
        assert!(
            hunks[0]
                .lines
                .iter()
                .any(|l| l.kind == LineKind::Marker && l.number.is_none())
        );
    }
}
