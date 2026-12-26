//! Parses diffs and builds patches from selected lines.

use std::ops::Range;

use anyhow::{Context, Result, bail};

use super::clean;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineKind {
    Meta,
    Message,
    File,
    Hunk,
    Context,
    Add,
    Delete,
    Note,
    Blank,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DetailLine {
    pub kind: LineKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
    /// Index of the line in `Detail::patch`.
    raw: usize,
}

impl DetailLine {
    pub fn new(kind: LineKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            old: None,
            new: None,
            text: text.into(),
            raw: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    pub path: String,
    /// Exact paths for git: the file, and its old name after a rename.
    pub sources: Vec<String>,
    pub status: char,
    pub added: usize,
    pub deleted: usize,
    /// Index of this file's header in `Detail::lines`.
    pub line: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detail {
    pub lines: Vec<DetailLine>,
    pub files: Vec<FileChange>,
    /// The patch exactly as git printed it. Only kept for local changes.
    pub(super) patch: Vec<u8>,
}

/// What to move between the working tree and the index.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    All,
    Paths(Vec<String>),
    Patch(Vec<u8>),
}

impl Detail {
    #[cfg(test)]
    pub fn with_line(kind: LineKind, text: &str) -> Self {
        Self {
            lines: vec![DetailLine::new(kind, text)],
            ..Self::default()
        }
    }

    /// The lines that belong to a file, starting with its header.
    pub fn file_lines(&self, file: usize) -> Range<usize> {
        let end = self
            .files
            .get(file + 1)
            .map_or(self.lines.len(), |f| f.line);
        self.files[file].line..end
    }

    /// The hunk around a line, or `None` above the first hunk of its file.
    pub fn hunk_lines(&self, file: usize, line: usize) -> Option<Range<usize>> {
        let lines = self.file_lines(file);
        let is_hunk = |i: &usize| self.lines[*i].kind == LineKind::Hunk;
        let start = (lines.start..=line).rev().find(is_hunk)?;
        let end = (start + 1..lines.end).find(is_hunk).unwrap_or(lines.end);
        Some(start..end)
    }

    /// Builds the change for the selected lines of a file. `reverse` is for unstaging.
    pub fn select(&self, file: usize, selection: Range<usize>, reverse: bool) -> Result<Change> {
        let change = &self.files[file];
        match change.status {
            '?' => bail!("New files can only be staged whole"),
            'U' => bail!("Resolve the conflict, then stage the whole file"),
            _ => {}
        }
        let lines = self.file_lines(file);
        let changed = |i: &usize| matches!(self.lines[*i].kind, LineKind::Add | LineKind::Delete);
        if !lines
            .clone()
            .filter(changed)
            .any(|i| selection.contains(&i))
        {
            bail!("No changed lines selected");
        }
        // A patch of lines would leave an empty file instead of adding or removing it.
        if matches!(change.status, 'A' | 'D')
            && lines
                .clone()
                .filter(changed)
                .all(|i| selection.contains(&i))
        {
            return Ok(Change::Paths(change.sources.clone()));
        }
        if reverse && change.status == 'D' {
            bail!("Deleted files can only be unstaged whole");
        }

        let raw: Vec<&[u8]> = self.patch.split(|b| *b == b'\n').collect();
        let mut out = Vec::new();
        // How far earlier hunks have moved the lines of the side that changes.
        let mut shift = 0i64;
        let hunks: Vec<usize> = lines
            .clone()
            .filter(|i| self.lines[*i].kind == LineKind::Hunk)
            .collect();
        for (n, &start) in hunks.iter().enumerate() {
            let end = hunks.get(n + 1).copied().unwrap_or(lines.end);
            let mut body = Vec::new();
            let (mut old, mut new) = (0i64, 0i64);
            let mut any = false;
            let (mut old_ended, mut new_ended) = (false, false);
            let mut previous = None;
            for (i, line) in self.lines.iter().enumerate().take(end).skip(start + 1) {
                let selected = selection.contains(&i);
                let marker = match line.kind {
                    LineKind::Context => Some(b' '),
                    LineKind::Add if selected => Some(b'+'),
                    LineKind::Delete if selected => Some(b'-'),
                    LineKind::Add => reverse.then_some(b' '),
                    LineKind::Delete => (!reverse).then_some(b' '),
                    LineKind::Note => {
                        if let Some(marker) = previous {
                            body.extend(b"\\ No newline at end of file\n");
                            old_ended |= marker != b'+';
                            new_ended |= marker != b'-';
                        }
                        continue;
                    }
                    _ => continue,
                };
                previous = marker;
                let Some(marker) = marker else {
                    continue;
                };
                if (marker != b'+' && old_ended) || (marker != b'-' && new_ended) {
                    bail!("Select both versions of the last line, it has no newline");
                }
                old += i64::from(marker != b'+');
                new += i64::from(marker != b'-');
                any |= marker != b' ';
                body.push(marker);
                body.extend(&raw[line.raw][1..]);
                body.push(b'\n');
            }
            if !any {
                continue;
            }
            if out.is_empty() {
                let at = self.lines[hunks[0]].raw;
                let name = [raw[at - 1], raw[at - 2]]
                    .into_iter()
                    .map(|line| &line[4..])
                    .find(|name| *name != b"/dev/null")
                    .context("patch has no file name")?;
                let mut name = name.strip_suffix(b"\t").unwrap_or(name).to_vec();
                let side = usize::from(name[0] == b'"');
                let (mut from, tab) = (name.clone(), if side == 0 { "\t" } else { "" });
                from[side] = b'a';
                name[side] = b'b';
                for part in [b"diff --git ", &from[..], b" ", &name, b"\n--- ", &from] {
                    out.extend(part);
                }
                for part in [tab.as_bytes(), b"\n+++ ", &name, tab.as_bytes(), b"\n"] {
                    out.extend(part);
                }
            }
            let (old_start, new_start) =
                hunk_start(&self.lines[start].text).context("unexpected hunk header")?;
            let (fixed_start, fixed, moved) = if reverse {
                (i64::from(new_start), new, old)
            } else {
                (i64::from(old_start), old, new)
            };
            // An empty side names the line before it instead of its first line.
            let above = fixed_start - i64::from(fixed > 0);
            let fixed_start = above + i64::from(fixed > 0);
            let moved_start = above + shift + i64::from(moved > 0);
            let (old_start, new_start) = if reverse {
                (moved_start, fixed_start)
            } else {
                (fixed_start, moved_start)
            };
            shift += moved - fixed;
            out.extend(format!("@@ -{old_start},{old} +{new_start},{new} @@\n").bytes());
            out.extend(body);
        }
        Ok(Change::Patch(out))
    }
}

pub fn note_cut(detail: &mut Detail, cut: bool) {
    if cut {
        let text = "Diff is too large, the rest is not shown";
        detail.lines.push(DetailLine::new(LineKind::Note, text));
    }
}

pub fn parse_show(text: &str) -> Result<Detail> {
    let fields: Vec<&str> = text.splitn(9, '\0').collect();
    let [
        oid,
        parents,
        author,
        date,
        committer,
        committed,
        refs,
        message,
        patch,
    ] = fields[..]
    else {
        bail!("unexpected output from git show");
    };
    let mut detail = Detail::default();
    let mut meta = |label: &str, value: &str| {
        let text = format!("{label:<10} {}", clean(value));
        detail.lines.push(DetailLine::new(LineKind::Meta, text));
    };
    meta("commit", oid);
    meta("author", &format!("{author}  {date}"));
    if (committer, committed) != (author, date) {
        meta("committer", &format!("{committer}  {committed}"));
    }
    let short: Vec<&str> = parents
        .split_whitespace()
        .map(|p| p.get(..10).unwrap_or(p))
        .collect();
    match short.len() {
        0 => {}
        1 => meta("parent", short[0]),
        _ => meta(
            "parents",
            &format!("{}  (diff against the first)", short.join(" ")),
        ),
    }
    let mut line = String::new();
    let mut label = "refs";
    for name in refs.split(", ").filter(|n| !n.is_empty()) {
        if !line.is_empty() && line.len() + name.len() > 70 {
            meta(label, &line);
            line.clear();
            label = "";
        }
        if !line.is_empty() {
            line.push_str("  ");
        }
        line.push_str(name);
    }
    if !line.is_empty() {
        meta(label, &line);
    }
    detail.lines.push(DetailLine::new(LineKind::Blank, ""));
    for line in message.trim_end().lines() {
        detail
            .lines
            .push(DetailLine::new(LineKind::Message, clean(line)));
    }
    parse_patch(patch, &mut detail);
    Ok(detail)
}

pub fn begin_file(detail: &mut Detail, path: String, status: char) {
    if !detail.lines.is_empty() {
        detail.lines.push(DetailLine::new(LineKind::Blank, ""));
    }
    let shown = clean(&path);
    detail.files.push(FileChange {
        path: shown.clone(),
        sources: vec![path],
        status,
        added: 0,
        deleted: 0,
        line: detail.lines.len(),
    });
    detail.lines.push(DetailLine::new(LineKind::File, shown));
}

pub fn parse_patch(patch: &str, detail: &mut Detail) {
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    // Conflicted files use the combined format, with one marker column per side.
    let mut combined = false;
    for (index, raw) in patch.split('\n').enumerate() {
        // Hunk lines always start with a marker, so this can't be file content.
        if let Some(rest) = raw.strip_prefix("diff --") {
            combined = !rest.starts_with("git ");
            let path = match rest.strip_prefix("git ") {
                Some(names) => header_path(names),
                None => unquote(rest.split_once(' ').map_or(rest, |(_, path)| path)),
            };
            let status = if combined { 'U' } else { 'M' };
            begin_file(detail, path, status);
            in_hunk = false;
            continue;
        }
        let Some(file) = detail.files.last_mut() else {
            continue;
        };
        if raw.starts_with("@@") {
            in_hunk = true;
            if !combined {
                (old, new) = hunk_start(raw).unwrap_or((0, 0));
            }
            let mut line = DetailLine::new(LineKind::Hunk, clean(raw));
            line.raw = index;
            detail.lines.push(line);
            continue;
        }
        if !in_hunk {
            if raw.starts_with("new file") {
                file.status = 'A';
            } else if raw.starts_with("deleted file") {
                file.status = 'D';
            } else if let Some(from) = raw.strip_prefix("rename from ") {
                file.status = 'R';
                let from = unquote(from);
                let text = format!("renamed from {}", clean(&from));
                file.sources.push(from);
                let line = DetailLine::new(LineKind::Note, text);
                detail.lines.push(line);
            } else if let Some(to) = raw.strip_prefix("rename to ") {
                file.sources[0] = unquote(to);
                file.path = clean(&file.sources[0]);
                detail.lines[file.line].text = file.path.clone();
            } else if raw.starts_with("Binary files") {
                detail
                    .lines
                    .push(DetailLine::new(LineKind::Note, "binary file"));
            } else if raw.starts_with("old mode") || raw.starts_with("new mode") {
                detail.lines.push(DetailLine::new(LineKind::Note, raw));
            }
            continue;
        }
        if raw.is_empty() {
            continue;
        }
        if raw.starts_with('\\') {
            let line = DetailLine::new(LineKind::Note, "no newline at end of file");
            detail.lines.push(line);
            continue;
        }
        // Conflicts in the index are listed between files, outside any hunk.
        if !raw.starts_with([' ', '+', '-']) {
            in_hunk = false;
            continue;
        }
        let markers = if combined { 2 } else { 1 };
        let (marker, text) = raw.split_at_checked(markers).unwrap_or((raw, ""));
        let kind = if marker.contains('+') {
            LineKind::Add
        } else if marker.contains('-') {
            LineKind::Delete
        } else {
            LineKind::Context
        };
        let mut line = DetailLine::new(kind, clean(text));
        line.raw = index;
        file.added += usize::from(kind == LineKind::Add);
        file.deleted += usize::from(kind == LineKind::Delete);
        if !combined {
            if kind != LineKind::Add {
                line.old = Some(old);
                old += 1;
            }
            if kind != LineKind::Delete {
                line.new = Some(new);
                new += 1;
            }
        }
        detail.lines.push(line);
    }
}

/// `a/x b/x` names the same path twice, unless it's a rename, which has its own lines.
fn header_path(names: &str) -> String {
    let half = names.get(..names.len() / 2).unwrap_or(names);
    let half = unquote(half);
    half.strip_prefix("a/").map(str::to_owned).unwrap_or(half)
}

/// Undoes the C-style quoting git uses for paths with special characters.
fn unquote(path: &str) -> String {
    let inner = path.strip_prefix('"').and_then(|p| p.strip_suffix('"'));
    let Some(inner) = inner else {
        return path.to_owned();
    };
    let mut out = Vec::new();
    let mut bytes = inner.bytes();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        out.push(match bytes.next() {
            Some(b'a') => 7,
            Some(b'b') => 8,
            Some(b't') => b'\t',
            Some(b'n') => b'\n',
            Some(b'v') => 11,
            Some(b'f') => 12,
            Some(b'r') => b'\r',
            Some(digit @ b'0'..=b'3') => {
                let mut octal = || bytes.next().unwrap_or(b'0').wrapping_sub(b'0') & 7;
                ((digit - b'0') << 6) | (octal() << 3) | octal()
            }
            Some(other) => other,
            None => b'\\',
        });
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hunk_start(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.split(' ').skip(1);
    let mut start = |sign: char| -> Option<u32> {
        let range = parts.next()?.strip_prefix(sign)?;
        range.split(',').next()?.parse().ok()
    };
    Some((start('-')?, start('+')?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_lines_are_numbered() {
        let patch =
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -3,3 +3,3 @@ fn x\n a\n--- b\n+++ c\n d\n";
        let mut detail = Detail::default();
        parse_patch(patch, &mut detail);
        let numbers: Vec<_> = detail.lines[2..].iter().map(|l| (l.old, l.new)).collect();
        assert_eq!(
            numbers,
            [
                (Some(3), Some(3)),
                (Some(4), None),
                (None, Some(4)),
                (Some(5), Some(5))
            ]
        );
        assert_eq!(detail.lines[3].text, "-- b");
    }

    #[test]
    fn renames_use_the_new_path() {
        let patch =
            "diff --git a/old b/newer\nsimilarity index 100%\nrename from old\nrename to newer\n";
        let mut detail = Detail::default();
        parse_patch(patch, &mut detail);
        assert_eq!(detail.files[0].path, "newer");
        assert_eq!(detail.files[0].status, 'R');
        assert_eq!(detail.lines[0].text, "newer");
    }
}
