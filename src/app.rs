//! Application state and how it reacts to events.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::layout::{Position, Rect};

use crate::git::{Commit, Detail, INDEX, Operation, RefKind, Refs, Repo, Status, WORKTREE};
use crate::graph::{Layout, Row};

mod operations;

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
    Refs,
    Head,
    Parent,
    Child,
    NextFile,
    PreviousFile,
    Zoom,
    Stage,
    SelectLines,
    Commit,
    Amend,
    Checkout,
    NewBranch,
    DeleteBranch,
    Merge,
    CherryPick,
    Continue,
    Abort,
    Stash,
    Stashes,
    Fetch,
    Pull,
    Push,
    Compact,
    Copy,
    Reload,
    Palette,
    Quit,
}

pub const COMMANDS: &[(Command, &str, &str)] = &[
    (Command::Search, "Search commits", "/"),
    (Command::NextMatch, "Next match", "n"),
    (Command::PreviousMatch, "Previous match", "N"),
    (Command::Refs, "Go to branch or tag", "b"),
    (Command::Head, "Go to HEAD", "H"),
    (Command::Parent, "Go to parent commit", "p"),
    (Command::Child, "Go to child commit", "c"),
    (Command::NextFile, "Next file in diff", "]"),
    (Command::PreviousFile, "Previous file in diff", "["),
    (Command::Zoom, "Toggle full-screen diff", "enter"),
    (Command::Stage, "Stage or unstage", "s"),
    (Command::SelectLines, "Select lines to stage", "v"),
    (Command::Commit, "Commit staged changes", "C"),
    (Command::Amend, "Amend last commit", "A"),
    (Command::Checkout, "Check out branch or tag", "o"),
    (Command::NewBranch, "Create branch here", "B"),
    (Command::DeleteBranch, "Delete branch", "D"),
    (Command::Merge, "Merge into current branch", "m"),
    (Command::CherryPick, "Cherry-pick this commit", ""),
    (Command::Continue, "Continue merge or rebase", ""),
    (Command::Abort, "Abort merge or rebase", ""),
    (Command::Stash, "Stash all changes", "S"),
    (Command::Stashes, "Show stashes", "U"),
    (Command::Fetch, "Fetch all remotes", "f"),
    (Command::Pull, "Pull", "u"),
    (Command::Push, "Push", "P"),
    (Command::Compact, "Toggle lines between commits", "z"),
    (Command::Copy, "Copy commit SHA", "y"),
    (Command::Reload, "Reload repository", "r"),
    (Command::Quit, "Quit", "q"),
];

#[derive(Clone, Debug)]
pub enum Action {
    Run(Command),
    Goto(String),
    Operate(Operation),
    Menu(String, Vec<(String, Action)>),
    Cancel,
}

#[derive(Clone, Debug)]
pub enum Question {
    /// Name of a branch that starts at this commit.
    Branch(String),
    StashMessage,
}

/// Asks for a line of text.
pub struct Prompt {
    pub title: String,
    pub text: String,
    pub question: Question,
}

pub struct Item {
    pub label: String,
    pub hint: String,
    pub action: Action,
}

pub struct Picker {
    pub title: String,
    pub query: String,
    pub items: Vec<Item>,
    pub shown: Vec<usize>,
    pub selected: usize,
}

impl Picker {
    fn new(title: impl Into<String>, items: Vec<Item>) -> Self {
        Self {
            title: title.into(),
            query: String::new(),
            shown: (0..items.len()).collect(),
            items,
            selected: 0,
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
    pub query: String,
    pub typing: bool,
    pub matches: Vec<usize>,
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

    pub selected: usize,
    pub offset: usize,
    pub focus: Focus,
    pub zoom: bool,
    pub detail: Option<(String, Result<Detail, String>)>,
    pub diff_scroll: usize,
    pub diff_cursor: usize,
    /// The other end of the line selection, while there is one.
    pub diff_anchor: Option<usize>,
    pub diff_column: usize,
    pub compact: bool,
    /// Height of the graph in thousandths of the space it shares with the diff.
    pub split: u16,
    pub dragging: bool,
    pub search: Search,
    pub picker: Option<Picker>,
    pub prompt: Option<Prompt>,
    pub areas: Areas,
    pub clipboard: Option<String>,
    /// Asks the main loop to run this in the terminal.
    pub terminal: Option<Operation>,
    pub quit: bool,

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
    /// Staging waits until the diff shows the result of the last change.
    busy: bool,
    /// An operation is running in the background.
    running: bool,
    wake: Sender<()>,
    events: Sender<Event>,
    details: Sender<(u64, String)>,
}

impl App {
    pub fn new(repo: Repo, events: Sender<Event>) -> Self {
        let (details, requests) = mpsc::channel::<(u64, String)>();
        let (worker, results) = (repo.clone(), events.clone());
        std::thread::spawn(move || {
            while let Ok(mut request) = requests.recv() {
                // Moving quickly queues many commits, and only the last one is still wanted.
                while let Ok(newer) = requests.try_recv() {
                    request = newer;
                }
                let (generation, oid) = request;
                let detail = worker.detail(&oid).map_err(|e| e.to_string());
                if results
                    .send(Event::Detail(generation, oid, detail))
                    .is_err()
                {
                    break;
                }
            }
        });
        let epoch = Arc::<AtomicU64>::default();
        let (wake, wakes) = mpsc::channel();
        let (poll_repo, polls, poll_epoch) = (repo.clone(), events.clone(), epoch.clone());
        std::thread::spawn(move || {
            let mut wait = POLL;
            loop {
                match wakes.recv_timeout(wait) {
                    Ok(()) => while wakes.try_recv().is_ok() {},
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                let started = Instant::now();
                let epoch = poll_epoch.load(Ordering::Relaxed);
                if let (Ok(refs), Ok(status)) = (poll_repo.refs(), poll_repo.status())
                    && polls.send(Event::Poll(epoch, refs, status)).is_err()
                {
                    break;
                }
                // Large repositories are checked less often.
                wait = POLL.max(started.elapsed() * 10);
            }
        });
        Self {
            repo,
            refs: Refs::default(),
            status: Status::default(),
            commits: Vec::new(),
            rows: Vec::new(),
            loading: false,
            error: None,
            notice: None,
            selected: 0,
            offset: 0,
            focus: Focus::Graph,
            zoom: false,
            detail: None,
            diff_scroll: 0,
            diff_cursor: 0,
            diff_anchor: None,
            diff_column: 0,
            compact: true,
            split: 480,
            dragging: false,
            search: Search::default(),
            picker: None,
            prompt: None,
            areas: Areas::default(),
            clipboard: None,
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
        std::thread::spawn(move || {
            let refs = match repo.refs() {
                Ok(refs) => refs,
                Err(e) => {
                    let _ = events.send(Event::Loaded(generation, Err(e.to_string())));
                    return;
                }
            };
            let has_head = refs.head.is_some();
            let _ = events.send(Event::Refs(generation, refs));

            let result = repo.log(has_head, |batch| {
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
                if self.local_selected() {
                    self.requested = None;
                }
            }
            Event::Changed(result) => {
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
                self.diff_scroll = self.diff_scroll.min(self.diff_cursor);
                self.diff_anchor = None;
                self.detail = Some((oid, detail));
            }
            _ => {}
        }
    }

    /// Asks for the selected commit's diff if it isn't loaded or on its way.
    pub fn request_detail(&mut self) {
        let Some(commit) = self.commits.get(self.selected) else {
            return;
        };
        if self.requested.as_ref() == Some(&commit.oid) {
            return;
        }
        let oid = commit.oid.clone();
        // The same commit after a reload keeps its place in the diff.
        if self.detail.as_ref().is_none_or(|(shown, _)| *shown != oid) {
            self.diff_scroll = 0;
            self.diff_cursor = 0;
            self.diff_anchor = None;
            self.diff_column = 0;
        }
        self.requested = Some(oid.clone());
        let epoch = self.epoch.load(Ordering::Relaxed);
        let _ = self.details.send((epoch, oid));
    }

    /// The selected commit's diff, or `None` while it loads.
    pub fn current_detail(&self) -> Option<&Result<Detail, String>> {
        let oid = &self.commits.get(self.selected)?.oid;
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
        self.layout = Layout::new(self.refs.head.as_deref());
        self.rows.clear();
        self.index.clear();
        self.search.matches.clear();
        for i in 0..self.commits.len() {
            self.lay_out(i);
        }
    }

    fn lay_out(&mut self, i: usize) {
        let commit = &self.commits[i];
        let refs = self.refs.by_oid.get(&commit.oid);
        let branch = refs.and_then(|refs| {
            let named = refs.iter().find(|r| r.kind != RefKind::Tag)?;
            match named.kind {
                RefKind::Remote => named.name.split_once('/').map(|(_, name)| name),
                _ => Some(named.name.as_str()),
            }
        });
        let row = self.layout.push(&commit.oid, &commit.parents, branch);
        self.rows.push(row);
        self.index.insert(commit.oid.clone(), i);
        if !self.search.query.is_empty() && matches(commit, &self.search.query.to_lowercase()) {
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
            None => self.notice = Some("Commit is not in this history".into()),
        }
    }

    fn key(&mut self, key: KeyEvent) {
        self.notice = None;
        if !self.commits.is_empty() {
            self.error = None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
        } else if self.prompt.is_some() {
            self.prompt_key(key, ctrl);
        } else if self.picker.is_some() {
            self.picker_key(key, ctrl);
        } else if self.search.typing {
            self.search_key(key, ctrl);
        } else {
            self.main_key(key, ctrl);
        }
    }

    fn picker_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let last = picker.shown.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Down => picker.selected = (picker.selected + 1).min(last),
            KeyCode::Char('p') if ctrl => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Char('n') if ctrl => picker.selected = (picker.selected + 1).min(last),
            KeyCode::Enter => {
                let action = picker
                    .shown
                    .get(picker.selected)
                    .map(|&i| picker.items[i].action.clone());
                self.picker = None;
                match action {
                    Some(Action::Run(command)) => self.run(command),
                    Some(Action::Goto(oid)) => self.goto(oid),
                    Some(Action::Operate(operation)) => self.operate(operation),
                    Some(Action::Menu(title, options)) => self.menu(title, options),
                    Some(Action::Cancel) | None => {}
                }
            }
            KeyCode::Backspace => {
                picker.query.pop();
                picker.filter();
            }
            KeyCode::Char(c) if !ctrl => {
                picker.query.push(c);
                picker.filter();
            }
            _ => {}
        }
    }

    fn prompt_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Backspace => {
                prompt.text.pop();
            }
            KeyCode::Char('u') if ctrl => prompt.text.clear(),
            KeyCode::Char(c) if !ctrl => prompt.text.push(c),
            KeyCode::Enter => {
                let text = prompt.text.trim().to_owned();
                let operation = match &prompt.question {
                    Question::Branch(_) if text.is_empty() => return,
                    Question::Branch(oid) => Operation::new(
                        &["switch", "--no-track", "-c", &text, oid],
                        format!("Created {text}"),
                    )
                    .moving_head(),
                    Question::StashMessage => {
                        let mut args = vec!["stash", "push", "--include-untracked"];
                        if !text.is_empty() {
                            args.extend(["-m", &text]);
                        }
                        Operation::new(&args, "Stashed all changes").moving_head()
                    }
                };
                self.prompt = None;
                self.operate(operation);
            }
            _ => {}
        }
    }

    fn search_key(&mut self, key: KeyEvent, ctrl: bool) {
        match key.code {
            KeyCode::Esc => self.search = Search::default(),
            KeyCode::Enter => self.search.typing = false,
            KeyCode::Down => self.step_match(true),
            KeyCode::Up => self.step_match(false),
            KeyCode::Backspace => {
                self.search.query.pop();
                self.update_search();
            }
            KeyCode::Char(c) if !ctrl => {
                self.search.query.push(c);
                self.update_search();
            }
            _ => {}
        }
    }

    fn update_search(&mut self) {
        let query = self.search.query.to_lowercase();
        self.search.matches = if query.is_empty() {
            Vec::new()
        } else {
            (0..self.commits.len())
                .filter(|&i| matches(&self.commits[i], &query))
                .collect()
        };
        let next = self.search.matches.iter().find(|&&i| i >= self.selected);
        if let Some(&i) = next.or(self.search.matches.first()) {
            self.jump(i);
        }
    }

    fn step_match(&mut self, forward: bool) {
        let found = &self.search.matches;
        let at = found.partition_point(|&i| i < self.selected);
        let next = if forward {
            let after = found.partition_point(|&i| i <= self.selected);
            found.get(after).or(found.first())
        } else {
            at.checked_sub(1).map(|i| &found[i]).or(found.last())
        };
        if let Some(&i) = next {
            self.jump(i);
        }
    }

    fn main_key(&mut self, key: KeyEvent, ctrl: bool) {
        let page = match self.focus {
            Focus::Graph => self.visible_commits(),
            Focus::Diff => self.areas.diff.height.into(),
            Focus::Files => self.areas.files.height.into(),
        };
        let page = (page as isize).max(2);
        match key.code {
            KeyCode::Char('p') if ctrl => self.run(Command::Palette),
            KeyCode::Char('d') if ctrl => self.step(page / 2),
            KeyCode::Char('u') if ctrl => self.step(-page / 2),
            KeyCode::Char('f') if ctrl => self.step(page - 1),
            KeyCode::Char('b') if ctrl => self.step(1 - page),
            _ if ctrl => {}
            KeyCode::PageDown => self.step(page - 1),
            KeyCode::PageUp => self.step(1 - page),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Home | KeyCode::Char('g') => self.step(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.step(isize::MAX / 2),
            KeyCode::Char('J') => self.scroll_diff(3),
            KeyCode::Char('K') => self.scroll_diff(-3),
            KeyCode::Char(' ') => self.scroll_diff(isize::from(self.areas.diff.height as i16) - 1),
            KeyCode::Left | KeyCode::Char('h') => {
                self.diff_column = self.diff_column.saturating_sub(8);
            }
            KeyCode::Right | KeyCode::Char('l') => self.diff_column += 8,
            KeyCode::Tab => self.cycle_focus(true),
            KeyCode::BackTab => self.cycle_focus(false),
            KeyCode::Enter => self.run(Command::Zoom),
            KeyCode::Char('+' | '=') => self.resize(self.areas.graph.height + 1),
            KeyCode::Char('-') => self.resize(self.areas.graph.height.saturating_sub(1)),
            KeyCode::Esc => {
                if self.diff_anchor.take().is_some() {
                    return;
                }
                if self.zoom {
                    self.run(Command::Zoom);
                } else if !self.search.query.is_empty() {
                    self.search = Search::default();
                } else {
                    self.focus = Focus::Graph;
                }
            }
            KeyCode::Char('?') => self.run(Command::Palette),
            KeyCode::Char(c) => {
                let hint = c.to_string();
                if let Some((command, ..)) = COMMANDS.iter().find(|(_, _, key)| *key == hint) {
                    self.run(*command);
                }
            }
            _ => {}
        }
    }

    fn cycle_focus(&mut self, forward: bool) {
        let mut order = vec![Focus::Graph, Focus::Diff, Focus::Files];
        if self.zoom {
            order.remove(0);
        }
        if self.areas.files.is_empty() {
            order.pop();
        }
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let step = if forward { 1 } else { order.len() - 1 };
        self.focus = order[(at + step) % order.len()];
    }

    fn run(&mut self, command: Command) {
        match command {
            Command::Search => {
                self.search = Search {
                    typing: true,
                    ..Search::default()
                };
                self.zoom = false;
                self.focus = Focus::Graph;
            }
            Command::NextMatch => self.step_match(true),
            Command::PreviousMatch => self.step_match(false),
            Command::Refs => {
                let items = self.refs.all.iter().map(|r| Item {
                    label: r.name.clone(),
                    hint: match r.kind {
                        _ if r.current => "current",
                        RefKind::Local => "branch",
                        RefKind::Remote => "remote",
                        RefKind::Tag => "tag",
                    }
                    .into(),
                    action: Action::Goto(r.oid.clone()),
                });
                self.picker = Some(Picker::new("Go to branch or tag", items.collect()));
            }
            Command::Head => {
                if let Some(oid) = self.refs.head.clone() {
                    self.goto(oid);
                }
            }
            Command::Parent => {
                let commit = self.commits.get(self.selected);
                if let Some(oid) = commit.and_then(|c| c.parents.first()).cloned() {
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
                    self.jump(i);
                }
            }
            Command::NextFile => self.step_file(1),
            Command::PreviousFile => self.step_file(-1),
            Command::Zoom => {
                self.zoom = !self.zoom;
                self.focus = if self.zoom { Focus::Diff } else { Focus::Graph };
            }
            Command::Stage => self.stage(),
            Command::SelectLines => {
                self.focus = Focus::Diff;
                self.diff_anchor = match self.diff_anchor {
                    Some(_) => None,
                    None => Some(self.diff_cursor),
                };
            }
            Command::Commit if self.status.staged == 0 && self.refs.unfinished.is_none() => {
                self.notice = Some("Nothing is staged, press s on a change first".into());
            }
            Command::Commit => {
                let commit = Operation::new(&["commit"], "Committed");
                self.operate(commit.in_terminal().moving_head());
            }
            Command::Amend if self.refs.head.is_none() => {
                self.notice = Some("There is no commit to amend".into());
            }
            Command::Amend => {
                let amend = Operation::new(&["commit", "--amend"], "Amended the last commit")
                    .in_terminal()
                    .moving_head();
                match &self.refs.upstream {
                    Some(upstream) if upstream.ahead == 0 => {
                        let title = format!("This commit is already in {}", upstream.name);
                        let options = vec![
                            ("Cancel".into(), Action::Cancel),
                            ("Amend it anyway".into(), Action::Operate(amend)),
                        ];
                        self.menu(title, options);
                    }
                    _ => self.operate(amend),
                }
            }
            Command::Checkout => self.pick_checkout(),
            Command::NewBranch => {
                let commit = self.commits.get(self.selected);
                let oid = match commit.filter(|c| !c.is_local_changes()) {
                    Some(commit) => commit.oid.clone(),
                    None => "HEAD".into(),
                };
                self.prompt = Some(Prompt {
                    title: format!("New branch at {}", oid.get(..10).unwrap_or(&oid)),
                    text: String::new(),
                    question: Question::Branch(oid),
                });
            }
            Command::DeleteBranch => self.pick_deletion(),
            Command::Merge => self.pick_merge(),
            Command::CherryPick => self.cherry_pick(),
            Command::Continue | Command::Abort => {
                let Some(name) = self.refs.unfinished else {
                    self.notice = Some("No merge or rebase is in progress".into());
                    return;
                };
                if command == Command::Continue {
                    let next = Operation::new(&[name, "--continue"], format!("Continued {name}"));
                    self.operate(next.in_terminal().moving_head());
                    return;
                }
                let abort = Operation::new(&[name, "--abort"], format!("Aborted {name}"));
                let options = vec![
                    ("Cancel".into(), Action::Cancel),
                    (
                        format!("Abort {name} and lose its changes"),
                        Action::Operate(abort.moving_head()),
                    ),
                ];
                self.menu(format!("Abort {name}?"), options);
            }
            Command::Stash if self.status == Status::default() => {
                self.notice = Some("There are no changes to stash".into());
            }
            Command::Stash => {
                self.prompt = Some(Prompt {
                    title: "Stash message (optional)".into(),
                    text: String::new(),
                    question: Question::StashMessage,
                });
            }
            Command::Stashes => self.pick_stash(),
            Command::Fetch => {
                self.operate(Operation::new(&["fetch", "--all"], "Fetched").in_terminal());
            }
            Command::Pull => self.pull(),
            Command::Push => self.push(),
            Command::Compact => {
                self.compact = !self.compact;
                self.select(self.selected);
            }
            Command::Copy => {
                let commit = self.commits.get(self.selected);
                if let Some(commit) = commit.filter(|c| !c.is_local_changes()) {
                    self.clipboard = Some(commit.oid.clone());
                    self.notice = Some(format!("Copied {}", &commit.oid[..10]));
                }
            }
            Command::Reload => {
                self.error = None;
                self.reload();
            }
            Command::Palette => {
                let items = COMMANDS.iter().map(|(command, label, key)| Item {
                    label: (*label).into(),
                    hint: (*key).into(),
                    action: Action::Run(*command),
                });
                self.picker = Some(Picker::new("Commands", items.collect()));
            }
            Command::Quit => self.quit = true,
        }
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
        let lines = self.loaded_detail().map_or(0, |d| d.lines.len());
        lines.saturating_sub(1)
    }

    /// Scrolls the diff and keeps the cursor inside it.
    fn scroll_diff(&mut self, delta: isize) {
        let last = self.last_line();
        let height = usize::from(self.areas.diff.height).max(1);
        self.diff_scroll = self.diff_scroll.saturating_add_signed(delta).min(last);
        let bottom = (self.diff_scroll + height - 1).min(last);
        self.diff_cursor = self.diff_cursor.clamp(self.diff_scroll, bottom);
    }

    /// Moves the cursor and scrolls the diff to keep it in view.
    fn move_cursor(&mut self, delta: isize) {
        let height = usize::from(self.areas.diff.height).max(1);
        let cursor = self.diff_cursor.saturating_add_signed(delta);
        self.diff_cursor = cursor.min(self.last_line());
        let lowest = (self.diff_cursor + 1).saturating_sub(height);
        self.diff_scroll = self.diff_scroll.clamp(lowest, self.diff_cursor);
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
            self.diff_scroll = line;
            self.diff_cursor = line;
            self.diff_anchor = None;
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        if self.picker.is_some() || self.prompt.is_some() {
            if let MouseEventKind::Down(_) = mouse.kind {
                self.picker = None;
                self.prompt = None;
            }
            return;
        }
        let at = Position::new(mouse.column, mouse.row);
        let (graph, diff, files) = (self.areas.graph, self.areas.diff, self.areas.files);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if self.areas.divider.contains(at) => {
                self.dragging = true;
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                self.resize(at.y.saturating_sub(self.areas.main.y));
            }
            MouseEventKind::Up(MouseButton::Left) => self.dragging = false,
            MouseEventKind::Down(MouseButton::Left) if graph.contains(at) => {
                self.focus = Focus::Graph;
                let row = self.offset + usize::from(at.y - graph.y) / self.row_height();
                if row < self.commits.len() {
                    self.select(row);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if diff.contains(at) => {
                self.focus = Focus::Diff;
                let line = self.diff_scroll + usize::from(at.y - diff.y);
                self.diff_cursor = line.min(self.last_line());
                self.diff_anchor = None;
            }
            MouseEventKind::Down(MouseButton::Left) if files.contains(at) => {
                self.focus = Focus::Files;
                let row = self.areas.files_offset + usize::from(at.y - files.y);
                if self.loaded_detail().is_some_and(|d| row < d.files.len()) {
                    self.show_file(row);
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let delta = if mouse.kind == MouseEventKind::ScrollDown {
                    3
                } else {
                    -3
                };
                if graph.contains(at) {
                    let last = self.commits.len().saturating_sub(self.visible_commits());
                    self.offset = self.offset.saturating_add_signed(delta).min(last);
                } else {
                    self.scroll_diff(delta);
                }
            }
            _ => {}
        }
    }
}

fn matches(commit: &Commit, query: &str) -> bool {
    commit.subject.to_lowercase().contains(query)
        || commit.author.to_lowercase().contains(query)
        || commit.oid.starts_with(query)
}

#[cfg(test)]
mod tests;
