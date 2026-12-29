//! What keys and the mouse do.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use super::commands::commands;
use super::{Action, App, Command, Focus, Search};

impl App {
    pub(super) fn key(&mut self, key: KeyEvent) {
        self.notice = None;
        self.awaiting = None;
        if let Some(error) = &self.error {
            self.last_error = Some(error.clone());
        }
        if !self.commits.is_empty() {
            self.error = None;
        }
        // Windows reports AltGr, which types [ and ] on many keyboards, as Ctrl+Alt.
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
        } else if self.message.is_some() {
            self.message_key(key);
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

    fn message_key(&mut self, key: KeyEvent) {
        let Some(message) = &mut self.message else {
            return;
        };
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => message.scroll += 1,
            KeyCode::Up | KeyCode::Char('k') => message.scroll = message.scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => message.scroll += 10,
            KeyCode::PageUp => message.scroll = message.scroll.saturating_sub(10),
            KeyCode::Char('y') => {
                self.clipboard = Some(message.text.clone());
                self.notice = Some("Copied the text".into());
                self.message = None;
            }
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '!') => self.message = None,
            _ => {}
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
                    Some(Action::Goto(oid)) => {
                        self.remember();
                        self.goto(oid);
                    }
                    Some(Action::Operate(operation)) => self.operate(operation),
                    Some(Action::Resolve(path, resolution)) => self.resolve(path, resolution),
                    Some(Action::Menu(title, options)) => self.menu(title, options),
                    Some(Action::GotoFile(oid, path)) => self.goto_file(oid, path),
                    Some(Action::GotoText(oid, path, text)) => self.goto_text(oid, path, &text),
                    Some(Action::File(command, file)) => {
                        self.show_file(file);
                        self.run(command);
                    }
                    Some(Action::Discard(change, new_files)) => self.discard(change, new_files),
                    Some(Action::Compare(base, tip)) => self.compare(&base, &tip),
                    Some(Action::Filter(filter)) => self.set_filter(filter),
                    Some(Action::Open(url)) => self.open = Some(url),
                    Some(Action::OpenWorktree(path)) => self.open_worktree(&path),
                    Some(Action::Ask(prompt)) => self.prompt = Some(prompt),
                    Some(Action::Copy(text)) => {
                        self.notice = Some(format!("Copied {text}"));
                        self.clipboard = Some(text);
                    }
                    Some(Action::Set(name, on, everywhere)) => self.set(name, on, everywhere),
                    Some(Action::Cancel) | None => {}
                }
            }
            _ => {
                if picker.query.key(key, ctrl) {
                    picker.filter();
                }
            }
        }
    }

    fn prompt_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Enter => {
                let text = prompt.text.trim().to_owned();
                if text.is_empty() && !prompt.optional() {
                    return;
                }
                let question = prompt.question.clone();
                self.prompt = None;
                self.answer(question, &text);
            }
            _ => {
                prompt.text.key(key, ctrl);
            }
        }
    }

    fn search_key(&mut self, key: KeyEvent, ctrl: bool) {
        match key.code {
            KeyCode::Esc => self.search = Search::default(),
            KeyCode::Enter => self.search.typing = false,
            KeyCode::Down => self.step_match(true),
            KeyCode::Up => self.step_match(false),
            _ => {
                if self.search.query.key(key, ctrl) {
                    self.update_search();
                }
            }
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
            KeyCode::Enter if self.goto_origin() => {}
            KeyCode::Enter => self.run(Command::Zoom),
            KeyCode::Char('+' | '=') => self.resize(self.areas.graph.height + 1),
            KeyCode::Char('-') => self.resize(self.areas.graph.height.saturating_sub(1)),
            KeyCode::Esc => {
                if self.diff_anchor.take().is_some() {
                    return;
                }
                if self.search.in_diff {
                    self.search = Search::default();
                } else if self.view.is_some() {
                    self.close_view();
                } else if self.zoom {
                    self.run(Command::Zoom);
                } else if !self.search.query.is_empty() {
                    self.search = Search::default();
                } else if self.focus == Focus::Graph {
                    self.marked.clear();
                } else {
                    self.focus = Focus::Graph;
                }
            }
            KeyCode::Backspace => self.run(Command::Back),
            KeyCode::Char('?') => self.run(Command::Palette),
            // In the diff, the same key selects lines.
            KeyCode::Char('v') if self.focus == Focus::Graph && !self.local_selected() => {
                self.run(Command::Mark);
            }
            KeyCode::Char(c) => {
                let hint = c.to_string();
                if let Some((command, ..)) = commands().find(|(_, _, key)| *key == hint) {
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

    pub(super) fn mouse(&mut self, mouse: MouseEvent) {
        if self.picker.is_some() || self.prompt.is_some() || self.message.is_some() {
            if let MouseEventKind::Down(_) = mouse.kind {
                self.message = None;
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
                let row = self.diff_scroll + usize::from(at.y - diff.y);
                self.diff_cursor = self.line_under(row, at.x - diff.x);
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
