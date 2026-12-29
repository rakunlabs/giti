//! Commands that change the repository, and the menus that lead to them.

use super::{Action, App, Command, Event, Focus, Item, Picker, Prompt, Question, with_cancel};
use crate::git::{
    Change, GPG_SIGN, INDEX, Operation, Ref, RefKind, Remote, Repo, Resolution, SIGN_OFF, Side,
};

impl App {
    /// Starts an operation, or hands it to the main loop if it needs the terminal.
    pub(super) fn operate(&mut self, operation: Operation) {
        if self.busy || self.running {
            self.notice = Some("Wait for the last change to finish".into());
        } else if operation.terminal {
            match self.repo.check(&operation) {
                Ok(()) => self.terminal = Some(operation),
                Err(e) => self.error = Some(e.to_string()),
            }
        } else {
            self.running = true;
            let (repo, events) = (self.repo.clone(), self.events.clone());
            std::thread::spawn(move || {
                let _lock = repo.lock();
                let result = repo.run(&operation).map_err(|e| e.to_string());
                let _ = events.send(Event::Finished(operation, result));
            });
        }
    }

    /// Acts on what was typed into a prompt.
    pub(super) fn answer(&mut self, question: Question, text: &str) {
        let operation = match question {
            Question::Branch(oid) => {
                let args = ["switch", "--no-track", "-c", text, &oid];
                Operation::new(&args, format!("Created {text}")).moving_head()
            }
            Question::StashMessage => {
                let mut args = vec!["stash", "push", "--include-untracked"];
                if !text.is_empty() {
                    args.extend(["-m", text]);
                }
                Operation::new(&args, "Stashed all changes").moving_head()
            }
            Question::Tag(oid) => {
                let title = format!("Message for {text} (optional)");
                let question = Question::TagMessage(text.to_owned(), oid);
                self.prompt = Some(Prompt::new(title, question));
                return;
            }
            Question::TagMessage(name, oid) => {
                let done = format!("Created tag {name}");
                if text.is_empty() {
                    Operation::new(&["tag", "--no-sign", "--", &name, &oid], done)
                } else {
                    Operation::new(&["tag", "-m", text, "--", &name, &oid], done).in_terminal()
                }
            }
            Question::Remote => {
                let title = format!("URL of {text}");
                let question = Question::NewRemoteUrl(text.to_owned());
                self.prompt = Some(Prompt::new(title, question));
                return;
            }
            Question::NewRemoteUrl(name) => {
                let args = ["remote", "add", "--", &name, text];
                Operation::new(&args, format!("Added {name}, press f to fetch"))
            }
            Question::RemoteUrl(name) => {
                let args = ["remote", "set-url", "--", &name, text];
                Operation::new(&args, format!("{name} now points to {text}"))
            }
            Question::RemotePushUrl(name) => {
                let args = ["remote", "set-url", "--push", "--", &name, text];
                Operation::new(&args, format!("{name} now pushes to {text}"))
            }
            Question::RemoteName(name) => {
                let args = ["remote", "rename", "--", &name, text];
                Operation::new(&args, format!("Renamed {name} to {text}"))
            }
            Question::Line => {
                self.goto_line(text);
                return;
            }
            Question::Find => {
                self.find_text(text);
                return;
            }
            Question::BranchName(name) => {
                let args = ["branch", "-m", "--", &name, text];
                Operation::new(&args, format!("Renamed {name} to {text}"))
            }
            Question::Compare(oid) => {
                match self.repo.resolve_revision(text) {
                    Ok(base) => self.compare(&base, &oid),
                    Err(e) => self.notice = Some(e.to_string()),
                }
                return;
            }
            Question::WorktreeBranch(oid) => {
                self.ask_worktree_path(text, oid);
                return;
            }
            Question::WorktreePath(branch, oid) => self.add_worktree(&branch, &oid, text),
        };
        self.operate(operation);
    }

    pub(super) fn commit_staged(&mut self) {
        // Finishing a merge can need a commit without any changes.
        if self.status.staged == 0 && self.refs.unfinished.is_none() {
            self.notice = Some("Nothing is staged, press s on a change first".into());
            return;
        }
        let args = self.signing_off(&["commit"]);
        let commit = Operation::new(&args, "Committed");
        self.operate(commit.in_terminal().moving_head());
    }

    /// Adds the option for a Signed-off-by line, if the user wants one.
    pub(super) fn signing_off<'a>(&self, args: &[&'a str]) -> Vec<&'a str> {
        let mut args = args.to_vec();
        if self.repo.signs_off() {
            args.push("--signoff");
        }
        args
    }

    /// Shows how commits are signed, and offers to change it.
    pub(super) fn pick_signing(&mut self) {
        let settings = [
            ("Sign with GPG (-S)", GPG_SIGN, self.repo.signs()),
            ("Add Signed-off-by (-s)", SIGN_OFF, self.repo.signs_off()),
        ];
        let items = settings.map(|(label, name, on)| {
            let turn = if on { "Turn off" } else { "Turn on" };
            let options = vec![
                (
                    format!("{turn} in this repository"),
                    Action::Set(name, !on, false),
                ),
                (
                    format!("{turn} in all repositories"),
                    Action::Set(name, !on, true),
                ),
            ];
            Item {
                label: label.into(),
                hint: if on { "on" } else { "off" }.into(),
                action: Action::Menu(label.into(), options),
            }
        });
        self.picker = Some(Picker::new("Commits made in giti", items.into()));
    }

    pub(super) fn set(&mut self, name: &'static str, on: bool, everywhere: bool) {
        if let Err(e) = self.repo.set(name, on, everywhere) {
            self.error = Some(e.to_string());
            return;
        }
        let what = if name == GPG_SIGN {
            "GPG signing"
        } else {
            "Sign-off"
        };
        let state = if on { "on" } else { "off" };
        let place = if everywhere {
            "in all repositories"
        } else {
            "in this repository"
        };
        self.notice = Some(format!("{what} is {state} {place}"));
    }

    pub(super) fn amend(&mut self) {
        if self.refs.head.is_none() {
            self.notice = Some("There is no commit to amend".into());
            return;
        }
        let args = self.signing_off(&["commit", "--amend"]);
        let amend = Operation::new(&args, "Amended the last commit");
        let amend = amend.in_terminal().moving_head();
        match self.rewriting(1, amend) {
            Action::Menu(title, options) => self.menu(title, options),
            Action::Operate(amend) => self.operate(amend),
            _ => {}
        }
    }

    /// The command that is in progress, or a notice that there is none.
    fn unfinished(&mut self) -> Option<&'static str> {
        if self.refs.unfinished.is_none() {
            self.notice = Some("No merge or rebase is in progress".into());
        }
        self.refs.unfinished
    }

    pub(super) fn continue_unfinished(&mut self) {
        if let Some(name) = self.unfinished() {
            let next = Operation::new(&[name, "--continue"], format!("Continued {name}"));
            self.operate(next.in_terminal().moving_head());
        }
    }

    pub(super) fn abort_unfinished(&mut self) {
        if let Some(name) = self.unfinished() {
            let abort = Operation::new(&[name, "--abort"], format!("Aborted {name}"));
            let label = format!("Abort {name} and lose its changes");
            let options = vec![(label, Action::Operate(abort.moving_head()))];
            self.confirm(format!("Abort {name}?"), options);
        }
    }

    /// Offers refs that `action` accepts, the ones on the selected commit first.
    pub(super) fn pick_ref(&mut self, title: String, action: impl Fn(&Ref) -> Option<Action>) {
        let selected = self.commits.get(self.selected).map(|c| &c.oid);
        let mut refs: Vec<&Ref> = self.refs.all.iter().collect();
        refs.sort_by_key(|r| Some(&r.oid) != selected);
        let items: Vec<Item> = refs
            .into_iter()
            .filter_map(|r| {
                Some(Item {
                    label: r.name.clone(),
                    hint: r.kind.label().into(),
                    action: action(r)?,
                })
            })
            .collect();
        if items.is_empty() {
            self.notice = Some("There are no branches or tags to choose from".into());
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
        let remotes = self.repo.remotes().unwrap_or_default();
        self.pick_ref("Check out".into(), |r| {
            let done = format!("Checked out {}", r.name);
            let operation = match r.kind {
                RefKind::Local if r.current => return None,
                RefKind::Local => Operation::new(&["switch", &r.name], done),
                RefKind::Remote => {
                    // Its local branch is already in the list.
                    let (_, name) = split_remote(&remotes, &r.name)?;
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
        let merge = self.signing_off(&["merge", "--no-edit"]);
        self.pick_ref(format!("Merge into {into}"), |r| {
            if r.current {
                return None;
            }
            // The short name reads better in the merge message, but has to be unique.
            let name = if names.iter().filter(|n| **n == r.name).count() < 2 {
                r.name.clone()
            } else {
                r.full_name()
            };
            let args = [&merge[..], &[&name]].concat();
            let merge = Operation::new(&args, format!("Merged {}", r.name));
            Some(Action::Operate(merge.in_terminal().moving_head()))
        });
    }

    pub(super) fn pick_rebase(&mut self) {
        let Some(branch) = self.refs.branch.clone() else {
            self.notice = Some("Check out a branch first".into());
            return;
        };
        self.pick_ref(format!("Rebase {branch} onto"), |r| {
            if r.current {
                return None;
            }
            let done = format!("Rebased {branch} onto {}", r.name);
            let rebase = Operation::new(&["rebase", &r.full_name()], done);
            Some(Action::Operate(rebase.in_terminal().moving_head()))
        });
    }

    pub(super) fn pick_deletion(&mut self) {
        let remotes = self.repo.remotes().unwrap_or_default();
        self.pick_ref("Delete".into(), |r| {
            if r.current {
                return None;
            }
            let mut options = Vec::new();
            match r.kind {
                RefKind::Local => {
                    let revision = format!("refs/heads/{}", r.name);
                    let delete = |flag: &str| {
                        let args = ["branch", flag, "--", &r.name];
                        let delete = Operation::new(&args, format!("Deleted {}", r.name));
                        Action::Operate(delete.expecting(&revision, &r.oid))
                    };
                    options.push(("Delete if it is merged".into(), delete("-d")));
                    options.push(("Delete even if commits are lost".into(), delete("-D")));
                }
                RefKind::Remote => {
                    let (remote, name) = split_remote(&remotes, &r.name)?;
                    // Fails if someone has pushed to it since the last fetch.
                    let lease = format!("--force-with-lease=refs/heads/{name}:{}", r.oid);
                    let refspec = format!(":refs/heads/{name}");
                    let args = ["push", &lease, remote, &refspec];
                    let delete = Operation::new(&args, format!("Deleted {}", r.name));
                    options.push((
                        format!("Delete it on {remote} for everyone"),
                        Action::Operate(delete.in_terminal()),
                    ));
                }
                RefKind::Tag => {
                    let args = ["tag", "-d", "--", &r.name];
                    let delete = Operation::new(&args, format!("Deleted tag {}", r.name));
                    let revision = format!("refs/tags/{}^{{}}", r.name);
                    options.push((
                        "Delete it here".into(),
                        Action::Operate(delete.expecting(&revision, &r.oid)),
                    ));
                    for remote in &remotes {
                        let refspec = format!(":refs/tags/{}", r.name);
                        let done = format!("Deleted tag {} on {remote}", r.name);
                        let delete = Operation::new(&["push", remote, &refspec], done);
                        options.push((
                            format!("Delete it on {remote} for everyone"),
                            Action::Operate(delete.in_terminal()),
                        ));
                    }
                }
            }
            Some(Action::Menu(
                format!("Delete {}?", r.name),
                with_cancel(options),
            ))
        });
    }

    pub(super) fn pick_tag_to_push(&mut self) {
        let remotes = self.repo.remotes().unwrap_or_default();
        if remotes.is_empty() {
            self.notice = Some("This repository has no remote".into());
            return;
        }
        self.pick_ref("Push tag".into(), |r| {
            if r.kind != RefKind::Tag {
                return None;
            }
            let push = |remote: &String| {
                let full = format!("refs/tags/{}", r.name);
                let done = format!("Pushed tag {} to {remote}", r.name);
                Action::Operate(Operation::new(&["push", remote, &full], done).in_terminal())
            };
            if let [remote] = &remotes[..] {
                return Some(push(remote));
            }
            let options = remotes.iter().map(|r| (r.clone(), push(r))).collect();
            Some(Action::Menu(format!("Push {} to", r.name), options))
        });
    }

    pub(super) fn cherry_pick(&mut self) {
        let Some(commit) = self.selected_commit() else {
            self.notice = Some("Select a commit first".into());
            return;
        };
        let mut args = vec!["cherry-pick"];
        if commit.parents.len() > 1 {
            args.extend(["-m", "1"]);
        }
        args.push(&commit.oid);
        let pick = Operation::new(&args, format!("Picked {}", commit.short()));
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
            let drop = with_cancel(vec![(
                "Drop it for good".into(),
                run(&["drop"], "Dropped the stash"),
            )]);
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
            ("Pull first".into(), Action::Run(Command::Pull)),
            (
                format!("Force push, remove {} remote commits", upstream.behind),
                Action::Operate(force.in_terminal()),
            ),
        ];
        self.confirm(title, options);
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

    /// Shows where the remotes point, and the ways to change them.
    pub(super) fn pick_remote(&mut self) {
        let remotes = match self.repo.remote_urls() {
            Ok(remotes) => remotes,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let width = remotes.iter().map(|r| r.name.chars().count()).max();
        let width = width.unwrap_or(0);
        let mut items: Vec<Item> = remotes
            .iter()
            .map(|r| Item {
                label: format!("{:width$}  {}", r.name, r.url),
                hint: match &self.refs.upstream {
                    Some(upstream) if upstream.remote == r.name => "upstream",
                    _ if r.push_url.is_some() => "own push URL",
                    _ => "",
                }
                .into(),
                action: remote_menu(r),
            })
            .collect();
        items.push(Item {
            label: "Add a remote".into(),
            hint: String::new(),
            action: Action::Ask(Prompt::new("Name of the new remote", Question::Remote)),
        });
        self.picker = Some(Picker::new("Remotes", items));
    }

    /// Shows which remote branch the current one follows, and offers others.
    pub(super) fn pick_upstream(&mut self) {
        let Some(branch) = self.refs.branch.clone() else {
            self.notice = Some("Check out a branch first".into());
            return;
        };
        let upstream = self.refs.upstream.as_ref().map(|u| u.name.clone());
        let missing = self.refs.missing_upstream.clone();
        let title = match (&upstream, &missing) {
            (Some(name), _) => format!("{branch} follows {name}"),
            (None, Some(name)) => format!("{branch} follows {name}, which is missing"),
            (None, None) => format!("{branch} has no upstream"),
        };
        let remotes = self.repo.remotes().unwrap_or_default();
        let all = self.refs.all.iter();
        let mut refs: Vec<&Ref> = all.filter(|r| r.kind == RefKind::Remote).collect();
        // The current one comes first, then branches with the same name.
        refs.sort_by_key(|r| {
            let same = split_remote(&remotes, &r.name).is_some_and(|(_, name)| name == branch);
            (Some(&r.name) != upstream.as_ref(), !same)
        });
        let mut items: Vec<Item> = refs
            .into_iter()
            .map(|r| {
                let current = Some(&r.name) == upstream.as_ref();
                let to = format!("--set-upstream-to=refs/remotes/{}", r.name);
                let done = format!("{branch} now follows {}", r.name);
                Item {
                    label: r.name.clone(),
                    hint: if current { "current" } else { "" }.into(),
                    action: if current {
                        Action::Cancel
                    } else {
                        Action::Operate(Operation::new(&["branch", &to, &branch], done))
                    },
                }
            })
            .collect();
        if upstream.is_some() || missing.is_some() {
            let done = format!("{branch} has no upstream now");
            let unset = Operation::new(&["branch", "--unset-upstream", &branch], done);
            items.push(Item {
                label: "Remove the upstream setting".into(),
                hint: String::new(),
                action: Action::Operate(unset),
            });
        }
        if items.is_empty() {
            self.notice = Some(format!("{title}, press P to publish it"));
        } else {
            self.picker = Some(Picker::new(title, items));
        }
    }

    /// Stages what has the focus: everything, a file, a hunk or the selected lines.
    pub(super) fn stage(&mut self) {
        if self.view.is_some() || !self.local_selected() {
            self.notice = Some("Select the uncommitted or staged changes first".into());
            return;
        }
        if self.busy || self.running {
            return;
        }
        let unstage = self.commits[self.selected].oid == INDEX;
        match self.stage_target(unstage) {
            Ok(change) => {
                self.change_files(move |repo| repo.change(unstage, &change));
            }
            Err(reason) => self.notice = Some(reason),
        }
    }

    /// Changes the index or the working tree in the background.
    pub(super) fn change_files(
        &mut self,
        change: impl FnOnce(&Repo) -> anyhow::Result<()> + Send + 'static,
    ) {
        self.running = true;
        self.error = None;
        let (repo, events) = (self.repo.clone(), self.events.clone());
        std::thread::spawn(move || {
            let _lock = repo.lock();
            let result = change(&repo).map_err(|e| e.to_string());
            let _ = events.send(Event::Changed(result));
        });
    }

    pub(super) fn resolve(&mut self, path: String, resolution: Resolution) {
        if self.busy || self.running {
            self.notice = Some("Wait for the last change to finish".into());
        } else {
            self.change_files(move |repo| repo.resolve(&path, &resolution));
        }
    }

    /// Offers the ways to resolve the conflict at the cursor, or the next one.
    pub(super) fn pick_resolution(&mut self) {
        match self.resolutions() {
            Ok((title, options)) => self.menu(title, options),
            Err(reason) => self.notice = Some(reason),
        }
    }

    fn resolutions(&mut self) -> Result<(String, Vec<(String, Action)>), String> {
        if self.view.is_some() || !self.local_selected() {
            return Err("Select the uncommitted changes first".into());
        }
        let staged = self.commits[self.selected].oid == INDEX;
        let current = self.current_file();
        let detail = self.loaded_detail().ok_or("The diff is still loading")?;
        if staged {
            let path = current.map(|i| detail.files[i].sources[0].clone());
            let path = path.filter(|p| self.repo.can_reopen(p));
            let path = path.ok_or("This file had no conflict that can be brought back")?;
            let title = format!("Resolve {path} again?");
            let reopen = Action::Resolve(path, Resolution::Reopen);
            let options = vec![("Bring the conflict back, lose edits".into(), reopen)];
            return Ok((title, with_cancel(options)));
        }

        let is_conflict = |i: &usize| detail.files[*i].status == 'U';
        let here = current.filter(is_conflict);
        let file = here.or_else(|| (0..detail.files.len()).find(is_conflict));
        let file = file.ok_or("There are no conflicts")?;
        let path = detail.files[file].sources[0].clone();
        let line = here.and_then(|file| {
            let end = detail.file_lines(file).end;
            let mut below = detail.lines[self.diff_cursor..end].iter();
            below.find_map(|l| l.new)
        });
        if here.is_none() {
            self.show_file(file);
        }

        let conflict = self.repo.conflict(&path).map_err(|e| e.to_string())?;
        let act = |resolution| Action::Resolve(path.clone(), resolution);
        let mut options = Vec::new();
        if !(conflict.ours && conflict.theirs) {
            if conflict.ours || conflict.theirs {
                let side = if conflict.ours {
                    Side::Ours
                } else {
                    Side::Theirs
                };
                options.push(("Keep the file".into(), act(Resolution::File(side))));
            }
            let side = if conflict.ours {
                Side::Theirs
            } else {
                Side::Ours
            };
            options.push(("Delete the file".into(), act(Resolution::File(side))));
            return Ok((format!("{path} was deleted on one side"), options));
        }

        let blocks = &conflict.blocks;
        let next = blocks
            .iter()
            .position(|b| line.is_some_and(|line| *b.lines.end() >= line))
            .unwrap_or(0);
        let name = |label: Option<&String>, fallback: &str| match label {
            Some(label) if !label.is_empty() => label.clone(),
            _ => fallback.to_owned(),
        };
        let ours = name(blocks.get(next).map(|b| &b.ours), "HEAD");
        let theirs = name(blocks.get(next).map(|b| &b.theirs), "the other side");
        if let Some(block) = blocks.get(next).filter(|b| b.sides.is_some()) {
            let keep = |side| act(Resolution::Block(block.clone(), side));
            options.push((format!("Keep {ours}"), keep(Side::Ours)));
            options.push((format!("Keep {theirs}"), keep(Side::Theirs)));
            options.push((format!("Keep both, {ours} first"), keep(Side::Both)));
        }
        let whole = |side| act(Resolution::File(side));
        options.push((format!("Whole file from {ours}"), whole(Side::Ours)));
        options.push((format!("Whole file from {theirs}"), whole(Side::Theirs)));
        options.push(("Stage the file as it is".into(), act(Resolution::Mark)));
        options.push((
            "Start this file over, lose edits".into(),
            act(Resolution::Reopen),
        ));
        let title = match blocks.get(next) {
            Some(block) if block.sides.is_none() => {
                format!("Line {} needs an editor: {path}", block.lines.start())
            }
            Some(_) => format!("Conflict {} of {} in {path}", next + 1, blocks.len()),
            None => format!("Conflict in {path}"),
        };
        Ok((title, options))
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
        if detail.files[file].status == 'U' {
            let conflict = self.repo.conflict(&detail.files[file].sources[0]);
            let conflict = conflict.map_err(|e| e.to_string())?;
            if !conflict.blocks.is_empty() || !conflict.ours || !conflict.theirs {
                return Err("This file still has conflicts, press x to resolve them".into());
            }
            return Ok(whole);
        }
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

fn remote_menu(remote: &Remote) -> Action {
    let name = &remote.name;
    let ask = |title: String, question, text: &str| {
        Action::Ask(Prompt::new(title, question).with_text(text))
    };
    let mut options = vec![(
        "Change URL".into(),
        ask(
            format!("New URL of {name}"),
            Question::RemoteUrl(name.clone()),
            &remote.url,
        ),
    )];
    if let Some(url) = &remote.push_url {
        options.push((
            format!("Change push URL {url}"),
            ask(
                format!("New push URL of {name}"),
                Question::RemotePushUrl(name.clone()),
                url,
            ),
        ));
    }
    options.push((
        "Rename".into(),
        ask(
            format!("New name of {name}"),
            Question::RemoteName(name.clone()),
            name,
        ),
    ));
    options.push(("Copy URL".into(), Action::Copy(remote.url.clone())));
    let remove = Operation::new(&["remote", "remove", "--", name], format!("Removed {name}"));
    let remove = with_cancel(vec![(
        "Remove it and its branches from here".into(),
        Action::Operate(remove),
    )]);
    options.push((
        "Remove".into(),
        Action::Menu(format!("Remove {name}?"), remove),
    ));
    Action::Menu(format!("{name}  {}", remote.url), options)
}

/// Splits `origin/feat/x` into the remote and its branch. Remote names can have slashes too.
pub(super) fn split_remote<'a>(remotes: &'a [String], name: &'a str) -> Option<(&'a str, &'a str)> {
    let matches = remotes.iter().filter_map(|remote| {
        let branch = name.strip_prefix(remote.as_str())?.strip_prefix('/')?;
        Some((remote.as_str(), branch))
    });
    matches.max_by_key(|(remote, _)| remote.len())
}
