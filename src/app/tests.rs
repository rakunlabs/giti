use super::*;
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

    /// Handles events and terminal operations until nothing is left to do.
    fn settle(&mut self) {
        let mut polled = false;
        loop {
            if let Some(operation) = self.app.terminal.take() {
                let output = self.app.repo.command(&operation).output().unwrap();
                self.app.finish(operation, output.status.success());
            }
            self.app.request_detail();
            if !self.app.loading && !self.app.running && !self.app.busy && polled {
                return;
            }
            if !self.app.loading && !self.app.running && !polled {
                let _ = self.app.wake.send(());
            }
            let event = self.events.recv_timeout(Duration::from_secs(10)).unwrap();
            let epoch = self.app.epoch.load(Ordering::Relaxed);
            polled = matches!(&event, Event::Poll(e, ..) if *e == epoch);
            self.app.handle(event);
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
        let picker = self.app.picker.as_mut().expect("a menu");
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
