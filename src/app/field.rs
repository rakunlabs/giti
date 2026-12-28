//! A line of text that can be edited anywhere.

use std::ops::Deref;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Debug, Default)]
pub struct Field {
    text: String,
    /// Position in bytes.
    cursor: usize,
}

impl Deref for Field {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<&str> for Field {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            cursor: text.len(),
        }
    }
}

impl Field {
    /// The text before and after the cursor.
    pub fn parts(&self) -> (&str, &str) {
        self.text.split_at(self.cursor)
    }

    /// Handles a key and returns whether the text changed.
    pub fn key(&mut self, key: KeyEvent, ctrl: bool) -> bool {
        let alt = key.modifiers.contains(KeyModifiers::ALT)
            && !key.modifiers.contains(KeyModifiers::CONTROL);
        let by_word = ctrl || alt;
        let (before, after) = self.parts();
        let left = before.chars().next_back().map_or(0, char::len_utf8);
        let right = after.chars().next().map_or(0, char::len_utf8);
        let (at, end) = (self.cursor, self.text.len());
        let (word_left, word_right) = (word_start(before), at + word_end(after));
        let removed = match key.code {
            KeyCode::Left if by_word => return self.go(word_left),
            KeyCode::Right if by_word => return self.go(word_right),
            KeyCode::Char('b') if alt => return self.go(word_left),
            KeyCode::Char('f') if alt => return self.go(word_right),
            KeyCode::Left => return self.go(at - left),
            KeyCode::Right => return self.go(at + right),
            KeyCode::Home => return self.go(0),
            KeyCode::End => return self.go(end),
            KeyCode::Char('a') if ctrl => return self.go(0),
            KeyCode::Char('e') if ctrl => return self.go(end),
            KeyCode::Backspace if by_word => word_left..at,
            KeyCode::Char('w') if ctrl => word_left..at,
            KeyCode::Backspace => at - left..at,
            KeyCode::Delete => at..at + right,
            KeyCode::Char('u') if ctrl => 0..at,
            KeyCode::Char('k') if ctrl => at..end,
            KeyCode::Char(c) if !ctrl => {
                self.text.insert(at, c);
                self.cursor += c.len_utf8();
                return true;
            }
            _ => return false,
        };
        self.cursor = removed.start;
        let changed = !removed.is_empty();
        self.text.drain(removed);
        changed
    }

    fn go(&mut self, to: usize) -> bool {
        self.cursor = to;
        false
    }
}

/// Words end at spaces and punctuation, so one part of a URL or path is a word.
fn word_start(text: &str) -> usize {
    let words = text.trim_end_matches(|c: char| !c.is_alphanumeric());
    words.trim_end_matches(|c: char| c.is_alphanumeric()).len()
}

fn word_end(text: &str) -> usize {
    let words = text.trim_start_matches(|c: char| !c.is_alphanumeric());
    let rest = words.trim_start_matches(|c: char| c.is_alphanumeric());
    text.len() - rest.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_edited_at_the_cursor() {
        let mut field = Field::from("git@host:ğa/b.git");
        let mut press = |code: KeyCode, ctrl: bool| {
            field.key(code.into(), ctrl);
            let (before, after) = field.parts();
            format!("{before}|{after}")
        };
        assert_eq!(press(KeyCode::Left, true), "git@host:ğa/b.|git");
        assert_eq!(press(KeyCode::Char('w'), true), "git@host:ğa/|git");
        press(KeyCode::Left, false);
        press(KeyCode::Left, false);
        assert_eq!(press(KeyCode::Backspace, false), "git@host:|a/git");
        assert_eq!(press(KeyCode::Char('ş'), false), "git@host:ş|a/git");
        assert_eq!(press(KeyCode::Delete, false), "git@host:ş|/git");
        assert_eq!(press(KeyCode::Right, true), "git@host:ş/git|");
        press(KeyCode::Home, false);
        assert_eq!(press(KeyCode::Backspace, false), "|git@host:ş/git");
        assert_eq!(press(KeyCode::Char('k'), true), "|");
    }
}
