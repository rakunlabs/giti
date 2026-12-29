//! Reads and changes a repository by running the system `git`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail};

mod conflict;
mod diff;
mod inspect;

pub use conflict::{Resolution, Side};
pub use diff::{Change, Detail, DetailLine, LineKind};
use diff::{begin_file, note_cut, parse_patch, parse_show};
pub use inspect::{FileCommit, Origin};

/// Stand-ins for the rows above HEAD that show local changes.
pub const WORKTREE: &str = "worktree";
pub const INDEX: &str = "index";

const MAX_PATCH_BYTES: u64 = 8 * 1024 * 1024;
const MAX_UNTRACKED_FILES: usize = 200;
const MAX_UNTRACKED_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: i64,
    pub subject: String,
}

impl Commit {
    pub fn is_local_changes(&self) -> bool {
        self.oid == WORKTREE || self.oid == INDEX
    }

    pub fn short(&self) -> &str {
        self.oid.get(..10).unwrap_or(&self.oid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RefKind {
    Local,
    Remote,
    Tag,
}

impl RefKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "branch",
            Self::Remote => "remote",
            Self::Tag => "tag",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub name: String,
    pub kind: RefKind,
    pub current: bool,
    pub oid: String,
}

impl Ref {
    pub fn full_name(&self) -> String {
        let folder = match self.kind {
            RefKind::Local => "heads",
            RefKind::Remote => "remotes",
            RefKind::Tag => "tags",
        };
        format!("refs/{folder}/{}", self.name)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Refs {
    pub head: Option<String>,
    pub branch: Option<String>,
    pub upstream: Option<Upstream>,
    /// The upstream's name if it is set but was deleted or never fetched.
    pub missing_upstream: Option<String>,
    /// The git command waiting to be continued or aborted, such as `merge`.
    pub unfinished: Option<&'static str>,
    pub all: Vec<Ref>,
    pub by_oid: HashMap<String, Vec<Ref>>,
}

/// The branch that the current one follows.
#[derive(Clone, Debug, PartialEq)]
pub struct Upstream {
    pub name: String,
    pub remote: String,
    /// The branch's full name on the remote.
    pub remote_ref: String,
    pub oid: String,
    pub ahead: usize,
    pub behind: usize,
    /// Whether `git push` goes to this same remote.
    pub pushes_here: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stash {
    pub oid: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    pub name: String,
    /// As written in the config, before any `insteadOf` rules.
    pub url: String,
    /// Where pushes go, if that is somewhere else.
    pub push_url: Option<String>,
}

/// A git command that changes the repository.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Operation {
    pub args: Vec<String>,
    /// Shown when it succeeds.
    pub done: String,
    /// Gives git the terminal, for passwords, editors and long output.
    pub terminal: bool,
    /// Selects HEAD afterwards.
    pub moves_head: bool,
    /// Refuses to run unless this revision still has this id.
    pub expect: Option<(String, String)>,
    pub env: Vec<(String, String)>,
    /// Runs afterwards, if this succeeds.
    pub next: Option<Box<Operation>>,
}

impl Operation {
    pub fn new(args: &[&str], done: impl Into<String>) -> Self {
        Self {
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            done: done.into(),
            ..Self::default()
        }
    }

    pub fn in_terminal(mut self) -> Self {
        self.terminal = true;
        self
    }

    pub fn moving_head(mut self) -> Self {
        self.moves_head = true;
        self
    }

    pub fn with_env(mut self, name: &str, value: String) -> Self {
        self.env.push((name.to_owned(), value));
        self
    }

    /// Runs `next` too, and shows its message instead.
    pub fn followed_by(mut self, next: Self) -> Self {
        self.done.clone_from(&next.done);
        self.next = Some(Box::new(next));
        self
    }

    pub fn expecting(mut self, revision: &str, oid: &str) -> Self {
        self.expect = Some((revision.to_owned(), oid.to_owned()));
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
}

#[derive(Clone, Debug)]
pub struct Repo {
    root: PathBuf,
    git_dir: PathBuf,
    bare: bool,
    index: Arc<Mutex<()>>,
}

/// Settings of giti, kept in git's own configuration.
pub const GPG_SIGN: &str = "giti.gpgSign";
pub const SIGN_OFF: &str = "giti.signOff";

impl Repo {
    pub fn open(path: &Path) -> Result<Self> {
        let rev_parse = |arg: &str| -> Result<String> {
            let output = Command::new("git")
                .arg("-C")
                .arg(path)
                .args(["rev-parse", arg])
                .stdin(Stdio::null())
                .output()
                .context("could not run git, is it installed?")?;
            if !output.status.success() {
                bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
            }
            let text = String::from_utf8_lossy(&output.stdout);
            Ok(text.trim_end_matches(['\n', '\r']).to_owned())
        };
        let bare = rev_parse("--is-inside-work-tree")? != "true";
        let git_dir = rev_parse("--absolute-git-dir")?;
        let root = if bare {
            git_dir.clone()
        } else {
            rev_parse("--show-toplevel")?
        };
        Ok(Self {
            root: root.into(),
            git_dir: git_dir.into(),
            bare,
            index: Arc::default(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Hold this while changing the repository. `git diff` can lock the index too,
    /// and git fails instead of waiting when it finds the lock taken.
    pub fn lock(&self) -> MutexGuard<'_, ()> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn git(&self) -> Command {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&self.root)
            .args(["--no-pager", "--literal-pathspecs"])
            .args(["-c", "core.quotePath=false"])
            .args(["-c", "diff.suppressBlankEmpty=false"])
            .args(["-c", "log.showRoot=true"])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null());
        command
    }

    fn output(&self, args: &[&str]) -> Result<String> {
        let output = self.git().args(args).output()?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn refs(&self) -> Result<Refs> {
        // Both fail in ordinary situations: no commits yet, or a detached HEAD.
        let head = self.output(&["rev-parse", "--verify", "--quiet", "HEAD"]);
        let branch = self.output(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
        let list = self.output(&[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(symref)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ])?;
        let head = head.ok().map(|s| s.trim().to_owned());
        let branch = branch.ok().map(|s| s.trim().to_owned());
        let mut refs = parse_refs(&list, head, branch);
        refs.upstream = refs.branch.as_deref().and_then(|b| self.upstream(b));
        if let (Some(branch), None) = (&refs.branch, &refs.upstream) {
            let full = format!("refs/heads/{branch}");
            let name = self.output(&["for-each-ref", "--format=%(upstream:short)", &full]);
            let name = name.ok().map(|s| s.trim().to_owned());
            refs.missing_upstream = name.filter(|s| !s.is_empty());
        }
        refs.unfinished = self.unfinished();
        Ok(refs)
    }

    fn upstream(&self, branch: &str) -> Option<Upstream> {
        let format = "--format=%(upstream)%00%(upstream:short)%00%(upstream:remotename)\
            %00%(upstream:remoteref)%00%(push:remotename)";
        let full = format!("refs/heads/{branch}");
        let text = self.output(&["for-each-ref", format, &full]).ok()?;
        let fields: Vec<&str> = text.trim_end().split('\0').collect();
        let [upstream, name, remote, remote_ref, push_remote] = fields[..] else {
            return None;
        };
        if upstream.is_empty() {
            return None;
        }
        let oid = self.output(&["rev-parse", "--verify", "--quiet", upstream]);
        let range = format!("{full}...{upstream}");
        let counts = self.output(&["rev-list", "--left-right", "--count", &range]);
        let counts = counts.ok()?;
        let (ahead, behind) = counts.trim().split_once('\t')?;
        Some(Upstream {
            name: name.to_owned(),
            remote: remote.to_owned(),
            remote_ref: remote_ref.to_owned(),
            oid: oid.ok()?.trim().to_owned(),
            ahead: ahead.parse().ok()?,
            behind: behind.parse().ok()?,
            pushes_here: remote == push_remote,
        })
    }

    fn unfinished(&self) -> Option<&'static str> {
        let marks = [
            ("rebase-merge", "rebase"),
            ("rebase-apply/applying", "am"),
            ("rebase-apply", "rebase"),
            ("MERGE_HEAD", "merge"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
        ];
        let found = marks.iter().find(|(f, _)| self.git_dir.join(f).exists());
        found.map(|(_, command)| *command)
    }

    pub fn remotes(&self) -> Result<Vec<String>> {
        let text = self.output(&["remote"])?;
        Ok(text.lines().map(str::to_owned).collect())
    }

    pub fn remote_urls(&self) -> Result<Vec<Remote>> {
        let names = self.remotes()?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        // Fails when no remote has a URL.
        let pattern = r"^remote\..*\.(url|pushurl)$";
        let config = self.output(&["config", "-z", "--get-regexp", pattern]);
        let config = config.unwrap_or_default();
        let find = |name: &str, key: &str| {
            let key = format!("remote.{name}.{key}");
            let mut entries = config.split('\0').filter_map(|e| e.split_once('\n'));
            entries.find(|(k, _)| *k == key).map(|(_, v)| v.to_owned())
        };
        let remotes = names.into_iter().map(|name| Remote {
            url: find(&name, "url").unwrap_or_default(),
            push_url: find(&name, "pushurl"),
            name,
        });
        Ok(remotes.collect())
    }

    /// Newest first, so the position is the number in `stash@{0}`.
    pub fn stashes(&self) -> Result<Vec<Stash>> {
        let text = self.output(&["stash", "list", "--format=%H%x00%gs"])?;
        let entries = text.lines().filter_map(|line| line.split_once('\0'));
        Ok(entries
            .map(|(oid, message)| Stash {
                oid: oid.to_owned(),
                message: clean(message),
            })
            .collect())
    }

    pub fn status(&self) -> Result<Status> {
        if self.bare {
            return Ok(Status::default());
        }
        let text = self.output(&["status", "--porcelain=v1", "--untracked-files=all", "-z"])?;
        Ok(parse_status(&text))
    }

    /// Stages a change, or unstages it.
    pub fn change(&self, unstage: bool, change: &Change) -> Result<()> {
        let mut command = self.git();
        let mut patch: &[u8] = &[];
        match (change, unstage) {
            (Change::All, false) => {
                command.args(["add", "-A"]);
            }
            // Without a path, reset would also forget a merge in progress.
            (Change::All, true) => {
                command.args(["reset", "-q", "--", "."]);
            }
            (Change::Paths(paths), false) => {
                command.args(["add", "-A", "--"]).args(paths);
            }
            (Change::Paths(paths), true) => {
                command.args(["reset", "-q", "--"]).args(paths);
            }
            (Change::Patch(bytes), _) => {
                command.args(["apply", "--cached", "--whitespace=nowarn"]);
                if unstage {
                    command.arg("--reverse");
                }
                command.arg("-");
                patch = bytes;
            }
        }
        feed(&mut command, patch)
    }

    /// Throws away changes in the working tree. `new_files` also deletes untracked files.
    pub fn discard(&self, change: &Change, new_files: bool) -> Result<()> {
        match change {
            Change::All => {
                // Checkout fails if there is nothing it could restore.
                if !self.output(&["diff", "--name-only"])?.is_empty() {
                    self.output(&["checkout", "--", "."])?;
                }
                if new_files {
                    self.output(&["clean", "-q", "-f", "-d"])?;
                }
            }
            Change::Paths(paths) if new_files => {
                for path in paths {
                    self.output(&["clean", "-q", "-f", "--", path])?;
                    if std::fs::symlink_metadata(self.root.join(path)).is_ok() {
                        bail!("git did not delete {path}, it may be another repository");
                    }
                }
            }
            Change::Paths(paths) => {
                let paths = paths.iter().map(String::as_str);
                let args: Vec<&str> = ["checkout", "--"].into_iter().chain(paths).collect();
                self.output(&args)?;
            }
            Change::Patch(bytes) => {
                let mut command = self.git();
                command.args(["apply", "--reverse", "--whitespace=nowarn", "-"]);
                feed(&mut command, bytes)?;
            }
        }
        Ok(())
    }

    fn config(&self, args: &[&str]) -> Command {
        let mut command = self.git();
        command.arg("config").args(args);
        if cfg!(test) {
            // Tests must not change the settings of whoever runs them.
            command.env("GIT_CONFIG_GLOBAL", self.root.join(".git/global"));
        }
        command
    }

    fn setting(&self, name: &str) -> Option<bool> {
        let output = self.config(&["--type=bool", "--get", name]).output().ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    /// Whether giti signs commits with GPG. Without a choice of its own, git's setting counts.
    pub fn signs(&self) -> bool {
        let own = self.setting(GPG_SIGN);
        own.or_else(|| self.setting("commit.gpgSign"))
            .unwrap_or(false)
    }

    /// Whether giti adds a Signed-off-by line to commits.
    pub fn signs_off(&self) -> bool {
        self.setting(SIGN_OFF).unwrap_or(false)
    }

    /// Changes a setting for this repository, or for all of them.
    pub fn set(&self, name: &str, on: bool, everywhere: bool) -> Result<()> {
        let scope = if everywhere { "--global" } else { "--local" };
        let output = self.config(&[scope, name, &on.to_string()]).output()?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        if everywhere {
            // A choice for this repository would hide the new one. Usually there is none.
            self.config(&["--local", "--unset-all", name]).output()?;
        }
        Ok(())
    }

    /// The command for an operation, with git's normal settings and the caller's terminal.
    pub fn command(&self, operation: &Operation) -> Command {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.root);
        // A setting also reaches the commits that a rebase or a merge makes.
        if let Some(sign) = self.setting(GPG_SIGN) {
            command.args(["-c", &format!("commit.gpgSign={sign}")]);
        }
        command.args(&operation.args);
        command.envs(operation.env.iter().map(|(name, value)| (name, value)));
        command
    }

    /// Fails if the repository isn't what the operation expects.
    pub fn check(&self, operation: &Operation) -> Result<()> {
        if let Some((revision, oid)) = &operation.expect {
            let now = self.output(&["rev-parse", "--verify", "--quiet", revision]);
            if now.ok().as_deref().map(str::trim) != Some(oid) {
                bail!("The repository has changed, try again");
            }
        }
        Ok(())
    }

    /// Runs an operation without the terminal.
    pub fn run(&self, operation: &Operation) -> Result<()> {
        self.check(operation)?;
        let output = self.command(operation).stdin(Stdio::null()).output()?;
        if !output.status.success() {
            let text = if output.stderr.trim_ascii().is_empty() {
                &output.stdout
            } else {
                &output.stderr
            };
            bail!("{}", String::from_utf8_lossy(text).trim());
        }
        Ok(())
    }

    /// Streams history to `emit` in batches until it returns false.
    /// `filter` limits it to HEAD and these refs.
    pub fn log(
        &self,
        has_head: bool,
        filter: Option<&[String]>,
        mut emit: impl FnMut(Vec<Commit>) -> bool,
    ) -> Result<()> {
        let mut command = self.git();
        command.args([
            "log",
            "-z",
            "--topo-order",
            "--no-color",
            "--no-show-signature",
            "--format=%H%x1f%P%x1f%at%x1f%an%x1f%s",
        ]);
        match filter {
            // Without any revision git would insist on HEAD.
            Some(refs) if has_head || !refs.is_empty() => command.args(refs),
            _ => command.args(["--branches", "--remotes", "--tags"]),
        };
        if has_head {
            command.arg("HEAD");
        }
        command.arg("--");
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr = child.stderr.take().context("no stderr")?;
        let errors = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = BufReader::new(stderr).read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).trim().to_owned()
        });

        let mut reader = BufReader::new(child.stdout.take().context("no stdout")?);
        let mut record = Vec::new();
        let mut batch = Vec::new();
        let mut limit = 256;
        loop {
            record.clear();
            if reader.read_until(0, &mut record)? == 0 {
                break;
            }
            if record.last() == Some(&0) {
                record.pop();
            }
            batch.extend(parse_commit(&String::from_utf8_lossy(&record)));
            if batch.len() >= limit {
                limit = 4096;
                if !emit(std::mem::take(&mut batch)) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(());
                }
            }
        }
        emit(batch);
        let status = child.wait()?;
        if !status.success() {
            bail!("{}", errors.join().unwrap_or_default());
        }
        Ok(())
    }

    /// The diff for a commit or local changes. `a...b` compares, and `commit:path` blames.
    pub fn detail(&self, oid: &str) -> Result<Detail> {
        if let Some((revision, path)) = oid.split_once(':') {
            return self.blame(revision, path);
        }
        if oid.contains("...") {
            return self.compare(oid);
        }
        match oid {
            WORKTREE => self.worktree_detail(),
            INDEX => {
                let (patch, cut) = self.patch(&["diff", "--cached", "--no-textconv"], &[])?;
                let mut detail = Detail::default();
                parse_patch(&String::from_utf8_lossy(&patch), &mut detail);
                detail.patch = patch;
                note_cut(&mut detail, cut);
                Ok(detail)
            }
            _ => {
                let (text, cut) = self.patch(
                    &[
                        "show",
                        "--no-show-signature",
                        "--diff-merges=first-parent",
                        "--date=format-local:%Y-%m-%d %H:%M:%S",
                        "--format=%H%x00%P%x00%an <%ae>%x00%ad%x00%cn <%ce>%x00%cd%x00%D%x00%B%x00",
                    ],
                    &[oid],
                )?;
                let mut detail = parse_show(&String::from_utf8_lossy(&text))?;
                note_cut(&mut detail, cut);
                Ok(detail)
            }
        }
    }

    /// Runs a diff command with user settings that change its format turned off.
    fn patch(&self, args: &[&str], revisions: &[&str]) -> Result<(Vec<u8>, bool)> {
        let mut child = self
            .git()
            .args(args)
            .args([
                "--patch",
                "--unified=3",
                "--no-color",
                "--no-ext-diff",
                "--find-renames",
                "--submodule=short",
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ])
            .args(revisions)
            .arg("--")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut bytes = Vec::new();
        let stdout = child.stdout.take().context("no stdout")?;
        stdout.take(MAX_PATCH_BYTES).read_to_end(&mut bytes)?;
        let cut = bytes.len() as u64 == MAX_PATCH_BYTES;
        if cut {
            let _ = child.kill();
        }
        let status = child.wait()?;
        if !cut && !status.success() {
            bail!("git {} failed", args[0]);
        }
        Ok((bytes, cut))
    }

    fn worktree_detail(&self) -> Result<Detail> {
        let lock = self.lock();
        let (patch, cut) = self.patch(&["diff", "--no-textconv"], &[])?;
        drop(lock);
        let mut detail = Detail::default();
        parse_patch(&String::from_utf8_lossy(&patch), &mut detail);
        detail.patch = patch;
        note_cut(&mut detail, cut);

        // Git leaves out conflicts it has no combined diff for, such as a deleted file.
        for (path, stages) in self.unmerged(&["--unmerged"])? {
            if let Some(file) = detail.files.iter_mut().find(|f| f.sources[0] == path) {
                file.status = 'U';
                continue;
            }
            begin_file(&mut detail, path, 'U');
            let text = if stages[1] && stages[2] {
                "conflict without a diff, press x to choose a version"
            } else {
                "deleted on one side and changed on the other, press x to choose"
            };
            detail.lines.push(DetailLine::new(LineKind::Note, text));
        }

        let list = self.output(&["ls-files", "--others", "--exclude-standard", "-z"])?;
        let paths: Vec<&str> = list.split('\0').filter(|p| !p.is_empty()).collect();
        for path in paths.iter().take(MAX_UNTRACKED_FILES) {
            self.push_untracked(path, &mut detail);
        }
        if paths.len() > MAX_UNTRACKED_FILES {
            let more = paths.len() - MAX_UNTRACKED_FILES;
            let text = format!("{more} more untracked files not shown");
            detail.lines.push(DetailLine::new(LineKind::Note, text));
        }
        Ok(detail)
    }

    fn push_untracked(&self, path: &str, detail: &mut Detail) {
        let full = self.root.join(path);
        let content = match std::fs::symlink_metadata(&full) {
            Ok(m) if !m.is_file() => Err("not a regular file"),
            Ok(m) if m.len() > MAX_UNTRACKED_BYTES => Err("file is too large to show"),
            Ok(_) => std::fs::read(&full).map_err(|_| "file could not be read"),
            Err(_) => Err("file could not be read"),
        };
        let content = content.and_then(|bytes| {
            if bytes.contains(&0) {
                Err("binary file")
            } else {
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            }
        });
        begin_file(detail, path.to_owned(), '?');
        match content {
            Ok(text) => {
                for (n, line) in text.lines().enumerate() {
                    let mut line = DetailLine::new(LineKind::Add, clean(line));
                    line.new = Some(n as u32 + 1);
                    detail.lines.push(line);
                }
                if let Some(file) = detail.files.last_mut() {
                    file.added = text.lines().count();
                }
            }
            Err(reason) => detail.lines.push(DetailLine::new(LineKind::Note, reason)),
        }
    }
}

/// Runs a command with `input` on its standard input.
fn feed(command: &mut Command, input: &[u8]) -> Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    // If git stops reading early, its own error below says why.
    let _ = child.stdin.take().context("no stdin")?.write_all(input);
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Expands tabs and replaces characters that could move the cursor or reorder text.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut column = 0;
    for c in text.chars() {
        match c {
            '\t' => {
                let width = 4 - column % 4;
                out.extend(std::iter::repeat_n(' ', width));
                column += width;
                continue;
            }
            '\r' => continue,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => out.push('\u{fffd}'),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
        column += 1;
    }
    out
}

fn parse_commit(record: &str) -> Option<Commit> {
    let mut fields = record.splitn(5, '\x1f');
    Some(Commit {
        oid: fields.next().filter(|oid| !oid.is_empty())?.to_owned(),
        parents: fields
            .next()?
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        time: fields.next()?.parse().unwrap_or(0),
        author: clean(fields.next()?),
        subject: clean(fields.next()?),
    })
}

fn parse_refs(list: &str, head: Option<String>, branch: Option<String>) -> Refs {
    let mut refs = Refs {
        head,
        branch,
        ..Refs::default()
    };
    for line in list.lines() {
        let fields: Vec<&str> = line.split('\0').collect();
        let [name, oid, peeled, symref] = fields[..] else {
            continue;
        };
        // origin/HEAD only repeats another remote branch.
        if !symref.is_empty() {
            continue;
        }
        let (kind, short) = if let Some(short) = name.strip_prefix("refs/heads/") {
            (RefKind::Local, short)
        } else if let Some(short) = name.strip_prefix("refs/remotes/") {
            (RefKind::Remote, short)
        } else if let Some(short) = name.strip_prefix("refs/tags/") {
            (RefKind::Tag, short)
        } else {
            continue;
        };
        refs.all.push(Ref {
            name: short.to_owned(),
            kind,
            current: kind == RefKind::Local && refs.branch.as_deref() == Some(short),
            oid: if peeled.is_empty() { oid } else { peeled }.to_owned(),
        });
    }
    refs.all.sort_by_key(|r| (!r.current, r.kind as u8));
    for r in &refs.all {
        refs.by_oid
            .entry(r.oid.clone())
            .or_default()
            .push(r.clone());
    }
    refs
}

fn parse_status(text: &str) -> Status {
    let mut status = Status::default();
    let mut entries = text.split('\0');
    while let Some(entry) = entries.next() {
        let &[x, y, ..] = entry.as_bytes() else {
            continue;
        };
        if x == b'?' {
            status.untracked += 1;
            continue;
        }
        if matches!((x, y), (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D')) {
            status.unstaged += 1;
            continue;
        }
        status.staged += usize::from(x != b' ');
        status.unstaged += usize::from(y != b' ');
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            entries.next();
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args([
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    fn history(repo: &Repo) -> Vec<Commit> {
        let mut commits = Vec::new();
        let has_head = repo.refs().unwrap().head.is_some();
        repo.log(has_head, None, |batch| {
            commits.extend(batch);
            true
        })
        .unwrap();
        commits
    }

    #[test]
    fn reads_a_real_repository() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"]);
        let repo = Repo::open(path).unwrap();
        assert!(history(&repo).is_empty());

        std::fs::write(path.join("a b.txt"), "one\ntwo\n").unwrap();
        git(path, &["add", "."]);
        git(path, &["commit", "-qm", "First\n\nBody text"]);
        git(path, &["checkout", "-qb", "feat"]);
        std::fs::write(path.join("a b.txt"), "one\n2\n").unwrap();
        git(path, &["commit", "-qam", "Change"]);
        git(path, &["checkout", "-q", "main"]);
        git(
            path,
            &["merge", "-q", "--no-ff", "-m", "Merge feat", "feat"],
        );
        git(path, &["tag", "-a", "v1", "-m", "v1"]);

        let commits = history(&repo);
        let subjects: Vec<&str> = commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(subjects, ["Merge feat", "Change", "First"]);
        assert_eq!(commits[0].parents.len(), 2);

        let refs = repo.refs().unwrap();
        assert_eq!(refs.branch.as_deref(), Some("main"));
        let names: Vec<&str> = refs.by_oid[&commits[0].oid]
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, ["main", "v1"]);

        let merge = repo.detail(&commits[0].oid).unwrap();
        assert_eq!(merge.files.len(), 1);
        assert_eq!(merge.files[0].path, "a b.txt");
        assert_eq!((merge.files[0].added, merge.files[0].deleted), (1, 1));
        let first = repo.detail(&commits[2].oid).unwrap();
        assert_eq!(first.files[0].status, 'A');
        assert!(first.lines.iter().any(|l| l.text == "Body text"));

        std::fs::write(path.join("a b.txt"), "staged\n").unwrap();
        git(path, &["add", "."]);
        std::fs::write(path.join("new.txt"), "hello\n").unwrap();
        let status = repo.status().unwrap();
        assert_eq!(
            (status.staged, status.unstaged, status.untracked),
            (1, 0, 1)
        );
        assert_eq!(repo.detail(INDEX).unwrap().files[0].path, "a b.txt");
        let worktree = repo.detail(WORKTREE).unwrap();
        assert_eq!(worktree.files[0].status, '?');
        assert_eq!(worktree.files[0].added, 1);
    }

    #[test]
    fn shows_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"]);
        for (branch, text) in [("main", "base\n"), ("feat", "theirs\n"), ("main", "ours\n")] {
            if branch == "feat" {
                git(path, &["checkout", "-qb", "feat"]);
            } else if text == "ours\n" {
                git(path, &["checkout", "-q", "main"]);
            }
            std::fs::write(path.join("f"), text).unwrap();
            git(path, &["add", "."]);
            git(path, &["commit", "-qm", text.trim()]);
        }
        let merge = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(["merge", "feat"])
            .output()
            .unwrap();
        assert!(!merge.status.success());

        let repo = Repo::open(path).unwrap();
        let status = repo.status().unwrap();
        assert_eq!((status.staged, status.unstaged), (0, 1));
        let detail = repo.detail(WORKTREE).unwrap();
        assert_eq!(detail.files[0].status, 'U');
        assert_eq!(detail.files[0].path, "f");
        assert!(detail.lines.iter().any(|l| l.text == "ours"));
    }

    fn cached(dir: &Path, path: &str) -> Vec<u8> {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["show", &format!(":{path}")])
            .output();
        output.unwrap().stdout
    }

    /// Commits `old`, writes `new`, then stages the changed lines `pick` accepts.
    fn stage_lines(name: &str, old: &[u8], new: &[u8], pick: &[&str]) -> (Repo, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"]);
        git(path, &["config", "core.autocrlf", "false"]);
        std::fs::write(path.join(name), old).unwrap();
        git(path, &["add", "."]);
        git(path, &["commit", "-qm", "First"]);
        std::fs::write(path.join(name), new).unwrap();
        let repo = Repo::open(path).unwrap();
        let detail = repo.detail(WORKTREE).unwrap();
        for text in pick.iter().rev() {
            let i = detail.lines.iter().position(|l| l.text == *text).unwrap();
            let change = detail.select(0, i..i + 1, false).unwrap();
            repo.change(false, &change).unwrap();
        }
        (repo, dir)
    }

    #[test]
    fn user_settings_do_not_hide_anything() {
        let (repo, dir) = stage_lines("f", b"a\n", b"a\n", &[]);
        git(dir.path(), &["config", "log.showRoot", "false"]);
        git(dir.path(), &["config", "status.showUntrackedFiles", "no"]);
        let root = history(&repo).remove(0);
        assert_eq!(repo.detail(&root.oid).unwrap().files.len(), 1);
        std::fs::create_dir(dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("d/1"), "").unwrap();
        std::fs::write(dir.path().join("d/2"), "").unwrap();
        assert_eq!(repo.status().unwrap().untracked, 2);
    }

    #[test]
    fn part_of_a_staged_deletion_is_refused() {
        let (repo, dir) = stage_lines("f", b"a\nb\n", b"a\nb\n", &[]);
        git(dir.path(), &["rm", "-q", "f"]);
        let detail = repo.detail(INDEX).unwrap();
        let i = detail.lines.iter().position(|l| l.text == "b").unwrap();
        assert!(detail.select(0, i..i + 1, true).is_err());
        let all = detail.select(0, detail.file_lines(0), true).unwrap();
        repo.change(true, &all).unwrap();
        assert_eq!(repo.status().unwrap().staged, 0);
    }

    #[test]
    fn stages_and_unstages_single_lines() {
        let old = b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
        let new = b"1\nnew a\nnew b\n3\n4\n5\n6\n7\n8\n9\n10\n11\nend\n12\n";
        // Git quotes this name in patches. Windows doesn't allow quotes in names.
        let name = if cfg!(windows) {
            "a ğ.txt"
        } else {
            "a \"b\".txt"
        };
        let (repo, dir) = stage_lines(name, old, new, &["new b", "end"]);
        let both = b"1\n2\nnew b\n3\n4\n5\n6\n7\n8\n9\n10\n11\nend\n12\n";
        assert_eq!(cached(dir.path(), name), both);

        let detail = repo.detail(INDEX).unwrap();
        let i = detail.lines.iter().position(|l| l.text == "end").unwrap();
        let hunk = detail.hunk_lines(0, i).unwrap();
        repo.change(true, &detail.select(0, hunk, true).unwrap())
            .unwrap();
        let one = b"1\n2\nnew b\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
        assert_eq!(cached(dir.path(), name), one);
        repo.change(true, &Change::All).unwrap();
        assert_eq!(cached(dir.path(), name), old);
        assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), new);
    }

    #[test]
    fn repeated_lines_are_staged_where_they_were_selected() {
        let old = "x\n".repeat(40);
        let mut lines: Vec<&str> = old.lines().collect();
        lines.insert(30, "late");
        lines.insert(10, "early");
        let new = lines.join("\n") + "\n";
        let (_repo, dir) = stage_lines("f", old.as_bytes(), new.as_bytes(), &["late"]);
        let expected = format!("{}late\n{}", "x\n".repeat(30), "x\n".repeat(10));
        assert_eq!(cached(dir.path(), "f"), expected.as_bytes());
    }

    #[test]
    fn staging_keeps_bytes_that_are_not_text() {
        let new = b"a\r\n\xff\tz\r\nb\r\n";
        let (_repo, dir) = stage_lines("f", b"a\r\nb\r\n", new, &["\u{fffd}   z"]);
        assert_eq!(cached(dir.path(), "f"), new);
    }

    #[test]
    fn a_last_line_without_newline_is_staged_whole() {
        let (repo, dir) = stage_lines("f", b"a\nb", b"a\nc", &[]);
        let detail = repo.detail(WORKTREE).unwrap();
        let i = detail.lines.iter().position(|l| l.text == "c").unwrap();
        assert!(detail.select(0, i..i + 1, false).is_err());
        let hunk = detail.hunk_lines(0, i).unwrap();
        repo.change(false, &detail.select(0, hunk, false).unwrap())
            .unwrap();
        assert_eq!(cached(dir.path(), "f"), b"a\nc");
    }

    #[test]
    fn part_of_a_new_file_can_be_unstaged() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        std::fs::write(dir.path().join("f"), "a\nb\nc\n").unwrap();
        let repo = Repo::open(dir.path()).unwrap();
        let untracked = repo.detail(WORKTREE).unwrap();
        assert!(untracked.select(0, 0..4, false).is_err());
        let paths = Change::Paths(untracked.files[0].sources.clone());
        repo.change(false, &paths).unwrap();

        let detail = repo.detail(INDEX).unwrap();
        let i = detail.lines.iter().position(|l| l.text == "b").unwrap();
        repo.change(true, &detail.select(0, i..i + 1, true).unwrap())
            .unwrap();
        assert_eq!(cached(dir.path(), "f"), b"a\nc\n");
        repo.change(true, &Change::All).unwrap();
        assert_eq!(repo.status().unwrap().untracked, 1);
    }

    #[test]
    fn a_staged_rename_is_unstaged_whole() {
        let (repo, dir) = stage_lines("old", b"a\nb\n", b"a\nb\n", &[]);
        git(dir.path(), &["mv", "old", "new"]);
        let detail = repo.detail(INDEX).unwrap();
        assert_eq!(detail.files[0].sources, ["new", "old"]);
        repo.change(true, &Change::Paths(detail.files[0].sources.clone()))
            .unwrap();
        assert_eq!(repo.status().unwrap().staged, 0);
    }

    #[test]
    fn status_skips_the_old_name_of_a_rename() {
        let status = parse_status("R  new\0?? old\0 M b\0?? c\0");
        assert_eq!(
            (status.staged, status.unstaged, status.untracked),
            (1, 1, 1)
        );
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        assert_eq!(clean("a\tb\x1b[2J\r"), "a   b\u{fffd}[2J");
    }
}
