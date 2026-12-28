use super::operations::split_remote;
use super::*;
use crossterm::event::KeyCode;
use std::path::Path;
use std::process::Command as Process;
use std::sync::mpsc::Receiver;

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
                let mut command = self.app.repo.command(&operation);
                let output = command.env("GIT_EDITOR", "true").output().unwrap();
                drop(lock);
                self.app.finish(operation, output.status.success());
                (polled, fresh) = (false, false);
            }
            self.app.request_detail();
            let idle = !self.app.loading && !self.app.running && !self.app.busy;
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
            let selected = self.app.commits.get(self.app.selected);
            match &event {
                Event::Poll(e, ..) if *e == epoch => polled = true,
                Event::Detail(e, oid, _) if *e == epoch => {
                    fresh = selected.is_some_and(|c| c.oid == *oid);
                }
                _ => {}
            }
            let selected = selected.map(|c| c.oid.clone());
            self.app.handle(event);
            if self.app.epoch.load(Ordering::Relaxed) != epoch {
                (polled, fresh) = (false, false);
            }
            if self.app.commits.get(self.app.selected).map(|c| &c.oid) != selected.as_ref() {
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
