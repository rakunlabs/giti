//! Finds text inside lines: what changed between two versions, and what a search matches.

use std::ops::Range;

use crate::git::{Detail, LineKind};

/// Larger blocks are rewritten code, where comparing line by line says little.
const MAX_LINES: usize = 40;
const MAX_WORDS: usize = 150;
/// Limits the work for one block, in pairs of words.
const MAX_WORK: usize = 1_000_000;

pub type Ranges = Vec<Range<usize>>;

/// The parts that changed in each line of the block around line `at`.
pub fn changed_words(detail: &Detail, at: usize) -> Vec<(usize, Ranges)> {
    let in_block = |i: &usize| {
        let kind = detail.lines[*i].kind;
        matches!(kind, LineKind::Add | LineKind::Delete | LineKind::Note)
    };
    let start = (0..at).rev().take_while(in_block).last().unwrap_or(at);
    let end = (at..detail.lines.len()).take_while(in_block).last();
    let block = start..end.map_or(at, |end| end + 1);
    let mut ranges: Vec<Ranges> = vec![Vec::new(); block.len()];
    let of_kind = |kind| {
        let lines = block.clone();
        lines.filter(move |i| detail.lines[*i].kind == kind)
    };
    let small = |kind| of_kind(kind).take(MAX_LINES + 1).count() <= MAX_LINES;
    if small(LineKind::Delete) && small(LineKind::Add) {
        let mut added = of_kind(LineKind::Add);
        let mut work = 0;
        for old in of_kind(LineKind::Delete) {
            let text = &detail.lines[old].text;
            let mut rest = added.clone();
            let found = rest.find_map(|new| {
                let (a, b) = compare(text, &detail.lines[new].text, &mut work)?;
                Some((new, a, b))
            });
            if let Some((new, a, b)) = found {
                ranges[old - start] = a;
                ranges[new - start] = b;
                added = rest;
            }
        }
    }
    block.zip(ranges).collect()
}

/// Finds what differs, or `None` if the lines have too little in common.
fn compare(old: &str, new: &str, work: &mut usize) -> Option<(Ranges, Ranges)> {
    let (a, b) = (split_words(old), split_words(new));
    *work += a.len() * b.len();
    if a.len() > MAX_WORDS || b.len() > MAX_WORDS || *work > MAX_WORK {
        return None;
    }
    // The longest common part of what follows each pair of words.
    let width = b.len() + 1;
    let mut common = vec![0u16; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i * width + j] = if old[a[i].clone()] == new[b[j].clone()] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j, mut same) = (0, 0, 0);
    let (mut from, mut to) = (Ranges::new(), Ranges::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && old[a[i].clone()] == new[b[j].clone()] {
            same += old[a[i].clone()].trim().len();
            i += 1;
            j += 1;
        } else if j == b.len()
            || (i < a.len() && common[(i + 1) * width + j] >= common[i * width + j + 1])
        {
            push(&mut from, old, a[i].clone());
            i += 1;
        } else {
            push(&mut to, new, b[j].clone());
            j += 1;
        }
    }
    let solid = |text: &str| text.split_whitespace().map(str::len).sum::<usize>();
    (same * 4 >= solid(old) + solid(new) && same > 0).then_some((from, to))
}

/// Adds a range, joined with the last one if only spaces are between them.
fn push(ranges: &mut Ranges, text: &str, range: Range<usize>) {
    match ranges.last_mut() {
        Some(last) if text[last.end..range.start].trim().is_empty() => last.end = range.end,
        _ => ranges.push(range),
    }
}

fn split_words(text: &str) -> Ranges {
    let class = |c: char| match c {
        c if c.is_alphanumeric() || c == '_' => 0,
        c if c.is_whitespace() => 1,
        _ => 2,
    };
    let mut words = Ranges::new();
    let mut last = 2;
    for (i, c) in text.char_indices() {
        let (this, end) = (class(c), i + c.len_utf8());
        match words.last_mut() {
            Some(word) if this == last && this != 2 => word.end = end,
            _ => words.push(i..end),
        }
        last = this;
    }
    words
}

/// Where `text` contains `query`, which has to be in lower case.
pub fn find(text: &str, query: &str) -> Ranges {
    if query.is_empty() {
        return Ranges::new();
    }
    // Lower case can have a different length, so every byte remembers its character.
    let mut lower = String::with_capacity(text.len());
    let mut sources = Vec::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        lower.extend(c.to_lowercase());
        sources.resize(lower.len(), i..i + c.len_utf8());
    }
    lower
        .match_indices(query)
        .map(|(at, _)| sources[at].start..sources[at + query.len() - 1].end)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts<'a>(text: &'a str, ranges: &Ranges) -> Vec<&'a str> {
        ranges.iter().map(|r| &text[r.clone()]).collect()
    }

    #[test]
    fn changed_words_are_found() {
        let (old, new) = ("let ğ = old_name(1);", "let ğ = new_name(1, 2);");
        let (a, b) = compare(old, new, &mut 0).unwrap();
        assert_eq!(parts(old, &a), ["old_name"]);
        assert_eq!(parts(new, &b), ["new_name", ", 2"]);
        assert_eq!(compare("return None;", "for x in list {", &mut 0), None);
        assert_eq!(compare("", "new", &mut 0), None);
    }

    #[test]
    fn similar_lines_are_paired() {
        let patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,4 @@\n a\n-call(one);\n\
            -gone\n+// a new comment\n+call(two);\n+last\n";
        let detail = Detail::from_patch(patch);
        let changed = changed_words(&detail, 5);
        let lines: Vec<(usize, Vec<&str>)> = changed
            .iter()
            .map(|(i, ranges)| (*i, parts(&detail.lines[*i].text, ranges)))
            .collect();
        assert_eq!(
            lines,
            [
                (3, vec!["one"]),
                (4, vec![]),
                (5, vec![]),
                (6, vec!["two"]),
                (7, vec![])
            ]
        );
    }

    #[test]
    fn searches_ignore_case() {
        let text = "İx Foo foo";
        assert_eq!(parts(text, &find(text, "foo")), ["Foo", "foo"]);
        assert_eq!(parts(text, &find(text, "x")), ["x"]);
        assert!(find(text, "").is_empty());
    }
}
