//! Application state and how it reacts to events.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use crossterm::event::{Event as Input, KeyEventKind};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::layout::Rect;

use crate::git::{
    Change, Commit, Detail, FileCommit, INDEX, Operation, Ref, RefKind, Refs, Repo, Resolution,
    Status, WORKTREE,
};
use crate::graph::{Layout, Row};
use crate::highlight::Highlights;
use crate::words::Ranges;

mod background;
mod columns;
mod commands;
mod diff;
mod edit;
mod field;
mod input;
mod inspect;
mod operations;
mod places;
mod search;

use background::{Request, spawn_details, spawn_poll};
use columns::Columns;
pub use columns::{DiffRow, column_widths};
pub use commands::Command;
use diff::Landing;
pub use diff::View;
pub use field::Field;
use places::Place;
pub use search::Search;
use search::matches;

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
    /// Turns this setting on or off, and with `true` at the end for all repositories.
    Set(&'static str, bool, bool),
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
    /// Commits to combine into one.
    pub marked: Vec<String>,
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
    /// Hides the diff while the graph has the focus.
    pub graph_only: bool,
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
            marked: Vec::new(),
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
            graph_only: false,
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
        if operation.moves_head {
            self.marked.clear();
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
                match result {
                    Ok(()) => self.marked.retain(|oid| self.index.contains_key(oid)),
                    Err(e) => self.error = Some(e),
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

    pub fn diff_hidden(&self) -> bool {
        self.graph_only && !self.zoom && self.focus == Focus::Graph
    }

    fn toggle_graph_only(&mut self) {
        self.graph_only = !self.diff_hidden();
        if self.graph_only {
            self.zoom = false;
            self.focus = Focus::Graph;
            self.diff_anchor = None;
        }
    }

    fn resize(&mut self, height: u16) {
        // The divider takes one row.
        let room = u32::from(self.areas.main.height.saturating_sub(1));
        if room > 6 && !self.zoom && !self.diff_hidden() {
            let height = u32::from(height).clamp(3, room - 3);
            self.split = (height * 1000).div_ceil(room) as u16;
        }
    }
}

/// Puts Cancel first, so that enter alone never does anything dangerous.
fn with_cancel(mut options: Vec<(String, Action)>) -> Vec<(String, Action)> {
    options.insert(0, ("Cancel".into(), Action::Cancel));
    options
}

/// The branch that gives a commit its color.
fn branch_name(refs: &[Ref]) -> Option<&str> {
    let named = refs.iter().find(|r| r.kind != RefKind::Tag)?;
    match named.kind {
        RefKind::Remote => named.name.split_once('/').map(|(_, name)| name),
        _ => Some(&named.name),
    }
}

#[cfg(test)]
mod tests;
