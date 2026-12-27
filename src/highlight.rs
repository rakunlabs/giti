//! Colors the code in diffs.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

use crate::git::{Detail, LineKind};

/// The rest of a huge diff stays plain.
const MAX_TIME: Duration = Duration::from_secs(1);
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

/// For each line of a `Detail`, where its tokens end in bytes. Empty for lines without colors.
pub type Highlights = Arc<Vec<Vec<(usize, Token)>>>;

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

/// Finds the tokens in a diff, or `None` if `cancelled` said to stop.
pub fn highlight(detail: &Detail, mut cancelled: impl FnMut() -> bool) -> Option<Highlights> {
    let started = Instant::now();
    let mut tokens = vec![Vec::new(); detail.lines.len()];
    for (i, file) in detail.files.iter().enumerate() {
        let Some(syntax) = find_syntax(&file.path) else {
            continue;
        };
        let mut sides = (Side::new(syntax), Side::new(syntax));
        for n in detail.file_lines(i) {
            if cancelled() {
                return None;
            }
            let line = &detail.lines[n];
            if line.text.len() > MAX_LINE {
                break;
            }
            let parsed = match line.kind {
                // The lines between hunks are missing, so both sides start over.
                LineKind::Hunk => {
                    sides = (Side::new(syntax), Side::new(syntax));
                    continue;
                }
                LineKind::Delete => sides.0.parse(&line.text),
                LineKind::Add => sides.1.parse(&line.text),
                LineKind::Context => sides
                    .0
                    .parse(&line.text)
                    .and_then(|_| sides.1.parse(&line.text)),
                _ => continue,
            };
            let Some(parsed) = parsed else {
                break;
            };
            tokens[n] = parsed;
            if started.elapsed() > MAX_TIME {
                return Some(Arc::new(tokens));
            }
        }
    }
    Some(Arc::new(tokens))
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
        let tokens = highlight(detail, || false).unwrap();
        let mut start = 0;
        let spans = tokens[line].iter().map(|&(end, token)| {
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
    fn highlighting_can_be_cancelled() {
        let patch = "diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n+let x\n";
        assert!(highlight(&Detail::from_patch(patch), || true).is_none());
    }
}
