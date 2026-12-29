//! Every command, its key, and what it does.

use super::{Action, App, Focus, Item, Message, Picker, Prompt, Question, Search};
use crate::git::{Operation, Status};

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
    GraphOnly,
    Stage,
    SelectLines,
    Discard,
    Commit,
    Amend,
    Signing,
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
    Mark,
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
                Command::GraphOnly,
                "Show only the graph, hide the diff",
                "O",
            ),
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
            (
                Command::Signing,
                "Sign commits: GPG and sign-off (-S, -s)",
                "",
            ),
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
                "Edit commit: reword, fixup, drop, rebase -i",
                "E",
            ),
            (
                Command::Mark,
                "Mark commits, then E combines them (squash)",
                "v",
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

pub(super) fn commands() -> impl Iterator<Item = &'static Entry> {
    GROUPS.iter().flat_map(|(_, commands)| *commands)
}

impl App {
    pub(super) fn run(&mut self, command: Command) {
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
            Command::GraphOnly => self.toggle_graph_only(),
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
            Command::Signing => self.pick_signing(),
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
            Command::Mark => self.mark(),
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
}
