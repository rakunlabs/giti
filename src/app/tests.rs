use super::operations::split_remote;
use super::*;
use crate::git::LineKind;
use crossterm::event::KeyCode;
use std::path::Path;
use std::process::Command as Process;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Process::new("git").arg("-C").arg(dir).args(args).output();
    let output = output.unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", text]);
}

/// Runs the app against a clone in `work` of the bare repository `origin`.
struct Session {
    app: App,
    events: Receiver<Event>,
    root: tempfile::TempDir,
}

impl Session {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        git(
            root.path(),
            &["init", "-q", "--bare", "-b", "main", "origin"],
        );
        git(root.path(), &["init", "-q", "-b", "main", "work"]);
        for (key, value) in [
            ("user.name", "Ada"),
            ("user.email", "ada@example.com"),
            ("commit.gpgSign", "false"),
            ("core.hooksPath", "/dev/null"),
            ("core.editor", "true"),
            ("core.autocrlf", "false"),
        ] {
            git(&work, &["config", key, value]);
        }
        commit(&work, "f", "first");
        git(&work, &["remote", "add", "origin", "../origin"]);
        let (sender, events) = mpsc::channel();
        let app = App::new(Repo::open(&work).unwrap(), sender);
        let mut session = Self { app, events, root };
        session.app.reload();
        session.settle();
        session
    }

    fn work(&self) -> std::path::PathBuf {
        self.root.path().join("work")
    }

    /// Handles events and terminal operations until the app shows the current state.
    fn settle(&mut self) {
        // Whether the status and the diff have arrived since the last change.
        let (mut polled, mut fresh) = (false, false);
        loop {
            if let Some(operation) = self.app.terminal.take() {
                let lock = self.app.repo.lock();
                let run = |step: &Operation| {
                    let mut command = self.app.repo.command(step);
                    // The environment must not replace the editor that a test has set.
                    let own = command.get_envs().any(|(k, _)| k == "GIT_SEQUENCE_EDITOR");
                    if !own {
                        command.env_remove("GIT_SEQUENCE_EDITOR");
                    }
                    let output = command.env("GIT_EDITOR", "true").output().unwrap();
                    output.status.success()
                };
                let next = operation.next.as_deref();
                let succeeded = run(&operation) && next.is_none_or(run);
                drop(lock);
                self.app.finish(operation, succeeded);
                (polled, fresh) = (false, false);
            }
            self.app.request_detail();
            let idle = !self.app.loading
                && !self.app.running
                && !self.app.busy
                && self.app.awaiting.is_none();
            // Commits never change, so any diff of the selected one will do.
            let shown =
                fresh || (!self.app.local_selected() && self.app.current_detail().is_some());
            if idle && polled && shown {
                return;
            }
            if idle && !polled {
                let _ = self.app.wake.send(());
            }
            let event = self.events.recv_timeout(Duration::from_secs(10)).unwrap();
            let epoch = self.app.epoch.load(Ordering::Relaxed);
            let shown = self.app.shown_key().map(str::to_owned);
            match &event {
                Event::Poll(e, ..) if *e == epoch => polled = true,
                Event::Detail(e, oid, _) if *e == epoch => {
                    fresh = shown.as_ref() == Some(oid);
                }
                _ => {}
            }
            self.app.handle(event);
            if self.app.epoch.load(Ordering::Relaxed) != epoch {
                (polled, fresh) = (false, false);
            }
            if self.app.shown_key() != shown.as_deref() {
                fresh = false;
            }
        }
    }

    fn press(&mut self, keys: &str) {
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                c => KeyCode::Char(c),
            };
            self.app.handle(Event::Input(Input::Key(code.into())));
        }
        self.settle();
    }

    fn choose(&mut self, label: &str) {
        assert_eq!(self.app.error, None, "before {label}");
        let notice = self.app.notice.clone();
        let picker = self.app.picker.as_mut();
        let picker = picker.unwrap_or_else(|| panic!("no menu for {label}: {notice:?}"));
        let found = picker
            .shown
            .iter()
            .position(|&i| picker.items[i].label.contains(label));
        picker.selected = found.expect(label);
        self.press("\n");
    }
}

#[test]
fn branches_are_created_merged_and_deleted() {
    let mut s = Session::new();
    s.press("Bfeat\n");
    assert_eq!(s.app.refs.branch.as_deref(), Some("feat"));
    commit(&s.work(), "g", "second");
    s.press("r");
    s.press("o");
    s.choose("main");
    assert_eq!(s.app.refs.branch.as_deref(), Some("main"));
    assert_eq!(s.app.commits[s.app.selected].subject, "first");

    s.press("D");
    s.choose("feat");
    s.choose("if it is merged");
    assert!(s.app.error.is_some());
    commit(&s.work(), "h", "third");
    s.press("r");
    // A tag with the same name must not be merged instead.
    git(&s.work(), &["tag", "feat", "HEAD"]);
    s.press("r");
    s.press("m");
    let picker = s.app.picker.as_mut().unwrap();
    picker.selected = picker
        .items
        .iter()
        .position(|i| i.hint == "branch")
        .unwrap();
    s.press("\n");
    assert_eq!(s.app.commits[s.app.selected].parents.len(), 2);
    assert!(s.work().join("g").exists());
    s.press("D");
    s.choose("feat");
    s.choose("if it is merged");
    assert_eq!(
        git(&s.work(), &["branch", "--format=%(refname)"]),
        "refs/heads/main"
    );
}

#[test]
fn a_conflicted_merge_can_be_aborted() {
    let mut s = Session::new();
    git(&s.work(), &["checkout", "-qb", "feat"]);
    commit(&s.work(), "f", "theirs");
    git(&s.work(), &["checkout", "-q", "main"]);
    commit(&s.work(), "f", "ours");
    s.press("r");
    s.press("m");
    s.choose("feat");
    assert_eq!(s.app.refs.unfinished, Some("merge"));
    let message = std::fs::read_to_string(s.work().join(".git/MERGE_MSG")).unwrap();
    assert!(message.starts_with("Merge branch 'feat'\n"));
    assert_eq!(s.app.status.unstaged, 1);
    s.app.run(Command::Abort);
    s.choose("Abort merge");
    assert_eq!(s.app.refs.unfinished, None);
    assert_eq!(s.app.status, Status::default());
}

#[test]
fn stashes_come_back_with_new_files() {
    let mut s = Session::new();
    std::fs::write(s.work().join("f"), "edited").unwrap();
    std::fs::write(s.work().join("new"), "new").unwrap();
    s.press("r");
    s.press("Shalf done\n");
    assert_eq!(s.app.status, Status::default());
    s.press("U");
    s.choose("half done");
    // Another stash moves this one, so the menu no longer matches.
    std::fs::write(s.work().join("f"), "other").unwrap();
    git(&s.work(), &["stash"]);
    s.choose("Pop");
    assert!(s.app.error.as_ref().unwrap().contains("changed"));
    s.press("U");
    s.choose("half done");
    s.choose("Pop");
    assert_eq!((s.app.status.unstaged, s.app.status.untracked), (1, 1));
    assert_eq!(s.app.repo.stashes().unwrap().len(), 1);
}

#[test]
fn pushes_pulls_and_forces_only_what_was_shown() {
    let mut s = Session::new();
    s.press("P");
    let upstream = s.app.refs.upstream.clone().unwrap();
    assert_eq!((upstream.name.as_str(), upstream.ahead), ("origin/main", 0));

    s.press("A");
    assert!(
        s.app.picker.is_some(),
        "amending a pushed commit asks first"
    );
    s.choose("Cancel");

    let other = s.root.path().join("other");
    git(s.root.path(), &["clone", "-q", "origin", "other"]);
    git(&other, &["config", "user.name", "Bob"]);
    git(&other, &["config", "user.email", "bob@example.com"]);
    git(&other, &["config", "commit.gpgSign", "false"]);
    commit(&other, "g", "remote");
    git(&other, &["push", "-q"]);
    s.press("f");
    assert_eq!(s.app.refs.upstream.as_ref().unwrap().behind, 1);
    s.press("u");
    assert_eq!(s.app.commits[s.app.selected].subject, "remote");

    commit(&other, "g", "remote 2");
    git(&other, &["push", "-q"]);
    commit(&s.work(), "h", "local");
    s.press("f");
    s.press("P");
    // The remote moves after the menu opened, so the force push must fail.
    commit(&other, "g", "remote 3");
    git(&other, &["push", "-q"]);
    s.choose("Force push");
    let origin = s.root.path().join("origin");
    assert_eq!(git(&origin, &["log", "-1", "--format=%s"]), "remote 3");

    s.press("f");
    s.press("P");
    s.choose("Force push, remove 2");
    assert_eq!(git(&origin, &["log", "-1", "--format=%s"]), "local");
    assert_eq!(s.app.refs.upstream.as_ref().unwrap().behind, 0);
}

/// Merges `feat` into `main` with two conflicts in `f`, and `gone` deleted on one side.
fn conflicted() -> Session {
    let mut s = Session::new();
    let work = s.work();
    let text = |a: &str, b: &str| format!("{a}\n2\n3\n4\n5\n6\n7\n8\n9\n{b}\n");
    std::fs::write(work.join("gone"), "gone").unwrap();
    commit(&work, "f", &text("1", "10"));
    git(&work, &["checkout", "-qb", "feat"]);
    git(&work, &["rm", "-q", "gone"]);
    commit(&work, "f", &text("one theirs", "ten theirs"));
    git(&work, &["checkout", "-q", "main"]);
    std::fs::write(work.join("gone"), "changed").unwrap();
    commit(&work, "f", &text("one ours", "ten ours"));
    s.press("r");
    s.press("m");
    s.choose("feat");
    s.press("g");
    s
}

#[test]
fn conflicts_are_resolved_one_by_one() {
    let mut s = conflicted();
    assert!(s.app.has_conflicts());
    s.app.focus = Focus::Files;
    s.press("s");
    assert!(
        s.app
            .notice
            .as_ref()
            .unwrap()
            .contains("still has conflicts")
    );

    s.press("x");
    assert_eq!(s.app.picker.as_ref().unwrap().title, "Conflict 1 of 2 in f");
    s.choose("Keep feat");
    s.press("x");
    assert_eq!(s.app.picker.as_ref().unwrap().title, "Conflict 1 of 1 in f");
    s.choose("Keep both");
    let text = std::fs::read_to_string(s.work().join("f")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        (lines[0], lines[9], lines[10]),
        ("one theirs", "ten ours", "ten theirs")
    );

    s.press("x");
    s.choose("Delete the file");
    assert_eq!(git(&s.work(), &["ls-files", "-u"]), "");
    assert!(!s.work().join("gone").exists());

    // Everything is staged now, and the conflict can still be brought back.
    let staged = s.app.commits.iter().position(|c| c.oid == INDEX).unwrap();
    s.app.select(staged);
    s.settle();
    let f = s
        .app
        .loaded_detail()
        .unwrap()
        .files
        .iter()
        .position(|f| f.path == "f");
    s.app.show_file(f.unwrap());
    s.press("x");
    s.choose("Bring the conflict back");
    assert_eq!(s.app.status.unstaged, 1);
    s.app.select(0);
    s.settle();
    s.press("x");
    s.choose("Whole file from ours");
    let text = std::fs::read_to_string(s.work().join("f")).unwrap();
    assert!(text.starts_with("one ours\n") && text.ends_with("ten ours\n"));

    s.press("C");
    assert_eq!(s.app.refs.unfinished, None);
    assert_eq!(s.app.commits[s.app.selected].parents.len(), 2);
}

#[test]
fn the_conflict_under_the_cursor_is_offered() {
    let mut s = conflicted();
    let detail = s.app.loaded_detail().unwrap();
    let line = detail.lines.iter().position(|l| l.text == "ten ours");
    s.app.diff_cursor = line.unwrap();
    s.press("x");
    assert_eq!(s.app.picker.as_ref().unwrap().title, "Conflict 2 of 2 in f");
}

#[test]
fn tags_and_remote_branches_are_shared_and_deleted() {
    let mut s = Session::new();
    let origin = s.root.path().join("origin");
    s.press("P");
    s.press("Tv1\n\n");
    s.press("Tv2\nSecond version\n");
    assert_eq!(git(&s.work(), &["cat-file", "-t", "v1"]), "commit");
    assert_eq!(git(&s.work(), &["cat-file", "-t", "v2"]), "tag");
    s.app.run(Command::PushTag);
    s.choose("v2");
    assert_eq!(git(&origin, &["tag"]), "v2");
    s.press("D");
    s.choose("v2");
    s.choose("on origin");
    s.press("D");
    s.choose("v2");
    s.choose("Delete it here");
    assert_eq!(git(&origin, &["tag"]), "");
    assert_eq!(git(&s.work(), &["tag"]), "v1");

    s.press("Bfeat\n");
    s.press("P");
    // Someone pushes to the branch, so deleting it must fail until the next fetch.
    let other = s.root.path().join("other");
    git(
        s.root.path(),
        &["clone", "-q", "-b", "feat", "origin", "other"],
    );
    git(&other, &["config", "user.name", "Bob"]);
    git(&other, &["config", "user.email", "bob@example.com"]);
    git(&other, &["config", "commit.gpgSign", "false"]);
    commit(&other, "g", "new");
    git(&other, &["push", "-q"]);
    let branches = ["branch", "--format=%(refname:short)"];
    for (fetch, left) in [(false, "feat\nmain"), (true, "main")] {
        if fetch {
            s.press("f");
        }
        s.press("D");
        s.choose("origin/feat");
        s.choose("on origin");
        assert_eq!(git(&origin, &branches), left);
    }
}

#[test]
fn remotes_are_shown_and_changed() {
    let mut s = Session::new();
    s.press("P");
    s.press("R");
    s.choose("origin  ../origin");
    s.choose("Copy URL");
    assert_eq!(s.app.clipboard.as_deref(), Some("../origin"));

    s.press("R");
    s.choose("origin");
    s.choose("Change URL");
    // The prompt starts with the old URL.
    s.press("2\n");
    let url = ["config", "remote.origin.url"];
    assert_eq!(git(&s.work(), &url), "../origin2");

    git(
        &s.work(),
        &["remote", "set-url", "--push", "origin", "../push"],
    );
    s.press("R");
    s.choose("origin");
    s.choose("Change push URL ../push");
    s.press("2\n");
    let push_url = ["config", "remote.origin.pushurl"];
    assert_eq!(git(&s.work(), &push_url), "../push2");
    assert_eq!(git(&s.work(), &url), "../origin2");

    s.press("R");
    s.choose("origin");
    s.choose("Rename");
    s.press("al\n");
    assert_eq!(s.app.refs.upstream.as_ref().unwrap().name, "original/main");

    s.press("R");
    s.choose("Add a remote");
    s.press("fork\n../fork\n");
    assert_eq!(s.app.repo.remotes().unwrap(), ["fork", "original"]);

    s.press("R");
    s.choose("original");
    s.choose("Remove");
    s.choose("Remove it");
    assert_eq!(s.app.repo.remotes().unwrap(), ["fork"]);
    assert!(s.app.refs.all.iter().all(|r| r.kind != RefKind::Remote));
}

#[test]
fn the_upstream_is_shown_and_changed() {
    let mut s = Session::new();
    s.press("t");
    assert!(s.app.picker.is_none());
    assert!(s.app.notice.as_ref().unwrap().contains("no upstream"));
    s.press("P");
    s.press("Bfeat\n");
    s.press("t");
    assert_eq!(s.app.picker.as_ref().unwrap().title, "feat has no upstream");
    s.choose("origin/main");
    let upstream = s.app.refs.upstream.as_ref().unwrap();
    assert_eq!(
        (upstream.name.as_str(), upstream.remote.as_str()),
        ("origin/main", "origin")
    );

    git(&s.work(), &["update-ref", "-d", "refs/remotes/origin/main"]);
    s.press("r");
    assert_eq!(s.app.refs.upstream, None);
    assert_eq!(s.app.refs.missing_upstream.as_deref(), Some("origin/main"));
    s.press("t");
    s.choose("Remove the upstream");
    assert_eq!(s.app.refs.missing_upstream, None);
}

#[test]
fn a_branch_is_rebased_onto_another() {
    let mut s = Session::new();
    let work = s.work();
    git(&work, &["checkout", "-qb", "feat"]);
    commit(&work, "g", "mine");
    commit(&work, "f", "my edit");
    git(&work, &["checkout", "-q", "main"]);
    commit(&work, "f", "main moved");
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["checkout", "-q", "feat"]);
    s.press("r");
    s.press("e");
    assert_eq!(s.app.picker.as_ref().unwrap().title, "Rebase feat onto");
    s.choose("origin/main");
    assert_eq!(s.app.refs.unfinished, Some("rebase"));

    s.press("g");
    s.press("x");
    s.choose("(my edit)");
    s.app.run(Command::Continue);
    s.settle();
    assert_eq!(s.app.refs.unfinished, None);
    assert_eq!(s.app.refs.branch.as_deref(), Some("feat"));
    assert_eq!(
        git(&work, &["log", "--format=%s"]),
        "my edit\nmine\nmain moved\nfirst"
    );
}

fn subjects(dir: &Path) -> String {
    git(dir, &["log", "--format=%s"]).replace('\n', " ")
}

/// Selects the commit with this subject.
fn select(s: &mut Session, subject: &str) {
    let i = s.app.commits.iter().position(|c| c.subject == subject);
    s.app.select(i.expect(subject));
    s.settle();
}

#[test]
fn changes_are_discarded_by_hunk_line_file_or_all() {
    let mut s = Session::new();
    let work = s.work();
    let numbers = |a: &str, b: &str| format!("{a}\n2\n3\n4\n5\n6\n7\n8\n9\n{b}\n");
    commit(&work, "f", &numbers("1", "10"));
    commit(&work, "g", "kept");
    s.press("r");
    std::fs::write(work.join("f"), numbers("one", "ten\nmore")).unwrap();
    std::fs::write(work.join("g"), "edited").unwrap();
    std::fs::write(work.join("new"), "new").unwrap();
    s.press("r");
    s.press("g");
    let read = |name: &str| std::fs::read_to_string(work.join(name)).unwrap();
    let line = |s: &Session, text: &str| {
        let lines = &s.app.loaded_detail().unwrap().lines;
        lines.iter().position(|l| l.text == text).unwrap()
    };

    s.app.focus = Focus::Diff;
    s.app.diff_cursor = line(&s, "one");
    s.press("d");
    s.press("\n");
    assert!(read("f").starts_with("one\n"), "enter alone does nothing");
    s.press("d");
    s.choose("Discard this hunk");
    assert_eq!(read("f"), numbers("1", "ten\nmore"));

    s.app.diff_cursor = line(&s, "more");
    s.press("vd");
    s.choose("Discard the selected lines");
    assert_eq!(read("f"), numbers("1", "ten"));

    s.app.diff_cursor = line(&s, "new");
    s.app.focus = Focus::Files;
    s.press("d");
    s.choose("Delete it");
    assert!(!work.join("new").exists());

    std::fs::write(work.join("new"), "new").unwrap();
    s.press("r");
    s.app.focus = Focus::Graph;
    s.press("d");
    s.choose("Discard changes in 2 files");
    assert_eq!((read("f"), read("g")), (numbers("1", "10"), "kept".into()));
    assert!(work.join("new").exists());
    s.press("g");
    s.press("d");
    s.choose("delete 1 new files");
    assert_eq!(s.app.status, Status::default());
}

#[test]
fn commits_are_reworded_squashed_fixed_up_and_dropped() {
    let mut s = Session::new();
    let work = s.work();
    for name in ["a", "b", "c", "d"] {
        commit(&work, name, name);
    }
    s.press("r");
    select(&mut s, "b");
    s.press("E");
    s.choose("Drop it");
    s.choose("Drop it");
    assert_eq!(subjects(&work), "d c a first");
    assert!(!work.join("b").exists());

    select(&mut s, "a");
    s.press("E");
    s.choose("Squash into first");
    assert_eq!(subjects(&work), "d c first");
    assert!(git(&work, &["log", "-1", "--format=%b", "HEAD~2"]).contains('a'));

    std::fs::write(work.join("c"), "fixed").unwrap();
    git(&work, &["add", "."]);
    s.press("r");
    select(&mut s, "c");
    s.press("E");
    s.choose("Add the staged changes");
    assert_eq!(subjects(&work), "d c first");
    assert_eq!(git(&work, &["show", "HEAD~1:c"]), "fixed");
    assert_eq!(s.app.status, Status::default());

    select(&mut s, "c");
    s.press("E");
    s.choose("Change the message");
    assert_eq!(s.app.error, None);
    assert_eq!(subjects(&work), "d c first");

    // Commits that are already shared need a second answer.
    s.press("P");
    select(&mut s, "d");
    s.press("E");
    s.choose("Squash into c");
    s.choose("Cancel");
    assert_eq!(subjects(&work), "d c first");

    s.press("E");
    s.choose("Drop it");
    s.choose("Drop it");
    s.choose("Do it anyway");
    assert_eq!(subjects(&work), "c first");

    // A commit from elsewhere must not get lost.
    commit(&work, "e", "e");
    s.press("r");
    select(&mut s, "c");
    s.press("E");
    git(&work, &["commit", "-q", "--allow-empty", "-m", "late"]);
    s.choose("Squash into first");
    if s.app.picker.is_some() {
        s.choose("Do it anyway");
    }
    assert!(s.app.error.as_ref().unwrap().contains("changed"));
    assert_eq!(subjects(&work), "late e c first");
}

#[test]
fn commits_are_signed_on_request() {
    let mut s = Session::new();
    let work = s.work();
    let line = "Signed-off-by: Ada <ada@example.com>";
    let body = |revision: &str| git(&work, &["log", "-1", "--format=%b", revision]);
    let set = |s: &mut Session, what: &str, turn: &str| {
        s.app.run(Command::Signing);
        s.choose(what);
        s.choose(turn);
    };
    set(&mut s, "Signed-off-by", "Turn on in this repository");
    s.press("A");
    assert_eq!(body("HEAD"), line);
    s.press("A");
    assert_eq!(body("HEAD"), line, "it is only added once");
    s.press("V");
    assert!(body("HEAD").contains(line));

    // The choice for all repositories replaces the one for this repository.
    set(&mut s, "Signed-off-by", "Turn off in all repositories");
    assert!(!s.app.repo.signs_off());
    s.press("V");
    assert!(!body("HEAD").contains(line));

    // Without a working GPG, commits only succeed if they aren't signed.
    git(&work, &["config", "gpg.program", "false"]);
    std::fs::write(work.join("f"), "signed").unwrap();
    git(&work, &["add", "."]);
    s.press("r");
    let head = s.app.refs.head.clone();
    set(&mut s, "GPG", "Turn on in all repositories");
    s.press("A");
    assert_eq!(s.app.refs.head, head);
    git(&work, &["config", "commit.gpgSign", "true"]);
    set(&mut s, "GPG", "Turn off in this repository");
    s.press("A");
    assert_ne!(s.app.refs.head, head);
}

#[test]
fn marked_commits_are_combined() {
    let mut s = Session::new();
    let work = s.work();
    for name in ["a", "b", "c", "d", "e"] {
        commit(&work, name, name);
    }
    s.press("r");
    s.press("g");
    // Each mark moves on to the parent.
    s.press("vv");
    assert_eq!(s.app.commits[s.app.selected].subject, "c");
    s.press("E");
    s.choose("Keep only the message d");
    assert_eq!(s.app.error, None);
    assert_eq!(subjects(&work), "d c b a first");
    assert_eq!(git(&work, &["log", "-1", "--format=%b"]), "");
    assert_eq!(git(&work, &["show", "HEAD:e"]), "e");
    assert!(s.app.marked.is_empty());

    // They can be apart, and marked in any order.
    select(&mut s, "a");
    s.press("v");
    select(&mut s, "c");
    s.press("v");
    s.press("E");
    s.choose("Edit their messages");
    assert_eq!(subjects(&work), "d b a first");
    let message = git(&work, &["log", "-1", "--format=%B", "HEAD~2"]);
    assert!(message.contains('a') && message.contains('c'));
    assert_eq!(git(&work, &["show", "HEAD~2:c"]), "c");

    // The first commit of all can be one of them.
    select(&mut s, "a");
    s.press("vvE");
    s.choose("Keep only the message first");
    assert_eq!(subjects(&work), "d b first");

    // Commits that are already shared need a second answer.
    s.press("P");
    s.press("gvvE");
    s.choose("Keep only");
    s.choose("Cancel");
    assert_eq!(subjects(&work), "d b first");
    assert_eq!(s.app.marked.len(), 2);
    s.app.handle(Event::Input(Input::Key(KeyCode::Esc.into())));
    assert!(s.app.marked.is_empty());

    s.press("gvE");
    assert!(s.app.picker.is_none());
    assert!(s.app.notice.as_ref().unwrap().contains("another"));
    std::fs::write(work.join("b"), "changed").unwrap();
    s.press("r");
    select(&mut s, "b");
    s.press("vE");
    assert!(s.app.picker.is_none());
    assert!(s.app.notice.as_ref().unwrap().contains("stash"));
}

#[test]
fn commits_are_edited_in_a_list() {
    let mut s = Session::new();
    let work = s.work();
    for name in ["a", "b", "c", "d"] {
        commit(&work, name, name);
    }
    let editor = |script: &str| {
        let script = format!("f() {{ {script}; }}; f");
        git(&work, &["config", "sequence.editor", &script]);
    };
    s.press("r");

    // The list starts with the selected commit. Here b is dropped and d goes before c.
    editor(r#"cp "$1" seen; sed -n 3p seen > "$1"; sed -n 2p seen >> "$1""#);
    select(&mut s, "b");
    s.press("E");
    s.choose("Edit 3 commits up to HEAD");
    assert_eq!(s.app.error, None);
    assert_eq!(subjects(&work), "c d a first");
    let seen = std::fs::read_to_string(work.join("seen")).unwrap();
    let picks = seen.lines().filter(|l| l.starts_with("pick "));
    assert_eq!(picks.count(), 3);
    std::fs::remove_file(work.join("seen")).unwrap();

    // It can stop on a commit and go on later, also on the first one of all.
    editor(r#"echo break >> "$1""#);
    select(&mut s, "first");
    s.press("E");
    s.choose("Edit 4 commits up to HEAD");
    assert_eq!(s.app.refs.unfinished, Some("rebase"));
    s.app.run(Command::Continue);
    s.settle();
    assert_eq!(s.app.refs.unfinished, None);
    assert_eq!(subjects(&work), "c d a first");
}

#[test]
fn only_plain_commits_of_this_branch_are_marked() {
    let mut s = Session::new();
    let work = s.work();
    git(&work, &["checkout", "-qb", "feat"]);
    commit(&work, "a", "a");
    git(&work, &["checkout", "-q", "main"]);
    s.press("r");
    select(&mut s, "a");
    s.press("v");
    assert!(s.app.notice.as_ref().unwrap().contains("current branch"));
    git(&work, &["merge", "-q", "--no-ff", "-m", "merged", "feat"]);
    s.press("r");
    for subject in ["merged", "a"] {
        select(&mut s, subject);
        s.press("v");
        assert!(
            s.app
                .notice
                .as_ref()
                .unwrap()
                .to_lowercase()
                .contains("merge")
        );
    }
    assert!(s.app.marked.is_empty());
}

#[test]
fn commits_are_reverted_reset_and_brought_back() {
    let mut s = Session::new();
    let work = s.work();
    commit(&work, "a", "a");
    commit(&work, "b", "b");
    s.press("r");
    select(&mut s, "a");
    s.press("V");
    assert!(!work.join("a").exists());
    assert_eq!(s.app.commits[s.app.selected].subject, "Revert \"a\"");

    select(&mut s, "first");
    s.press("X");
    s.choose("Lose them");
    assert_eq!(subjects(&work), "first");
    assert!(!work.join("b").exists());
    s.press("Z");
    s.choose("reset: moving to");
    s.choose("Take the changes out");
    assert_eq!(subjects(&work), "Revert \"a\" b a first");
    assert!(work.join("b").exists());

    select(&mut s, "b");
    s.press("X");
    s.choose("Keep the changes, staged");
    assert_eq!(s.app.status.staged, 1);
}

#[test]
fn files_have_a_history_and_a_blame() {
    let mut s = Session::new();
    let work = s.work();
    commit(&work, "old", "one\ntwo\nthree\nfour\n");
    git(&work, &["mv", "old", "new"]);
    git(&work, &["commit", "-qm", "rename"]);
    commit(&work, "new", "one\n2\nthree\nfour\n");
    commit(&work, "f", "other");
    s.press("r");
    select(&mut s, "one 2 three four");
    s.press("L");
    let picker = s.app.picker.as_ref().unwrap();
    assert_eq!(picker.items.len(), 3);
    s.choose("one two three four");
    assert_eq!(s.app.commits[s.app.selected].subject, "one two three four");
    let detail = s.app.loaded_detail().unwrap();
    assert_eq!(detail.files[s.app.current_file().unwrap()].path, "old");

    select(&mut s, "one 2 three four");
    s.press("w");
    let detail = s.app.loaded_detail().unwrap();
    assert_eq!(detail.lines.len(), 5);
    assert_eq!(detail.lines[1].text, "one");
    s.app.diff_cursor = 1;
    s.press("\n");
    assert_eq!(s.app.commits[s.app.selected].subject, "one two three four");
    assert!(s.app.view.is_none());
}

#[test]
fn branches_are_compared_filtered_and_renamed() {
    let mut s = Session::new();
    let work = s.work();
    git(&work, &["checkout", "-qb", "feat"]);
    commit(&work, "a", "a");
    commit(&work, "b", "b");
    git(&work, &["branch", "other", "main"]);
    git(&work, &["checkout", "-q", "main"]);
    commit(&work, "c", "c");
    git(&work, &["checkout", "-q", "feat"]);
    s.press("r");
    select(&mut s, "b");
    s.press("a");
    s.choose("main");
    let files = |s: &Session| -> Vec<String> {
        let files = &s.app.loaded_detail().unwrap().files;
        files.iter().map(|f| f.path.clone()).collect()
    };
    assert_eq!(files(&s), ["a", "b"]);
    s.app.handle(Event::Input(Input::Key(KeyCode::Esc.into())));
    s.settle();
    assert_eq!(files(&s), ["b"]);
    s.press("a");
    s.choose("Another commit");
    s.press("HEAD~1\n");
    assert_eq!(files(&s), ["b"]);
    assert!(s.app.view.is_some());

    s.press("F");
    s.choose("Only feat");
    assert_eq!(s.app.commits.len(), 3);
    s.press("F");
    s.choose("main");
    assert_eq!(s.app.commits.len(), 4);
    git(&work, &["branch", "-qD", "main"]);
    s.press("r");
    assert_eq!(s.app.commits.len(), 3);
    s.press("F");
    s.choose("Everything");

    s.app.run(Command::RenameBranch);
    s.choose("feat");
    s.press("ure\n");
    assert_eq!(s.app.refs.branch.as_deref(), Some("feature"));
}

#[test]
fn worktrees_are_added_opened_and_removed() {
    let mut s = Session::new();
    s.app.run(Command::Worktrees);
    s.choose("Add a worktree");
    s.press("side/x\n\n");
    assert_eq!(s.app.error, None);
    let side = s.root.path().join("work-side-x");
    assert!(side.join("f").exists());
    s.app.run(Command::Worktrees);
    s.choose("work-side-x");
    s.choose("Switch to it");
    assert_eq!(s.app.refs.branch.as_deref(), Some("side/x"));
    assert_eq!(s.app.commits.len(), 1);
    s.app.run(Command::Worktrees);
    let main = s.app.repo.worktrees().unwrap()[0]
        .path
        .display()
        .to_string();
    s.choose(&main);
    s.choose("Switch to it");
    assert_eq!(s.app.refs.branch.as_deref(), Some("main"));
    s.app.run(Command::Worktrees);
    s.choose("work-side-x");
    s.choose("Remove");
    s.choose("Delete its folder");
    assert!(!side.exists());
}

#[test]
fn lines_are_found_by_number() {
    let mut s = Session::new();
    let work = s.work();
    let mut lines: Vec<String> = (1..=50).map(|n| n.to_string()).collect();
    commit(&work, "g", &lines.join("\n"));
    lines[29] = "thirty".into();
    commit(&work, "g", &lines.join("\n"));
    s.press("r");
    s.press("g");
    let at = |s: &Session| {
        let line = &s.app.loaded_detail().unwrap().lines[s.app.diff_cursor];
        line.text.clone()
    };
    s.press(":30\n");
    assert_eq!(at(&s), "thirty");
    assert_eq!(s.app.focus, Focus::Diff);
    s.press(":5\n");
    assert_eq!(at(&s), "thirty");
    assert!(s.app.notice.as_ref().unwrap().contains("not in this diff"));

    s.press("w");
    assert_eq!(at(&s), "thirty");
    s.press(":5\n");
    assert_eq!(at(&s), "5");
    s.press(":999\n");
    assert_eq!(at(&s), "50");
    s.press(":x\n");
    assert_eq!(at(&s), "50");
}

#[test]
fn the_last_place_is_one_key_away() {
    let mut s = Session::new();
    let work = s.work();
    let text = |mid: &str| format!("{}{mid}\n{}", "a\n".repeat(60), "b\n".repeat(60));
    commit(&work, "g", &text("one"));
    commit(&work, "g", &text("two"));
    commit(&work, "h", "last");
    s.press("r");
    s.app.select(1);
    s.settle();
    let subject = |s: &Session| s.app.commits[s.app.selected].subject.clone();
    let newer = subject(&s);
    s.press("\n");
    assert!(s.app.zoom);
    s.press(":61\n");
    let line = s.app.diff_cursor;
    s.press("w");
    assert!(s.app.view.is_some());
    s.press(":5\n");
    s.press("\n");
    assert_ne!(subject(&s), newer);

    // Back to the blame and the line in it, then out of the blame.
    s.press("<");
    assert_eq!((subject(&s), s.app.view.is_some()), (newer.clone(), true));
    assert_eq!(s.app.diff_cursor, 5);
    s.press(">");
    assert_ne!(subject(&s), newer);
    s.press("<");
    s.app.handle(Event::Input(Input::Key(KeyCode::Esc.into())));
    s.settle();
    assert!(s.app.view.is_none() && s.app.zoom);
    assert_eq!(s.app.diff_cursor, line);
    s.press("<<");
    assert!(!s.app.zoom);
    s.press("H<");
    assert_eq!(subject(&s), newer);

    // A commit that is gone is skipped.
    s.press("H");
    s.press("p");
    git(&work, &["reset", "-q", "--hard", "HEAD~1"]);
    s.press("r");
    s.press("<<<<<<<<");
    assert!(s.app.notice.as_ref().unwrap().contains("nothing"));
}

#[test]
fn text_is_found_in_the_diff_and_in_all_commits() {
    let mut s = Session::new();
    let work = s.work();
    commit(&work, "g", "x\nNeedle\ny\nneedle\n");
    commit(&work, "g", "x\ny\nneedle\n");
    commit(&work, "h", "unrelated");
    s.press("r");
    s.press("i");
    s.press("Needle\n");
    let picker = s.app.picker.as_ref().unwrap();
    assert_eq!(picker.items.len(), 2);
    s.press("\n");
    let line = |s: &Session| {
        let line = &s.app.loaded_detail().unwrap().lines[s.app.diff_cursor];
        (line.kind, line.text.clone())
    };
    assert_eq!(line(&s), (LineKind::Delete, "Needle".into()));

    s.press("/y\n");
    assert_eq!(line(&s).1, "y");
    s.press("/needle\n");
    let first = s.app.diff_cursor;
    s.press("n");
    assert_ne!(s.app.diff_cursor, first);
    let count = s.app.search.matches.len();
    // The search goes on in the next diff.
    s.app.focus = Focus::Graph;
    s.press("g");
    assert!(s.app.search.in_diff && s.app.search.matches.len() < count);
    s.app.handle(Event::Input(Input::Key(KeyCode::Esc.into())));
    s.press("/unrelated\n");
    assert!(!s.app.search.in_diff);
    assert_eq!(s.app.commits[s.app.selected].subject, "unrelated");
    s.press("inothing at all\n");
    assert!(s.app.notice.as_ref().unwrap().contains("No commit"));
}

#[test]
fn everything_works_side_by_side() {
    let mut s = Session::new();
    let work = s.work();
    let text = |mark: &str| -> String {
        let line = |n| match n % 40 {
            10..=12 => format!("{mark}{n}\n"),
            _ => format!("{n}\n"),
        };
        (0..200).map(line).collect()
    };
    commit(&work, "g", &text("old"));
    std::fs::write(work.join("g"), text("new")).unwrap();
    s.press("r");
    s.press("g");
    s.app.areas.diff = Rect::new(0, 0, 100, 10);
    s.app.focus = Focus::Diff;
    s.press("|");
    let line = |s: &Session| {
        let line = &s.app.loaded_detail().unwrap().lines[s.app.diff_cursor];
        line.text.clone()
    };
    let visible = |s: &Session| {
        let row = s.app.row_of(s.app.diff_cursor);
        (s.app.diff_scroll..s.app.diff_scroll + 10).contains(&row)
    };
    s.press("/new90\n");
    assert!(visible(&s));
    s.press("k");
    assert_eq!(line(&s), "old92");
    let top = s.app.line_at(s.app.diff_scroll);
    s.press("|");
    assert_eq!(s.app.diff_scroll, top);
    s.press("|");
    assert!(visible(&s));

    // The mouse chooses a side.
    let row = s.app.row_of(s.app.diff_cursor);
    let (old, new) = (s.app.line_under(row, 5), s.app.line_under(row, 80));
    let lines = &s.app.loaded_detail().unwrap().lines;
    assert_eq!((&*lines[old].text, &*lines[new].text), ("old92", "new92"));

    s.app.diff_cursor = new;
    s.press("v");
    s.press("s");
    let staged = git(&work, &["diff", "--cached", "--unified=0"]);
    assert!(staged.contains("+new92") && !staged.contains("-old"));
    s.press("G");
    assert!(visible(&s));
    s.press("K");
    assert!(visible(&s));
    s.press("g");
    assert_eq!((s.app.diff_cursor, s.app.diff_scroll), (0, 0));
}

#[test]
fn commands_are_found_by_their_git_names() {
    let mut s = Session::new();
    for (name, command) in [
        ("blame", Command::Blame),
        ("log", Command::History),
        ("diff", Command::Compare),
        ("reflog", Command::Undo),
        ("fixup", Command::Edit),
        ("rebase -i", Command::Edit),
        ("sign", Command::Signing),
        ("combine", Command::Mark),
        ("switch", Command::Checkout),
        ("checkout", Command::Checkout),
        ("restore", Command::Discard),
    ] {
        s.app.run(Command::Palette);
        s.press(name);
        let picker = s.app.picker.as_ref().unwrap();
        let mut shown = picker.shown.iter().map(|&i| &picker.items[i].action);
        assert!(
            shown.any(|a| matches!(a, Action::Run(c) if *c == command)),
            "{name}"
        );
    }
}

#[test]
fn web_pages_are_offered() {
    let mut s = Session::new();
    s.press("W");
    assert!(s.app.notice.as_ref().unwrap().contains("web page"));
    let url = "git@github.com:a/b.git";
    git(&s.work(), &["remote", "set-url", "origin", url]);
    s.press("W");
    s.choose("Commit");
    let head = s.app.refs.head.clone().unwrap();
    let expected = format!("https://github.com/a/b/commit/{head}");
    assert_eq!(s.app.open, Some(expected));
}

#[test]
fn remote_names_can_have_slashes() {
    let remotes = ["team".to_owned(), "team/x".to_owned()];
    assert_eq!(
        split_remote(&remotes, "team/x/feat"),
        Some(("team/x", "feat"))
    );
    assert_eq!(split_remote(&remotes, "team/y"), Some(("team", "y")));
    assert_eq!(split_remote(&remotes, "other/y"), None);
}

#[test]
fn rewriting_shared_commits_asks_first_on_a_new_branch() {
    let mut s = Session::new();
    commit(&s.work(), "a", "a");
    commit(&s.work(), "b", "b");
    s.press("r");
    s.press("g");
    s.press("P");
    s.press("Bfeat\n");
    s.press("A");
    s.choose("Cancel");
    s.press("E");
    s.choose("Squash into a");
    s.choose("Cancel");
    assert_eq!(subjects(&s.work()), "b a first");
    commit(&s.work(), "c", "c");
    s.press("r");
    s.press("g");
    s.press("E");
    s.choose("Drop it");
    s.choose("Drop it");
    assert!(
        s.app.picker.is_none(),
        "a commit of our own needs no warning"
    );
    assert_eq!(subjects(&s.work()), "b a first");
}

#[test]
fn a_blame_leads_to_the_old_name_of_a_file() {
    let mut s = Session::new();
    let work = s.work();
    std::fs::write(work.join("another"), "x").unwrap();
    commit(&work, "old", "one\ntwo\nthree\nfour\n");
    git(&work, &["mv", "old", "new"]);
    git(&work, &["commit", "-qm", "rename"]);
    s.press("r");
    s.press("g");
    s.press("w");
    s.app.diff_cursor = 1;
    s.press("\n");
    let file = s.app.current_file().unwrap();
    assert_eq!(s.app.loaded_detail().unwrap().files[file].path, "old");

    std::fs::write(work.join("fresh"), "x\n").unwrap();
    git(&work, &["add", "fresh"]);
    s.press("r");
    s.app.focus = Focus::Graph;
    s.press("g");
    s.press("w");
    assert!(s.app.view.is_none());
    assert!(s.app.notice.as_ref().unwrap().contains("No commit"));
}

#[test]
fn a_reload_keeps_the_place_deep_in_the_history() {
    let mut s = Session::new();
    s.app.focus = Focus::Diff;
    let head = s.app.refs.head.clone().unwrap();
    s.app.diff_cursor = 3;
    // Only newer commits have arrived so far.
    s.app.target = Some(head);
    s.app.loading = true;
    s.app.commits[0].oid = "f".repeat(40);
    s.app.request_detail();
    assert_eq!(s.app.diff_cursor, 3);
}

/// Presses random keys to find states that crash or put the cursor out of the diff.
#[test]
fn random_keys_do_no_harm() {
    use crossterm::event::{KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};
    let keys: Vec<char> = "/nN<>bHpc[]:|OiLwaFysvdCASUxoBTDmeVXEZPRt!zrjkgGJKhl+-? 123abxHEAD~"
        .chars()
        .collect();
    let special = [
        KeyCode::Enter,
        KeyCode::Enter,
        KeyCode::Esc,
        KeyCode::Tab,
        KeyCode::Left,
        KeyCode::Delete,
        KeyCode::Backspace,
        KeyCode::Down,
        KeyCode::PageDown,
    ];
    let mouse = [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::ScrollDown,
    ];
    let sizes = [(130, 40), (70, 12), (24, 8), (3, 2)];
    for seed in 1..=3u64 {
        let mut s = Session::new();
        let work = s.work();
        commit(&work, "a.rs", "fn one() {}\n日本\nsame\n");
        git(&work, &["checkout", "-qb", "feat"]);
        commit(&work, "a.rs", "fn two() {}\n日本\nsame\n");
        git(&work, &["checkout", "-q", "main"]);
        commit(&work, "a.rs", "fn three() {}\n\t日本 x\nsame");
        std::fs::write(work.join("f"), "changed\n").unwrap();
        std::fs::write(work.join("new"), "n\nm\n").unwrap();
        s.press("r");
        let mut state = seed * 7919;
        let mut random = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        for step in 0..150 {
            let event = match random(10) {
                0..=2 => Input::Key(special[random(special.len())].into()),
                3 => {
                    let code = KeyCode::Char(['p', 'd', 'u', 'w', 'k'][random(5)]);
                    Input::Key(KeyEvent::new(code, KeyModifiers::CONTROL))
                }
                4 => Input::Mouse(MouseEvent {
                    kind: mouse[random(mouse.len())],
                    column: random(130) as u16,
                    row: random(40) as u16,
                    modifiers: KeyModifiers::NONE,
                }),
                _ => Input::Key(KeyCode::Char(keys[random(keys.len())]).into()),
            };
            s.app.handle(Event::Input(event));
            let (width, height) = sizes[random(sizes.len())];
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut s.app))
                .unwrap();
            if random(3) == 0 {
                s.settle();
            }
            let inside = s.app.diff_cursor <= s.app.last_line();
            assert!(
                inside || s.app.loaded_detail().is_none(),
                "seed {seed}, step {step}"
            );
        }
    }
}
