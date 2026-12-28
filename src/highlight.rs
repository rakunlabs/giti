//! Colors the code in diffs.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

use crate::git::{Detail, LineKind};

/// How long to work before showing the result and looking for newer requests.
const STEP: Duration = Duration::from_millis(40);
/// Lines to color outside the screen, so that scrolling rarely shows plain ones.
const LINES_ABOVE: usize = 200;
const LINES_BELOW: usize = 600;
/// Longer lines are usually generated, and slow to parse.
const MAX_LINE: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Token {
    Plain,
    Comment,
    Keyword,
    String,
    Constant,
    Function,
    Type,
}

/// For lines of a `Detail`, where their tokens end in bytes.
pub type Highlights = HashMap<usize, Vec<(usize, Token)>>;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// The first match for the innermost scope decides.
static SCOPES: LazyLock<Vec<(Scope, Token)>> = LazyLock::new(|| {
    let scopes = [
        ("comment", Token::Comment),
        ("constant.character.escape", Token::Constant),
        ("string", Token::String),
        ("constant", Token::Constant),
        ("keyword.operator", Token::Plain),
        ("keyword", Token::Keyword),
        ("storage", Token::Keyword),
        ("entity.name.function", Token::Function),
        ("support.function", Token::Function),
        ("support.macro", Token::Function),
        ("variable.function", Token::Function),
        ("entity.name.tag", Token::Keyword),
        ("entity.other.attribute-name", Token::Type),
        ("entity.name", Token::Type),
        ("entity.other.inherited-class", Token::Type),
        ("support.type", Token::Type),
        ("support.class", Token::Type),
        ("markup.heading", Token::Function),
        ("markup.raw", Token::String),
    ];
    let scopes = scopes.into_iter();
    scopes
        .filter_map(|(scope, token)| Some((Scope::new(scope).ok()?, token)))
        .collect()
});

/// One version of a file, as far as the diff shows it.
struct Side {
    state: ParseState,
    scopes: ScopeStack,
}

impl Side {
    fn new(syntax: &SyntaxReference) -> Self {
        Self {
            state: ParseState::new(syntax),
            scopes: ScopeStack::new(),
        }
    }

    fn parse(&mut self, text: &str) -> Option<Vec<(usize, Token)>> {
        let line = format!("{text}\n");
        let changes = self.state.parse_line(&line, &SYNTAXES).ok()?;
        let mut tokens: Vec<(usize, Token)> = Vec::new();
        let mut push = |end: usize, token| {
            let end = end.min(text.len());
            let start = tokens.last().map_or(0, |(end, _)| *end);
            match tokens.last_mut() {
                _ if end <= start => {}
                Some(last) if last.1 == token => last.0 = end,
                _ => tokens.push((end, token)),
            }
        };
        for (at, change) in &changes {
            push(*at, token(&self.scopes));
            self.scopes.apply(change).ok()?;
        }
        push(text.len(), token(&self.scopes));
        Some(tokens)
    }
}

fn token(stack: &ScopeStack) -> Token {
    let mut scopes = stack.as_slice().iter().rev();
    let found = scopes.find_map(|scope| {
        SCOPES
            .iter()
            .find(|(prefix, _)| prefix.is_prefix_of(*scope))
    });
    found.map_or(Token::Plain, |(_, token)| *token)
}

/// Lines that can be parsed on their own: a hunk, or a file shown without hunks.
struct Section {
    start: usize,
    end: usize,
    /// The first line that isn't parsed yet.
    next: usize,
    /// The old and the new version, or `None` if the rest stays plain.
    sides: Option<(Side, Side)>,
}

/// Colors a diff bit by bit, starting with the part on screen.
pub struct Highlighter {
    detail: Detail,
    sections: Vec<Section>,
    /// Everything found so far.
    pub done: Highlights,
}

impl Highlighter {
    pub fn new(detail: Detail) -> Self {
        let mut sections: Vec<Section> = Vec::new();
        for (i, file) in detail.files.iter().enumerate() {
            let syntax = find_syntax(&file.path);
            let lines = detail.file_lines(i);
            for n in lines.clone() {
                if n > lines.start && detail.lines[n].kind != LineKind::Hunk {
                    continue;
                }
                if let Some(last) = sections.last_mut().filter(|_| n > lines.start) {
                    last.end = n;
                }
                sections.push(Section {
                    start: n,
                    end: lines.end,
                    next: n,
                    // The lines between hunks are missing, so both sides start over.
                    sides: syntax.map(|syntax| (Side::new(syntax), Side::new(syntax))),
                });
            }
        }
        Self {
            detail,
            sections,
            done: Highlights::new(),
        }
    }

    pub fn is_for(&self, detail: &Detail) -> bool {
        self.detail == *detail
    }

    /// Works for a moment on the lines on screen and the ones around them.
    /// Returns what is new, or `None` if these lines are done.
    pub fn advance(&mut self, lines: &Range<usize>) -> Option<Highlights> {
        let started = Instant::now();
        let mut found = Highlights::new();
        let below = lines.start..lines.end.saturating_add(LINES_BELOW);
        let above = lines.start.saturating_sub(LINES_ABOVE)..lines.start;
        while started.elapsed() < STEP {
            let next = self.next_line(&below).or_else(|| self.next_line(&above));
            let Some((section, n)) = next else {
                break;
            };
            if let Some(tokens) = self.parse(section, n) {
                found.insert(n, tokens);
            }
        }
        // Even lines without colors count as progress.
        let worked = self.next_line(&below).is_some() || self.next_line(&above).is_some();
        self.done.extend(found.clone());
        (worked || !found.is_empty()).then_some(found)
    }

    /// The next line to parse for `wanted`, and its section. A section can only be parsed
    /// from its start, so the line can be above.
    fn next_line(&self, wanted: &Range<usize>) -> Option<(usize, usize)> {
        let first = self.sections.partition_point(|s| s.end <= wanted.start);
        let sections = self.sections.iter().enumerate().skip(first);
        sections
            .take_while(|(_, s)| s.start < wanted.end)
            .find(|(_, s)| s.sides.is_some() && s.next < s.end.min(wanted.end))
            .map(|(i, s)| (i, s.next))
    }

    fn parse(&mut self, section: usize, n: usize) -> Option<Vec<(usize, Token)>> {
        let section = &mut self.sections[section];
        section.next += 1;
        let line = &self.detail.lines[n];
        if line.text.len() > MAX_LINE {
            return None;
        }
        let (old, new) = section.sides.as_mut()?;
        let parsed = match line.kind {
            LineKind::Delete => old.parse(&line.text),
            LineKind::Add => new.parse(&line.text),
            LineKind::Context => old.parse(&line.text).and_then(|_| new.parse(&line.text)),
            _ => return None,
        };
        if parsed.is_none() {
            section.sides = None;
        }
        parsed
    }
}

fn find_syntax(path: &str) -> Option<&'static SyntaxReference> {
    let name = path.rsplit('/').next()?;
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    // Some languages go by the whole name, such as Dockerfile.
    SYNTAXES
        .find_syntax_by_extension(name)
        .or_else(|| SYNTAXES.find_syntax_by_extension(extension?))
        .filter(|syntax| syntax.name != "Plain Text")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(detail: &Detail, line: usize) -> Vec<(&str, Token)> {
        let mut highlighter = Highlighter::new(detail.clone());
        while highlighter.advance(&(line..line)).is_some() {}
        let tokens = highlighter.done.remove(&line).unwrap_or_default();
        let mut start = 0;
        let spans = tokens.into_iter().map(|(end, token)| {
            let word = detail.lines[line].text[start..end].trim();
            start = end;
            (word, token)
        });
        spans.filter(|(word, _)| !word.is_empty()).collect()
    }

    #[test]
    fn code_gets_colors() {
        let patch = "diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n@@ -1,1 +1,1 @@\n\
            -/* old\n+let ğ = \"é\"; // note\n";
        let detail = Detail::from_patch(patch);
        let line = words(&detail, 3);
        // The comment left open on the old side doesn't reach the new one.
        assert_eq!(line[0], ("let", Token::Keyword));
        assert!(line.contains(&("\"é\"", Token::String)), "{line:?}");
        assert!(line.contains(&("// note", Token::Comment)), "{line:?}");
        assert_eq!(words(&detail, 2), [("/* old", Token::Comment)]);
    }

    #[test]
    fn unknown_files_stay_plain() {
        let patch = "diff --git a/f.zzz b/f.zzz\n--- a/f.zzz\n+++ b/f.zzz\n@@ -1 +1 @@\n+let x\n";
        assert!(words(&Detail::from_patch(patch), 2).is_empty());
        assert!(find_syntax("src/Dockerfile").is_some());
    }

    #[test]
    fn only_lines_near_the_screen_are_colored() {
        let long = format!("+let x = \"{}\";\n", "a".repeat(MAX_LINE));
        let body = [
            &*"+let x = 1;\n".repeat(20),
            &long,
            &"+let x = 1;\n".repeat(5000),
        ]
        .concat();
        let file = |name: &str| {
            format!(
                "diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n@@ -0,0 +1 @@\n{body}"
            )
        };
        let detail = Detail::from_patch(&(file("a.rs") + &file("b.rs")));
        let second = detail.files[1].line;
        let mut highlighter = Highlighter::new(detail);
        while highlighter.advance(&(0..0)).is_some() {}
        let done = &highlighter.done;
        assert!(
            done.contains_key(&500),
            "a long line doesn't end the colors"
        );
        assert!(!done.contains_key(&2000));

        let below = second + LINES_ABOVE + 10;
        while highlighter.advance(&(below..below)).is_some() {}
        let done = &highlighter.done;
        assert!(done.contains_key(&(second + 300)));
        assert!(!done.contains_key(&2000), "the first file is skipped");
        while highlighter.advance(&(4000..4000)).is_some() {}
        assert!(highlighter.done.contains_key(&4000));
    }
}
