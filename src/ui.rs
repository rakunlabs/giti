//! Drawing. The layout follows gitk: history on top, the diff and its files below.

mod dialog;

use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Areas, DiffRow, Focus, column_widths};
use crate::git::{Commit, Detail, DetailLine, INDEX, LineKind, Origin, Ref, RefKind};
use crate::graph::Row;
use crate::highlight::Token;
use crate::words::{self, Ranges};

const BACKGROUND: Color = Color::from_u32(0x0a0a0a);
const PANEL: Color = Color::from_u32(0x141414);
const ELEMENT: Color = Color::from_u32(0x1e1e1e);
const SELECTED: Color = Color::from_u32(0x2a2a2a);
const BORDER: Color = Color::from_u32(0x484848);
const TEXT: Color = Color::from_u32(0xeeeeee);
const MUTED: Color = Color::from_u32(0x808080);
const PRIMARY: Color = Color::from_u32(0xfab283);
const GREEN: Color = Color::from_u32(0x7fd88f);
const RED: Color = Color::from_u32(0xe06c75);
const YELLOW: Color = Color::from_u32(0xe5c07b);
const CYAN: Color = Color::from_u32(0x56b6c2);
const ADDED: Color = Color::from_u32(0x15251c);
const DELETED: Color = Color::from_u32(0x2d191d);
const TAG: Color = Color::from_u32(0x5c4813);
const TAG_TEXT: Color = Color::from_u32(0xffe08a);
const ADDED_WORD: Color = Color::from_u32(0x2c5c3d);
const DELETED_WORD: Color = Color::from_u32(0x74323b);
const PICKED: Color = Color::from_u32(0x40342b);

const LANES: [Color; crate::graph::COLORS as usize] = [
    PRIMARY,
    Color::from_u32(0x5c9cf5),
    Color::from_u32(0x9d7cd8),
    Color::from_u32(0x7fd88f),
    Color::from_u32(0xe06c75),
    Color::from_u32(0x56b6c2),
    Color::from_u32(0xe5c07b),
    Color::from_u32(0xd787af),
];

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    buf.set_style(area, Style::new().bg(BACKGROUND).fg(TEXT));
    if area.width < 24 || area.height < 8 {
        app.areas = Areas::default();
        if !area.is_empty() {
            let text = "Terminal is too small";
            buf.set_stringn(area.x, area.y, text, area.width.into(), MUTED);
        }
        return;
    }

    let [main, footer] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    app.areas.main = main;
    let (top, divider, bottom) = if app.zoom {
        (Rect::ZERO, Rect::ZERO, main)
    } else {
        let room = main.height - 1;
        let height = (u32::from(room) * u32::from(app.split) / 1000) as u16;
        let [top, divider, bottom] = Layout::vertical([
            Constraint::Length(height.clamp(3, room - 3)),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(main);
        (top, divider, bottom)
    };
    app.areas.divider = divider;
    let files_width = if area.width >= 100 {
        (area.width / 4).clamp(28, 48)
    } else {
        0
    };
    let [diff, files] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(files_width)]).areas(bottom);

    draw_graph(buf, app, top);
    draw_divider(buf, divider, app.dragging);
    draw_diff(buf, app, diff);
    draw_files(buf, app, files);
    let cursor = draw_footer(buf, app, footer);
    if let Some(message) = &mut app.message {
        dialog::draw_message(buf, message, area);
        return;
    }
    let cursor = match (&app.prompt, &app.picker) {
        (Some(prompt), _) => Some(dialog::draw_prompt(buf, prompt, area)),
        (None, Some(picker)) => Some(dialog::draw_picker(buf, picker, area)),
        (None, None) => cursor,
    };
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

fn draw_divider(buf: &mut Buffer, area: Rect, dragging: bool) {
    let color = if dragging { PRIMARY } else { BORDER };
    let grip = area.width / 2 - 3.min(area.width / 2);
    for x in 0..area.width {
        let (line, color) = match x.checked_sub(grip) {
            Some(0..6) if !dragging => ("━", MUTED),
            Some(0..6) => ("━", color),
            _ => ("─", color),
        };
        buf.set_string(area.x + x, area.y, line, color);
    }
}

fn draw_graph(buf: &mut Buffer, app: &mut App, area: Rect) {
    let resized = app.areas.graph.height != area.height;
    app.areas.graph = area;
    if area.is_empty() {
        return;
    }
    if resized {
        // Keeps the selection on screen, without cancelling a pending jump.
        let height = app.visible_commits();
        let lowest = (app.selected + 1).saturating_sub(height);
        app.offset = app.offset.clamp(lowest, app.selected.max(lowest));
    }
    if app.commits.is_empty() {
        let text = if app.loading {
            "Loading history…"
        } else {
            "No commits yet"
        };
        buf.set_string(area.x + 2, area.y, text, MUTED);
        return;
    }

    let now = now();
    let end = (app.offset + app.visible_commits()).min(app.commits.len());
    let lines = (area.y..area.bottom()).step_by(app.row_height());
    for (y, i) in lines.zip(app.offset..end) {
        if !app.compact && y + 1 < area.bottom() {
            draw_connections(buf, &app.rows[i], area, y + 1);
        }
        draw_commit(
            buf,
            app,
            i,
            Rect {
                y,
                height: 1,
                ..area
            },
            now,
        );
    }
}

/// Room for the lanes, so that a wide graph doesn't push out the subjects.
fn graph_limit(width: u16) -> usize {
    usize::from(width / 3).max(3)
}

/// Draws the lines between a commit and the next one.
fn draw_connections(buf: &mut Buffer, row: &Row, area: Rect, y: u16) {
    for (cell, color) in row.continuing() {
        if cell < graph_limit(area.width) {
            let x = area.x + 2 + cell as u16;
            buf.set_string(x, y, "│", LANES[usize::from(color)]);
        }
    }
}

fn draw_commit(buf: &mut Buffer, app: &App, i: usize, line: Rect, now: i64) {
    let (commit, row) = (&app.commits[i], &app.rows[i]);
    let selected = i == app.selected;
    if selected {
        buf.set_style(line, Style::new().bg(SELECTED));
        let focused = app.focus == Focus::Graph;
        buf.set_string(line.x, line.y, "┃", if focused { PRIMARY } else { BORDER });
    }

    let author_width = match line.width {
        120.. => 30,
        80.. => 18,
        _ => 0,
    };
    let date_width = if line.width >= 60 { 10 } else { 0 };
    let side = author_width + date_width;

    let limit = graph_limit(line.width);
    let mut spans = graph_spans(row, commit, app.refs.head.as_deref(), limit);
    spans.push(Span::raw("  "));
    let left = Rect::new(line.x + 2, line.y, line.width.saturating_sub(side + 4), 1);
    // Labels may take half the row, or more if the subject leaves space.
    let taken: usize = spans.iter().map(Span::width).sum();
    let spare = usize::from(left.width).saturating_sub(taken + commit.subject.width());
    let room = spare.max(usize::from(left.width) / 2);
    spans.extend(label_spans(
        app,
        commit,
        LANES[usize::from(row.color)],
        room,
    ));

    let searching = !app.search.in_diff && !app.search.query.is_empty();
    let color = if commit.is_local_changes() {
        YELLOW
    } else if searching && app.search.matches.binary_search(&i).is_err() {
        MUTED
    } else {
        TEXT
    };
    let mut style = Style::new().fg(color);
    if selected {
        style = style.add_modifier(Modifier::BOLD);
    }
    spans.push(Span::styled(commit.subject.as_str(), style));
    if commit.is_local_changes() {
        let count = if commit.oid == INDEX {
            app.status.staged
        } else {
            app.status.unstaged + app.status.untracked
        };
        spans.push(Span::styled(format!("  {count}"), MUTED));
    }
    Line::from(spans).render(left, buf);

    if commit.is_local_changes() {
        return;
    }
    let right = line.right().saturating_sub(side + 1);
    if author_width > 0 {
        let name = fit(&commit.author, usize::from(author_width) - 2);
        buf.set_string(right, line.y, name, MUTED);
    }
    if date_width > 0 {
        let age = format!("{:>9}", age(now - commit.time));
        buf.set_string(right + author_width, line.y, age, MUTED);
    }
}

/// The branches and tags on a commit, and how many more there are if `room` runs out.
fn label_spans(app: &App, commit: &Commit, lane: Color, room: usize) -> Vec<Span<'static>> {
    let refs = app.refs.by_oid.get(&commit.oid);
    let mut refs: Vec<&Ref> = refs.into_iter().flatten().collect();
    refs.sort_by_key(|r| (!r.current, r.kind == RefKind::Remote));
    // The first tag comes right after the first branch, so it's rarely hidden.
    let tag = refs.iter().position(|r| r.kind == RefKind::Tag);
    if let Some(tag) = tag.filter(|i| *i > 1) {
        refs[1..=tag].rotate_right(1);
    }

    let mut spans = Vec::new();
    let mut used = 0;
    for (n, r) in refs.iter().enumerate() {
        let label = ref_span(r, lane);
        used += label.width() + 1;
        // Keeps space for the count, unless this is the last label.
        let count = if n + 1 < refs.len() { 6 } else { 0 };
        if n > 0 && used + count > room {
            let more = format!(" +{} ", refs.len() - n);
            spans.push(Span::styled(more, Style::new().fg(TEXT).bg(BORDER)));
            spans.push(Span::raw(" "));
            break;
        }
        spans.push(label);
        spans.push(Span::raw(" "));
    }
    if app.refs.branch.is_none() && app.refs.head.as_ref() == Some(&commit.oid) {
        let style = Style::new().fg(BACKGROUND).bg(TEXT);
        spans.push(Span::styled(" HEAD ", style));
        spans.push(Span::raw(" "));
    }
    spans
}

fn graph_spans<'a>(row: &Row, commit: &Commit, head: Option<&str>, limit: usize) -> Vec<Span<'a>> {
    let mut spans: Vec<Span> = Vec::with_capacity(row.cells.len().min(limit) + 1);
    for (i, cell) in row.cells.iter().enumerate().take(limit) {
        let (glyph, color) = if i == row.node {
            let glyph = if commit.is_local_changes() {
                "□"
            } else if head == Some(commit.oid.as_str()) {
                "▣"
            } else if commit.parents.len() > 1 {
                "▦"
            } else {
                "■"
            };
            (glyph, row.color)
        } else {
            (cell.glyph(), cell.color)
        };
        spans.push(Span::styled(glyph, LANES[usize::from(color)]));
    }
    if row.cells.len() > limit {
        spans.push(Span::styled("…", MUTED));
    }
    spans
}

fn ref_span(r: &Ref, lane: Color) -> Span<'static> {
    let style = match r.kind {
        _ if r.current => Style::new()
            .fg(BACKGROUND)
            .bg(lane)
            .add_modifier(Modifier::BOLD),
        RefKind::Local => Style::new().fg(lane).bg(ELEMENT),
        RefKind::Remote => Style::new().fg(MUTED).bg(ELEMENT),
        RefKind::Tag => Style::new().fg(TAG_TEXT).bg(TAG),
    };
    Span::styled(format!(" {} ", fit(&r.name, 32)), style)
}

fn draw_diff(buf: &mut Buffer, app: &mut App, area: Rect) {
    buf.set_style(area, Style::new().bg(PANEL));
    let inner = padded(area);
    app.areas.diff = inner;
    draw_focus(buf, area, app.focus == Focus::Diff);
    app.arrange(inner.width);
    app.compare_words(inner.height.into());
    let detail = match app.current_detail() {
        Some(Ok(detail)) => detail,
        Some(Err(error)) => {
            buf.set_stringn(inner.x, inner.y, error, inner.width.into(), RED);
            return;
        }
        None => return,
    };
    let last_number = detail.lines.iter().filter_map(|l| l.old.max(l.new)).max();
    let digits = last_number.unwrap_or(0).to_string().len().max(3);
    let picked = app.line_selection();
    let query = if app.search.in_diff {
        app.search.query.to_lowercase()
    } else {
        String::new()
    };
    let style = DiffStyle {
        digits,
        picked,
        query,
    };
    for y in inner.y..inner.bottom() {
        let n = app.diff_scroll + usize::from(y - inner.y);
        let row = Rect::new(inner.x, y, inner.width, 1);
        let (old, new) = match app.diff_row(n) {
            None => break,
            Some(DiffRow::Full(i)) => {
                let mut code = row;
                if let Some(origin) = &detail.lines[i].origin {
                    let above = i.checked_sub(1).filter(|_| y > inner.y);
                    let above = above.and_then(|i| detail.lines[i].origin.as_ref());
                    code = draw_origin(buf, row, origin, above == Some(origin));
                }
                draw_diff_line(buf, app, &style, (detail, i), code, Numbers::Both);
                style.mark_cursor(
                    buf,
                    app,
                    i,
                    Rect {
                        width: code.x - row.x,
                        ..row
                    },
                );
                continue;
            }
            Some(DiffRow::Pair(old, new)) => (old, new),
        };
        let (left, right) = column_widths(row.width);
        let left = Rect { width: left, ..row };
        let right = Rect::new(row.right() - right, y, right, 1);
        buf.set_string(left.right(), y, "│", BORDER);
        for (line, cell, numbers) in [(old, left, Numbers::Old), (new, right, Numbers::New)] {
            match line {
                Some(i) => draw_diff_line(buf, app, &style, (detail, i), cell, numbers),
                None => buf.set_style(cell, Style::new().bg(BACKGROUND)),
            }
        }
    }
}

/// What all lines of a diff have in common when they are drawn.
struct DiffStyle {
    /// Width of a line number.
    digits: usize,
    picked: Option<(usize, usize)>,
    query: String,
}

impl DiffStyle {
    fn mark_cursor(&self, buf: &mut Buffer, app: &App, i: usize, area: Rect) {
        let picked = self.picked;
        if picked.is_some_and(|(first, last)| (first..=last).contains(&i)) {
            buf.set_style(area, Style::new().bg(PICKED));
        } else if app.focus == Focus::Diff && i == app.diff_cursor {
            buf.set_style(area, Style::new().bg(BORDER));
        }
    }
}

/// The line numbers to show.
#[derive(Clone, Copy, PartialEq)]
enum Numbers {
    Both,
    Old,
    New,
}

fn draw_diff_line(
    buf: &mut Buffer,
    app: &App,
    style: &DiffStyle,
    (detail, i): (&Detail, usize),
    area: Rect,
    numbers: Numbers,
) {
    let line = &detail.lines[i];
    let tokens = app.highlights.get(&i);
    let tokens = tokens.map_or(&[][..], Vec::as_slice);
    let gutter = gutter(line, numbers, style.digits);
    let code = draw_detail_line(buf, area, line, tokens, &gutter, app.diff_column);
    style.mark_cursor(buf, app, i, area);
    let color = if line.kind == LineKind::Add {
        ADDED_WORD
    } else {
        DELETED_WORD
    };
    if let Some(changed) = app.changed_words.get(&i) {
        mark(buf, code, &line.text, changed, Style::new().bg(color));
    }
    let found = words::find(&line.text, &style.query);
    let style = Style::new().fg(BACKGROUND).bg(YELLOW);
    mark(buf, code, &line.text, &found, style);
}

fn gutter(line: &DetailLine, numbers: Numbers, digits: usize) -> String {
    let number = |n: Option<u32>| n.map_or(String::new(), |n| n.to_string());
    let (old, new) = (number(line.old), number(line.new));
    match numbers {
        Numbers::Old => format!("{old:>digits$} "),
        Numbers::Both if line.origin.is_none() => format!("{old:>digits$} {new:>digits$} "),
        Numbers::New | Numbers::Both => format!("{new:>digits$} "),
    }
}

/// Styles parts of a text that was drawn in `area`, without its first `column` characters.
fn mark(buf: &mut Buffer, (area, column): (Rect, usize), text: &str, parts: &Ranges, style: Style) {
    let mut chars = text.char_indices();
    let hidden = chars.nth(column).map_or(text.len(), |(i, _)| i);
    for part in parts {
        let (start, end) = (part.start.max(hidden), part.end.max(hidden));
        let x = text[hidden..start].width().min(area.width.into()) as u16;
        let left = area.width - x;
        let width = text[start..end].width().min(left.into()) as u16;
        buf.set_style(Rect::new(area.x + x, area.y, width, area.height), style);
    }
}

/// Draws who last changed a line, unless the line above says the same. Returns the space left.
fn draw_origin(buf: &mut Buffer, row: Rect, origin: &Origin, repeated: bool) -> Rect {
    let width = if row.width >= 80 { 36 } else { 10 };
    let width = width.min(row.width);
    if !repeated {
        let short = origin.oid.as_deref().and_then(|oid| oid.get(..8));
        let short = short.unwrap_or("new line");
        buf.set_stringn(row.x, row.y, short, width.into(), PRIMARY);
        if width == 36 && origin.oid.is_some() {
            buf.set_string(row.x + 10, row.y, fit(&origin.author, 14), TEXT);
            let age = format!("{:>9}", age(now() - origin.time));
            buf.set_string(row.x + 25, row.y, age, MUTED);
        }
    }
    Rect::new(row.x + width, row.y, row.width - width, 1)
}

fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

/// Returns where the text is, and how many of its characters are hidden on the left.
fn draw_detail_line(
    buf: &mut Buffer,
    row: Rect,
    line: &DetailLine,
    tokens: &[(usize, Token)],
    gutter: &str,
    column: usize,
) -> (Rect, usize) {
    let (color, background) = match line.kind {
        LineKind::Add => (GREEN, Some(ADDED)),
        LineKind::Delete => (RED, Some(DELETED)),
        LineKind::File => (TEXT, Some(SELECTED)),
        LineKind::Hunk => (CYAN, None),
        LineKind::Conflict => (YELLOW, Some(PICKED)),
        LineKind::Meta | LineKind::Note => (MUTED, None),
        LineKind::Context | LineKind::Message | LineKind::Blank => (TEXT, None),
    };
    if let Some(background) = background {
        buf.set_style(row, Style::new().bg(background));
    }
    let width = usize::from(row.width);
    let sign = match line.kind {
        LineKind::Add => "+",
        LineKind::Delete => "-",
        LineKind::Context | LineKind::Conflict => " ",
        LineKind::File => {
            let style = Style::new().fg(color).add_modifier(Modifier::BOLD);
            buf.set_stringn(row.x + 1, row.y, &line.text, width.saturating_sub(1), style);
            let left = row.width.saturating_sub(1);
            return (Rect::new(row.right() - left, row.y, left, 1), 0);
        }
        LineKind::Meta => {
            let (label, value) = line.text.split_at_checked(11).unwrap_or(("", &line.text));
            let (x, _) = buf.set_stringn(row.x, row.y, label, width, MUTED);
            let color = if label.starts_with("commit ") {
                PRIMARY
            } else {
                TEXT
            };
            buf.set_stringn(x, row.y, value, usize::from(row.right() - x), color);
            return (row, 0);
        }
        _ => {
            buf.set_stringn(row.x, row.y, &line.text, width, color);
            return (row, 0);
        }
    };
    let (x, _) = buf.set_stringn(row.x, row.y, gutter, width, BORDER);
    let (x, _) = buf.set_stringn(x, row.y, sign, usize::from(row.right() - x), color);
    let left = (row.right() - x).saturating_sub(1);
    let area = Rect::new(row.right() - left, row.y, left, 1);
    code_line(&line.text, tokens, color, column).render(area, buf);
    (area, column)
}

/// Splits code into colored spans. Text without a token gets the color of the line.
fn code_line<'a>(
    text: &'a str,
    tokens: &[(usize, Token)],
    color: Color,
    column: usize,
) -> Line<'a> {
    let mut start = text
        .char_indices()
        .nth(column)
        .map_or(text.len(), |(i, _)| i);
    let mut spans = Vec::with_capacity(tokens.len() + 1);
    for (end, token) in tokens {
        if let Some(part) = text.get(start..*end).filter(|part| !part.is_empty()) {
            spans.push(Span::styled(part, token_color(*token)));
            start = *end;
        }
    }
    spans.push(Span::styled(&text[start..], color));
    Line::from(spans)
}

fn token_color(token: Token) -> Color {
    match token {
        Token::Plain => TEXT,
        Token::Comment => MUTED,
        Token::Keyword => Color::from_u32(0xb294e6),
        Token::String => GREEN,
        Token::Constant => Color::from_u32(0xf5a742),
        Token::Function => PRIMARY,
        Token::Type => YELLOW,
    }
}

fn draw_files(buf: &mut Buffer, app: &mut App, area: Rect) {
    app.areas.files = Rect::ZERO;
    if area.is_empty() {
        if app.focus == Focus::Files {
            app.focus = Focus::Diff;
        }
        return;
    }
    let inner = padded(area);
    let [title, list] = Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(inner);
    app.areas.files = list;
    draw_focus(buf, area, app.focus == Focus::Files);
    let Some(Ok(detail)) = app.current_detail() else {
        return;
    };

    let added: usize = detail.files.iter().map(|f| f.added).sum();
    let deleted: usize = detail.files.iter().map(|f| f.deleted).sum();
    let bold = Style::new().fg(TEXT).add_modifier(Modifier::BOLD);
    Line::from(vec![
        Span::styled("Files ", bold),
        Span::styled(detail.files.len().to_string(), MUTED),
        Span::styled(format!("  +{added}"), GREEN),
        Span::styled(format!(" -{deleted}"), RED),
    ])
    .render(title, buf);

    let current = app.current_file();
    let height = usize::from(list.height).max(1);
    let offset = (current.unwrap_or(0) + 1).saturating_sub(height);
    for (y, i) in (list.y..list.bottom()).zip(offset..detail.files.len()) {
        let file = &detail.files[i];
        if current == Some(i) {
            buf.set_style(
                Rect::new(list.x, y, list.width, 1),
                Style::new().bg(SELECTED),
            );
        }
        let color = match file.status {
            'A' | '?' => GREEN,
            'D' | 'U' => RED,
            'R' => CYAN,
            _ => YELLOW,
        };
        buf.set_string(list.x, y, file.status.to_string(), color);
        let counts = format!("+{} -{}", file.added, file.deleted);
        let counts_width = counts.len() as u16;
        let room = usize::from(list.width.saturating_sub(counts_width + 3));
        buf.set_string(list.x + 2, y, fit_end(&file.path, room), TEXT);
        if list.width > counts_width {
            buf.set_string(list.right() - counts_width, y, counts, MUTED);
        }
    }
    app.areas.files_offset = offset;
}

/// Returns where the cursor goes while a search is being typed.
fn draw_footer(buf: &mut Buffer, app: &App, area: Rect) -> Option<(u16, u16)> {
    buf.set_style(area, Style::new().bg(ELEMENT));
    let width = usize::from(area.width);
    let quiet = app.error.is_none() && app.notice.is_none();
    if app.search.typing || (quiet && !app.search.query.is_empty()) {
        let (x, _) = buf.set_stringn(area.x + 1, area.y, "/ ", width, PRIMARY);
        let room = usize::from(area.width / 2);
        let cursor = dialog::draw_field(buf, x, area.y, room as u16, &app.search.query);
        let x = x + app.search.query.width().min(room) as u16;
        let found = &app.search.matches;
        let position = found
            .binary_search(&app.search_position())
            .map_or(0, |i| i + 1);
        let hint = if app.search.typing {
            "enter keep  esc clear"
        } else {
            "n next  N previous  esc clear"
        };
        let what = if app.search.in_diff {
            "in this diff"
        } else {
            "commits"
        };
        let text = format!("{position}/{} {what}   {hint} ", found.len());
        draw_right(buf, area, x + 1, &text);
        return app.search.typing.then_some((cursor, area.y));
    }

    let root = app.repo.root();
    let name = root.file_name().unwrap_or(root.as_os_str());
    let branch = app.refs.branch.as_deref().unwrap_or("detached");
    let mut spans = vec![
        Span::styled(
            format!(" {} ", name.to_string_lossy()),
            Style::new()
                .fg(BACKGROUND)
                .bg(PRIMARY)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {}", fit(branch, 32)), TEXT),
    ];
    if let Some(upstream) = &app.refs.upstream {
        let name = format!(" → {}", fit(&upstream.name, 32));
        spans.push(Span::styled(name, MUTED));
        if upstream.ahead > 0 {
            spans.push(Span::styled(format!(" ↑{}", upstream.ahead), GREEN));
        }
        if upstream.behind > 0 {
            spans.push(Span::styled(format!(" ↓{}", upstream.behind), YELLOW));
        }
    } else if let Some(name) = &app.refs.missing_upstream {
        let text = format!(" → {} (missing)", fit(name, 32));
        spans.push(Span::styled(text, YELLOW));
    } else if app.refs.branch.is_some() {
        spans.push(Span::styled(" (no upstream)", MUTED));
    }
    if app.filter.is_some() {
        spans.push(Span::styled("  filtered", YELLOW));
    }
    if let Some(name) = app.refs.unfinished {
        spans.push(Span::styled(format!("  {name} in progress"), YELLOW));
    }
    if let Some(error) = &app.error {
        // Git often explains itself before or after the line that matters.
        let is_reason = |l: &&str| l.starts_with("fatal:") || l.starts_with("error:");
        let first = error.lines().find(|l| !l.trim().is_empty());
        let line = error.lines().find(is_reason).or(first);
        let line = line.unwrap_or("git failed");
        let used: usize = spans.iter().map(Span::width).sum();
        let room = width.saturating_sub(used + 2);
        let more = "  ! shows all";
        if error.trim().lines().count() > 1 || line.width() > room {
            let line = fit(line, room.saturating_sub(more.len()));
            spans.push(Span::styled(format!("  {line}"), RED));
            spans.push(Span::styled(more, TEXT));
        } else {
            spans.push(Span::styled(format!("  {line}"), RED));
        }
    } else if let Some(notice) = &app.notice {
        spans.push(Span::styled(format!("  {notice}"), GREEN));
    } else {
        let count = app.commits.len() - app.local_rows();
        let more = if app.loading { "…" } else { "" };
        spans.push(Span::styled(format!("  {count}{more} commits"), MUTED));
    }
    let line = Line::from(spans);
    let end = area.x + (line.width() as u16).min(area.width);
    line.render(area, buf);
    let room = usize::from(area.right().saturating_sub(end + 1));
    draw_right(buf, area, end + 1, &join_hints(&key_hints(app), room));
    None
}

/// Leaves out the last hints that don't fit, but keeps the command list.
fn join_hints(hints: &[String], room: usize) -> String {
    let last = "ctrl+p commands ";
    let mut text = String::new();
    for hint in hints {
        if text.width() + hint.width() + 2 + last.len() > room {
            break;
        }
        text.push_str(hint);
        text.push_str("  ");
    }
    text + last
}

/// The keys that help most with what is on screen, the most useful ones first.
fn key_hints(app: &App) -> Vec<String> {
    let mut hints: Vec<String> = Vec::new();
    let mut add = |more: &[&str]| hints.extend(more.iter().map(|h| (*h).to_owned()));
    if app.diff_anchor.is_none() {
        if app.view.is_some() || app.zoom {
            add(&["esc close"]);
        }
        if !app.back.is_empty() {
            add(&["< back"]);
        }
    }
    let on_code = app.focus != Focus::Graph;
    if let Some(view) = &app.view {
        if view.key.contains(':') {
            add(&["enter go to commit", "/ search", ": line", "L history"]);
        } else {
            add(&[
                "[ ] files",
                "/ search",
                "| side by side",
                "w blame",
                "L history",
            ]);
        }
    } else if app.has_conflicts() {
        add(&["x resolve conflict", "s stage file"]);
    } else if app.local_selected() {
        let staged = app.commits[app.selected].oid == INDEX;
        let verb = if staged { "unstage" } else { "stage" };
        let what = match app.focus {
            Focus::Graph => "all",
            Focus::Files => "file",
            Focus::Diff if app.diff_anchor.is_some() => "lines",
            Focus::Diff => "hunk",
        };
        add(&[&format!("s {verb} {what}")]);
        if !staged {
            add(&[&format!("d discard {what}")]);
        }
        if app.diff_anchor.is_some() {
            add(&["esc cancel"]);
        } else if on_code {
            add(&["v select lines"]);
        }
        if app.status.staged > 0 {
            add(&["C commit"]);
        }
        add(&["tab focus", "S stash"]);
    } else if on_code {
        add(&[
            "/ search",
            "w blame",
            "L history",
            "| side by side",
            "[ ] files",
            ": line",
        ]);
    } else {
        match &app.refs.upstream {
            Some(upstream) if upstream.behind > 0 => add(&["u pull"]),
            Some(upstream) if upstream.ahead > 0 => add(&["P push"]),
            None if app.refs.branch.is_some() => add(&["P push"]),
            _ => {}
        }
        add(&[
            "enter open",
            "/ search",
            "o checkout",
            "m merge",
            "e rebase",
            "E edit",
        ]);
    }
    if app.refs.unfinished.is_some() {
        add(&["ctrl+p continue or abort"]);
    }
    hints
}

fn draw_right(buf: &mut Buffer, area: Rect, from: u16, text: &str) {
    let width = text.width() as u16;
    if from + width <= area.right() {
        buf.set_string(area.right() - width, area.y, text, MUTED);
    }
}

fn padded(area: Rect) -> Rect {
    Rect::new(
        area.x + 2.min(area.width),
        area.y,
        area.width.saturating_sub(3),
        area.height,
    )
}

fn draw_focus(buf: &mut Buffer, area: Rect, focused: bool) {
    if area.is_empty() {
        return;
    }
    let color = if focused { PRIMARY } else { ELEMENT };
    for y in area.top()..area.bottom() {
        buf.set_string(area.x, y, "┃", color);
    }
}

/// Shortens text to `width` columns, keeping the start.
fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let kept = take_width(text.chars(), width.saturating_sub(1));
    kept.chain(['…']).take(width).collect()
}

/// Shortens text to `width` columns, keeping the end.
fn fit_end(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let kept: Vec<char> = take_width(text.chars().rev(), width.saturating_sub(1)).collect();
    let mark = (width > 0).then_some('…');
    mark.into_iter().chain(kept.into_iter().rev()).collect()
}

fn take_width(chars: impl Iterator<Item = char>, width: usize) -> impl Iterator<Item = char> {
    chars
        .scan(0, |used, c| {
            *used += c.width().unwrap_or(0);
            Some((*used, c))
        })
        .take_while(move |(used, _)| *used <= width)
        .map(|(_, c)| c)
}

fn age(seconds: i64) -> String {
    let units = [
        (31_536_000, "y"),
        (2_592_000, "mo"),
        (604_800, "w"),
        (86_400, "d"),
        (3_600, "h"),
        (60, "m"),
    ];
    match units.iter().find(|(size, _)| seconds >= *size) {
        Some((size, unit)) => format!("{}{unit} ago", seconds / size),
        None => "now".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Event;
    use crate::git::{Refs, Repo, Status};
    use crossterm::event::{Event as Input, KeyCode, KeyEvent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn commit(oid: &str, parents: &[&str], subject: &str) -> Commit {
        Commit {
            oid: oid.repeat(40),
            parents: parents.iter().map(|p| p.repeat(40)).collect(),
            author: "Ada".into(),
            time: 0,
            subject: subject.into(),
        }
    }

    /// Feeds events by hand, so the background threads never run.
    fn app() -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status();
        assert!(init.unwrap().success());
        let (sender, _) = std::sync::mpsc::channel();
        let mut app = App::new(Repo::open(dir.path()).unwrap(), sender);
        let main = Ref {
            name: "main".into(),
            kind: RefKind::Local,
            current: true,
            oid: "a".repeat(40),
        };
        app.handle(Event::Refs(
            0,
            Refs {
                head: Some(main.oid.clone()),
                branch: Some("main".into()),
                all: vec![main.clone()],
                by_oid: [(main.oid.clone(), vec![main])].into(),
                ..Refs::default()
            },
        ));
        app.handle(Event::Commits(
            0,
            vec![
                commit("a", &["b", "c"], "Merge search"),
                commit("c", &["d"], "Add search"),
                commit("b", &["d"], "Fix parser"),
                commit("d", &[], "First"),
            ],
        ));
        (app, dir)
    }

    fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let rows = buffer.content().chunks(width.into());
        rows.map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    fn press(app: &mut App, keys: &str) {
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                c => KeyCode::Char(c),
            };
            app.handle(Event::Input(Input::Key(KeyEvent::from(code))));
        }
    }

    #[test]
    fn shows_the_graph_with_labels() {
        let (mut app, _dir) = app();
        press(&mut app, "z");
        let rows = screen(&mut app, 100, 20);
        assert!(
            rows[0].starts_with("┃ ▣─┐   main  Merge search"),
            "{}",
            rows[0]
        );
        assert!(rows[1].starts_with("  │ │   "), "{}", rows[1]);
        assert!(rows[3].starts_with("  │ │   "), "{}", rows[3]);
        assert!(rows[6].starts_with("  ■─┘  First"), "{}", rows[6]);
        press(&mut app, "z");
        let rows = screen(&mut app, 100, 20);
        assert!(rows[1].starts_with("  │ ■  Add search"), "{}", rows[1]);
    }

    #[test]
    fn many_tags_are_summed_up() {
        let (mut app, _dir) = app();
        let oid = app.commits[0].oid.clone();
        let labels = app.refs.by_oid.get_mut(&oid).unwrap();
        labels.extend((1..=9).map(|n| Ref {
            name: format!("v1.0.{n}"),
            kind: RefKind::Tag,
            current: false,
            oid: oid.clone(),
        }));
        let row = &screen(&mut app, 100, 20)[0];
        assert!(
            row.contains(" main   v1.0.1   v1.0.2   v1.0.3   v1.0.4   +5  Merge search"),
            "{row}"
        );
    }

    #[test]
    fn local_changes_sit_above_head_without_moving_the_selection() {
        let (mut app, _dir) = app();
        screen(&mut app, 100, 20);
        press(&mut app, "j");
        let status = Status {
            staged: 1,
            unstaged: 2,
            untracked: 0,
        };
        app.handle(poll(&app, status));
        let rows = screen(&mut app, 100, 20);
        assert!(rows[0].contains("□  Uncommitted changes  2"));
        assert!(rows[1].contains("□  Staged changes  1"));
        assert_eq!(app.commits[app.selected].subject, "Add search");
        app.select(1);
        app.handle(poll(&app, Status::default()));
        assert_eq!(app.commits[app.selected].subject, "Merge search");
    }

    fn poll(app: &App, status: Status) -> Event {
        // Loading history counts as one change.
        Event::Poll(1, app.refs.clone(), status)
    }

    #[test]
    fn the_divider_can_be_dragged() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let (mut app, _dir) = app();
        screen(&mut app, 100, 40);
        let from = app.areas.divider.y;
        for (kind, row) in [
            (MouseEventKind::Down(MouseButton::Left), from),
            (MouseEventKind::Drag(MouseButton::Left), 25),
            (MouseEventKind::Up(MouseButton::Left), 25),
            (MouseEventKind::Drag(MouseButton::Left), 30),
        ] {
            app.handle(Event::Input(Input::Mouse(MouseEvent {
                kind,
                column: 5,
                row,
                modifiers: KeyModifiers::NONE,
            })));
        }
        let rows = screen(&mut app, 100, 40);
        assert_eq!(app.areas.divider.y, 25);
        assert!(rows[25].starts_with("────"));
        press(&mut app, "-");
        screen(&mut app, 100, 40);
        assert_eq!(app.areas.divider.y, 24);
    }

    #[test]
    fn altgr_types_characters() {
        use crossterm::event::KeyModifiers;
        let (mut app, _dir) = app();
        press(&mut app, "/");
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let key = KeyEvent::new(KeyCode::Char(']'), altgr);
        app.handle(Event::Input(Input::Key(key)));
        assert_eq!(&*app.search.query, "]");
    }

    #[test]
    fn search_moves_between_matches() {
        let (mut app, _dir) = app();
        screen(&mut app, 100, 20);
        press(&mut app, "/search\n");
        assert_eq!((app.selected, app.search.matches.len()), (0, 2));
        press(&mut app, "n");
        assert_eq!(app.selected, 1);
        press(&mut app, "n");
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn branch_picker_jumps_to_the_branch() {
        let (mut app, _dir) = app();
        press(&mut app, "Gbmai");
        assert!(
            screen(&mut app, 100, 24)
                .iter()
                .any(|r| r.contains("current"))
        );
        press(&mut app, "\n");
        assert_eq!(app.selected, 0);
        assert!(app.picker.is_none());
    }

    #[test]
    fn every_size_draws() {
        let (mut app, _dir) = app();
        app.detail = Some((
            app.commits[0].oid.clone(),
            Ok(Detail::with_line(LineKind::Add, "日本語 text")),
        ));
        for keys in ["", "\n", "|", "?", "\n", "abc", "\nBname"] {
            press(&mut app, keys);
            for width in [1, 5, 23, 24, 30, 59, 60, 80, 100, 200] {
                for height in [1, 7, 8, 9, 24] {
                    screen(&mut app, width, height);
                }
            }
        }
    }

    #[test]
    fn changes_and_matches_are_marked() {
        let (mut app, _dir) = app();
        let patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-call(日本, one)\n\
            +call(日本, two)\n";
        app.detail = Some((app.commits[0].oid.clone(), Ok(Detail::from_patch(patch))));
        screen(&mut app, 60, 10);
        press(&mut app, "\n/two\n");
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let marked = |color| -> String {
            let cells = buffer.content().iter().filter(|c| c.bg == color);
            cells.map(|c| c.symbol()).collect()
        };
        assert_eq!(marked(DELETED_WORD), "one");
        assert_eq!(marked(YELLOW), "two");
    }

    #[test]
    fn both_versions_are_shown_side_by_side() {
        let (mut app, _dir) = app();
        let patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,2 @@\n same\n-old one\n\
            -gone\n+new one\n";
        app.detail = Some((app.commits[0].oid.clone(), Ok(Detail::from_patch(patch))));
        screen(&mut app, 80, 10);
        press(&mut app, "\n|");
        let rows = screen(&mut app, 80, 10);
        let row = |text: &str| rows.iter().find(|r| r.contains(text)).unwrap();
        assert!(row("old one").contains("new one"));
        assert_eq!(row("same").matches("same").count(), 2);
        assert!(row("gone").contains("  3 - gone"));
        // Without enough room it's one column again.
        let rows = screen(&mut app, 50, 10);
        assert!(
            !rows
                .iter()
                .any(|r| r.contains("old one") && r.contains("new one"))
        );
        press(&mut app, "|");
        let rows = screen(&mut app, 80, 10);
        assert!(
            !rows
                .iter()
                .any(|r| r.contains("old one") && r.contains("new one"))
        );
    }

    #[test]
    fn hints_that_fit_are_shown() {
        let hints = ["a one".to_owned(), "b two".to_owned()];
        assert_eq!(join_hints(&hints, 80), "a one  b two  ctrl+p commands ");
        assert_eq!(join_hints(&hints, 25), "a one  ctrl+p commands ");
        assert_eq!(join_hints(&hints, 3), "ctrl+p commands ");
    }

    #[test]
    fn long_errors_can_be_read() {
        let (mut app, _dir) = app();
        let error = format!(
            "hint: read this\nfatal: it broke\n{}the end",
            "x\n".repeat(30)
        );
        app.error = Some(error);
        let rows = screen(&mut app, 100, 24);
        assert!(
            rows[23].contains("fatal: it broke  ! shows all"),
            "{}",
            rows[23]
        );
        press(&mut app, "j!");
        let shown = |app: &mut App, text: &str| {
            let rows = screen(app, 100, 24);
            rows.iter().any(|r| r.contains(text))
        };
        assert!(shown(&mut app, "hint: read this"));
        assert!(!shown(&mut app, "the end"));
        press(&mut app, "      ");
        assert!(shown(&mut app, "the end"));
        press(&mut app, "q");
        assert!(app.message.is_none() && !app.quit);
    }

    #[test]
    fn code_can_be_scrolled_sideways() {
        let tokens = [(3, Token::Keyword), (9, Token::Plain)];
        let line = code_line("let ğ = 1", &tokens, RED, 2);
        assert_eq!(line.to_string(), "t ğ = 1");
        assert_eq!(line.spans[0].content, "t");
        assert_eq!(code_line("ab", &tokens, RED, 9).to_string(), "");
        assert_eq!(
            code_line("aé", &[(2, Token::Plain)], RED, 0).to_string(),
            "aé"
        );
    }

    #[test]
    fn text_is_shortened_by_width() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit_end("src/main.rs", 8), "…main.rs");
        assert_eq!(fit("日本語", 4), "日…");
        assert_eq!(fit("abc", 0), "");
    }
}
