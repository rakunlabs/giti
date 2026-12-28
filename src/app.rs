//! Application state and how it reacts to events.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{Event as Input, KeyEventKind};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::layout::Rect;

use crate::git::LineKind;
use crate::git::{
    Change, Commit, Detail, FileCommit, INDEX, Operation, Ref, RefKind, Refs, Repo, Resolution,
    Status, WORKTREE,
};
use crate::graph::{Layout, Row};
use crate::highlight::{Highlighter, Highlights};
use crate::words::{self, Ranges, changed_words};

mod columns;
mod edit;
mod field;
mod input;
mod inspect;
mod operations;
mod places;

use columns::Columns;
pub use columns::{DiffRow, column_widths};
pub use field::Field;
use places::Place;

const POLL: Duration = Duration::from_secs(2);

pub enum Event {
    Input(Input),
    Refs(u64, Refs),
    Poll(u64, Refs, Status),
    Changed(Result<(), String>),
    Finished(Operation, Result<(), String>),
    Commits(u64, Vec<Commit>),
    Loaded(u64, Result<(), String>),
    Detail(u64, String, Result<Detail, String>),
    Highlights(u64, String, Highlights),
    /// Commits for the question in `App::awaiting`.
    Found(Lookup, Result<Vec<FileCommit>, String>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Focus {
    Graph,
    Diff,
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Search,
    NextMatch,
    PreviousMatch,
    Back,
    Forward,
    Refs,
    Head,
    Parent,
    Child,
    NextFile,
    PreviousFile,
    Line,
    Zoom,
    SideBySide,
    Stage,
    SelectLines,
    Discard,
    Commit,
    Amend,
    Checkout,
    NewBranch,
    Delete,
    Tag,
    PushTag,
    Resolve,
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Reset,
    Edit,
    Undo,
    Continue,
    Abort,
    Stash,
    Stashes,
    Fetch,
    Pull,
    Push,
    Remotes,
    Upstream,
    Find,
    History,
    Blame,
    Compare,
    Filter,
    Browse,
    RenameBranch,
    Worktrees,
    Compact,
    Copy,
    Reload,
    LastError,
    Palette,
    Quit,
}

type Entry = (Command, &'static str, &'static str);

/// Every command with its key, in the groups of the command list.
const GROUPS: &[(&str, &[Entry])] = &[
    (
        "Move around",
        &[
            (Command::Search, "Search commits or the open diff", "/"),
            (Command::NextMatch, "Next match", "n"),
            (Command::PreviousMatch, "Previous match", "N"),
            (Command::Back, "Go back to where you were", "<"),
            (Command::Forward, "Go forward again", ">"),
            (Command::Refs, "Go to branch or tag", "b"),
            (Command::Head, "Go to HEAD", "H"),
            (Command::Parent, "Go to parent commit", "p"),
            (Command::Child, "Go to child commit", "c"),
            (Command::NextFile, "Next file in diff", "]"),
            (Command::PreviousFile, "Previous file in diff", "["),
            (Command::Line, "Go to line in file", ":"),
        ],
    ),
    (
        "Look closer",
        &[
            (Command::Zoom, "Toggle full-screen diff", "enter"),
            (Command::SideBySide, "Toggle side-by-side diff (split)", "|"),
            (
                Command::Find,
                "Find commits that changed a text (log -S)",
                "i",
            ),
            (Command::History, "Show file history (log)", "L"),
            (Command::Blame, "Blame: show who changed each line", "w"),
            (
                Command::Compare,
                "Compare with branch or commit (diff)",
                "a",
            ),
            (Command::Filter, "Filter branches in the graph", "F"),
            (Command::Browse, "Open in the browser", "W"),
            (Command::Copy, "Copy commit SHA", "y"),
        ],
    ),
    (
        "Changes",
        &[
            (Command::Stage, "Stage or unstage", "s"),
            (
                Command::SelectLines,
                "Select lines to stage or discard",
                "v",
            ),
            (Command::Discard, "Discard changes (restore)", "d"),
            (Command::Commit, "Commit staged changes", "C"),
            (Command::Amend, "Amend last commit", "A"),
            (Command::Stash, "Stash all changes", "S"),
            (Command::Stashes, "Show stashes", "U"),
            (Command::Resolve, "Resolve conflict", "x"),
            (Command::Continue, "Continue merge or rebase", ""),
            (Command::Abort, "Abort merge or rebase", ""),
        ],
    ),
    (
        "Branches and tags",
        &[
            (Command::Checkout, "Check out branch or tag (switch)", "o"),
            (Command::NewBranch, "Create branch here", "B"),
            (Command::RenameBranch, "Rename branch", ""),
            (Command::Tag, "Create tag here", "T"),
            (Command::Delete, "Delete branch or tag", "D"),
            (Command::Merge, "Merge into current branch", "m"),
            (Command::Rebase, "Rebase current branch", "e"),
            (Command::Worktrees, "Show or change worktrees", ""),
        ],
    ),
    (
        "Selected commit",
        &[
            (Command::CherryPick, "Cherry-pick this commit", ""),
            (Command::Revert, "Revert this commit", "V"),
            (Command::Reset, "Reset branch to this commit", "X"),
            (
                Command::Edit,
                "Edit commit: reword, squash, fixup or drop",
                "E",
            ),
            (Command::Undo, "Undo what changed this branch (reflog)", "Z"),
        ],
    ),
    (
        "Remotes",
        &[
            (Command::Fetch, "Fetch all remotes", "f"),
            (Command::Pull, "Pull", "u"),
            (Command::Push, "Push", "P"),
            (Command::PushTag, "Push tag", ""),
            (Command::Remotes, "Show or change remotes", "R"),
            (Command::Upstream, "Show or change upstream", "t"),
        ],
    ),
    (
        "giti",
        &[
            (Command::LastError, "Show the last error", "!"),
            (Command::Compact, "Toggle lines between commits", "z"),
            (Command::Reload, "Reload repository", "r"),
            (Command::Quit, "Quit", "q"),
        ],
    ),
];

fn commands() -> impl Iterator<Item = &'static Entry> {
    GROUPS.iter().flat_map(|(_, commands)| *commands)
}

#[derive(Clone, Debug)]
pub enum Action {
    Run(Command),
    Goto(String),
    Operate(Operation),
    Resolve(String, Resolution),
    Menu(String, Vec<(String, Action)>),
    Ask(Prompt),
    /// Goes to a commit and then to this file in its diff.
    GotoFile(String, String),
    /// Goes to where this commit changed a text: commit, file and text.
    GotoText(String, String, String),
    /// Runs a command on the file with this position in the diff.
    File(Command, usize),
    /// Throws changes away, and with `true` also deletes new files.
    Discard(Change, bool),
    /// Shows what the second commit adds to the first.
    Compare(String, String),
    Filter(Option<Vec<String>>),
    Open(String),
    OpenWorktree(PathBuf),
    Copy(String),
    Cancel,
}

#[derive(Clone, Debug)]
pub enum Question {
    /// Name of a branch that starts at this commit.
    Branch(String),
    StashMessage,
    /// Name of a tag for this commit.
    Tag(String),
    /// Message of the tag with this name, for this commit.
    TagMessage(String, String),
    /// Name of a new remote.
    Remote,
    /// URL of the new remote with this name.
    NewRemoteUrl(String),
    /// New URL of this remote.
    RemoteUrl(String),
    /// New push URL of this remote.
    RemotePushUrl(String),
    /// New name of this remote.
    RemoteName(String),
    /// Number of a line in the file under the cursor.
    Line,
    /// Text to find in the changes of all commits.
    Find,
    /// New name of this branch.
    BranchName(String),
    /// Commit to compare this one with.
    Compare(String),
    /// Branch of a new worktree, which starts at this commit if the branch is new.
    WorktreeBranch(String),
    /// Folder of the new worktree for this branch and commit.
    WorktreePath(String, String),
}

/// Asks for a line of text.
#[derive(Clone, Debug)]
pub struct Prompt {
    pub title: String,
    pub text: Field,
    pub question: Question,
}

impl Prompt {
    fn new(title: impl Into<String>, question: Question) -> Self {
        Self {
            title: title.into(),
            text: Field::default(),
            question,
        }
    }

    fn with_text(mut self, text: &str) -> Self {
        self.text = text.into();
        self
    }

    fn optional(&self) -> bool {
        matches!(
            self.question,
            Question::StashMessage | Question::TagMessage(..)
        )
    }
}

pub struct Item {
    pub label: String,
    pub hint: String,
    pub action: Action,
}

pub struct Picker {
    pub title: String,
    pub query: Field,
    pub items: Vec<Item>,
    pub shown: Vec<usize>,
    pub selected: usize,
    /// Headings, and the item that each one is above.
    pub headings: Vec<(usize, &'static str)>,
}

impl Picker {
    fn new(title: impl Into<String>, items: Vec<Item>) -> Self {
        Self {
            title: title.into(),
            query: Field::default(),
            shown: (0..items.len()).collect(),
            items,
            selected: 0,
            headings: Vec::new(),
        }
    }

    fn filter(&mut self) {
        let pattern = Pattern::parse(&self.query, CaseMatching::Smart, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buffer = Vec::new();
        let mut scored: Vec<(u32, usize)> = (0..self.items.len())
            .filter_map(|i| {
                let text = Utf32Str::new(&self.items[i].label, &mut buffer);
                Some((pattern.score(text, &mut matcher)?, i))
            })
            .collect();
        scored.sort_by_key(|&(score, i)| (std::cmp::Reverse(score), i));
        self.shown = scored.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
    }
}

#[derive(Default)]
pub struct Search {
    pub query: Field,
    pub typing: bool,
    /// Searches the lines of the diff instead of the commits.
    pub in_diff: bool,
    pub matches: Vec<usize>,
}

/// Something to look up in the history in the background.
#[derive(Clone, Debug, PartialEq)]
pub enum Lookup {
    File(String),
    Text(String),
}

/// Text in a window of its own.
pub struct Message {
    pub title: String,
    pub text: String,
    pub scroll: usize,
}

/// Something other than its own diff to show for a commit.
pub struct View {
    /// The commit that has to stay selected.
    pub commit: String,
    /// What to ask `Repo::detail` for.
    pub key: String,
}

/// Where to put the cursor once the diff arrives.
enum Landing {
    File(String),
    Line(u32),
    /// The first change with this text in a file.
    Text(String, String),
    /// Cursor and the first line on screen.
    Exact(usize, usize),
}

/// Where things were last drawn, for paging and the mouse.
#[derive(Default)]
pub struct Areas {
    /// Everything the divider moves in, from the graph to the bottom of the diff.
    pub main: Rect,
    pub divider: Rect,
    pub graph: Rect,
    pub diff: Rect,
    pub files: Rect,
    pub files_offset: usize,
}

pub struct App {
    pub repo: Repo,
    pub refs: Refs,
    pub status: Status,
    pub commits: Vec<Commit>,
    pub rows: Vec<Row>,
    pub loading: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub message: Option<Message>,
    last_error: Option<String>,

    pub selected: usize,
    pub offset: usize,
    pub focus: Focus,
    pub zoom: bool,
    pub detail: Option<(String, Result<Detail, String>)>,
    /// Colors for the code in `detail`, as far as they are ready.
    pub highlights: Highlights,
    /// What changed inside the lines of `detail`, as far as they were on screen.
    pub changed_words: HashMap<usize, Ranges>,
    /// The first row on screen. It has more than one line if there are two columns.
    pub diff_scroll: usize,
    pub diff_cursor: usize,
    /// The other end of the line selection, while there is one.
    pub diff_anchor: Option<usize>,
    pub diff_column: usize,
    pub side_by_side: bool,
    /// Whether the diff has room for two columns.
    wide: bool,
    /// The rows of `detail` while it is shown side by side.
    columns: Option<Columns>,
    pub compact: bool,
    /// Height of the graph in thousandths of the space it shares with the diff.
    pub split: u16,
    pub dragging: bool,
    pub search: Search,
    pub picker: Option<Picker>,
    pub prompt: Option<Prompt>,
    pub areas: Areas,
    pub clipboard: Option<String>,
    /// Asks the main loop to open this address in the browser.
    pub open: Option<String>,
    pub view: Option<View>,
    /// Refs in the graph besides HEAD, or `None` for all.
    pub filter: Option<Vec<String>>,
    /// Asks the main loop to run this in the terminal.
    pub terminal: Option<Operation>,
    pub quit: bool,

    /// What has to be on screen first, and where to go in it.
    landing: Option<(String, Landing)>,
    awaiting: Option<Lookup>,
    /// Where the user was before the last jumps.
    pub back: Vec<Place>,
    ahead: Vec<Place>,
    layout: Layout,
    index: HashMap<String, usize>,
    /// Select this commit once it has loaded.
    target: Option<String>,
    requested: Option<String>,
    generation: Arc<AtomicU64>,
    /// New refs wait here until their history arrives, so the old one stays on screen.
    pending: Option<Refs>,
    follow_head: bool,
    /// Counts changes to the repository, so that older results can be dropped.
    epoch: Arc<AtomicU64>,
    /// The last change is done, but the diff doesn't show it yet.
    busy: bool,
    /// An operation or a change is running in the background.
    running: bool,
    wake: Sender<()>,
    events: Sender<Event>,
    details: Sender<Request>,
    /// The lines on screen when colors were last asked for.
    colored: Range<usize>,
}

impl App {
    pub fn new(repo: Repo, events: Sender<Event>) -> Self {
        let epoch = Arc::<AtomicU64>::default();
        let details = spawn_details(repo.clone(), events.clone());
        let wake = spawn_poll(repo.clone(), events.clone(), epoch.clone());
        Self {
            repo,
            refs: Refs::default(),
            status: Status::default(),
            commits: Vec::new(),
            rows: Vec::new(),
            loading: false,
            error: None,
            notice: None,
            message: None,
            last_error: None,
            selected: 0,
            offset: 0,
            focus: Focus::Graph,
            zoom: false,
            detail: None,
            highlights: Highlights::new(),
            changed_words: HashMap::new(),
            colored: 0..0,
            diff_scroll: 0,
            diff_cursor: 0,
            diff_anchor: None,
            diff_column: 0,
            side_by_side: false,
            wide: true,
            columns: None,
            compact: true,
            split: 480,
            dragging: false,
            search: Search::default(),
            picker: None,
            prompt: None,
            areas: Areas::default(),
            clipboard: None,
            open: None,
            view: None,
            filter: None,
            landing: None,
            awaiting: None,
            back: Vec::new(),
            ahead: Vec::new(),
            terminal: None,
            quit: false,
            layout: Layout::default(),
            index: HashMap::new(),
            target: None,
            requested: None,
            generation: Arc::default(),
            pending: None,
            follow_head: false,
            epoch,
            busy: false,
            running: false,
            wake,
            events,
            details,
        }
    }

    pub fn reload(&mut self) {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.loading = true;
        self.pending = None;
        self.outdate();
        if self.target.is_none() {
            self.target = self.commits.get(self.selected).map(|c| c.oid.clone());
        }

        let (repo, events) = (self.repo.clone(), self.events.clone());
        let current = self.generation.clone();
        let filter = self.filter.clone();
        std::thread::spawn(move || {
            let refs = match repo.refs() {
                Ok(refs) => refs,
                Err(e) => {
                    let _ = events.send(Event::Loaded(generation, Err(e.to_string())));
                    return;
                }
            };
            let has_head = refs.head.is_some();
            // A ref that was deleted would make git fail.
            let filter = filter.map(|mut names| {
                names.retain(|name| refs.all.iter().any(|r| r.full_name() == *name));
                names
            });
            let _ = events.send(Event::Refs(generation, refs));

            let result = repo.log(has_head, filter.as_deref(), |batch| {
                current.load(Ordering::Relaxed) == generation
                    && events.send(Event::Commits(generation, batch)).is_ok()
            });
            let result = result.map_err(|e| e.to_string());
            let _ = events.send(Event::Loaded(generation, result));
        });
    }

    /// Drops results that are still on their way and asks for the diff again.
    fn outdate(&mut self) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
        self.requested = None;
    }

    pub fn finish(&mut self, operation: Operation, succeeded: bool) {
        self.follow_head = succeeded && operation.moves_head;
        if self.follow_head {
            self.target = None;
        }
        self.reload();
        if succeeded {
            self.notice = Some(operation.done);
        }
    }

    pub fn handle(&mut self, event: Event) {
        let current = self.generation.load(Ordering::Relaxed);
        match event {
            Event::Input(Input::Key(key)) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Input(Input::Mouse(mouse)) => self.mouse(mouse),
            Event::Input(_) => {}
            Event::Refs(g, refs) if g == current => {
                self.pending = Some(refs);
            }
            Event::Poll(epoch, refs, status) if epoch == self.epoch.load(Ordering::Relaxed) => {
                if self.pending.is_some() {
                    return;
                }
                if refs != self.refs {
                    self.reload();
                    return;
                }
                self.set_status(status);
                // Editing a changed file again doesn't show in the status.
                let view = self.view.as_ref();
                let steady = view.is_some_and(|v| !v.key.starts_with(WORKTREE));
                if self.local_selected() && !steady {
                    self.requested = None;
                }
            }
            Event::Changed(result) => {
                self.running = false;
                self.outdate();
                self.busy = result.is_ok() && self.local_selected();
                if let Err(e) = result {
                    self.error = Some(e);
                }
                let _ = self.wake.send(());
            }
            Event::Finished(operation, result) => {
                self.running = false;
                match result {
                    Ok(()) => self.finish(operation, true),
                    // Even a failed command can leave changes behind.
                    Err(e) => {
                        self.error = Some(e);
                        self.outdate();
                        let _ = self.wake.send(());
                    }
                }
            }
            Event::Commits(g, batch) if g == current => {
                if let Some(refs) = self.pending.take() {
                    if std::mem::take(&mut self.follow_head) || self.target.is_none() {
                        self.target = refs.head.clone();
                    }
                    if let Some(names) = &mut self.filter {
                        names.retain(|name| refs.all.iter().any(|r| r.full_name() == *name));
                    }
                    self.refs = refs;
                    self.commits.clear();
                    self.selected = 0;
                    self.outdate();
                    self.rebuild();
                    self.set_status(self.status);
                    let _ = self.wake.send(());
                }
                for commit in batch {
                    self.commits.push(commit);
                    self.lay_out(self.commits.len() - 1);
                }
                self.select_target();
            }
            Event::Loaded(g, result) if g == current => {
                self.loading = false;
                self.pending = None;
                if let Err(e) = result {
                    self.error = Some(e);
                }
                if self.target.take().is_some() {
                    self.select(self.selected);
                }
            }
            Event::Detail(g, oid, detail)
                if g == self.epoch.load(Ordering::Relaxed)
                    && self.requested.as_ref() == Some(&oid) =>
            {
                self.busy = false;
                let same = matches!((&self.detail, &detail),
                    (Some((shown, Ok(old))), Ok(new)) if *shown == oid && old == new);
                if same {
                    return;
                }
                let last = detail
                    .as_ref()
                    .map_or(0, |d| d.lines.len().saturating_sub(1));
                self.diff_cursor = self.diff_cursor.min(last);
                self.diff_anchor = None;
                self.detail = Some((oid, detail));
                self.rearrange();
                self.diff_scroll = self.diff_scroll.min(self.row_of(self.diff_cursor));
                self.highlights.clear();
                self.changed_words.clear();
                self.land();
                if self.search.in_diff {
                    self.search.matches = self.find_matches();
                }
            }
            Event::Found(lookup, commits) => self.show_found(lookup, commits),
            Event::Highlights(g, oid, highlights)
                if g == self.epoch.load(Ordering::Relaxed)
                    && self.detail.as_ref().is_some_and(|(shown, _)| *shown == oid) =>
            {
                self.highlights.extend(highlights);
            }
            _ => {}
        }
    }

    /// Asks for the selected commit's diff if it isn't loaded or on its way.
    pub fn request_detail(&mut self) {
        let Some(commit) = self.commits.get(self.selected) else {
            return;
        };
        let moved = self.view.as_ref().is_some_and(|v| v.commit != commit.oid);
        if moved && !self.loading {
            self.view = None;
        }
        let oid = self.shown_key().unwrap_or_default().to_owned();
        let elsewhere = self.landing.as_ref().is_some_and(|(key, _)| *key != oid);
        if elsewhere && self.target.is_none() && !self.loading {
            self.landing = None;
        }
        if self.requested.as_ref() == Some(&oid) {
            let lines = self.lines_on_screen();
            if self.colored != lines {
                self.colored = lines;
                let _ = self.details.send(Request::Color(self.colored.clone()));
            }
            return;
        }
        // The same commit after a reload keeps its place in the diff.
        if self.detail.as_ref().is_none_or(|(shown, _)| *shown != oid) {
            self.diff_scroll = 0;
            self.diff_cursor = 0;
            self.diff_anchor = None;
            self.diff_column = 0;
            if self.search.in_diff {
                self.search.matches.clear();
            }
        }
        self.requested = Some(oid.clone());
        let epoch = self.epoch.load(Ordering::Relaxed);
        self.colored = self.lines_on_screen();
        let load = Request::Load(epoch, oid, self.colored.clone());
        let _ = self.details.send(load);
    }

    /// What the lower half shows: the selected commit, or a view of it.
    fn shown_key(&self) -> Option<&str> {
        let oid = &self.commits.get(self.selected)?.oid;
        let view = self.view.as_ref().filter(|v| v.commit == *oid);
        Some(view.map_or(oid, |v| &v.key))
    }

    /// Moves the cursor to where the last jump wanted it.
    fn land(&mut self) {
        let Some(Ok(detail)) = self.current_detail() else {
            return;
        };
        let Some((_, landing)) = self
            .landing
            .as_ref()
            .filter(|(key, _)| Some(key.as_str()) == self.shown_key())
        else {
            return;
        };
        let centered = |line: usize| {
            let above = usize::from(self.areas.diff.height) / 2;
            (line, self.row_of(line).saturating_sub(above))
        };
        let header = |line: usize| (line, self.row_of(line));
        let file = |path: &str| detail.files.iter().position(|f| f.sources[0] == *path);
        let found = match landing {
            Landing::File(path) => file(path).map(|i| header(detail.files[i].line)),
            Landing::Line(n) => {
                let line = detail.lines.iter().position(|l| l.new == Some(*n));
                line.map(centered)
            }
            Landing::Text(path, text) => file(path).map(|i| {
                let text = text.to_lowercase();
                let mut lines = detail.file_lines(i);
                let line = lines.find(|n| {
                    let line = &detail.lines[*n];
                    matches!(line.kind, LineKind::Add | LineKind::Delete)
                        && !words::find(&line.text, &text).is_empty()
                });
                line.map_or(header(detail.files[i].line), centered)
            }),
            Landing::Exact(cursor, scroll) => {
                let last = detail.lines.len().saturating_sub(1);
                Some(((*cursor).min(last), self.row_of((*scroll).min(last))))
            }
        };
        self.landing = None;
        if let Some((cursor, scroll)) = found {
            self.diff_cursor = cursor;
            self.diff_scroll = scroll;
            self.diff_anchor = None;
        }
    }

    /// Finds what changed inside the lines on screen.
    pub fn compare_words(&mut self, rows: usize) {
        let Some(Ok(detail)) = self.current_detail() else {
            return;
        };
        let mut found: HashMap<usize, Ranges> = HashMap::new();
        for i in self.lines_in(self.diff_scroll..self.diff_scroll + rows) {
            let changed = matches!(detail.lines[i].kind, LineKind::Add | LineKind::Delete);
            if changed && !self.changed_words.contains_key(&i) && !found.contains_key(&i) {
                found.extend(changed_words(detail, i));
            }
        }
        self.changed_words.extend(found);
    }

    /// The selected commit's diff, or `None` while it loads.
    pub fn current_detail(&self) -> Option<&Result<Detail, String>> {
        let oid = self.shown_key()?;
        let (shown, detail) = self.detail.as_ref()?;
        (shown == oid).then_some(detail)
    }

    fn loaded_detail(&self) -> Option<&Detail> {
        self.current_detail()?.as_ref().ok()
    }

    fn set_status(&mut self, status: Status) {
        self.status = status;
        let head: Vec<String> = self.refs.head.iter().cloned().collect();
        let mut local = Vec::new();
        let row = |oid: &str, parents, subject: &str| Commit {
            oid: oid.to_owned(),
            parents,
            author: String::new(),
            time: 0,
            subject: subject.to_owned(),
        };
        if status.unstaged + status.untracked > 0 {
            let parents = if status.staged > 0 {
                vec![INDEX.to_owned()]
            } else {
                head.clone()
            };
            local.push(row(WORKTREE, parents, "Uncommitted changes"));
        }
        if status.staged > 0 {
            local.push(row(INDEX, head, "Staged changes"));
        }
        let old = self.local_rows();
        if self.commits[..old] == local[..] {
            return;
        }
        let count = local.len();
        let selected = self.commits.get(self.selected).map(|c| c.oid.clone());
        let row = local.iter().position(|c| Some(&c.oid) == selected.as_ref());
        self.commits.splice(0..old, local);
        self.selected = match row {
            Some(row) => row,
            None if self.selected < old => 0,
            None if selected.is_some() => self.selected - old + count,
            None => 0,
        };
        // Keep the top rows in view if they were in view.
        if self.offset > 0 {
            self.offset = (self.offset + count).saturating_sub(old);
        }
        self.rebuild();
        if self.target.is_some() {
            self.select_target();
        } else {
            self.select(self.selected);
        }
    }

    /// How many rows at the top show local changes.
    pub fn local_rows(&self) -> usize {
        let rows = self.commits.iter().take(2);
        rows.filter(|c| c.is_local_changes()).count()
    }

    pub fn local_selected(&self) -> bool {
        self.selected < self.local_rows()
    }

    fn rebuild(&mut self) {
        let branches = self
            .refs
            .by_oid
            .values()
            .filter_map(|refs| branch_name(refs));
        self.layout = Layout::new(self.refs.head.as_deref(), branches);
        self.rows.clear();
        self.index.clear();
        if !self.search.in_diff {
            self.search.matches.clear();
        }
        for i in 0..self.commits.len() {
            self.lay_out(i);
        }
    }

    fn lay_out(&mut self, i: usize) {
        let commit = &self.commits[i];
        let refs = self.refs.by_oid.get(&commit.oid);
        let branch = refs.and_then(|refs| branch_name(refs));
        let row = self.layout.push(&commit.oid, &commit.parents, branch);
        self.rows.push(row);
        self.index.insert(commit.oid.clone(), i);
        let searching = !self.search.in_diff && !self.search.query.is_empty();
        if searching && matches(commit, &self.search.query.to_lowercase()) {
            self.search.matches.push(i);
        }
    }

    fn select_target(&mut self) {
        if let Some(&i) = self.target.as_ref().and_then(|oid| self.index.get(oid)) {
            self.select(i);
        }
    }

    pub fn row_height(&self) -> usize {
        if self.compact { 1 } else { 2 }
    }

    pub fn visible_commits(&self) -> usize {
        usize::from(self.areas.graph.height)
            .div_ceil(self.row_height())
            .max(1)
    }

    pub fn select(&mut self, i: usize) {
        self.target = None;
        self.selected = i.min(self.commits.len().saturating_sub(1));
        let height = self.visible_commits();
        if self.selected < self.offset {
            self.offset = self.selected;
        } else if self.selected >= self.offset + height {
            self.offset = self.selected + 1 - height;
        }
    }

    /// Selects a commit and centers it when it was out of view.
    fn jump(&mut self, i: usize) {
        let height = self.visible_commits();
        if i < self.offset || i >= self.offset + height {
            self.offset = i.saturating_sub(height / 2);
        }
        self.select(i);
    }

    fn goto(&mut self, oid: String) {
        match self.index.get(&oid) {
            Some(&i) => self.jump(i),
            None if self.loading => self.target = Some(oid),
            None => {
                self.landing = None;
                self.notice = Some(if self.filter.is_some() {
                    "The filter hides this commit, press F to change it".into()
                } else {
                    "Commit is not in this history".into()
                });
            }
        }
    }

    /// The commits or lines of the diff that match the search.
    fn find_matches(&self) -> Vec<usize> {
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

    fn show_match(&mut self, i: usize) {
        if self.search.in_diff {
            self.show_line(i);
        } else {
            self.jump(i);
        }
    }

    fn update_search(&mut self) {
        self.search.matches = self.find_matches();
        let at = self.search_position();
        let next = self.search.matches.iter().find(|&&i| i >= at);
        if let Some(&i) = next.or(self.search.matches.first()) {
            self.show_match(i);
        }
    }

    fn step_match(&mut self, forward: bool) {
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

    fn run(&mut self, command: Command) {
        match command {
            Command::Search => {
                self.remember();
                self.search = Search {
                    typing: true,
                    in_diff: self.focus != Focus::Graph,
                    ..Search::default()
                };
                if self.search.in_diff {
                    self.focus = Focus::Diff;
                }
            }
            Command::NextMatch => self.step_match(true),
            Command::PreviousMatch => self.step_match(false),
            Command::Back => self.travel(true),
            Command::Forward => self.travel(false),
            Command::Refs => {
                let items = self.refs.all.iter().map(|r| Item {
                    label: r.name.clone(),
                    hint: if r.current { "current" } else { r.kind.label() }.into(),
                    action: Action::Goto(r.oid.clone()),
                });
                self.picker = Some(Picker::new("Go to branch or tag", items.collect()));
            }
            Command::Head => {
                if let Some(oid) = self.refs.head.clone() {
                    self.remember();
                    self.goto(oid);
                }
            }
            Command::Parent => {
                let commit = self.commits.get(self.selected);
                if let Some(oid) = commit.and_then(|c| c.parents.first()).cloned() {
                    self.remember();
                    self.goto(oid);
                }
            }
            Command::Child => {
                let Some(oid) = self.commits.get(self.selected).map(|c| &c.oid) else {
                    return;
                };
                let child = self.commits[..self.selected]
                    .iter()
                    .rposition(|c| c.parents.contains(oid));
                if let Some(i) = child {
                    self.remember();
                    self.jump(i);
                }
            }
            Command::NextFile => self.step_file(1),
            Command::PreviousFile => self.step_file(-1),
            Command::Line => self.ask_line(),
            Command::Zoom => {
                if !self.zoom {
                    self.remember();
                }
                self.zoom = !self.zoom;
                self.focus = if self.zoom { Focus::Diff } else { Focus::Graph };
            }
            Command::SideBySide => self.toggle_columns(),
            Command::Stage => self.stage(),
            Command::SelectLines => {
                self.focus = Focus::Diff;
                self.diff_anchor = match self.diff_anchor {
                    Some(_) => None,
                    None => Some(self.diff_cursor),
                };
            }
            Command::Discard => self.pick_discard(),
            Command::Commit => self.commit_staged(),
            Command::Amend => self.amend(),
            Command::Checkout => self.pick_checkout(),
            Command::NewBranch => {
                let (oid, short) = self.selected_revision();
                self.prompt = Some(Prompt::new(
                    format!("New branch at {short}"),
                    Question::Branch(oid),
                ));
            }
            Command::Delete => self.pick_deletion(),
            Command::Tag => {
                let (oid, short) = self.selected_revision();
                self.prompt = Some(Prompt::new(
                    format!("New tag at {short}"),
                    Question::Tag(oid),
                ));
            }
            Command::PushTag => self.pick_tag_to_push(),
            Command::Resolve => self.pick_resolution(),
            Command::Merge => self.pick_merge(),
            Command::Rebase => self.pick_rebase(),
            Command::CherryPick => self.cherry_pick(),
            Command::Revert => self.revert(),
            Command::Reset => self.pick_reset(),
            Command::Edit => self.pick_edit(),
            Command::Undo => self.pick_undo(),
            Command::Continue => self.continue_unfinished(),
            Command::Abort => self.abort_unfinished(),
            Command::Stash if self.status == Status::default() => {
                self.notice = Some("There are no changes to stash".into());
            }
            Command::Stash => {
                self.prompt = Some(Prompt::new(
                    "Stash message (optional)",
                    Question::StashMessage,
                ));
            }
            Command::Stashes => self.pick_stash(),
            Command::Fetch => {
                self.operate(Operation::new(&["fetch", "--all"], "Fetched").in_terminal());
            }
            Command::Pull => self.pull(),
            Command::Push => self.push(),
            Command::Remotes => self.pick_remote(),
            Command::Upstream => self.pick_upstream(),
            Command::Find => {
                let title = "Find commits that added or removed this text";
                self.prompt = Some(Prompt::new(title, Question::Find));
            }
            Command::History => self.pick_file_history(),
            Command::Blame => self.blame(),
            Command::Compare => self.pick_comparison(),
            Command::Filter => self.pick_filter(),
            Command::Browse => self.pick_web_page(),
            Command::RenameBranch => self.pick_rename(),
            Command::Worktrees => self.pick_worktree(),
            Command::Compact => {
                self.compact = !self.compact;
                self.select(self.selected);
            }
            Command::Copy => {
                if let Some(commit) = self.selected_commit() {
                    let notice = format!("Copied {}", commit.short());
                    self.clipboard = Some(commit.oid.clone());
                    self.notice = Some(notice);
                }
            }
            Command::Reload => {
                self.error = None;
                self.reload();
            }
            Command::LastError => {
                let Some(text) = self.last_error.clone() else {
                    self.notice = Some("Nothing has gone wrong".into());
                    return;
                };
                self.message = Some(Message {
                    title: "Last error".into(),
                    text,
                    scroll: 0,
                });
            }
            Command::Palette => {
                let items = commands().map(|(command, label, key)| Item {
                    label: (*label).into(),
                    hint: (*key).into(),
                    action: Action::Run(*command),
                });
                let mut picker = Picker::new("Commands", items.collect());
                let mut start = 0;
                for (name, commands) in GROUPS {
                    picker.headings.push((start, name));
                    start += commands.len();
                }
                self.picker = Some(picker);
            }
            Command::Quit => self.quit = true,
        }
    }

    /// The selected commit, unless local changes are selected.
    fn selected_commit(&self) -> Option<&Commit> {
        let commit = self.commits.get(self.selected)?;
        (!commit.is_local_changes()).then_some(commit)
    }

    /// The selected commit and its short name, or HEAD while local changes are selected.
    fn selected_revision(&self) -> (String, String) {
        match self.selected_commit() {
            Some(commit) => (commit.oid.clone(), commit.short().to_owned()),
            None => ("HEAD".into(), "HEAD".into()),
        }
    }

    pub fn has_conflicts(&self) -> bool {
        self.loaded_detail()
            .is_some_and(|d| d.files.iter().any(|f| f.status == 'U'))
    }

    /// A menu that does nothing unless another option is chosen.
    fn confirm(&mut self, title: String, options: Vec<(String, Action)>) {
        self.menu(title, with_cancel(options));
    }

    fn menu(&mut self, title: String, options: Vec<(String, Action)>) {
        let items = options.into_iter().map(|(label, action)| Item {
            label,
            hint: String::new(),
            action,
        });
        self.picker = Some(Picker::new(title, items.collect()));
    }

    fn step(&mut self, delta: isize) {
        match self.focus {
            Focus::Graph => self.select(self.selected.saturating_add_signed(delta)),
            Focus::Diff => self.move_cursor(delta),
            Focus::Files => self.step_file(delta),
        }
    }

    fn last_line(&self) -> usize {
        self.line_count().saturating_sub(1)
    }

    fn line_count(&self) -> usize {
        self.loaded_detail().map_or(0, |d| d.lines.len())
    }

    /// Scrolls the diff and keeps the cursor inside it.
    fn scroll_diff(&mut self, delta: isize) {
        let last = self.last_row();
        let height = usize::from(self.areas.diff.height).max(1);
        self.diff_scroll = self.diff_scroll.saturating_add_signed(delta).min(last);
        let bottom = (self.diff_scroll + height - 1).min(last);
        let row = self.row_of(self.diff_cursor);
        if !(self.diff_scroll..=bottom).contains(&row) {
            self.diff_cursor = self.line_at(row.clamp(self.diff_scroll, bottom));
        }
    }

    /// Moves the cursor and scrolls the diff to keep it in view.
    fn move_cursor(&mut self, delta: isize) {
        let height = usize::from(self.areas.diff.height).max(1);
        let by_row = self.columns.is_some() && self.diff_anchor.is_none();
        self.diff_cursor = if by_row && delta.unsigned_abs() > 1 {
            let row = self.row_of(self.diff_cursor).saturating_add_signed(delta);
            self.line_at(row.min(self.last_row()))
        } else {
            // In two columns this goes down the old lines of a change, then the new ones.
            let line = self.diff_cursor.saturating_add_signed(delta);
            line.min(self.last_line())
        };
        let row = self.row_of(self.diff_cursor);
        let lowest = (row + 1).saturating_sub(height);
        self.diff_scroll = self.diff_scroll.clamp(lowest, row);
    }

    /// Selected lines of the diff, first and last.
    pub fn line_selection(&self) -> Option<(usize, usize)> {
        let anchor = self.diff_anchor?;
        Some((anchor.min(self.diff_cursor), anchor.max(self.diff_cursor)))
    }

    fn resize(&mut self, height: u16) {
        // The divider takes one row.
        let room = u32::from(self.areas.main.height.saturating_sub(1));
        if room > 6 && !self.zoom {
            let height = u32::from(height).clamp(3, room - 3);
            self.split = (height * 1000).div_ceil(room) as u16;
        }
    }

    /// The file under the cursor of the diff.
    pub fn current_file(&self) -> Option<usize> {
        let files = &self.loaded_detail()?.files;
        files
            .partition_point(|f| f.line <= self.diff_cursor)
            .checked_sub(1)
    }

    /// Moves the cursor of the diff to a line and centers it when it was out of view.
    fn show_line(&mut self, line: usize) {
        let height = usize::from(self.areas.diff.height).max(1);
        let row = self.row_of(line);
        if row < self.diff_scroll || row >= self.diff_scroll + height {
            self.diff_scroll = row.saturating_sub(height / 2);
        }
        self.diff_cursor = line;
    }

    fn step_file(&mut self, delta: isize) {
        let next = match self.current_file() {
            Some(i) => i.saturating_add_signed(delta),
            None if delta > 0 => delta as usize - 1,
            None => return,
        };
        self.show_file(next);
    }

    fn show_file(&mut self, i: usize) {
        let line = self.loaded_detail().and_then(|detail| {
            let last = detail.files.len().checked_sub(1)?;
            Some(detail.files[i.min(last)].line)
        });
        if let Some(line) = line {
            self.diff_scroll = self.row_of(line);
            self.diff_cursor = line;
            self.diff_anchor = None;
        }
    }
}

/// Puts Cancel first, so that enter alone never does anything dangerous.
fn with_cancel(mut options: Vec<(String, Action)>) -> Vec<(String, Action)> {
    options.insert(0, ("Cancel".into(), Action::Cancel));
    options
}

/// What the thread that loads diffs should do.
enum Request {
    /// Loads a diff, which has these lines on screen.
    Load(u64, String, Range<usize>),
    /// Colors these lines and the ones around them.
    Color(Range<usize>),
}

/// Loads the diffs it is asked for, one at a time, and colors the lines on screen.
fn spawn_details(repo: Repo, events: Sender<Event>) -> Sender<Request> {
    let (sender, requests) = mpsc::channel();
    std::thread::spawn(move || {
        let mut shown: Option<(u64, String, Highlighter)> = None;
        let mut wanted = 0..0;
        let mut working = false;
        loop {
            let first = if working {
                None
            } else {
                match requests.recv() {
                    Ok(request) => Some(request),
                    Err(_) => break,
                }
            };
            // Moving quickly queues many commits, and only the last one is still wanted.
            let mut load = None;
            for request in first.into_iter().chain(requests.try_iter()) {
                match request {
                    Request::Load(epoch, oid, lines) => {
                        load = Some((epoch, oid));
                        wanted = lines;
                    }
                    Request::Color(lines) => wanted = lines,
                }
            }
            if let Some((epoch, oid)) = load {
                let detail = repo.detail(&oid).map_err(|e| e.to_string());
                let event = Event::Detail(epoch, oid.clone(), detail.clone());
                if events.send(event).is_err() {
                    break;
                }
                // Local changes are read again and again, mostly without a difference.
                let old = shown.take().map(|(.., highlighter)| highlighter);
                shown = detail.ok().map(|detail| {
                    let old = old.filter(|old| old.is_for(&detail));
                    let highlighter = old.unwrap_or_else(|| Highlighter::new(detail));
                    (epoch, oid, highlighter)
                });
                if let Some((epoch, oid, highlighter)) = &shown
                    && !highlighter.done.is_empty()
                {
                    let colors = highlighter.done.clone();
                    let _ = events.send(Event::Highlights(*epoch, oid.clone(), colors));
                }
            }
            working = false;
            if let Some((epoch, oid, highlighter)) = &mut shown
                && let Some(colors) = highlighter.advance(&wanted)
            {
                working = true;
                let event = Event::Highlights(*epoch, oid.clone(), colors);
                if events.send(event).is_err() {
                    break;
                }
            }
        }
    });
    sender
}

/// Checks the repository for changes now and then, or at once when woken.
fn spawn_poll(repo: Repo, events: Sender<Event>, epoch: Arc<AtomicU64>) -> Sender<()> {
    let (sender, wakes) = mpsc::channel();
    std::thread::spawn(move || {
        let mut wait = POLL;
        loop {
            match wakes.recv_timeout(wait) {
                Ok(()) => while wakes.try_recv().is_ok() {},
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let started = Instant::now();
            let epoch = epoch.load(Ordering::Relaxed);
            if let (Ok(refs), Ok(status)) = (repo.refs(), repo.status())
                && events.send(Event::Poll(epoch, refs, status)).is_err()
            {
                break;
            }
            // Large repositories are checked less often.
            wait = POLL.max(started.elapsed() * 10);
        }
    });
    sender
}

/// The branch that gives a commit its color.
fn branch_name(refs: &[Ref]) -> Option<&str> {
    let named = refs.iter().find(|r| r.kind != RefKind::Tag)?;
    match named.kind {
        RefKind::Remote => named.name.split_once('/').map(|(_, name)| name),
        _ => Some(&named.name),
    }
}

fn matches(commit: &Commit, query: &str) -> bool {
    commit.subject.to_lowercase().contains(query)
        || commit.author.to_lowercase().contains(query)
        || commit.oid.starts_with(query)
}

#[cfg(test)]
mod tests;
