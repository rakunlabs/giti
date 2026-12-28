//! Searches the commits, or the lines of the open diff.

use super::{App, Field, Focus};
use crate::git::Commit;
use crate::words;

#[derive(Default)]
pub struct Search {
    pub query: Field,
    pub typing: bool,
    /// Searches the lines of the diff instead of the commits.
    pub in_diff: bool,
    pub matches: Vec<usize>,
}

impl App {
    /// The commits or lines of the diff that match the search.
    pub(super) fn find_matches(&self) -> Vec<usize> {
        let query = self.search.query.to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        if self.search.in_diff {
            let lines = self.loaded_detail().map_or(&[][..], |d| &d.lines);
            let found = |i: &usize| !words::find(&lines[*i].text, &query).is_empty();
            return (0..lines.len()).filter(found).collect();
        }
        (0..self.commits.len())
            .filter(|&i| matches(&self.commits[i], &query))
            .collect()
    }

    /// Where the search is: a commit or a line of the diff.
    pub fn search_position(&self) -> usize {
        if self.search.in_diff {
            self.diff_cursor
        } else {
            self.selected
        }
    }

    pub(super) fn show_match(&mut self, i: usize) {
        if self.search.in_diff {
            if self.diff_hidden() {
                self.focus = Focus::Diff;
            }
            self.show_line(i);
        } else {
            self.jump(i);
        }
    }

    pub(super) fn update_search(&mut self) {
        self.search.matches = self.find_matches();
        let at = self.search_position();
        let next = self.search.matches.iter().find(|&&i| i >= at);
        if let Some(&i) = next.or(self.search.matches.first()) {
            self.show_match(i);
        }
    }

    pub(super) fn step_match(&mut self, forward: bool) {
        let found = &self.search.matches;
        let current = self.search_position();
        let at = found.partition_point(|&i| i < current);
        let next = if forward {
            let after = found.partition_point(|&i| i <= current);
            found.get(after).or(found.first())
        } else {
            at.checked_sub(1).map(|i| &found[i]).or(found.last())
        };
        if let Some(&i) = next {
            self.show_match(i);
        }
    }
}

pub(super) fn matches(commit: &Commit, query: &str) -> bool {
    commit.subject.to_lowercase().contains(query)
        || commit.author.to_lowercase().contains(query)
        || commit.oid.starts_with(query)
}
