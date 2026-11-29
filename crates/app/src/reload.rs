//! Scene loads and live reload, as generations.
//!
//! Every load of the scene gets a new generation. A change to a file the
//! scene uses waits out [`DEBOUNCE`] (so a burst of saves is one reload),
//! then starts a load. The page loads it beside the scene it shows and swaps
//! only once it's ready and drawn at the held frame; a newer load supersedes
//! one in flight. Anything reported for a generation that is neither shown,
//! loading nor the latest failure is stale and dropped.

use std::time::{Duration, Instant};

/// Quiet time after the last change before reloading.
pub const DEBOUNCE: Duration = Duration::from_millis(150);
/// How long the page waits for a new load's `ready`.
pub const PAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the app waits for the page to answer a load at all, in case the
/// page itself is stuck.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Default)]
pub struct Reload {
    /// The newest generation started.
    latest: u64,
    /// The generation on screen.
    shown: Option<u64>,
    /// The load in flight and when it started.
    pending: Option<(u64, Instant)>,
    /// The newest load that failed after the shown one.
    failed: Option<u64>,
    /// When a debounced reload is due.
    due: Option<Instant>,
}

/// What a page's `ready` means.
#[derive(Debug, PartialEq, Eq)]
pub enum Ready {
    /// The page swapped this generation in.
    Commit { previous: Option<u64> },
    /// A superseded load; ignore it.
    Stale,
}

/// What a failed load means.
#[derive(Debug, PartialEq, Eq)]
pub enum Failed {
    /// The latest load failed; the shown generation stays.
    Current,
    Stale,
}

impl Reload {
    /// Starts a load now and returns its generation.
    pub fn start(&mut self, now: Instant) -> u64 {
        self.latest += 1;
        self.pending = Some((self.latest, now));
        self.due = None;
        self.latest
    }

    /// A file the scene uses changed.
    pub fn changed(&mut self, now: Instant) {
        self.due = Some(now + DEBOUNCE);
    }

    /// When [`poll`](Self::poll) next has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        let timeout = self.pending.map(|(_, at)| at + LOAD_TIMEOUT);
        match (self.due, timeout) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Advances time: starts a due reload, or fails a load the page never
    /// answered.
    pub fn poll(&mut self, now: Instant) -> Poll {
        if let Some((g, at)) = self.pending
            && now >= at + LOAD_TIMEOUT
        {
            self.pending = None;
            self.failed = Some(g);
            return Poll::TimedOut(g);
        }
        if self.due.is_some_and(|d| now >= d) {
            return Poll::Load(self.start(now));
        }
        Poll::Idle
    }

    pub fn ready(&mut self, generation: u64) -> Ready {
        match self.pending {
            Some((g, _)) if g == generation => {
                self.pending = None;
                self.failed = None;
                let previous = self.shown.replace(generation);
                Ready::Commit { previous }
            }
            _ => Ready::Stale,
        }
    }

    pub fn failed(&mut self, generation: u64) -> Failed {
        match self.pending {
            Some((g, _)) if g == generation => {
                self.pending = None;
                self.failed = Some(generation);
                Failed::Current
            }
            _ => Failed::Stale,
        }
    }

    /// Forgets the page's loads, as when the page itself is replaced. The
    /// next load gets a fresh generation; the old ones become stale.
    pub fn reset(&mut self) {
        self.shown = None;
        self.pending = None;
        self.due = None;
    }

    pub fn shown(&self) -> Option<u64> {
        self.shown
    }

    pub fn pending(&self) -> Option<u64> {
        self.pending.map(|(g, _)| g)
    }

    /// The newest failure since the shown generation.
    pub fn last_failure(&self) -> Option<u64> {
        self.failed
    }

    /// Whether a report tagged `generation` is still about something on
    /// screen or on its way there. Untagged reports (0) are kept.
    pub fn is_current(&self, generation: u64) -> bool {
        generation == 0
            || Some(generation) == self.shown
            || Some(generation) == self.pending()
            || Some(generation) == self.failed
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    Idle,
    /// Load this generation.
    Load(u64),
    /// The page never answered this load.
    TimedOut(u64),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn first_load_commits() {
        let t0 = Instant::now();
        let mut r = Reload::default();
        assert_eq!(r.start(t0), 1);
        assert!(r.is_current(1));
        assert_eq!(r.ready(1), Ready::Commit { previous: None });
        assert_eq!(r.shown(), Some(1));
        assert_eq!(r.pending(), None);
        // A repeated ready is stale.
        assert_eq!(r.ready(1), Ready::Stale);
    }

    #[test]
    fn changes_are_debounced() {
        let t0 = Instant::now();
        let mut r = Reload::default();
        r.start(t0);
        r.ready(1);
        r.changed(t0);
        r.changed(t0 + ms(100));
        assert_eq!(r.deadline(), Some(t0 + ms(250)));
        assert_eq!(r.poll(t0 + ms(200)), Poll::Idle);
        assert_eq!(r.poll(t0 + ms(250)), Poll::Load(2));
        assert_eq!(r.poll(t0 + ms(300)), Poll::Idle);
        assert_eq!(r.ready(2), Ready::Commit { previous: Some(1) });
        assert!(!r.is_current(1), "the old generation's reports are stale");
    }

    #[test]
    fn newer_loads_supersede_older_ones() {
        let t0 = Instant::now();
        let mut r = Reload::default();
        r.start(t0);
        r.ready(1);
        r.changed(t0);
        assert_eq!(r.poll(t0 + DEBOUNCE), Poll::Load(2));
        r.changed(t0 + ms(160));
        assert_eq!(r.poll(t0 + ms(160) + DEBOUNCE), Poll::Load(3));
        // Generation 2 finishing late changes nothing.
        assert_eq!(r.ready(2), Ready::Stale);
        assert_eq!(r.failed(2), Failed::Stale);
        assert!(!r.is_current(2));
        assert_eq!(r.shown(), Some(1));
        assert_eq!(r.ready(3), Ready::Commit { previous: Some(1) });
    }

    #[test]
    fn failures_keep_the_shown_scene() {
        let t0 = Instant::now();
        let mut r = Reload::default();
        r.start(t0);
        r.ready(1);
        r.changed(t0);
        r.poll(t0 + DEBOUNCE);
        assert_eq!(r.failed(2), Failed::Current);
        assert_eq!(r.shown(), Some(1));
        assert_eq!(r.last_failure(), Some(2));
        // Its errors still count, for the banner.
        assert!(r.is_current(2));
        // The next good load clears the failure.
        r.changed(t0 + ms(500));
        assert_eq!(r.poll(t0 + ms(500) + DEBOUNCE), Poll::Load(3));
        r.ready(3);
        assert_eq!(r.last_failure(), None);
        assert!(!r.is_current(2));
    }

    #[test]
    fn unanswered_loads_time_out() {
        let t0 = Instant::now();
        let mut r = Reload::default();
        r.start(t0);
        assert_eq!(r.deadline(), Some(t0 + LOAD_TIMEOUT));
        assert_eq!(r.poll(t0 + LOAD_TIMEOUT), Poll::TimedOut(1));
        assert_eq!(r.shown(), None);
        assert_eq!(r.ready(1), Ready::Stale);
    }

    #[test]
    fn reset_makes_everything_stale() {
        let t0 = Instant::now();
        let mut r = Reload::default();
        r.start(t0);
        r.ready(1);
        r.reset();
        assert!(!r.is_current(1));
        assert!(r.is_current(0));
        assert_eq!(r.start(t0), 2);
    }
}
