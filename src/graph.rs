//! Assigns commits to lanes, one row at a time. Commits must arrive children first.

pub const UP: u8 = 1;
pub const DOWN: u8 = 2;
pub const LEFT: u8 = 4;
pub const RIGHT: u8 = 8;
/// A horizontal edge ends on this lane instead of passing over it.
const JOIN: u8 = 16;

pub const COLORS: u8 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub bits: u8,
    pub color: u8,
}

impl Cell {
    pub fn glyph(self) -> &'static str {
        match self.bits & (UP | DOWN | LEFT | RIGHT) {
            0 => " ",
            b if b == UP | DOWN | LEFT | RIGHT => {
                if self.bits & JOIN != 0 {
                    "┼"
                } else {
                    "│"
                }
            }
            b if b == UP | DOWN | LEFT => "┤",
            b if b == UP | DOWN | RIGHT => "├",
            b if b == LEFT | RIGHT | UP => "┴",
            b if b == LEFT | RIGHT | DOWN => "┬",
            b if b == UP | LEFT => "┘",
            b if b == UP | RIGHT => "└",
            b if b == DOWN | LEFT => "┐",
            b if b == DOWN | RIGHT => "┌",
            b if b & (UP | DOWN) != 0 => "│",
            _ => "─",
        }
    }
}

impl Row {
    /// Lanes that continue to the next row, with their colors.
    pub fn continuing(&self) -> impl Iterator<Item = (usize, u8)> {
        self.cells.iter().enumerate().filter_map(|(i, cell)| {
            let color = if i == self.node {
                self.color
            } else {
                cell.color
            };
            (cell.bits & DOWN != 0).then_some((i, color))
        })
    }
}

/// Lanes sit on even cells, the gaps between them on odd ones.
#[derive(Clone, Debug)]
pub struct Row {
    pub cells: Box<[Cell]>,
    pub node: usize,
    pub color: u8,
}

struct Lane {
    target: String,
    color: u8,
    /// Reserved for HEAD but not drawn, because nothing above leads to it yet.
    hidden: bool,
}

#[derive(Default)]
pub struct Layout {
    lanes: Vec<Option<Lane>>,
    /// Colors of branches with a name, which other lanes leave alone if they can.
    named: [bool; COLORS as usize],
    /// When each color was last given to a lane without a name.
    used: [usize; COLORS as usize],
    given: usize,
}

impl Layout {
    /// Keeps the first lane for the history of `head`. `branches` are all the names
    /// that `push` will get.
    pub fn new<'a>(head: Option<&str>, branches: impl IntoIterator<Item = &'a str>) -> Self {
        let mut named = [false; COLORS as usize];
        for branch in branches {
            named[usize::from(branch_color(branch))] = true;
        }
        let lanes = head
            .map(|oid| {
                Some(Lane {
                    target: oid.to_owned(),
                    color: 0,
                    hidden: true,
                })
            })
            .into_iter()
            .collect();
        Self {
            lanes,
            named,
            ..Self::default()
        }
    }

    pub fn push(&mut self, oid: &str, parents: &[String], branch: Option<&str>) -> Row {
        let hits: Vec<usize> = (0..self.lanes.len())
            .filter(|&i| self.lanes[i].as_ref().is_some_and(|l| l.target == oid))
            .collect();
        let col = match hits.first() {
            Some(&col) => col,
            None => self.free_slot(0, &[]),
        };
        let color = match (branch, &self.lanes[col]) {
            (Some(name), _) => branch_color(name),
            (None, Some(lane)) if !lane.hidden => lane.color,
            _ => self.next_color(),
        };

        let mut cells = vec![Cell::default(); self.lanes.len() * 2];
        for (i, lane) in self.lanes.iter().enumerate() {
            let Some(lane) = lane.as_ref().filter(|l| !l.hidden) else {
                continue;
            };
            let bits = if hits.contains(&i) { UP } else { UP | DOWN };
            cells[i * 2] = Cell {
                bits,
                color: lane.color,
            };
        }
        for &i in hits.iter().skip(1) {
            let lane_color = cells[i * 2].color;
            connect(&mut cells, col, i, lane_color);
        }
        for &i in &hits {
            self.lanes[i] = None;
        }

        if let Some(first) = parents.first() {
            self.lanes[col] = Some(Lane {
                target: first.clone(),
                color,
                hidden: false,
            });
            cells[col * 2].bits |= DOWN;
        }
        for (n, parent) in parents.iter().enumerate().skip(1) {
            if parents[..n].contains(parent) {
                continue;
            }
            let existing = (0..self.lanes.len())
                .find(|&i| i != col && self.lanes[i].as_ref().is_some_and(|l| &l.target == parent));
            let i = match existing {
                Some(i) => i,
                None => {
                    let lane = Lane {
                        target: parent.clone(),
                        color: self.next_color(),
                        hidden: false,
                    };
                    // A lane that just ended here would look like it continues.
                    let i = self.free_slot(col + 1, &hits);
                    self.lanes[i] = Some(lane);
                    i
                }
            };
            cells.resize(cells.len().max(self.lanes.len() * 2), Cell::default());
            if let Some(lane) = self.lanes[i].as_mut() {
                lane.hidden = false;
                cells[i * 2].bits |= DOWN;
                cells[i * 2].color = lane.color;
                let lane_color = lane.color;
                connect(&mut cells, col, i, lane_color);
            }
        }

        while self.lanes.last().is_some_and(Option::is_none) {
            self.lanes.pop();
        }
        while cells.len() > col * 2 + 1 && cells.last().is_some_and(|c| c.bits == 0) {
            cells.pop();
        }
        Row {
            cells: cells.into(),
            node: col * 2,
            color,
        }
    }

    fn free_slot(&mut self, from: usize, avoid: &[usize]) -> usize {
        let free =
            (from..self.lanes.len()).find(|i| self.lanes[*i].is_none() && !avoid.contains(i));
        free.unwrap_or_else(|| {
            self.lanes.push(None);
            self.lanes.len() - 1
        })
    }

    /// Picks a color for a lane without a name: one that no lane has now, that no branch
    /// owns, and that was used the longest ago.
    fn next_color(&mut self) -> u8 {
        let active = |c: u8| self.lanes.iter().flatten().any(|l| l.color == c);
        let cost = |c: &u8| {
            let i = usize::from(*c);
            (active(*c), self.named[i], self.used[i])
        };
        let color = (1..COLORS).min_by_key(cost).unwrap_or(1);
        self.given += 1;
        self.used[usize::from(color)] = self.given;
        color
    }
}

fn connect(cells: &mut [Cell], node: usize, lane: usize, color: u8) {
    let (from, to) = (node.min(lane) * 2, node.max(lane) * 2);
    for cell in &mut cells[from + 1..to] {
        if cell.bits == 0 {
            cell.color = color;
        }
        cell.bits |= LEFT | RIGHT;
    }
    cells[lane * 2].bits |= JOIN | if lane > node { LEFT } else { RIGHT };
}

/// The same name always gets the same color, whatever else is in the graph.
pub fn branch_color(name: &str) -> u8 {
    if matches!(name, "main" | "master" | "trunk") {
        return 0;
    }
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    1 + (hash % u32::from(COLORS - 1)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn draw(head: Option<&str>, commits: &[(&str, &[&str])]) -> Vec<String> {
        let mut layout = Layout::new(head, []);
        commits
            .iter()
            .map(|(oid, parents)| {
                let parents: Vec<String> = parents.iter().map(|p| p.to_string()).collect();
                let row = layout.push(oid, &parents, None);
                let text: String = (0..row.cells.len())
                    .map(|i| {
                        if i == row.node {
                            "●"
                        } else {
                            row.cells[i].glyph()
                        }
                    })
                    .collect();
                text.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn linear_history_uses_one_lane() {
        assert_eq!(draw(None, &[("b", &["a"]), ("a", &[])]), ["●", "●"]);
    }

    #[test]
    fn merge_opens_a_lane_and_closes_it_at_the_fork() {
        let rows = draw(
            None,
            &[("m", &["a", "f"]), ("f", &["r"]), ("a", &["r"]), ("r", &[])],
        );
        assert_eq!(rows, ["●─┐", "│ ●", "● │", "●─┘"]);
    }

    #[test]
    fn edges_pass_over_unrelated_lanes() {
        let rows = draw(
            None,
            &[
                ("x", &["r"]),
                ("y", &["r"]),
                ("m", &["r", "x2"]),
                ("x2", &["r"]),
                ("r", &[]),
            ],
        );
        assert_eq!(rows, ["●", "│ ●", "│ │ ●─┐", "│ │ │ ●", "●─┴─┴─┘"]);
    }

    #[test]
    fn head_keeps_the_first_lane() {
        let rows = draw(Some("h"), &[("f", &["r"]), ("h", &["r"]), ("r", &[])]);
        assert_eq!(rows, ["  ●", "● │", "●─┘"]);
    }

    #[test]
    fn merging_head_reveals_its_lane() {
        let rows = draw(Some("h"), &[("m", &["f", "h"]), ("f", &["h"]), ("h", &[])]);
        assert_eq!(rows, ["┌─●", "│ ●", "●─┘"]);
    }

    #[test]
    fn nearby_lanes_get_different_colors() {
        let named = branch_color("feat");
        let mut layout = Layout::new(None, ["feat"]);
        let mut push = |oid: &str, parents: &[&str]| {
            let parents: Vec<String> = parents.iter().map(|p| p.to_string()).collect();
            layout.push(oid, &parents, None).color
        };
        // Two branches that never overlap, one after the other.
        push("m2", &["m1", "b"]);
        let b = push("b", &["m1"]);
        push("m1", &["r", "a"]);
        let a = push("a", &["r"]);
        assert_ne!(a, b);
        assert!(a != named && b != named);
    }

    #[test]
    fn main_and_master_share_the_first_color() {
        assert_eq!(branch_color("main"), 0);
        assert_eq!(branch_color("master"), 0);
        assert_ne!(branch_color("feature"), 0);
    }

    proptest! {
        /// Every line leaving a row downwards is picked up by the next row, and the reverse.
        #[test]
        fn rows_connect(edges in prop::collection::vec(prop::collection::vec(1usize..6, 0..4), 1..40), head in 0usize..40) {
            let n = edges.len();
            let head = (head < n).then(|| head.to_string());
            let mut layout = Layout::new(head.as_deref(), []);
            let mut previous: Vec<bool> = Vec::new();
            for (i, steps) in edges.iter().enumerate() {
                let parents: Vec<String> =
                    steps.iter().map(|s| i + s).filter(|p| *p < n).map(|p| p.to_string()).collect();
                let row = layout.push(&i.to_string(), &parents, None);
                let has = |c: usize, bit: u8| row.cells.get(c).is_some_and(|x| x.bits & bit != 0);
                for c in 0..row.cells.len().max(previous.len()) {
                    prop_assert_eq!(previous.get(c).copied().unwrap_or(false), has(c, UP), "row {} cell {}", i, c);
                }
                previous = (0..row.cells.len()).map(|c| has(c, DOWN)).collect();
            }
            prop_assert!(!previous.contains(&true));
        }
    }
}
