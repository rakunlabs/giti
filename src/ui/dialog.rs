//! Prompts and searchable lists, drawn over everything else.

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Clear, Widget};
use unicode_width::UnicodeWidthStr;

use super::{BACKGROUND, MUTED, PANEL, PRIMARY, TEXT, draw_right, fit, fit_end};
use crate::app::{Picker, Prompt};

pub fn draw_prompt(buf: &mut Buffer, prompt: &Prompt, area: Rect) -> (u16, u16) {
    let inner = draw_dialog(buf, area, 5, &prompt.title);
    let y = inner.y + 2;
    let text = fit_end(&prompt.text, usize::from(inner.width).saturating_sub(1));
    let (x, _) = buf.set_stringn(inner.x, y, text, inner.width.into(), PRIMARY);
    (x, y)
}

/// Draws an empty dialog with a title and returns the space inside its padding.
fn draw_dialog(buf: &mut Buffer, area: Rect, height: u16, title: &str) -> Rect {
    let width = area.width.saturating_sub(4).min(64);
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
    let height = (picker.items.len() + 6).min(20) as u16;
    let inner = draw_dialog(buf, area, height, &picker.title);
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
        let query = fit_end(&picker.query, usize::from(input.width).saturating_sub(1));
        (cursor, _) = buf.set_stringn(input.x, input.y, query, input.width.into(), PRIMARY);
    }

    if picker.shown.is_empty() && !list.is_empty() {
        buf.set_stringn(list.x, list.y, "No results", list.width.into(), MUTED);
    }
    let offset = (picker.selected + 1).saturating_sub(list.height.into());
    let shown = picker.shown.iter().enumerate().skip(offset);
    for (y, (n, &i)) in (list.y..list.bottom()).zip(shown) {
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
