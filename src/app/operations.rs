//! Commands that change the repository, and the menus that lead to them.

use super::{Action, App, Command, Event, Focus, Item, Picker};
use crate::git::{Change, INDEX, Operation, Ref, RefKind};

impl App {
    /// Starts an operation, or hands it to the main loop if it needs the terminal.
    pub(super) fn operate(&mut self, operation: Operation) {
        if self.busy || self.running {
            self.notice = Some("Wait for the last change to finish".into());
        } else if operation.terminal {
            self.terminal = Some(operation);
        } else {
            self.running = true;
            let (repo, events) = (self.repo.clone(), self.events.clone());
            std::thread::spawn(move || {
                let result = repo.run(&operation).map_err(|e| e.to_string());
                let _ = events.send(Event::Finished(operation, result));
            });
        }
    }

    /// Offers refs that `action` accepts, the ones on the selected commit first.
    fn pick_ref(&mut self, title: String, action: impl Fn(&Ref) -> Option<Action>) {
        let selected = self.commits.get(self.selected).map(|c| &c.oid);
        let mut refs: Vec<&Ref> = self.refs.all.iter().collect();
        refs.sort_by_key(|r| Some(&r.oid) != selected);
        let items: Vec<Item> = refs
            .into_iter()
            .filter_map(|r| {
                Some(Item {
                    label: r.name.clone(),
                    hint: match r.kind {
                        RefKind::Local => "branch",
                        RefKind::Remote => "remote",
                        RefKind::Tag => "tag",
                    }
                    .into(),
                    action: action(r)?,
                })
            })
            .collect();
        if items.is_empty() {
            self.notice = Some("There are no other branches".into());
        } else {
            self.picker = Some(Picker::new(title, items));
        }
    }

    pub(super) fn pick_checkout(&mut self) {
        let all = self.refs.all.iter();
        let local: Vec<String> = all
            .filter(|r| r.kind == RefKind::Local)
            .map(|r| r.name.clone())
            .collect();
        self.pick_ref("Check out".into(), |r| {
            let done = format!("Checked out {}", r.name);
            let operation = match r.kind {
                RefKind::Local if r.current => return None,
                RefKind::Local => Operation::new(&["switch", &r.name], done),
                RefKind::Remote => {
                    // Its local branch is already in the list.
                    let (_, name) = r.name.split_once('/')?;
                    if local.iter().any(|l| l == name) {
                        return None;
                    }
                    Operation::new(&["switch", "--track", &r.name], done)
                }
                RefKind::Tag => {
                    let tag = format!("refs/tags/{}", r.name);
                    Operation::new(&["switch", "--detach", &tag], done)
                }
            };
            Some(Action::Operate(operation.moving_head()))
        });
    }

    pub(super) fn pick_merge(&mut self) {
        let into = self.refs.branch.as_deref().unwrap_or("HEAD");
        let names: Vec<String> = self.refs.all.iter().map(|r| r.name.clone()).collect();
        self.pick_ref(format!("Merge into {into}"), |r| {
            if r.current {
                return None;
            }
            // The short name reads better in the merge message, but has to be unique.
            let name = match r.kind {
                _ if names.iter().filter(|n| **n == r.name).count() < 2 => r.name.clone(),
                RefKind::Local => format!("refs/heads/{}", r.name),
                RefKind::Remote => format!("refs/remotes/{}", r.name),
                RefKind::Tag => format!("refs/tags/{}", r.name),
            };
            let merge =
                Operation::new(&["merge", "--no-edit", &name], format!("Merged {}", r.name));
            Some(Action::Operate(merge.in_terminal().moving_head()))
        });
    }

    pub(super) fn pick_deletion(&mut self) {
        self.pick_ref("Delete branch".into(), |r| {
            if r.current || r.kind != RefKind::Local {
                return None;
            }
            let revision = format!("refs/heads/{}", r.name);
            let delete = |flag: &str| {
                let args = ["branch", flag, "--", &r.name];
                let delete = Operation::new(&args, format!("Deleted {}", r.name));
                Action::Operate(delete.expecting(&revision, &r.oid))
            };
            let options = vec![
                ("Cancel".into(), Action::Cancel),
                ("Delete if it is merged".into(), delete("-d")),
                ("Delete even if commits are lost".into(), delete("-D")),
            ];
            Some(Action::Menu(format!("Delete {}?", r.name), options))
        });
    }

    pub(super) fn cherry_pick(&mut self) {
        let commit = self.commits.get(self.selected);
        let Some(commit) = commit.filter(|c| !c.is_local_changes()) else {
            self.notice = Some("Select a commit first".into());
            return;
        };
        let mut args = vec!["cherry-pick"];
        if commit.parents.len() > 1 {
            args.extend(["-m", "1"]);
        }
        args.push(&commit.oid);
        let pick = Operation::new(&args, format!("Picked {}", &commit.oid[..10]));
        self.operate(pick.in_terminal().moving_head());
    }

    pub(super) fn pick_stash(&mut self) {
        let stashes = match self.repo.stashes() {
            Ok(stashes) if stashes.is_empty() => {
                self.notice = Some("There are no stashes".into());
                return;
            }
            Ok(stashes) => stashes,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let options = stashes.into_iter().enumerate().map(|(i, stash)| {
            let revision = format!("stash@{{{i}}}");
            let run = |args: &[&str], done: &str| {
                let args = [&["stash"], args, &[&revision]].concat();
                Action::Operate(Operation::new(&args, done).expecting(&revision, &stash.oid))
            };
            let drop = vec![
                ("Cancel".into(), Action::Cancel),
                (
                    "Drop it for good".into(),
                    run(&["drop"], "Dropped the stash"),
                ),
            ];
            let options = vec![
                (
                    "Pop: apply and remove".into(),
                    run(&["pop"], "Popped the stash"),
                ),
                (
                    "Apply and keep".into(),
                    run(&["apply"], "Applied the stash"),
                ),
                ("Drop".into(), Action::Menu("Drop this stash?".into(), drop)),
            ];
            let menu = Action::Menu(stash.message.clone(), options);
            (stash.message.clone(), menu)
        });
        let options = options.collect();
        self.menu("Stashes".into(), options);
    }

    pub(super) fn pull(&mut self) {
        let Some(upstream) = &self.refs.upstream else {
            self.notice = Some("This branch has no upstream to pull from".into());
            return;
        };
        let pull = |args: &[&str]| {
            let args = [&["pull"], args].concat();
            Operation::new(&args, format!("Pulled {}", upstream.name))
                .in_terminal()
                .moving_head()
        };
        if upstream.ahead == 0 || upstream.behind == 0 {
            let pull = pull(&[]);
            self.operate(pull);
            return;
        }
        let title = format!("{} has diverged", upstream.name);
        let options = vec![
            (
                "Merge it into this branch".into(),
                Action::Operate(pull(&["--no-rebase", "--no-edit"])),
            ),
            (
                format!("Rebase {} local commits onto it", upstream.ahead),
                Action::Operate(pull(&["--rebase"])),
            ),
        ];
        self.menu(title, options);
    }

    pub(super) fn push(&mut self) {
        let Some(branch) = self.refs.branch.clone() else {
            self.notice = Some("Check out a branch first".into());
            return;
        };
        let done = format!("Pushed {branch}");
        let Some(upstream) = &self.refs.upstream else {
            self.publish(&branch);
            return;
        };
        let push = Operation::new(&["push"], &done).in_terminal();
        if upstream.ahead == 0 || upstream.behind == 0 || !upstream.pushes_here {
            self.operate(push);
            return;
        }
        // Only overwrites the commits counted here, never newer ones.
        let lease = format!(
            "--force-with-lease={}:{}",
            upstream.remote_ref, upstream.oid
        );
        let refspec = format!("refs/heads/{branch}:{}", upstream.remote_ref);
        let force = Operation::new(&["push", &lease, &upstream.remote, &refspec], done);
        let title = format!("{} has diverged", upstream.name);
        let options = vec![
            ("Cancel".into(), Action::Cancel),
            ("Pull first".into(), Action::Run(Command::Pull)),
            (
                format!("Force push, remove {} remote commits", upstream.behind),
                Action::Operate(force.in_terminal()),
            ),
        ];
        self.menu(title, options);
    }

    /// Pushes a branch for the first time.
    fn publish(&mut self, branch: &str) {
        let remotes = self.repo.remotes().unwrap_or_default();
        let publish = |remote: &str| {
            let full = format!("refs/heads/{branch}");
            let args = ["push", "--set-upstream", remote, &full];
            Operation::new(&args, format!("Published {branch} to {remote}")).in_terminal()
        };
        match &remotes[..] {
            [] => self.notice = Some("This repository has no remote".into()),
            [remote] => self.operate(publish(remote)),
            _ => {
                let options = remotes.iter();
                let options = options.map(|r| (r.clone(), Action::Operate(publish(r))));
                self.menu(format!("Publish {branch} to"), options.collect());
            }
        }
    }

    /// Stages what has the focus: everything, a file, a hunk or the selected lines.
    pub(super) fn stage(&mut self) {
        if !self.local_selected() {
            self.notice = Some("Select the uncommitted or staged changes first".into());
            return;
        }
        if self.busy || self.running {
            return;
        }
        let unstage = self.commits[self.selected].oid == INDEX;
        match self.stage_target(unstage) {
            Ok(change) => {
                self.busy = true;
                self.error = None;
                let (repo, events) = (self.repo.clone(), self.events.clone());
                std::thread::spawn(move || {
                    let result = repo.change(unstage, &change).map_err(|e| e.to_string());
                    let _ = events.send(Event::Changed(result));
                });
            }
            Err(reason) => self.notice = Some(reason),
        }
    }

    fn stage_target(&self, unstage: bool) -> Result<Change, String> {
        let detail = self.loaded_detail().ok_or("The diff is still loading")?;
        if self.focus == Focus::Graph {
            if detail.files.iter().any(|f| f.status == 'U') {
                return Err("Stage conflicted files one by one".into());
            }
            return Ok(Change::All);
        }
        let file = self.current_file().ok_or("Select a file first")?;
        let whole = Change::Paths(detail.files[file].sources.clone());
        if self.focus == Focus::Files {
            return Ok(whole);
        }
        let lines = match self.line_selection() {
            Some((first, last)) => {
                if !detail.file_lines(file).contains(&first)
                    || !detail.file_lines(file).contains(&last)
                {
                    return Err("Select lines in one file at a time".into());
                }
                first..last + 1
            }
            None => match detail.hunk_lines(file, self.diff_cursor) {
                Some(hunk) => hunk,
                None => return Ok(whole),
            },
        };
        let change = detail.select(file, lines, unstage);
        change.map_err(|e| e.to_string())
    }
}
