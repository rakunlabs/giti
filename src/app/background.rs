//! Threads that read the repository while the interface stays responsive.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use super::Event;
use crate::git::Repo;
use crate::highlight::Highlighter;

const POLL: Duration = Duration::from_secs(2);

/// What the thread that loads diffs should do.
pub(super) enum Request {
    /// Loads a diff, which has these lines on screen.
    Load(u64, String, Range<usize>),
    /// Colors these lines and the ones around them.
    Color(Range<usize>),
}

/// Loads the diffs it is asked for, one at a time, and colors the lines on screen.
pub(super) fn spawn_details(repo: Repo, events: Sender<Event>) -> Sender<Request> {
    let (sender, requests) = mpsc::channel();
    std::thread::spawn(move || {
        let mut shown: Option<(u64, String, Highlighter)> = None;
        let mut wanted = 0..0;
        let mut working = false;
        loop {
            let first = if working {
                None
            } else {
                match requests.recv() {
                    Ok(request) => Some(request),
                    Err(_) => break,
                }
            };
            // Moving quickly queues many commits, and only the last one is still wanted.
            let mut load = None;
            for request in first.into_iter().chain(requests.try_iter()) {
                match request {
                    Request::Load(epoch, oid, lines) => {
                        load = Some((epoch, oid));
                        wanted = lines;
                    }
                    Request::Color(lines) => wanted = lines,
                }
            }
            if let Some((epoch, oid)) = load {
                let detail = repo.detail(&oid).map_err(|e| e.to_string());
                let event = Event::Detail(epoch, oid.clone(), detail.clone());
                if events.send(event).is_err() {
                    break;
                }
                // Local changes are read again and again, mostly without a difference.
                let old = shown.take().map(|(.., highlighter)| highlighter);
                shown = detail.ok().map(|detail| {
                    let old = old.filter(|old| old.is_for(&detail));
                    let highlighter = old.unwrap_or_else(|| Highlighter::new(detail));
                    (epoch, oid, highlighter)
                });
                if let Some((epoch, oid, highlighter)) = &shown
                    && !highlighter.done.is_empty()
                {
                    let colors = highlighter.done.clone();
                    let _ = events.send(Event::Highlights(*epoch, oid.clone(), colors));
                }
            }
            working = false;
            if let Some((epoch, oid, highlighter)) = &mut shown
                && let Some(colors) = highlighter.advance(&wanted)
            {
                working = true;
                let event = Event::Highlights(*epoch, oid.clone(), colors);
                if events.send(event).is_err() {
                    break;
                }
            }
        }
    });
    sender
}

/// Checks the repository for changes now and then, or at once when woken.
pub(super) fn spawn_poll(repo: Repo, events: Sender<Event>, epoch: Arc<AtomicU64>) -> Sender<()> {
    let (sender, wakes) = mpsc::channel();
    std::thread::spawn(move || {
        let mut wait = POLL;
        loop {
            match wakes.recv_timeout(wait) {
                Ok(()) => while wakes.try_recv().is_ok() {},
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let started = Instant::now();
            let epoch = epoch.load(Ordering::Relaxed);
            if let (Ok(refs), Ok(status)) = (repo.refs(), repo.status())
                && events.send(Event::Poll(epoch, refs, status)).is_err()
            {
                break;
            }
            // Large repositories are checked less often.
            wait = POLL.max(started.elapsed() * 10);
        }
    });
    sender
}
