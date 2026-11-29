//! Errors a scene raised, as the page's capture script reports them.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// One distinct error from a scene load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneError {
    /// `error`, `unhandledrejection`, `console.error`, `resource`, `seek`
    /// or `load`.
    pub kind: String,
    pub message: String,
    /// The file it came from, relative to the served root.
    pub source: Option<String>,
    pub line: Option<u32>,
    pub col: Option<u32>,
    /// The host's time when it happened. For errors while loading, the time
    /// being held, not a time the scene drew.
    pub t: Option<f64>,
    pub generation: u64,
    /// How many times it was reported.
    pub count: u32,
}

impl SceneError {
    /// Whether two reports are the same error.
    fn same(&self, o: &SceneError) -> bool {
        self.generation == o.generation
            && self.kind == o.kind
            && self.message == o.message
            && self.source == o.source
            && self.line == o.line
    }

    /// `scene.html:12`
    pub fn location(&self) -> Option<String> {
        let src = self.source.as_deref().filter(|s| !s.is_empty())?;
        Some(match self.line {
            Some(l) if l > 0 => format!("{src}:{l}"),
            _ => src.to_string(),
        })
    }
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    line: Option<f64>,
    #[serde(default)]
    col: Option<f64>,
    #[serde(default)]
    t: Option<f64>,
    #[serde(default, rename = "gen")]
    generation: Option<f64>,
}

/// A page's `error` or `load-error` message as a [`SceneError`], with URLs
/// made relative to the served root. `origin` is the server's
/// `http://127.0.0.1:<port>`.
pub fn parse(v: &serde_json::Value, origin: &str) -> Option<SceneError> {
    let raw: Raw = serde_json::from_value(v.clone()).ok()?;
    let kind = match v.get("type").and_then(|t| t.as_str()) {
        Some("load-error") => "load".to_string(),
        _ => raw.kind.unwrap_or_else(|| "error".into()),
    };
    let pos = |x: Option<f64>| x.filter(|x| *x > 0.0).map(|x| x as u32);
    Some(SceneError {
        kind,
        message: clean_urls(raw.message.as_deref().unwrap_or(""), origin),
        source: raw
            .source
            .filter(|s| !s.is_empty())
            .map(|s| clean_urls(&s, origin)),
        line: pos(raw.line),
        col: pos(raw.col),
        t: raw.t.filter(|t| t.is_finite()),
        generation: raw.generation.unwrap_or(0.0) as u64,
        count: 1,
    })
}

static CACHE_BUSTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([?&])v=\d+(&?)").unwrap());

/// Rewrites the server's URLs in `text` as paths relative to the root:
/// the origin and a load's `/__scenemux/load/<n>/` prefix go, and so does
/// a `?v=` cache-buster.
pub fn clean_urls(text: &str, origin: &str) -> String {
    let load = Regex::new(&format!(
        r"{}(?:/__scenemux/load/\d+)?/",
        regex::escape(origin)
    ))
    .unwrap();
    let s = load.replace_all(text, "");
    CACHE_BUSTER
        .replace_all(&s, |c: &regex::Captures| {
            // `a?v=1&b=2` keeps `?b=2`; `a?v=1` and `a&v=1` lose it all.
            if &c[2] == "&" {
                c[1].to_string()
            } else {
                String::new()
            }
        })
        .into_owned()
}

/// The errors a window has seen, for the banner now and the agent later.
#[derive(Debug, Default)]
pub struct ErrorLog {
    errors: Vec<SceneError>,
}

/// Errors kept per window; the oldest go first.
const MAX_ERRORS: usize = 200;

impl ErrorLog {
    /// Adds a report, folding it into an earlier identical one.
    pub fn push(&mut self, e: SceneError) {
        if let Some(prev) = self.errors.iter_mut().rev().find(|p| p.same(&e)) {
            prev.count += 1;
            if e.t.is_some() {
                prev.t = e.t;
            }
            return;
        }
        self.errors.push(e);
        if self.errors.len() > MAX_ERRORS {
            self.errors.remove(0);
        }
    }

    pub fn all(&self) -> &[SceneError] {
        &self.errors
    }

    /// Errors from one generation, oldest first.
    pub fn of(&self, generation: u64) -> impl Iterator<Item = &SceneError> {
        self.errors
            .iter()
            .filter(move |e| e.generation == generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const O: &str = "http://127.0.0.1:5555";

    #[test]
    fn urls_become_root_relative() {
        assert_eq!(
            clean_urls(
                "failed to load <img> http://127.0.0.1:5555/__scenemux/load/3/assets/missing.png",
                O
            ),
            "failed to load <img> assets/missing.png"
        );
        assert_eq!(
            clean_urls("http://127.0.0.1:5555/mock/app.js?v=1712", O),
            "mock/app.js"
        );
        assert_eq!(clean_urls("a.js?v=17&x=1", O), "a.js?x=1");
        assert_eq!(clean_urls("a.js?x=1&v=17", O), "a.js?x=1");
        // Other origins are left alone.
        assert_eq!(
            clean_urls("https://example.com/a.js", O),
            "https://example.com/a.js"
        );
    }

    #[test]
    fn parses_capture_reports() {
        let e = parse(
            &json!({"type": "error", "kind": "error", "message": "Error: boom", "source": "http://127.0.0.1:5555/__scenemux/load/2/scene.html?v=1", "line": 18, "col": 5, "t": 1.5, "gen": 2}),
            O,
        )
        .unwrap();
        assert_eq!(e.kind, "error");
        assert_eq!(e.source.as_deref(), Some("scene.html"));
        assert_eq!(e.location().as_deref(), Some("scene.html:18"));
        assert_eq!(
            (e.line, e.col, e.t, e.generation),
            (Some(18), Some(5), Some(1.5), 2)
        );

        let l = parse(
            &json!({"type": "load-error", "message": "not ready", "gen": 4}),
            O,
        )
        .unwrap();
        assert_eq!(
            (l.kind.as_str(), l.generation, l.location()),
            ("load", 4, None)
        );
        // A malformed report is dropped; a zero line means none.
        let j = parse(&json!({"type": "error", "line": "x", "gen": 1}), O);
        assert!(j.is_none());
        let z = parse(&json!({"type": "error", "line": 0, "gen": 1}), O).unwrap();
        assert_eq!(z.line, None);
    }

    #[test]
    fn log_folds_repeats_per_generation() {
        let mut log = ErrorLog::default();
        let e = |g: u64, m: &str| SceneError {
            kind: "error".into(),
            message: m.into(),
            source: None,
            line: None,
            col: None,
            t: None,
            generation: g,
            count: 1,
        };
        log.push(e(1, "a"));
        log.push(e(1, "a"));
        log.push(e(1, "b"));
        log.push(e(2, "a"));
        assert_eq!(log.all().len(), 3);
        assert_eq!(log.of(1).map(|e| e.count).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(log.of(2).count(), 1);
    }
}
