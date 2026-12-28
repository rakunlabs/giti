//! Prompts and searchable lists, drawn over everything else.

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Clear, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{BACKGROUND, CYAN, MUTED, PANEL, PRIMARY, TEXT, draw_right, fit, fit_end};
use crate::app::{Field, Message, Picker, Prompt};

pub fn draw_prompt(buf: &mut Buffer, prompt: &Prompt, area: Rect) -> (u16, u16) {
    let inner = draw_dialog(buf, area, (64, 5), &prompt.title);
    let y = inner.y + 2;
    (draw_field(buf, inner.x, y, inner.width, &prompt.text), y)
}

/// Draws the part of a text around its cursor and returns where the cursor is.
pub fn draw_field(buf: &mut Buffer, x: u16, y: u16, width: u16, field: &Field) -> u16 {
    let (before, after) = field.parts();
    let width = usize::from(width);
    let room = width.saturating_sub(1 + after.width().min(width / 4));
    let (cursor, _) = buf.set_stringn(x, y, fit_end(before, room), width, PRIMARY);
    let left = width.saturating_sub(usize::from(cursor - x));
    if left > 0 {
        buf.set_stringn(cursor, y, fit(after, left), left, PRIMARY);
    }
    cursor
}

pub fn draw_message(buf: &mut Buffer, message: &mut Message, area: Rect) {
    let width = area.width.saturating_sub(4).min(100);
    let lines = wrap(&message.text, usize::from(width.saturating_sub(4)).max(1));
    let height = (lines.len() + 6).min(area.height.into()) as u16;
    let inner = draw_dialog(buf, area, (width, height), &message.title);
    let [_, text, _, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let hidden = lines.len().saturating_sub(text.height.into());
    message.scroll = message.scroll.min(hidden);
    for (y, line) in (text.y..text.bottom()).zip(&lines[message.scroll..]) {
        buf.set_stringn(text.x, y, line, text.width.into(), TEXT);
    }
    let hint = if hidden > 0 {
        "j k scroll  y copy"
    } else {
        "y copy"
    };
    if !footer.is_empty() {
        buf.set_stringn(footer.x, footer.y, hint, footer.width.into(), MUTED);
    }
}

/// Breaks lines that are too long, at a space if there is one.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        // Progress output returns to the start of the line.
        let line = line.rsplit('\r').next().unwrap_or(line);
        let line = line.replace('\t', "    ");
        let mut rest = line.as_str();
        while rest.width() > width {
            let mut used = 0;
            let over = rest.char_indices().find(|(_, c)| {
                used += c.width().unwrap_or(0);
                used > width
            });
            // A wide character alone can be too much, but it has to go somewhere.
            let first = rest.chars().next().map_or(1, char::len_utf8);
            let limit = over.map_or(rest.len(), |(i, _)| i.max(first));
            let ends_here = rest[limit..].starts_with(' ').then_some(limit);
            let space = ends_here
                .or_else(|| rest[..limit].rfind(' '))
                .filter(|i| *i > 0);
            let (start, end) = rest.split_at(space.unwrap_or(limit));
            out.push(start.to_owned());
            rest = end.trim_start();
        }
        if !rest.is_empty() || line.is_empty() {
            out.push(rest.to_owned());
        }
    }
    out
}

/// Draws an empty dialog with a title and returns the space inside its padding.
fn draw_dialog(buf: &mut Buffer, area: Rect, size: (u16, u16), title: &str) -> Rect {
    let (width, height) = size;
    let width = area.width.saturating_sub(4).min(width);
    let height = area.height.saturating_sub(2).min(height);
    let dialog = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 4,
        width,
        height,
    );
    buf.set_style(area, Style::new().add_modifier(Modifier::DIM));
    Clear.render(dialog, buf);
    buf.set_style(dialog, Style::new().bg(PANEL).fg(TEXT));
    let inner = Rect::new(
        dialog.x + 2,
        dialog.y + 1,
        width.saturating_sub(4),
        height.saturating_sub(2),
    );
    let bold = Style::new().fg(TEXT).add_modifier(Modifier::BOLD);
    let title = fit(title, usize::from(inner.width).saturating_sub(5));
    let (end, _) = buf.set_stringn(inner.x, inner.y, title, inner.width.into(), bold);
    draw_right(buf, inner, end, "esc");
    inner
}

pub fn draw_picker(buf: &mut Buffer, picker: &Picker, area: Rect) -> (u16, u16) {
    let height = (picker.items.len() + 6).min(24) as u16;
    let inner = draw_dialog(buf, area, (64, height), &picker.title);
    let [_, input, list] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(2),
        Constraint::Fill(1),
    ])
    .areas(inner);

    let mut cursor = input.x;
    if picker.query.is_empty() {
        buf.set_stringn(input.x, input.y, "Search", input.width.into(), MUTED);
    } else {
        cursor = draw_field(buf, input.x, input.y, input.width, &picker.query);
    }

    if picker.shown.is_empty() && !list.is_empty() {
        buf.set_stringn(list.x, list.y, "No results", list.width.into(), MUTED);
    }
    // A search mixes the groups, so the headings only make sense without one.
    let mut rows = Vec::new();
    for (n, &i) in picker.shown.iter().enumerate() {
        let heading = picker.headings.iter().find(|(first, _)| *first == i);
        if let Some((_, name)) = heading.filter(|_| picker.query.is_empty()) {
            if n > 0 {
                rows.push(Err(""));
            }
            rows.push(Err(*name));
        }
        rows.push(Ok((n, i)));
    }
    let selected = rows
        .iter()
        .position(|row| matches!(row, Ok((n, _)) if *n == picker.selected));
    let offset = (selected.unwrap_or(0) + 1).saturating_sub(list.height.into());
    for (y, row) in (list.y..list.bottom()).zip(rows.iter().skip(offset)) {
        let (n, i) = match *row {
            Ok(item) => item,
            Err(name) => {
                buf.set_stringn(list.x, y, name, list.width.into(), CYAN);
                continue;
            }
        };
        let item = &picker.items[i];
        let selected = n == picker.selected;
        let (label, hint) = if selected {
            let row = Rect::new(list.x - 1, y, list.width + 2, 1);
            buf.set_style(row, Style::new().bg(PRIMARY));
            (BACKGROUND, BACKGROUND)
        } else {
            (TEXT, MUTED)
        };
        let hint_width = item.hint.width() as u16;
        let room = usize::from(list.width.saturating_sub(hint_width + 1));
        buf.set_string(list.x, y, fit(&item.label, room), label);
        if list.width > hint_width {
            buf.set_string(list.right() - hint_width, y, &item.hint, hint);
        }
    }
    (cursor, input.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_are_wrapped() {
        let text = "error: a long line\nabcdefghijkl\n\n1%\r2%";
        assert_eq!(
            wrap(text, 8),
            ["error: a", "long", "line", "abcdefgh", "ijkl", "", "2%"]
        );
        assert_eq!(wrap("日本", 1), ["日", "本"]);
    }
}
