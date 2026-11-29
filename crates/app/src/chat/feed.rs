//! What the agent's threads know about the scene: its errors, whether a
//! reload is under way, and which errors the agent was already told about.
//!
//! The window writes it on the main thread; hooks, the `frame` tool and the
//! pi bridge read it on their own threads, waiting on it for a reload to
//! settle. New errors reach the agent after each tool call (Claude's
//! PostToolUse, pi's `tool_result`) and, when the agent is about to stop,
//! as the reason to continue (Claude's Stop, pi's `agent_before_settle`).
//! Each error is delivered once until the scene loads cleanly again.

use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::errors::SceneError;
use crate::notes::js_number;

/// How long a write gets to show up as a file change before the scene
/// counts as settled: the watcher's latency and the reload's debounce.
pub const GRACE: Duration = Duration::from_millis(400);
/// How long the agent waits for the reload after its last write before it
/// is allowed to stop.
pub const STOP_WAIT: Duration = Duration::from_secs(3);
/// How long a tool result waits for the reload its write started.
pub const TOOL_WAIT: Duration = Duration::from_millis(2500);
/// Lines of errors in one report; the rest are counted.
const MAX_LINES: usize = 20;
/// Characters of one error message in a report.
const MAX_MESSAGE: usize = 300;

/// The scene as the window last reported it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Scene {
    /// The generation the errors are of: the newest load that ended.
    pub generation: Option<u64>,
    /// Whether that load failed, so the window shows an older one.
    pub failed: bool,
    pub errors: Vec<SceneError>,
    /// A reload is due or loading.
    pub busy: bool,
}

/// An error's identity for delivery: the same error from a later load is
/// the same error.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    kind: String,
    message: String,
    source: Option<String>,
    line: Option<u32>,
}

impl Key {
    fn of(e: &SceneError) -> Self {
        Key {
            kind: e.kind.clone(),
            message: e.message.clone(),
            source: e.source.clone(),
            line: e.line,
        }
    }
}

#[derive(Debug, Default)]
pub struct State {
    pub scene: Scene,
    delivered: HashSet<Key>,
    /// When the agent last ran a tool that may write files.
    last_write: Option<Instant>,
}

/// What a Stop hook (or pi's settle) answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Allow,
    /// Continue the run with this message.
    Block(String),
}

impl State {
    /// Takes the window's report. A clean, settled load forgets what was
    /// delivered, so an error that comes back is reported again.
    pub fn set_scene(&mut self, scene: Scene) {
        if !scene.busy && !scene.failed && scene.errors.is_empty() && scene.generation.is_some() {
            self.delivered.clear();
        }
        self.scene = scene;
    }

    pub fn wrote(&mut self, now: Instant) {
        self.last_write = Some(now);
    }

    /// Whether the files the agent wrote have been loaded.
    pub fn settled(&self, now: Instant) -> bool {
        !self.scene.busy && self.last_write.is_none_or(|w| now >= w + GRACE)
    }

    /// The scene's errors the agent hasn't been told about.
    pub fn undelivered(&self) -> Vec<&SceneError> {
        self.scene
            .errors
            .iter()
            .filter(|e| !self.delivered.contains(&Key::of(e)))
            .collect()
    }

    /// The report of the undelivered errors, marking them delivered; none
    /// when there are none.
    pub fn take_report(&mut self) -> Option<String> {
        let new: Vec<SceneError> = self.undelivered().into_iter().cloned().collect();
        if new.is_empty() {
            return None;
        }
        for e in &new {
            self.delivered.insert(Key::of(e));
        }
        Some(report(&new, self.scene.generation, self.scene.failed))
    }

    /// The answer to the agent stopping. `active` says the run already
    /// continued for a stop, so it isn't blocked again.
    pub fn stop(&mut self, active: bool) -> Stop {
        if active {
            return Stop::Allow;
        }
        match self.take_report() {
            Some(report) => Stop::Block(format!(
                "{report}\n\nFix these errors before you finish, or explain why they can't be \
                 fixed."
            )),
            None => Stop::Allow,
        }
    }
}

/// The errors as the agent reads them: one line each, at most
/// [`MAX_LINES`].
pub fn report(errors: &[SceneError], generation: Option<u64>, failed: bool) -> String {
    let what = if failed {
        "The scene failed to load"
    } else {
        "The scene raised errors"
    };
    let generation = generation.map(|g| format!(" (reload {g})")).unwrap_or_default();
    let mut lines = vec![format!(
        "{what} in the scenemux app{generation}. The app reloads the scene after every \
         change, so these are from the files as they are now:"
    )];
    let shown = errors.len().min(MAX_LINES);
    for e in &errors[..shown] {
        let mut message: String = e.message.chars().take(MAX_MESSAGE).collect();
        if message.len() < e.message.len() {
            message.push('…');
        }
        let message = message.replace('\n', " ");
        let mut line = format!("- [{}] {message}", e.kind);
        if let Some(at) = e.location() {
            line.push_str(&format!(" at {at}"));
        }
        if let Some(t) = e.t {
            line.push_str(&format!(", t={} s", js_number((t * 1000.0).round() / 1000.0)));
        }
        if e.count > 1 {
            line.push_str(&format!(" (×{})", e.count));
        }
        lines.push(line);
    }
    if errors.len() > shown {
        lines.push(format!("- … and {} more", errors.len() - shown));
    }
    lines.join("\n")
}

/// [`State`] shared between the window and the agent's threads.
#[derive(Clone, Default)]
pub struct Feed(Arc<(Mutex<State>, Condvar)>);

impl Feed {
    pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut s = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut s);
        self.0.1.notify_all();
        r
    }

    /// Waits until the scene has settled, at most `limit`; returns whether
    /// it did.
    pub fn wait_settled(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let (lock, cvar) = &*self.0;
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            if s.settled(now) {
                return true;
            }
            if now >= deadline {
                return false;
            }
            // Wake for the grace period's end as well as for reports.
            let wake = s
                .last_write
                .map(|w| w + GRACE)
                .filter(|w| *w > now)
                .map_or(deadline, |w| w.min(deadline));
            s = cvar
                .wait_timeout(s, wake.saturating_duration_since(now).max(Duration::from_millis(5)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// After a tool call: for one that may have written files, waits for the
    /// reload, then returns the new errors to show the agent.
    pub fn after_tool(&self, wrote: bool) -> Option<String> {
        if wrote {
            self.with(|s| s.wrote(Instant::now()));
            self.wait_settled(TOOL_WAIT);
        }
        self.with(State::take_report)
    }

    /// When the agent is about to stop: waits for the reload of its last
    /// write, then decides.
    pub fn before_stop(&self, active: bool) -> Stop {
        self.wait_settled(STOP_WAIT);
        self.with(|s| s.stop(active))
    }
}

/// Whether a Claude Code tool may write files the scene uses.
pub fn claude_writes(tool: &str) -> bool {
    matches!(tool, "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "Bash")
}

/// Whether a pi tool may write files the scene uses.
pub fn pi_writes(tool: &str) -> bool {
    matches!(tool, "edit" | "write" | "bash")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(message: &str, generation: u64) -> SceneError {
        SceneError {
            kind: "error".into(),
            message: message.into(),
            source: Some("scene.html".into()),
            line: Some(12),
            col: Some(3),
            t: Some(1.25),
            generation,
            count: 1,
        }
    }

    fn scene(generation: u64, errors: Vec<SceneError>) -> Scene {
        Scene {
            generation: Some(generation),
            failed: false,
            errors,
            busy: false,
        }
    }

    #[test]
    fn errors_are_delivered_once() {
        let mut s = State::default();
        s.set_scene(scene(1, vec![err("boom", 1)]));
        let r = s.take_report().unwrap();
        assert!(r.contains("- [error] boom at scene.html:12, t=1.25 s"), "{r}");
        assert_eq!(s.take_report(), None);
        // The same error from the next reload is still delivered.
        s.set_scene(scene(2, vec![err("boom", 2)]));
        assert_eq!(s.take_report(), None);
        s.set_scene(scene(2, vec![err("boom", 2), err("other", 2)]));
        let r = s.take_report().unwrap();
        assert!(r.contains("other") && !r.contains("boom"), "{r}");
    }

    #[test]
    fn a_clean_load_forgets_what_was_delivered() {
        let mut s = State::default();
        s.set_scene(scene(1, vec![err("boom", 1)]));
        s.take_report();
        // Busy or failed loads don't count as clean.
        s.set_scene(Scene {
            busy: true,
            ..scene(2, vec![])
        });
        s.set_scene(scene(2, vec![err("boom", 2)]));
        assert_eq!(s.take_report(), None);
        s.set_scene(scene(3, vec![]));
        s.set_scene(scene(4, vec![err("boom", 4)]));
        assert!(s.take_report().is_some());
    }

    #[test]
    fn stop_blocks_once_with_the_undelivered_errors() {
        let mut s = State::default();
        s.set_scene(scene(1, vec![err("boom", 1)]));
        let Stop::Block(reason) = s.stop(false) else {
            panic!("should block");
        };
        assert!(reason.contains("boom") && reason.contains("Fix these errors"));
        // Delivered now, so the next stop is allowed.
        assert_eq!(s.stop(false), Stop::Allow);
        // A run that already continued for a stop isn't blocked again; its
        // errors stay undelivered for the banner's "Send to agent".
        s.set_scene(scene(2, vec![err("new", 2)]));
        assert_eq!(s.stop(true), Stop::Allow);
        assert_eq!(s.undelivered().len(), 1);
    }

    #[test]
    fn stop_allows_a_clean_scene() {
        let mut s = State::default();
        s.set_scene(scene(1, vec![]));
        assert_eq!(s.stop(false), Stop::Allow);
    }

    #[test]
    fn settling_waits_for_the_write_to_show_and_the_reload() {
        let mut s = State::default();
        let t0 = Instant::now();
        assert!(s.settled(t0));
        s.wrote(t0);
        assert!(!s.settled(t0 + Duration::from_millis(100)));
        assert!(s.settled(t0 + GRACE));
        s.set_scene(Scene {
            busy: true,
            ..scene(1, vec![])
        });
        assert!(!s.settled(t0 + GRACE * 4));
    }

    #[test]
    fn reports_are_capped() {
        let errors: Vec<SceneError> = (0..30).map(|i| err(&format!("e{i}"), 1)).collect();
        let r = report(&errors, Some(1), false);
        assert_eq!(r.lines().count(), 1 + 20 + 1, "{r}");
        assert!(r.ends_with("… and 10 more"));
        let long = err(&"x".repeat(1000), 1);
        assert!(report(&[long], None, true).len() < 500);
        assert!(report(&[err("a", 1)], Some(3), true).starts_with("The scene failed to load"));
    }

    #[test]
    fn waiting_ends_when_the_reload_settles() {
        let feed = Feed::default();
        feed.with(|s| {
            s.set_scene(Scene {
                busy: true,
                ..scene(1, vec![])
            })
        });
        let f = feed.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            f.with(|s| s.set_scene(scene(2, vec![err("boom", 2)])));
        });
        let t0 = Instant::now();
        assert!(feed.wait_settled(Duration::from_secs(2)));
        assert!(t0.elapsed() < Duration::from_secs(1));
        t.join().unwrap();
        assert!(feed.after_tool(false).unwrap().contains("boom"));
        assert_eq!(feed.before_stop(false), Stop::Allow);
    }

    #[test]
    fn waiting_gives_up_at_the_limit() {
        let feed = Feed::default();
        feed.with(|s| {
            s.set_scene(Scene {
                busy: true,
                ..scene(1, vec![])
            })
        });
        let t0 = Instant::now();
        assert!(!feed.wait_settled(Duration::from_millis(100)));
        assert!(t0.elapsed() >= Duration::from_millis(100));
    }
}
