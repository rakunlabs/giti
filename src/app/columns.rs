//! Arranges a diff with the old version on the left and the new one on the right.

use std::ops::Range;

use super::App;
use crate::git::{Detail, LineKind};

/// With less room than this, the diff stays in one column.
pub const MIN_WIDTH: u16 = 60;

/// Lines of the `Detail` that share a row on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiffRow {
    Full(usize),
    Pair(Option<usize>, Option<usize>),
}

impl DiffRow {
    fn lines(self) -> impl Iterator<Item = usize> {
        let (a, b) = match self {
            Self::Full(line) => (Some(line), None),
            Self::Pair(old, new) => (old, new),
        };
        a.into_iter().chain(b)
    }
}

#[derive(Default)]
pub struct Columns {
    rows: Vec<DiffRow>,
    /// The row of each line.
    row_of: Vec<usize>,
}

impl Columns {
    fn new(detail: &Detail) -> Self {
        let mut columns = Self::default();
        let mut file = 0;
        let mut at = 0;
        while at < detail.lines.len() {
            while detail.files.get(file + 1).is_some_and(|f| f.line <= at) {
                file += 1;
            }
            // Conflicts have more than two versions, and whole files only one.
            let two_sided = detail
                .files
                .get(file)
                .is_some_and(|f| f.line <= at && !matches!(f.status, 'U' | 'A' | 'D' | '?'));
            let line = &detail.lines[at];
            match line.kind {
                LineKind::Context if two_sided && line.origin.is_none() => {
                    columns.rows.push(DiffRow::Pair(Some(at), Some(at)));
                    at += 1;
                }
                LineKind::Add | LineKind::Delete if two_sided => {
                    let (mut old, mut new) = (Vec::new(), Vec::new());
                    let mut deleted = false;
                    while let Some(line) = detail.lines.get(at) {
                        match line.kind {
                            LineKind::Delete => deleted = true,
                            LineKind::Add => deleted = false,
                            // A note about a missing newline belongs to the line above it.
                            LineKind::Note => {}
                            _ => break,
                        }
                        if deleted { &mut old } else { &mut new }.push(at);
                        at += 1;
                    }
                    for i in 0..old.len().max(new.len()) {
                        let pair = DiffRow::Pair(old.get(i).copied(), new.get(i).copied());
                        columns.rows.push(pair);
                    }
                }
                _ => {
                    columns.rows.push(DiffRow::Full(at));
                    at += 1;
                }
            }
        }
        columns.row_of = vec![0; detail.lines.len()];
        for (row, lines) in columns.rows.iter().enumerate() {
            for line in lines.lines() {
                columns.row_of[line] = row;
            }
        }
        columns
    }
}

impl App {
    /// Chooses between one and two columns for a diff of this width.
    pub fn arrange(&mut self, width: u16) {
        self.wide = width >= MIN_WIDTH;
        if self.columns.is_some() != (self.side_by_side && self.wide) {
            self.rearrange();
        }
    }

    /// Arranges the current diff again and keeps the same line at the top.
    pub(super) fn rearrange(&mut self) {
        let top = self.line_at(self.diff_scroll);
        self.columns = match &self.detail {
            Some((_, Ok(detail))) if self.side_by_side && self.wide => Some(Columns::new(detail)),
            _ if self.side_by_side && self.wide => Some(Columns::default()),
            _ => None,
        };
        self.diff_scroll = self.row_of(top);
    }

    pub(super) fn toggle_columns(&mut self) {
        self.side_by_side = !self.side_by_side;
        if self.side_by_side && !self.wide {
            self.notice = Some("Side by side needs a wider window".into());
        }
        self.rearrange();
        self.move_cursor(0);
    }

    /// The row on screen that shows a line, counted from the start of the diff.
    pub(super) fn row_of(&self, line: usize) -> usize {
        match &self.columns {
            Some(columns) => columns.row_of.get(line).copied().unwrap_or(0),
            None => line,
        }
    }

    pub fn diff_row(&self, row: usize) -> Option<DiffRow> {
        match &self.columns {
            Some(columns) => columns.rows.get(row).copied(),
            None => (row < self.line_count()).then_some(DiffRow::Full(row)),
        }
    }

    pub(super) fn line_at(&self, row: usize) -> usize {
        match &self.columns {
            Some(_) => self.diff_row(row).and_then(|r| r.lines().next()),
            None => Some(row),
        }
        .unwrap_or(0)
    }

    /// The line at a position in the diff, for the mouse.
    pub(super) fn line_under(&self, row: usize, x: u16) -> usize {
        let middle = column_widths(self.areas.diff.width).0;
        match self.diff_row(row) {
            Some(DiffRow::Pair(old, new)) => {
                let (this, other) = if x > middle { (new, old) } else { (old, new) };
                this.or(other).unwrap_or(0)
            }
            Some(DiffRow::Full(line)) => line,
            None => self.last_line(),
        }
    }

    pub(super) fn last_row(&self) -> usize {
        let rows = match &self.columns {
            Some(columns) => columns.rows.len(),
            None => self.line_count(),
        };
        rows.saturating_sub(1)
    }

    /// The lines in some rows, in the order of the diff.
    pub(super) fn lines_in(&self, rows: Range<usize>) -> Vec<usize> {
        let rows = rows.map_while(|row| self.diff_row(row));
        let mut lines: Vec<usize> = rows.flat_map(DiffRow::lines).collect();
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// From the first to the last line on screen, which can be far apart in two columns.
    pub(super) fn lines_on_screen(&self) -> Range<usize> {
        let top = self.diff_scroll;
        if self.columns.is_none() {
            return top..top;
        }
        let lines = self.lines_in(top..top + usize::from(self.areas.diff.height));
        match lines[..] {
            [first, .., last] => first..last,
            [line] => line..line,
            [] => 0..0,
        }
    }
}

/// Widths of the old and the new version, with a line between them.
pub fn column_widths(width: u16) -> (u16, u16) {
    let room = width.saturating_sub(1);
    (room / 2, room - room / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_versions_share_rows() {
        let patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,3 @@\n a\n-b\n-c\n+B\n d\n\
            -e\n\\ No newline at end of file\n+e\ndiff --git a/n b/n\nnew file mode 100644\n\
            --- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+x\n";
        let columns = Columns::new(&Detail::from_patch(patch));
        let pair = |old, new| DiffRow::Pair(old, new);
        assert_eq!(
            columns.rows,
            [
                DiffRow::Full(0),
                DiffRow::Full(1),
                pair(Some(2), Some(2)),
                pair(Some(3), Some(5)),
                pair(Some(4), None),
                pair(Some(6), Some(6)),
                pair(Some(7), Some(9)),
                pair(Some(8), None),
                DiffRow::Full(10),
                DiffRow::Full(11),
                DiffRow::Full(12),
                DiffRow::Full(13),
            ]
        );
        assert_eq!(columns.row_of[5], 3);
    }
}
