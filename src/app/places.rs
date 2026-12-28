//! Remembers where the user was, to go back there.

use super::{App, Focus, Landing, View};

const MAX_PLACES: usize = 100;

#[derive(Clone)]
pub struct Place {
    commit: String,
    /// The key of the `View`, if there was one.
    view: Option<String>,
    zoom: bool,
    focus: Focus,
    offset: usize,
    cursor: usize,
    scroll: usize,
}

impl Place {
    fn looks_like(&self, other: &Self) -> bool {
        (&self.commit, &self.view, self.zoom, self.cursor)
            == (&other.commit, &other.view, other.zoom, other.cursor)
    }
}

impl App {
    fn place(&self) -> Option<Place> {
        Some(Place {
            commit: self.commits.get(self.selected)?.oid.clone(),
            view: self.view.as_ref().map(|v| v.key.clone()),
            zoom: self.zoom,
            focus: self.focus,
            offset: self.offset,
            cursor: self.diff_cursor,
            scroll: self.line_at(self.diff_scroll),
        })
    }

    /// Call this before going somewhere else.
    pub(super) fn remember(&mut self) {
        let Some(place) = self.place() else {
            return;
        };
        self.ahead.clear();
        if self.back.last().is_some_and(|last| last.looks_like(&place)) {
            return;
        }
        if self.back.len() == MAX_PLACES {
            self.back.remove(0);
        }
        self.back.push(place);
    }

    /// Goes to where the user was before, or with `false` undoes that.
    pub(super) fn travel(&mut self, back: bool) {
        let current = self.place();
        let (row, place) = loop {
            let places = if back {
                &mut self.back
            } else {
                &mut self.ahead
            };
            let Some(place) = places.pop() else {
                let way = if back { "back" } else { "forward" };
                self.notice = Some(format!("There is nothing to go {way} to"));
                return;
            };
            match self.index.get(&place.commit) {
                Some(_) if current.as_ref().is_some_and(|c| c.looks_like(&place)) => {}
                Some(&row) => break (row, place),
                None if self.loading => {
                    places.push(place);
                    self.notice = Some("Wait until the history has loaded".into());
                    return;
                }
                // Rewritten commits and hidden branches can't be shown.
                None => {}
            }
        };
        let other = if back {
            &mut self.ahead
        } else {
            &mut self.back
        };
        other.extend(current);

        let key = place.view.clone().unwrap_or_else(|| place.commit.clone());
        self.view = place.view.map(|key| View {
            commit: place.commit,
            key,
        });
        self.zoom = place.zoom;
        self.focus = place.focus;
        self.diff_anchor = None;
        self.offset = place.offset;
        self.select(row);
        self.landing = Some((key, Landing::Exact(place.cursor, place.scroll)));
        self.land();
    }

    pub(super) fn close_view(&mut self) {
        let Some(view) = &self.view else {
            return;
        };
        let (commit, key) = (view.commit.clone(), view.key.clone());
        // Closing it skips every place inside it.
        while self
            .back
            .pop_if(|p| p.commit == commit && p.view.as_ref() == Some(&key))
            .is_some()
        {}
        if self.back.last().is_some_and(|p| p.commit == commit) {
            self.travel(true);
            return;
        }
        self.view = None;
        self.landing = key
            .split_once(':')
            .map(|(_, path)| (commit, Landing::File(path.to_owned())));
    }
}
