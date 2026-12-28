//! The diff, in one column or two.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use super::{
    ADDED, ADDED_WORD, BACKGROUND, BORDER, CYAN, DELETED, DELETED_WORD, GREEN, MUTED, PANEL,
    PICKED, PRIMARY, RED, SELECTED, TEXT, YELLOW, age, draw_focus, fit, now, padded,
};
use crate::app::{App, DiffRow, Focus, column_widths};
use crate::git::{Detail, DetailLine, LineKind, Origin};
use crate::highlight::Token;
use crate::words::{self, Ranges};

pub fn draw_diff(buf: &mut Buffer, app: &mut App, area: Rect) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
