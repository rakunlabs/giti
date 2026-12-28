//! Commands that look at history in other ways, and at other worktrees.

use std::path::Path;
use std::sync::atomic::Ordering;

use super::{
    Action, App, Command, Event, Focus, Item, Landing, Lookup, Picker, Prompt, Question, Search,
    View,
};
use crate::git::{FileCommit, INDEX, Operation, RefKind, Repo, WORKTREE};

impl App {
    /// The file under the cursor, or the only one. Otherwise asks for one and runs `command` again.
    fn file_or_ask(&mut self, title: &str, command: Command) -> Option<usize> {
        let count = self.loaded_detail().map_or(0, |d| d.files.len());
        match self.current_file() {
            Some(file) => return Some(file),
            None if count == 0 => self.notice = Some("There is no file here".into()),
            None if count == 1 => return Some(0),
            None => {
                let files = self.loaded_detail().into_iter().flat_map(|d| &d.files);
                let options = files.enumerate();
                let options = options.map(|(i, f)| (f.path.clone(), Action::File(command, i)));
                let options = options.collect();
                self.menu(title.into(), options);
            }
        }
        None
    }

    pub(super) fn pick_file_history(&mut self) {
        let title = "Show the history of";
        let Some(file) = self.file_or_ask(title, Command::History) else {
            return;
        };
        let (oid, _) = self.selected_revision();
        let Some(path) = self.loaded_detail().map(|d| d.files[file].sources.clone()) else {
            return;
        };
        // A rename that isn't committed yet has its history under the old name.
        let path = match path.last() {
            Some(old) if self.local_selected() => old.clone(),
            _ => path[0].clone(),
        };
        self.look_up(Lookup::File(path.clone()), move |repo| {
            repo.file_history(&oid, &path)
        });
    }

    pub(super) fn find_text(&mut self, text: &str) {
        let text = text.to_owned();
        self.look_up(Lookup::Text(text.clone()), move |repo| {
            repo.commits_changing(&text)
        });
    }

    /// Asks git in the background. The next key press stops waiting for the answer.
    fn look_up(
        &mut self,
        lookup: Lookup,
        ask: impl FnOnce(&Repo) -> anyhow::Result<Vec<FileCommit>> + Send + 'static,
    ) {
        self.awaiting = Some(lookup.clone());
        self.notice = Some("Searching the history…".into());
        let (repo, events) = (self.repo.clone(), self.events.clone());
        std::thread::spawn(move || {
            let found = ask(&repo).map_err(|e| e.to_string());
            let _ = events.send(Event::Found(lookup, found));
        });
    }

    pub(super) fn show_found(&mut self, lookup: Lookup, commits: Result<Vec<FileCommit>, String>) {
        if self.awaiting.as_ref() != Some(&lookup) {
            return;
        }
        self.awaiting = None;
        self.notice = None;
        let commits = match commits {
            Ok(commits) if commits.is_empty() => {
                self.notice = Some(match lookup {
                    Lookup::File(_) => "No commit has this file yet".into(),
                    Lookup::Text(text) => format!("No commit added or removed {text}"),
                });
                return;
            }
            Ok(commits) => commits,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        let items = commits.into_iter().map(|c| Item {
            label: c.subject,
            hint: format!("{} {}", c.author, c.date),
            action: match &lookup {
                Lookup::File(_) => Action::GotoFile(c.oid, c.path),
                Lookup::Text(text) => Action::GotoText(c.oid, c.path, text.clone()),
            },
        });
        let items = items.collect();
        let title = match &lookup {
            Lookup::File(path) => format!("History of {path}"),
            Lookup::Text(text) => format!("Changes of {text}"),
        };
        self.picker = Some(Picker::new(title, items));
    }

    pub(super) fn goto_file(&mut self, oid: String, path: String) {
        self.land_in(oid, Landing::File(path));
    }

    /// Goes to a change of `text`, and searches for it so that `n` finds the others.
    pub(super) fn goto_text(&mut self, oid: String, path: String, text: &str) {
        self.land_in(oid, Landing::Text(path, text.to_owned()));
        self.focus = Focus::Diff;
        self.search = Search {
            query: text.into(),
            in_diff: true,
            ..Search::default()
        };
        self.search.matches = self.find_matches();
    }

    fn land_in(&mut self, oid: String, landing: Landing) {
        self.remember();
        self.view = None;
        self.landing = Some((oid.clone(), landing));
        self.goto(oid);
        if self.target.is_none() {
            self.land();
        }
    }

    pub(super) fn ask_line(&mut self) {
        let Some(file) = self.file_or_ask("Go to a line in", Command::Line) else {
            return;
        };
        if let Some(detail) = self.loaded_detail() {
            let title = format!("Go to line in {}", detail.files[file].path);
            self.prompt = Some(Prompt::new(title, Question::Line));
        }
    }

    pub(super) fn goto_line(&mut self, text: &str) {
        let Ok(number) = text.parse::<u32>() else {
            self.notice = Some(format!("{text} is not a line number"));
            return;
        };
        let file = self.current_file().unwrap_or(0);
        let Some(detail) = self.loaded_detail().filter(|d| file < d.files.len()) else {
            return;
        };
        let deleted = detail.files[file].status == 'D';
        let mut numbered = detail.file_lines(file).filter_map(|i| {
            let line = &detail.lines[i];
            Some((i, if deleted { line.old } else { line.new }?))
        });
        let found = if self.view.as_ref().is_some_and(|v| v.key.contains(':')) {
            // A blame has every line, so a number past the end means the last one.
            numbered.take_while(|(_, n)| *n <= number.max(1)).last()
        } else {
            numbered.find(|(_, n)| *n == number)
        };
        let Some((line, _)) = found else {
            let notice = format!("Line {number} is not in this diff, press w for the whole file");
            self.notice = Some(notice);
            return;
        };
        self.remember();
        self.focus = Focus::Diff;
        self.show_line(line);
    }

    /// Shows who last changed each line of the file under the cursor.
    pub(super) fn blame(&mut self) {
        let Some(file) = self.file_or_ask("Blame", Command::Blame) else {
            return;
        };
        let Some(commit) = self.commits.get(self.selected).map(|c| c.oid.clone()) else {
            return;
        };
        let Some(detail) = self.loaded_detail() else {
            return;
        };
        // A comparison shows the files of its second commit.
        let shown = match self.view.as_ref().map(|v| v.key.as_str()) {
            Some(key) if key.contains(':') => {
                self.notice = Some("This is the blame already".into());
                return;
            }
            Some(key) => key.split_once("...").map_or(key, |(_, tip)| tip),
            None => commit.as_str(),
        };
        let change = &detail.files[file];
        let (revision, old_side) = match (shown, change.status) {
            (_, '?') | (WORKTREE | INDEX, 'A') => {
                self.notice = Some("No commit has this file yet".into());
                return;
            }
            (_, 'D') if self.view.is_some() => {
                self.notice = Some("This file was deleted".into());
                return;
            }
            (WORKTREE, 'D') | (INDEX, _) => ("HEAD".to_owned(), true),
            (WORKTREE, _) => (WORKTREE.to_owned(), false),
            (oid, 'D') => (format!("{oid}^"), true),
            (oid, _) => (oid.to_owned(), false),
        };
        let path = match change.sources.last() {
            Some(old) if old_side => old,
            _ => &change.sources[0],
        };
        let lines = detail.file_lines(file);
        let start = self.diff_cursor.max(lines.start);
        let mut below = detail.lines[start..lines.end.max(start)].iter();
        let line = below.find_map(|l| if old_side { l.old } else { l.new });
        let key = format!("{revision}:{path}");
        self.show_view(commit, key.clone());
        self.landing = line.map(|line| (key, Landing::Line(line)));
    }

    /// Goes to the commit that last changed the line under the cursor of a blame.
    pub(super) fn goto_origin(&mut self) -> bool {
        if self.focus != Focus::Diff || self.view.is_none() {
            return false;
        }
        let Some(detail) = self.loaded_detail() else {
            return false;
        };
        let line = detail.lines.get(self.diff_cursor);
        let Some(origin) = line.and_then(|l| l.origin.clone()) else {
            return false;
        };
        match &origin.oid {
            Some(oid) => self.goto_file(oid.clone(), origin.path.clone()),
            None => self.notice = Some("This line is not committed yet".into()),
        }
        true
    }

    fn show_view(&mut self, commit: String, key: String) {
        self.remember();
        self.view = Some(View { commit, key });
        self.focus = Focus::Diff;
        self.diff_anchor = None;
    }

    pub(super) fn pick_comparison(&mut self) {
        let (oid, short) = self.selected_revision();
        let oid = match self.repo.resolve_revision(&oid) {
            Ok(oid) => oid,
            Err(e) => {
                self.notice = Some(e.to_string());
                return;
            }
        };
        let refs = self.refs.all.iter().filter(|r| r.oid != oid);
        let mut items: Vec<Item> = refs
            .map(|r| Item {
                label: r.name.clone(),
                hint: r.kind.label().into(),
                action: Action::Compare(r.oid.clone(), oid.clone()),
            })
            .collect();
        let title = "Compare with a SHA, HEAD~3 or other commit";
        items.push(Item {
            label: "Another commit".into(),
            hint: String::new(),
            action: Action::Ask(Prompt::new(title, Question::Compare(oid.clone()))),
        });
        self.picker = Some(Picker::new(format!("Show what {short} adds to"), items));
    }

    pub(super) fn compare(&mut self, base: &str, tip: &str) {
        if let Some(commit) = self.commits.get(self.selected).map(|c| c.oid.clone()) {
            self.show_view(commit, format!("{base}...{tip}"));
        }
    }

    /// Chooses what the graph shows. HEAD is always in it.
    pub(super) fn pick_filter(&mut self) {
        let branch = self.refs.branch.as_deref().unwrap_or("HEAD");
        let mark = |on: bool| if on { "shown" } else { "" }.to_owned();
        let shown = self.filter.clone().unwrap_or_default();
        let mut items = vec![
            Item {
                label: "Everything".into(),
                hint: mark(self.filter.is_none()),
                action: Action::Filter(None),
            },
            Item {
                label: format!("Only {branch}"),
                hint: mark(self.filter.as_ref().is_some_and(Vec::is_empty)),
                action: Action::Filter(Some(Vec::new())),
            },
        ];
        items.extend(self.refs.all.iter().filter(|r| !r.current).map(|r| {
            let full = r.full_name();
            let on = shown.contains(&full);
            let mut next = shown.clone();
            if on {
                next.retain(|name| *name != full);
            } else {
                next.push(full);
            }
            Item {
                label: r.name.clone(),
                hint: if on {
                    mark(true)
                } else {
                    r.kind.label().into()
                },
                action: Action::Filter(Some(next)),
            }
        }));
        self.picker = Some(Picker::new(
            format!("Show with {branch} in the graph"),
            items,
        ));
    }

    pub(super) fn set_filter(&mut self, filter: Option<Vec<String>>) {
        self.notice = Some(match &filter {
            None => "Showing everything".into(),
            Some(names) if names.is_empty() => "Showing only the current branch".into(),
            Some(names) => format!("Showing {} more, press F to add or remove", names.len()),
        });
        self.filter = filter;
        self.reload();
    }

    pub(super) fn pick_web_page(&mut self) {
        let remotes = self.repo.remotes().unwrap_or_default();
        let upstream = self.refs.upstream.as_ref();
        let remote = match upstream.map(|u| &u.remote) {
            Some(remote) if remotes.contains(remote) => Some(remote),
            _ => remotes.iter().find(|r| *r == "origin").or(remotes.first()),
        };
        let Some(page) = remote.and_then(|r| self.repo.web_page(r)) else {
            self.notice = Some("No remote with a web page was found".into());
            return;
        };
        let mut options = Vec::new();
        if let Some(commit) = self.selected_commit() {
            options.push((
                format!("Commit {}", commit.short()),
                Action::Open(page.commit(&commit.oid)),
            ));
        }
        let pushed = upstream.and_then(|u| u.remote_ref.strip_prefix("refs/heads/"));
        if let Some(branch) = pushed.filter(|b| !matches!(*b, "main" | "master"))
            && let Some(url) = page.pull_request(branch)
        {
            options.push((format!("New pull request from {branch}"), Action::Open(url)));
        }
        options.push(("Repository".into(), Action::Open(page.url)));
        self.menu("Open in the browser".into(), options);
    }

    pub(super) fn pick_rename(&mut self) {
        self.pick_ref("Rename branch".into(), |r| {
            (r.kind == RefKind::Local).then(|| {
                let title = format!("New name of {}", r.name);
                let question = Question::BranchName(r.name.clone());
                Action::Ask(Prompt::new(title, question).with_text(&r.name))
            })
        });
    }

    pub(super) fn pick_worktree(&mut self) {
        let worktrees = match self.repo.worktrees() {
            Ok(worktrees) => worktrees,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let mut items: Vec<Item> = Vec::new();
        for (i, worktree) in worktrees.iter().enumerate() {
            let path = worktree.path.display().to_string();
            let branch = worktree.branch.as_deref().unwrap_or("detached");
            let mut options = vec![(
                "Switch to it".into(),
                Action::OpenWorktree(worktree.path.clone()),
            )];
            // Git never removes the main one.
            if i > 0 {
                let args = ["worktree", "remove", "--", &path];
                let remove = Operation::new(&args, format!("Removed {path}"));
                let remove = vec![("Delete its folder".into(), Action::Operate(remove))];
                let title = format!("Remove {path}?");
                options.push((
                    "Remove, keep the branch".into(),
                    Action::Menu(title, super::with_cancel(remove)),
                ));
            }
            items.push(Item {
                hint: if worktree.current {
                    format!("{branch}, open now")
                } else {
                    branch.into()
                },
                action: if worktree.current {
                    Action::Cancel
                } else {
                    Action::Menu(path.clone(), options)
                },
                label: path,
            });
        }
        let (oid, _) = self.selected_revision();
        let title = "Branch for the worktree, new or existing";
        items.push(Item {
            label: "Add a worktree".into(),
            hint: String::new(),
            action: Action::Ask(Prompt::new(title, Question::WorktreeBranch(oid))),
        });
        self.picker = Some(Picker::new("Worktrees", items));
    }

    pub(super) fn ask_worktree_path(&mut self, branch: &str, oid: String) {
        let root = self.repo.root();
        let name = root.file_name().unwrap_or(root.as_os_str());
        let path = format!("../{}-{}", name.to_string_lossy(), branch.replace('/', "-"));
        let question = Question::WorktreePath(branch.to_owned(), oid);
        let prompt = Prompt::new(format!("Folder for {branch}"), question);
        self.prompt = Some(prompt.with_text(&path));
    }

    pub(super) fn add_worktree(&self, branch: &str, oid: &str, path: &str) -> Operation {
        let done = format!("Added a worktree for {branch}");
        let mut local = self.refs.all.iter().filter(|r| r.kind == RefKind::Local);
        if local.any(|r| r.name == branch) {
            Operation::new(&["worktree", "add", "--", path, branch], done)
        } else {
            let args = [
                "worktree",
                "add",
                "--no-track",
                "-b",
                branch,
                "--",
                path,
                oid,
            ];
            Operation::new(&args, done)
        }
    }

    /// Starts over in another worktree.
    pub(super) fn open_worktree(&mut self, path: &Path) {
        if self.busy || self.running {
            self.notice = Some("Wait for the last change to finish".into());
            return;
        }
        let repo = match Repo::open(path) {
            Ok(repo) => repo,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        // Results for the old worktree carry lower numbers, so they are dropped.
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let epoch = self.epoch.load(Ordering::Relaxed) + 1;
        let mut next = App::new(repo, self.events.clone());
        next.generation.store(generation, Ordering::Relaxed);
        next.epoch.store(epoch, Ordering::Relaxed);
        next.compact = self.compact;
        next.graph_only = self.graph_only;
        next.split = self.split;
        next.side_by_side = self.side_by_side;
        next.areas = std::mem::take(&mut self.areas);
        next.notice = Some(format!("Switched to {}", path.display()));
        *self = next;
        self.reload();
    }
}
