//! Finds the conflicts git left in a file, and resolves them.

use std::ops::{Range, RangeInclusive};

use anyhow::{Result, bail};

use super::{Change, Repo, clean};

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Ours,
    Theirs,
    Both,
}

/// One conflict in a file, from `<<<<<<<` to `>>>>>>>`.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Line numbers in the file, from 1.
    pub lines: RangeInclusive<u32>,
    /// What git wrote after the markers, such as a branch name.
    pub ours: String,
    pub theirs: String,
    /// Where the two versions are in `text`, or `None` if the markers are ambiguous.
    pub sides: Option<(Range<usize>, Range<usize>)>,
    start: usize,
    text: Vec<u8>,
}

/// A path that git could not merge.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    /// Whether each side still has the file.
    pub ours: bool,
    pub theirs: bool,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug)]
pub enum Resolution {
    Block(Block, Side),
    /// Takes one side's version of the whole file, which can mean deleting it.
    File(Side),
    /// Stages the file as it is.
    Mark,
    /// Brings the conflict back.
    Reopen,
}

impl Repo {
    /// Paths with conflicts, and which of the base, ours and theirs exist.
    pub(super) fn unmerged(&self, args: &[&str]) -> Result<Vec<(String, [bool; 3])>> {
        let text = self.output(&[&["ls-files", "-z"], args].concat())?;
        let mut paths: Vec<(String, [bool; 3])> = Vec::new();
        for entry in text.split('\0') {
            let Some((info, path)) = entry.split_once('\t') else {
                continue;
            };
            if paths.last().is_none_or(|(last, _)| last != path) {
                paths.push((path.to_owned(), [false; 3]));
            }
            let stage = info.rsplit(' ').next().and_then(|s| s.parse().ok());
            if let (Some(stage @ 1..=3), Some((_, stages))) = (stage, paths.last_mut()) {
                stages[stage - 1_usize] = true;
            }
        }
        Ok(paths)
    }

    pub fn conflict(&self, path: &str) -> Result<Conflict> {
        let found = self.unmerged(&["--unmerged", "--", path])?;
        let Some((_, stages)) = found.into_iter().find(|(p, _)| p == path) else {
            bail!("This file has no conflict");
        };
        let full = self.root.join(path);
        let blocks = match std::fs::symlink_metadata(&full) {
            Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => parse(&std::fs::read(&full)?),
            _ => Vec::new(),
        };
        Ok(Conflict {
            ours: stages[1],
            theirs: stages[2],
            blocks,
        })
    }

    /// Whether git remembers the conflict that a staged file had.
    pub fn can_reopen(&self, path: &str) -> bool {
        let found = self.unmerged(&["--resolve-undo", "--", path]);
        found.is_ok_and(|f| {
            f.iter()
                .any(|(p, stages)| p == path && stages[1] && stages[2])
        })
    }

    pub fn resolve(&self, path: &str, resolution: &Resolution) -> Result<()> {
        let stage = || self.change(false, &Change::Paths(vec![path.to_owned()]));
        match resolution {
            Resolution::Block(block, side) => {
                let full = self.root.join(path);
                if !std::fs::symlink_metadata(&full)?.is_file() {
                    bail!("{path} is not a regular file");
                }
                let file = std::fs::read(&full)?;
                let Some(file) = replace(&file, block, *side) else {
                    bail!("The file has changed, try again");
                };
                std::fs::write(&full, &file)?;
                if parse(&file).is_empty() {
                    stage()?;
                }
                Ok(())
            }
            Resolution::File(side) => {
                let conflict = self.conflict(path)?;
                let (exists, flag) = match side {
                    Side::Ours => (conflict.ours, "--ours"),
                    Side::Theirs => (conflict.theirs, "--theirs"),
                    Side::Both => bail!("Choose one side"),
                };
                if !exists {
                    return self.output(&["rm", "-q", "--", path]).map(drop);
                }
                self.output(&["checkout", flag, "--", path])?;
                stage()
            }
            Resolution::Mark => stage(),
            Resolution::Reopen => self.output(&["checkout", "-m", "--", path]).map(drop),
        }
    }
}

fn replace(file: &[u8], block: &Block, side: Side) -> Option<Vec<u8>> {
    let end = block.start + block.text.len();
    if file.get(block.start..end) != Some(&block.text[..]) {
        return None;
    }
    let (ours, theirs) = block.sides.clone()?;
    let (ours, theirs) = (&block.text[ours], &block.text[theirs]);
    let chosen = match side {
        Side::Ours => ours.to_vec(),
        Side::Theirs => theirs.to_vec(),
        Side::Both => [ours, theirs].concat(),
    };
    Some([&file[..block.start], &chosen, &file[end..]].concat())
}

/// Recognizes a line such as `<<<<<<< HEAD` and returns its kind and label.
pub fn marker(line: &[u8]) -> Option<(u8, &[u8])> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let (mark, label) = line.split_at_checked(7)?;
    let kind = mark[0];
    let valid = match kind {
        b'<' | b'|' | b'>' => label.is_empty() || label[0] == b' ',
        b'=' => label.is_empty(),
        _ => false,
    };
    let same = mark.iter().all(|b| *b == kind);
    (valid && same).then(|| (kind, label.trim_ascii()))
}

fn parse(file: &[u8]) -> Vec<Block> {
    struct Open {
        line: u32,
        start: usize,
        label: String,
        ours: usize,
        ours_end: Option<usize>,
        theirs: Option<usize>,
        ambiguous: bool,
    }
    let text = |label: &[u8]| clean(&String::from_utf8_lossy(label));
    let mut blocks = Vec::new();
    let mut open: Option<Open> = None;
    let mut at = 0;
    for (line, number) in file.split_inclusive(|b| *b == b'\n').zip(1..) {
        let (start, end) = (at, at + line.len());
        at = end;
        let Some((kind, label)) = marker(line) else {
            continue;
        };
        let Some(block) = &mut open else {
            if kind == b'<' {
                open = Some(Open {
                    line: number,
                    start,
                    label: text(label),
                    ours: end,
                    ours_end: None,
                    theirs: None,
                    ambiguous: false,
                });
            }
            continue;
        };
        match kind {
            b'|' if block.ours_end.is_none() => block.ours_end = Some(start),
            b'=' if block.theirs.is_none() => {
                block.ours_end.get_or_insert(start);
                block.theirs = Some(end);
            }
            b'>' => {
                let sides = match (block.ours_end, block.theirs) {
                    (Some(ours_end), Some(theirs)) if !block.ambiguous => Some((
                        block.ours - block.start..ours_end - block.start,
                        theirs - block.start..start - block.start,
                    )),
                    _ => None,
                };
                blocks.push(Block {
                    lines: block.line..=number,
                    ours: std::mem::take(&mut block.label),
                    theirs: text(label),
                    sides,
                    start: block.start,
                    text: file[block.start..end].to_vec(),
                });
                open = None;
            }
            // The text itself has a line like a marker, such as a heading underline.
            _ => block.ambiguous = true,
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(file: &str, side: Side) -> Option<String> {
        let blocks = parse(file.as_bytes());
        let out = replace(file.as_bytes(), blocks.first()?, side)?;
        Some(String::from_utf8(out).unwrap())
    }

    #[test]
    fn each_side_can_be_kept() {
        let file = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feat/x\nb\n";
        let block = &parse(file.as_bytes())[0];
        assert_eq!(
            (block.ours.as_str(), block.theirs.as_str()),
            ("HEAD", "feat/x")
        );
        assert_eq!(block.lines, 2..=6);
        assert_eq!(resolved(file, Side::Ours).unwrap(), "a\nours\nb\n");
        assert_eq!(resolved(file, Side::Theirs).unwrap(), "a\ntheirs\nb\n");
        assert_eq!(resolved(file, Side::Both).unwrap(), "a\nours\ntheirs\nb\n");
    }

    #[test]
    fn the_base_and_line_endings_are_handled() {
        let file = "<<<<<<< a\r\n1\r\n||||||| base\r\n0\r\n=======\r\n>>>>>>> b\r\n";
        assert_eq!(resolved(file, Side::Ours).unwrap(), "1\r\n");
        assert_eq!(resolved(file, Side::Theirs).unwrap(), "");
    }

    #[test]
    fn ambiguous_markers_are_not_guessed() {
        let file = "<<<<<<< a\nHeading\n=======\n=======\nother\n>>>>>>> b\n";
        assert_eq!(parse(file.as_bytes()).len(), 1);
        assert_eq!(resolved(file, Side::Ours), None);
        assert!(parse(b"Heading\n=======\n<<<<<<<< not one\n").is_empty());
    }

    #[test]
    fn a_changed_file_is_left_alone() {
        let file = b"<<<<<<< a\n1\n=======\n2\n>>>>>>> b\n";
        let block = &parse(file)[0];
        assert_eq!(replace(b"new line\n", block, Side::Ours), None);
    }
}
