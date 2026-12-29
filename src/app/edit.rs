//! Commands that rewrite history or throw work away.

use super::{Action, App, Commit, Focus, with_cancel};
use crate::git::{Change, INDEX, Operation};

/// A longer list of commits might not fit on the command line.
const MAX_REWRITE: usize = 500;

impl App {
    /// Offers to throw away what has the focus: everything, a file, a hunk or lines.
    pub(super) fn pick_discard(&mut self) {
        match self.discards() {
            Ok((title, options)) => self.confirm(title, options),
            Err(reason) => self.notice = Some(reason),
        }
    }

    fn discards(&self) -> Result<(String, Vec<(String, Action)>), String> {
        if self.view.is_some() || !self.local_selected() {
            return Err("Select the uncommitted changes first".into());
        }
        if self.commits[self.selected].oid == INDEX {
            return Err("Unstage it with s first, then discard it".into());
        }
        let detail = self.loaded_detail().ok_or("The diff is still loading")?;
        let conflict = "Resolve the conflicts first, or abort the merge or rebase";
        // Git knows the name of these files, but has no version to go back to.
        let half_added = "This file is only marked as added, stage it or delete it yourself";
        if self.focus == Focus::Graph {
            for file in &detail.files {
                match file.status {
                    'U' => return Err(conflict.into()),
                    'A' | 'R' => return Err(format!("{}: {half_added}", file.path)),
                    _ => {}
                }
            }
            let mut options = Vec::new();
            if self.status.unstaged > 0 {
                options.push((
                    format!("Discard changes in {} files", self.status.unstaged),
                    Action::Discard(Change::All, false),
                ));
            }
            if self.status.untracked > 0 {
                options.push((
                    format!("Discard all, delete {} new files", self.status.untracked),
                    Action::Discard(Change::All, true),
                ));
            }
            return Ok(("Discard all unstaged changes?".into(), options));
        }

        let i = self.current_file().ok_or("Select a file first")?;
        let file = &detail.files[i];
        let whole = Change::Paths(vec![file.sources[0].clone()]);
        let selection = self.line_selection().filter(|_| self.focus == Focus::Diff);
        match file.status {
            'U' => return Err(conflict.into()),
            'A' | 'R' => return Err(half_added.into()),
            '?' if selection.is_some() => {
                return Err("New files can only be discarded whole".into());
            }
            '?' => {
                let delete = vec![("Delete it for good".into(), Action::Discard(whole, true))];
                return Ok((format!("Delete new file {}?", file.path), delete));
            }
            _ => {}
        }
        let whole_file = (
            format!("Discard changes in {}?", file.path),
            vec![(
                "Discard the whole file's changes".into(),
                Action::Discard(whole, false),
            )],
        );
        if self.focus == Focus::Files || file.status == 'D' {
            return Ok(whole_file);
        }
        let (what, lines) = match selection {
            Some((first, last)) => {
                let lines = detail.file_lines(i);
                if !lines.contains(&first) || !lines.contains(&last) {
                    return Err("Select lines in one file at a time".into());
                }
                ("the selected lines", first..last + 1)
            }
            None => match detail.hunk_lines(i, self.diff_cursor) {
                Some(hunk) => ("this hunk", hunk),
                None => return Ok(whole_file),
            },
        };
        let change = detail.select(i, lines, true).map_err(|e| e.to_string())?;
        let options = vec![(format!("Discard {what}"), Action::Discard(change, false))];
        Ok((format!("Discard {what} in {}?", file.path), options))
    }

    pub(super) fn discard(&mut self, change: Change, new_files: bool) {
        if self.busy || self.running {
            self.notice = Some("Wait for the last change to finish".into());
        } else {
            self.change_files(move |repo| repo.discard(&change, new_files));
        }
    }

    pub(super) fn revert(&mut self) {
        let Some(commit) = self.selected_commit() else {
            self.notice = Some("Select a commit first".into());
            return;
        };
        let mut args = self.signing_off(&["revert", "--no-edit"]);
        if commit.parents.len() > 1 {
            args.extend(["-m", "1"]);
        }
        args.push(&commit.oid);
        let revert = Operation::new(&args, format!("Reverted {}", commit.short()));
        self.operate(revert.in_terminal().moving_head());
    }

    pub(super) fn pick_reset(&mut self) {
        let (Some(commit), Some(head)) = (self.selected_commit(), &self.refs.head) else {
            self.notice = Some("Select a commit first".into());
            return;
        };
        let branch = self.refs.branch.as_deref().unwrap_or("HEAD");
        let short = commit.short();
        let reset = |mode: &str| {
            let done = format!("Moved {branch} to {short}");
            let reset = Operation::new(&["reset", "--quiet", mode, &commit.oid], done);
            Action::Operate(reset.moving_head().expecting("HEAD", head))
        };
        let options = vec![
            ("Keep the changes, staged".into(), reset("--soft")),
            ("Keep the changes, unstaged".into(), reset("--mixed")),
            (
                "Lose them, and all uncommitted changes".into(),
                reset("--hard"),
            ),
        ];
        self.confirm(format!("Move {branch} to {short}?"), options);
    }

    /// Offers to go back to before each recent change of the branch.
    pub(super) fn pick_undo(&mut self) {
        let Some(head) = self.refs.head.clone() else {
            self.notice = Some("There is nothing to undo".into());
            return;
        };
        let branch = self.refs.branch.as_deref();
        let reference = branch.map_or("HEAD".into(), |b| format!("refs/heads/{b}"));
        let moves = match self.repo.moves(&reference) {
            Ok(moves) if moves.is_empty() => {
                self.notice = Some("There is nothing to undo".into());
                return;
            }
            Ok(moves) => moves,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let branch = branch.unwrap_or("HEAD");
        let options = moves.into_iter().map(|m| {
            let short = &m.before[..m.before.len().min(10)];
            let reset = |mode: &str| {
                let done = format!("{branch} is back at {short}");
                let reset = Operation::new(&["reset", "--quiet", mode, &m.before], done);
                Action::Operate(reset.moving_head().expecting("HEAD", &head))
            };
            let options = with_cancel(vec![
                (
                    "Take the changes out of the files too".into(),
                    reset("--keep"),
                ),
                (
                    "Leave the files, changes become staged".into(),
                    reset("--soft"),
                ),
            ]);
            let title = format!("Move {branch} back to {short}?");
            (
                format!("{}  ({})", m.what, m.when),
                Action::Menu(title, options),
            )
        });
        let options = options.collect();
        self.menu(format!("Go back to before, on {branch}"), options);
    }

    /// Marks the selected commit, or takes the mark off, and goes on to its parent.
    pub(super) fn mark(&mut self) {
        let Some(commit) = self.selected_commit() else {
            self.notice = Some("Select a commit first".into());
            return;
        };
        let oid = commit.oid.clone();
        let parent = commit.parents.first();
        let parent = parent.and_then(|p| self.index.get(p)).copied();
        if let Some(i) = self.marked.iter().position(|m| *m == oid) {
            self.marked.remove(i);
        } else if commit.parents.len() > 1 {
            self.notice = Some("Merge commits can't be combined".into());
            return;
        } else if let Err(reason) = self.newer_commits(&oid) {
            self.notice = Some(reason);
            return;
        } else {
            self.marked.push(oid);
        }
        if let Some(parent) = parent {
            self.jump(parent);
        }
    }

    /// Offers the ways to combine the marked commits.
    fn combinations(&self) -> Result<(String, Vec<(String, Action)>), String> {
        if let Some(name) = self.refs.unfinished {
            return Err(format!("Continue or abort the {name} first"));
        }
        if self.marked.len() < 2 {
            return Err("Mark another commit with v to combine them".into());
        }
        if self.status.staged + self.status.unstaged > 0 {
            return Err("Commit or stash your changes first".into());
        }
        let mut oldest = (Vec::new(), "");
        for oid in &self.marked {
            let newer = self.newer_commits(oid)?;
            if oldest.1.is_empty() || newer.len() > oldest.0.len() {
                oldest = (newer, oid);
            }
        }
        let (newer, oid) = oldest;
        let into = self.commit(oid).ok_or("This commit is gone")?;
        let (marked, others): (Vec<&Commit>, Vec<&Commit>) = newer
            .iter()
            .rev()
            .partition(|c| self.marked.contains(&c.oid));
        let count = self.marked.len();
        let combine = |how: &str| {
            let mut todo = vec![format!("pick {oid}")];
            todo.extend(marked.iter().map(|c| format!("{how} {}", c.oid)));
            todo.extend(others.iter().map(|c| format!("pick {}", c.oid)));
            let done = format!("Combined {count} commits");
            let base = into.parents.first().map(String::as_str);
            self.rewriting(newer.len() + 1, rewrite(base, &todo, done))
        };
        let options = vec![
            ("Edit their messages into one".into(), combine("squash")),
            (
                format!("Keep only the message {}", into.subject),
                combine("fixup"),
            ),
        ];
        Ok((format!("Combine {count} commits into one"), options))
    }

    /// Offers the ways to change the selected commit, or to combine the marked ones.
    pub(super) fn pick_edit(&mut self) {
        let edits = if self.marked.is_empty() {
            self.edits()
        } else {
            self.combinations()
        };
        match edits {
            Ok((title, options)) => self.menu(title, options),
            Err(reason) => self.notice = Some(reason),
        }
    }

    fn edits(&self) -> Result<(String, Vec<(String, Action)>), String> {
        let commit = self.selected_commit().ok_or("Select a commit first")?;
        if let Some(name) = self.refs.unfinished {
            return Err(format!("Continue or abort the {name} first"));
        }
        let short = commit.short();
        let newer = self.newer_commits(&commit.oid)?;
        if commit.parents.len() > 1 {
            return Err("Merge commits can't be edited".into());
        }
        let is_head = newer.is_empty();
        let clean = self.status.staged + self.status.unstaged == 0;
        let parent = commit.parents.first().and_then(|p| self.commit(p));
        let picks = || newer.iter().rev().map(|c| format!("pick {}", c.oid));
        let list = |first: Vec<String>| first.into_iter().chain(picks()).collect::<Vec<_>>();
        let below = commit.parents.first().map(String::as_str);

        let mut options = Vec::new();
        let reworded = format!("Changed the message of {short}");
        if is_head {
            // Without paths, this leaves out what is staged.
            let args = ["commit", "--amend", "--only", "--allow-empty"];
            let amend = Operation::new(&args, reworded).in_terminal().moving_head();
            options.push(("Change the message".into(), self.rewriting(1, amend)));
        } else if clean {
            let todo = list(vec![format!("reword {}", commit.oid)]);
            let reword = rewrite(below, &todo, reworded);
            let action = self.rewriting(newer.len() + 1, reword);
            options.push(("Change the message".into(), action));
        }
        if self.status.staged > 0 && (is_head || self.status.unstaged == 0) {
            let done = format!("Added the staged changes to {short}");
            let add = if is_head {
                let args = ["commit", "--amend", "--no-edit"];
                Operation::new(&args, done).in_terminal().moving_head()
            } else {
                let mut todo = vec![
                    format!("pick {}", commit.oid),
                    "fixup $(git rev-parse HEAD)".into(),
                ];
                todo.extend(picks());
                let fixup = format!("--fixup={}", commit.oid);
                let commit = Operation::new(&["commit", &fixup], "").in_terminal();
                commit
                    .moving_head()
                    .followed_by(rewrite(below, &todo, done))
            };
            let action = self.rewriting(newer.len() + 1, add);
            options.push(("Add the staged changes to it".into(), action));
        }
        if clean {
            if let Some(parent) = parent.filter(|p| p.parents.len() < 2) {
                let todo = list(vec![
                    format!("pick {}", parent.oid),
                    format!("squash {}", commit.oid),
                ]);
                let done = format!("Squashed {short} into {}", parent.short());
                let squash = rewrite(parent.parents.first().map(String::as_str), &todo, done);
                options.push((
                    format!("Squash into {}", parent.subject),
                    self.rewriting(newer.len() + 2, squash),
                ));
            }
            if below.is_some() {
                let todo = list(vec![format!("drop {}", commit.oid)]);
                let drop = rewrite(below, &todo, format!("Dropped {short}"));
                let drop = self.rewriting(newer.len() + 1, drop);
                let options_drop = with_cancel(vec![("Drop it".into(), drop)]);
                let title = format!("Drop {short} and its changes?");
                options.push(("Drop it".into(), Action::Menu(title, options_drop)));
            }
            // It can also stop halfway, so this doesn't say that it is done.
            let args = ["rebase", "-i", below.unwrap_or("--root")];
            let rebase = Operation::new(&args, "Ran rebase -i");
            let rebase = rebase.in_terminal().moving_head();
            options.push((
                format!("Edit {} commits up to HEAD (rebase -i)", newer.len() + 1),
                self.rewriting(newer.len() + 1, rebase),
            ));
        }
        if options.is_empty() {
            return Err("Commit or stash your changes first".into());
        }
        let title = if clean {
            format!("Edit {short} {}", commit.subject)
        } else {
            format!("Edit {short}, stash your changes for more")
        };
        Ok((title, options))
    }

    /// Asks first if the rewrite changes commits that others may already have.
    /// `count` is how many commits it changes, from HEAD down.
    pub(super) fn rewriting(&self, count: usize, operation: Operation) -> Action {
        // The list of commits would leave out any that were added since.
        let head = self.refs.head.as_deref().unwrap_or_default();
        let operation = operation.expecting("HEAD", head);
        let place = match &self.refs.upstream {
            Some(upstream) if count > upstream.ahead => upstream.name.as_str(),
            // A new branch has no upstream yet, but starts with commits from another one.
            _ if self.repo.unshared().is_ok_and(|unshared| count > unshared) => "a remote branch",
            _ => return Action::Operate(operation),
        };
        let title = format!("This changes commits already in {place}");
        let anyway = vec![("Do it anyway".into(), Action::Operate(operation))];
        Action::Menu(title, with_cancel(anyway))
    }

    fn commit(&self, oid: &str) -> Option<&Commit> {
        self.index.get(oid).map(|&i| &self.commits[i])
    }

    /// The commits after `oid` on the current branch, newest first.
    fn newer_commits(&self, oid: &str) -> Result<Vec<&Commit>, String> {
        let elsewhere = "Only commits on the current branch can be edited";
        let mut newer = Vec::new();
        let mut at = self.refs.head.as_deref().ok_or(elsewhere)?;
        while at != oid {
            let commit = self.commit(at).ok_or(elsewhere)?;
            if commit.parents.len() > 1 {
                return Err("Commits before a merge can't be edited here".into());
            }
            if newer.len() >= MAX_REWRITE {
                return Err("This commit is too far back to edit here".into());
            }
            newer.push(commit);
            at = commit.parents.first().ok_or(elsewhere)?;
        }
        Ok(newer)
    }
}

/// Replays commits after `base`, or from the start, as `todo` says.
fn rewrite(base: Option<&str>, todo: &[String], done: String) -> Operation {
    let args = ["rebase", "-i", "--no-autosquash", base.unwrap_or("--root")];
    let lines: Vec<String> = todo.iter().map(|line| format!("\"{line}\"")).collect();
    // Git runs this with its own shell and the file to write as the argument.
    let editor = format!("f() {{ printf '%s\\n' {} > \"$1\"; }}; f", lines.join(" "));
    Operation::new(&args, done)
        .in_terminal()
        .moving_head()
        .with_env("GIT_SEQUENCE_EDITOR", editor)
}
