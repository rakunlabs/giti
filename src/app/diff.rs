//! Loads the diff of the selected commit and moves around in it.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use super::{App, Request};
use crate::git::{Detail, LineKind};
use crate::words::{self, Ranges, changed_words};

/// Something other than its own diff to show for a commit.
pub struct View {
    /// The commit that has to stay selected.
    pub commit: String,
    /// What to ask `Repo::detail` for.
    pub key: String,
}

/// Where to put the cursor once the diff arrives.
pub(super) enum Landing {
    File(String),
    Line(u32),
    /// The first change with this text in a file.
    Text(String, String),
    /// Cursor and the first line on screen.
    Exact(usize, usize),
}

impl App {
    /// Asks for the selected commit's diff if it isn't loaded or on its way.
    pub fn request_detail(&mut self) {
        let Some(commit) = self.commits.get(self.selected) else {
            return;
        };
        // While history loads again, the selected commit may not be back yet.
        if self.target.as_ref().is_some_and(|t| *t != commit.oid) {
            return;
        }
        let moved = self.view.as_ref().is_some_and(|v| v.commit != commit.oid);
        if moved && !self.loading {
            self.view = None;
        }
        let oid = self.shown_key().unwrap_or_default().to_owned();
        let elsewhere = self.landing.as_ref().is_some_and(|(key, _)| *key != oid);
        if elsewhere && self.target.is_none() && !self.loading {
            self.landing = None;
        }
        if self.requested.as_ref() == Some(&oid) {
            let lines = self.lines_on_screen();
            if self.colored != lines {
                self.colored = lines;
                let _ = self.details.send(Request::Color(self.colored.clone()));
            }
            return;
        }
        // The same commit after a reload keeps its place in the diff.
        if self.detail.as_ref().is_none_or(|(shown, _)| *shown != oid) {
            self.diff_scroll = 0;
            self.diff_cursor = 0;
            self.diff_anchor = None;
            self.diff_column = 0;
            if self.search.in_diff {
                self.search.matches.clear();
            }
        }
        self.requested = Some(oid.clone());
        let epoch = self.epoch.load(Ordering::Relaxed);
        self.colored = self.lines_on_screen();
        let load = Request::Load(epoch, oid, self.colored.clone());
        let _ = self.details.send(load);
    }

    /// What the lower half shows: the selected commit, or a view of it.
    pub(super) fn shown_key(&self) -> Option<&str> {
        let oid = &self.commits.get(self.selected)?.oid;
        let view = self.view.as_ref().filter(|v| v.commit == *oid);
        Some(view.map_or(oid, |v| &v.key))
    }

    /// Moves the cursor to where the last jump wanted it.
    pub(super) fn land(&mut self) {
        let Some(Ok(detail)) = self.current_detail() else {
            return;
        };
        let Some((_, landing)) = self
            .landing
            .as_ref()
            .filter(|(key, _)| Some(key.as_str()) == self.shown_key())
        else {
            return;
        };
        let centered = |line: usize| {
            let above = usize::from(self.areas.diff.height) / 2;
            (line, self.row_of(line).saturating_sub(above))
        };
        let header = |line: usize| (line, self.row_of(line));
        let file = |path: &str| detail.files.iter().position(|f| f.sources[0] == *path);
        let found = match landing {
            Landing::File(path) => file(path).map(|i| header(detail.files[i].line)),
            Landing::Line(n) => {
                let line = detail.lines.iter().position(|l| l.new == Some(*n));
                line.map(centered)
            }
            Landing::Text(path, text) => file(path).map(|i| {
                let text = text.to_lowercase();
                let mut lines = detail.file_lines(i);
                let line = lines.find(|n| {
                    let line = &detail.lines[*n];
                    matches!(line.kind, LineKind::Add | LineKind::Delete)
                        && !words::find(&line.text, &text).is_empty()
                });
                line.map_or(header(detail.files[i].line), centered)
            }),
            Landing::Exact(cursor, scroll) => {
                let last = detail.lines.len().saturating_sub(1);
                Some(((*cursor).min(last), self.row_of((*scroll).min(last))))
            }
        };
        self.landing = None;
        if let Some((cursor, scroll)) = found {
            self.diff_cursor = cursor;
            self.diff_scroll = scroll;
            self.diff_anchor = None;
        }
    }

    /// Finds what changed inside the lines on screen.
    pub fn compare_words(&mut self, rows: usize) {
        let Some(Ok(detail)) = self.current_detail() else {
            return;
        };
        let mut found: HashMap<usize, Ranges> = HashMap::new();
        for i in self.lines_in(self.diff_scroll..self.diff_scroll + rows) {
            let changed = matches!(detail.lines[i].kind, LineKind::Add | LineKind::Delete);
            if changed && !self.changed_words.contains_key(&i) && !found.contains_key(&i) {
                found.extend(changed_words(detail, i));
            }
        }
        self.changed_words.extend(found);
    }

    /// The selected commit's diff, or `None` while it loads.
    pub fn current_detail(&self) -> Option<&Result<Detail, String>> {
        let oid = self.shown_key()?;
        let (shown, detail) = self.detail.as_ref()?;
        (shown == oid).then_some(detail)
    }

    pub(super) fn loaded_detail(&self) -> Option<&Detail> {
        self.current_detail()?.as_ref().ok()
    }

    pub fn has_conflicts(&self) -> bool {
        self.loaded_detail()
            .is_some_and(|d| d.files.iter().any(|f| f.status == 'U'))
    }

    pub(super) fn last_line(&self) -> usize {
        self.line_count().saturating_sub(1)
    }

    pub(super) fn line_count(&self) -> usize {
        self.loaded_detail().map_or(0, |d| d.lines.len())
    }

    /// Scrolls the diff and keeps the cursor inside it.
    pub(super) fn scroll_diff(&mut self, delta: isize) {
        let last = self.last_row();
        let height = usize::from(self.areas.diff.height).max(1);
        self.diff_scroll = self.diff_scroll.saturating_add_signed(delta).min(last);
        let bottom = (self.diff_scroll + height - 1).min(last);
        let row = self.row_of(self.diff_cursor);
        if !(self.diff_scroll..=bottom).contains(&row) {
            self.diff_cursor = self.line_at(row.clamp(self.diff_scroll, bottom));
        }
    }

    /// Moves the cursor and scrolls the diff to keep it in view.
    pub(super) fn move_cursor(&mut self, delta: isize) {
        let height = usize::from(self.areas.diff.height).max(1);
        let by_row = self.columns.is_some() && self.diff_anchor.is_none();
        self.diff_cursor = if by_row && delta.unsigned_abs() > 1 {
            let row = self.row_of(self.diff_cursor).saturating_add_signed(delta);
            self.line_at(row.min(self.last_row()))
        } else {
            // In two columns this goes down the old lines of a change, then the new ones.
            let line = self.diff_cursor.saturating_add_signed(delta);
            line.min(self.last_line())
        };
        let row = self.row_of(self.diff_cursor);
        let lowest = (row + 1).saturating_sub(height);
        self.diff_scroll = self.diff_scroll.clamp(lowest, row);
    }

    /// Selected lines of the diff, first and last.
    pub fn line_selection(&self) -> Option<(usize, usize)> {
        let anchor = self.diff_anchor?;
        Some((anchor.min(self.diff_cursor), anchor.max(self.diff_cursor)))
    }

    /// The file under the cursor of the diff.
    pub fn current_file(&self) -> Option<usize> {
        let files = &self.loaded_detail()?.files;
        files
            .partition_point(|f| f.line <= self.diff_cursor)
            .checked_sub(1)
    }

    /// Moves the cursor of the diff to a line and centers it when it was out of view.
    pub(super) fn show_line(&mut self, line: usize) {
        let height = usize::from(self.areas.diff.height).max(1);
        let row = self.row_of(line);
        if row < self.diff_scroll || row >= self.diff_scroll + height {
            self.diff_scroll = row.saturating_sub(height / 2);
        }
        self.diff_cursor = line;
    }

    pub(super) fn step_file(&mut self, delta: isize) {
        let next = match self.current_file() {
            Some(i) => i.saturating_add_signed(delta),
            None if delta > 0 => delta as usize - 1,
            None => return,
        };
        self.show_file(next);
    }

    pub(super) fn show_file(&mut self, i: usize) {
        let line = self.loaded_detail().and_then(|detail| {
            let last = detail.files.len().checked_sub(1)?;
            Some(detail.files[i.min(last)].line)
        });
        if let Some(line) = line {
            self.diff_scroll = self.row_of(line);
            self.diff_cursor = line;
            self.diff_anchor = None;
        }
    }
}
