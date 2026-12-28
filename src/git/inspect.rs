//! Answers questions about history: who changed a line, what a branch adds, where HEAD was.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};

use super::diff::{begin_file, note_cut, parse_patch, unquote};
use super::{Detail, DetailLine, LineKind, Repo, WORKTREE, clean};

const MAX_ENTRIES: &str = "--max-count=500";

/// Lists commits with the files they change, for `parse_found`.
const LIST_FILES: &[&str] = &[
    "log",
    "--name-only",
    "--no-color",
    "--no-show-signature",
    "--no-ext-diff",
    MAX_ENTRIES,
    "--format=%x01%H%x1f%as%x1f%an%x1f%s",
];

/// The commit that last changed a line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Origin {
    /// `None` for changes that aren't committed.
    pub oid: Option<String>,
    pub author: String,
    pub time: i64,
    /// The path of the file in that commit.
    pub path: String,
}

/// A commit that changed a file, and the file's path at that time.
#[derive(Clone, Debug, PartialEq)]
pub struct FileCommit {
    pub oid: String,
    pub date: String,
    pub author: String,
    pub subject: String,
    pub path: String,
}

/// A change to a branch that can be undone.
#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub what: String,
    pub when: String,
    /// Where the branch was before.
    pub before: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub current: bool,
}

impl Repo {
    pub fn resolve_revision(&self, text: &str) -> Result<String> {
        let revision = format!("{text}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", "--end-of-options"];
        match self.output(&[&args[..], &[&revision]].concat()) {
            Ok(oid) => Ok(oid.trim().to_owned()),
            Err(_) => bail!("{text} is not a commit here"),
        }
    }

    /// How many commits of HEAD are on no remote branch, as far as the last fetch knows.
    pub fn unshared(&self) -> Result<usize> {
        let count = self.output(&["rev-list", "--count", "HEAD", "--not", "--remotes"])?;
        Ok(count.trim().parse()?)
    }

    /// What `range` changes, written as `base...tip`.
    pub(super) fn compare(&self, range: &str) -> Result<Detail> {
        let (base, tip) = range.split_once("...").unwrap_or((range, "HEAD"));
        if self.output(&["merge-base", base, tip]).is_err() {
            bail!("These two have no history in common");
        }
        let count = self.output(&["rev-list", "--count", &format!("{base}..{tip}")])?;
        let (patch, cut) = self.patch(&["diff", "--no-textconv"], &[range])?;
        let mut detail = Detail::default();
        let short = |oid: &str| oid.get(..10).unwrap_or(oid).to_owned();
        for (label, value) in [
            ("commit", short(tip)),
            ("against", short(base)),
            ("adds", format!("{} commits", count.trim())),
        ] {
            let text = format!("{label:<10} {value}");
            detail.lines.push(DetailLine::new(LineKind::Meta, text));
        }
        parse_patch(&String::from_utf8_lossy(&patch), &mut detail);
        if detail.files.is_empty() {
            detail
                .lines
                .push(DetailLine::new(LineKind::Note, "no changes"));
        }
        note_cut(&mut detail, cut);
        Ok(detail)
    }

    pub(super) fn blame(&self, revision: &str, path: &str) -> Result<Detail> {
        let mut args = vec!["blame", "--porcelain"];
        if revision != WORKTREE {
            args.push(revision);
        }
        args.extend(["--", path]);
        let text = self.output(&args)?;
        let mut detail = Detail::default();
        begin_file(&mut detail, path.to_owned(), 'M');
        detail.lines.extend(parse_blame(&text));
        Ok(detail)
    }

    /// Commits that changed a file, following it through renames.
    pub fn file_history(&self, revision: &str, path: &str) -> Result<Vec<FileCommit>> {
        let args = ["--follow", revision, "--", path];
        let text = self.output(&[LIST_FILES, &args].concat())?;
        Ok(parse_found(&text, path))
    }

    /// Commits on any branch that added or removed `text`. Case matters if it has capitals.
    pub fn commits_changing(&self, text: &str) -> Result<Vec<FileCommit>> {
        let pickaxe = format!("-S{text}");
        let mut args = LIST_FILES.to_vec();
        args.extend([
            "--no-textconv",
            "--branches",
            "--remotes",
            "--tags",
            &pickaxe,
        ]);
        if !text.chars().any(char::is_uppercase) {
            args.push("-i");
        }
        if self
            .output(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .is_ok()
        {
            args.push("HEAD");
        }
        args.push("--");
        Ok(parse_found(&self.output(&args)?, ""))
    }

    /// What happened to a branch or HEAD, newest first.
    pub fn moves(&self, reference: &str) -> Result<Vec<Move>> {
        let text = self.output(&[
            "log",
            "--walk-reflogs",
            "--no-color",
            "--no-show-signature",
            "--no-patch",
            "--date=relative",
            MAX_ENTRIES,
            "--format=%H%x1f%gd%x1f%gs",
            reference,
            "--",
        ])?;
        let entries: Vec<Vec<&str>> = text
            .lines()
            .map(|l| l.splitn(3, '\x1f').collect())
            .collect();
        let moves = entries.windows(2).filter_map(|pair| {
            let [oid, selector, what] = pair[0][..] else {
                return None;
            };
            let when = selector.rsplit_once("@{").map_or("", |(_, when)| when);
            let before = *pair[1].first()?;
            (before != oid).then(|| Move {
                what: clean(what),
                when: when.trim_end_matches('}').to_owned(),
                before: before.to_owned(),
            })
        });
        Ok(moves.collect())
    }

    /// The main worktree comes first.
    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        let text = self.output(&["worktree", "list", "--porcelain"])?;
        let root = self.root.canonicalize().ok();
        let mut worktrees: Vec<Worktree> = Vec::new();
        for line in text.lines() {
            if let Some(path) = line.strip_prefix("worktree ") {
                let path = PathBuf::from(path);
                let current = root.is_some() && path.canonicalize().ok() == root;
                worktrees.push(Worktree {
                    path,
                    branch: None,
                    current,
                });
            } else if let (Some(branch), Some(last)) = (
                line.strip_prefix("branch refs/heads/"),
                worktrees.last_mut(),
            ) {
                last.branch = Some(branch.to_owned());
            }
        }
        Ok(worktrees)
    }

    /// The web address of a remote, if it has one.
    pub fn web_page(&self, remote: &str) -> Option<WebPage> {
        let url = self.output(&["remote", "get-url", "--", remote]).ok()?;
        WebPage::new(url.trim())
    }
}

fn parse_found(text: &str, path: &str) -> Vec<FileCommit> {
    let commits = text.split('\x01').filter_map(|record| {
        let (header, paths) = record.split_once('\n')?;
        let mut fields = header.splitn(4, '\x1f');
        let changed = paths.lines().find(|line| !line.is_empty());
        Some(FileCommit {
            oid: fields.next()?.to_owned(),
            date: fields.next()?.to_owned(),
            author: clean(fields.next()?),
            subject: clean(fields.next()?),
            path: changed.map_or_else(|| path.to_owned(), unquote),
        })
    });
    commits.collect()
}

fn parse_blame(text: &str) -> Vec<DetailLine> {
    let mut origins: HashMap<&str, Origin> = HashMap::new();
    let mut shared: HashMap<&str, Arc<Origin>> = HashMap::new();
    let mut lines = Vec::new();
    // The commit and line number that the next line of code belongs to.
    let mut at: Option<(&str, u32)> = None;
    for line in text.split('\n') {
        if let Some(code) = line.strip_prefix('\t') {
            let Some((oid, number)) = at.take() else {
                continue;
            };
            let origin = shared
                .entry(oid)
                .or_insert_with(|| Arc::new(origins.remove(oid).unwrap_or_default()));
            let mut line = DetailLine::new(LineKind::Context, clean(code));
            line.new = Some(number);
            line.origin = Some(origin.clone());
            lines.push(line);
            continue;
        }
        let Some((oid, _)) = at else {
            let mut fields = line.split(' ');
            let oid = fields.next().unwrap_or_default();
            if let Some(number) = fields.nth(1).and_then(|n| n.parse().ok()) {
                at = Some((oid, number));
                let committed = oid.bytes().any(|b| b != b'0');
                origins.entry(oid).or_insert_with(|| Origin {
                    oid: committed.then(|| oid.to_owned()),
                    ..Origin::default()
                });
            }
            continue;
        };
        if let Some(origin) = origins.get_mut(oid) {
            if let Some(author) = line.strip_prefix("author ") {
                origin.author = clean(author);
            } else if let Some(time) = line.strip_prefix("author-time ") {
                origin.time = time.parse().unwrap_or(0);
            } else if let Some(path) = line.strip_prefix("filename ") {
                origin.path = unquote(path);
            }
        }
    }
    lines
}

/// Where a repository can be seen in the browser.
#[derive(Clone, Debug, PartialEq)]
pub struct WebPage {
    pub url: String,
    host: Host,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Host {
    GitHub,
    GitLab,
    Bitbucket,
    Other,
}

impl WebPage {
    fn new(remote: &str) -> Option<Self> {
        let (scheme, rest) = match remote.split_once("://") {
            Some(("http", rest)) => ("http", rest),
            Some(("https", rest)) => ("https", rest),
            Some(("ssh" | "git+ssh", rest)) => ("ssh", rest),
            Some(_) => return None,
            None => ("scp", remote),
        };
        let separator = if scheme == "scp" { ':' } else { '/' };
        let (host, path) = rest.split_once(separator)?;
        // A slash or a single letter before the colon means a local path.
        if host.contains(['/', '\\']) || (scheme == "scp" && host.len() < 2) {
            return None;
        }
        let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
        // An SSH port says nothing about the web server.
        let host = match scheme {
            "ssh" => host.split(':').next()?,
            _ => host,
        };
        let path = path.trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        if host.is_empty() || path.is_empty() {
            return None;
        }
        let kind = if host.contains("github") {
            Host::GitHub
        } else if host.contains("gitlab") {
            Host::GitLab
        } else if host.contains("bitbucket") {
            Host::Bitbucket
        } else {
            Host::Other
        };
        let web = if scheme == "http" { "http" } else { "https" };
        Some(Self {
            url: format!("{web}://{host}/{}", encode(path)),
            host: kind,
        })
    }

    pub fn commit(&self, oid: &str) -> String {
        let folder = match self.host {
            Host::GitLab => "-/commit",
            Host::Bitbucket => "commits",
            Host::GitHub | Host::Other => "commit",
        };
        format!("{}/{folder}/{oid}", self.url)
    }

    /// The page that starts a pull request, on the sites where it is known.
    pub fn pull_request(&self, branch: &str) -> Option<String> {
        let branch = encode(branch);
        let page = match self.host {
            Host::GitHub => format!("compare/{branch}?expand=1"),
            Host::GitLab => {
                format!("-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}")
            }
            Host::Bitbucket => format!("pull-requests/new?source={branch}"),
            Host::Other => return None,
        };
        Some(format!("{}/{page}", self.url))
    }
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b.into());
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_have_web_pages() {
        for remote in [
            "git@github.com:a/b.git",
            "ssh://git@github.com:22/a/b.git",
            "https://token@github.com/a/b/",
        ] {
            let page = WebPage::new(remote).unwrap();
            assert_eq!(page.commit("1"), "https://github.com/a/b/commit/1");
            let request = page.pull_request("fix/#1").unwrap();
            assert_eq!(request, "https://github.com/a/b/compare/fix/%231?expand=1");
        }
        let page = WebPage::new("http://gitlab.local:8080/a/b/c.git").unwrap();
        assert_eq!(
            page.commit("1"),
            "http://gitlab.local:8080/a/b/c/-/commit/1"
        );
        for remote in ["../origin", "/srv/a.git", "file:///a", "C:\\a", "C:/a"] {
            assert_eq!(WebPage::new(remote), None, "{remote}");
        }
    }

    #[test]
    fn blame_names_the_commit_of_each_line() {
        let text = "aa 1 1 1\nauthor Ada\nauthor-time 5\nfilename f\n\tone\n\
            00 2 2 1\nauthor Not Committed Yet\nfilename f\n\ttwo\naa 2 3 1\n\tauthor x\n";
        let lines = parse_blame(text);
        let origin = |i: usize| lines[i].origin.as_ref().unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!((origin(0).author.as_str(), origin(0).time), ("Ada", 5));
        assert_eq!(origin(1).oid, None);
        assert_eq!(origin(2), origin(0));
        assert_eq!(
            (lines[2].text.as_str(), lines[2].new),
            ("author x", Some(3))
        );
    }
}
