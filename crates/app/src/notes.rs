//! Annotations: a note on one moment of a scene, optionally pointing at a
//! region, with what the scene says is there and a screenshot.
//!
//! An [`Annotation`] is a structured record; [`copy_one`] and [`copy_all`]
//! render it as the Markdown an agent reads.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::geometry::Region;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: String,
    /// Scene time in seconds, rounded to milliseconds.
    pub t: f64,
    pub frame: u64,
    pub fps: f64,
    /// The segment's label (or id) at `t`.
    #[serde(default)]
    pub segment: Option<String>,
    /// None for a note about the time only.
    #[serde(default)]
    pub region: Option<Region>,
    pub text: String,
    /// Lines from the scene's `inspect(rect)`.
    #[serde(default)]
    pub inspect: Vec<String>,
    /// The element under the region's centre, as a selector path and text.
    #[serde(default)]
    pub element: Option<String>,
    pub shot: Shot,
    /// The scene generation the note was made on.
    #[serde(default)]
    pub generation: u64,
}

/// The annotation's screenshot. Its path is fixed when the note is made, so
/// a note copied before the screenshot finishes still names it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shot {
    pub path: PathBuf,
    pub status: ShotStatus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum ShotStatus {
    Rendering,
    Done,
    Failed { error: String },
}

/// Where annotation screenshots go: working material for one review, so the
/// system's temporary directory rather than beside the scene.
pub fn shot_dir() -> PathBuf {
    std::env::temp_dir().join("scenemux").join("annotations")
}

/// `<id>-t<t>.png`, with `t` to two decimals.
pub fn shot_name(id: &str, t: f64) -> String {
    format!("{id}-t{t:.2}.png")
}

/// A short unique id: the time in milliseconds and a random suffix, base 36.
pub fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    // The sub-millisecond part and the process id stand in for randomness;
    // ids only need to differ between notes.
    let salt = (now.subsec_nanos() as u64 ^ (std::process::id() as u64) << 7) % (36 * 36 * 36);
    format!("{}{:0>3}", base36(now.as_millis() as u64), base36(salt))
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = vec![];
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

/// `0:09.50`: minutes, seconds and hundredths.
pub fn tc(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as i64;
    format!("{}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

/// `MM:SS.ss`
pub fn clock(s: f64) -> String {
    let s = s.max(0.0);
    let m = (s / 60.0).floor();
    format!("{:02}:{:05.2}", m as u64, s - m * 60.0)
}

/// A number as JavaScript prints it (`3`, `3.2`), which the Markdown uses.
pub fn js_number(x: f64) -> String {
    engine::render::js_number(x)
}

pub fn round3(t: f64) -> f64 {
    (t * 1000.0).round() / 1000.0
}

pub fn region_text(r: Option<&Region>) -> String {
    match r {
        None => "none, the note is about the time".into(),
        Some(Region::Point { x, y }) => format!("point x={} y={}", js_number(*x), js_number(*y)),
        Some(Region::Rect { x, y, w, h }) => format!(
            "x={} y={} w={} h={}",
            js_number(*x),
            js_number(*y),
            js_number(*w),
            js_number(*h)
        ),
    }
}

/// A region as the UI shows it: `region 700×156 at 520, 510`.
pub fn region_label(r: Option<&Region>) -> String {
    let n = |x: f64| js_number(x.round());
    match r {
        None => "whole frame".into(),
        Some(Region::Point { x, y }) => format!("point {}, {}", n(*x), n(*y)),
        Some(Region::Rect { x, y, w, h }) => {
            format!("region {}×{} at {}, {}", n(*w), n(*h), n(*x), n(*y))
        }
    }
}

/// One note's Markdown section. `index` numbers it (from 0) when it's part
/// of the kept list.
pub fn note_text(n: &Annotation, index: Option<usize>) -> String {
    let mut lines = vec![
        format!(
            "### {}{}{}",
            index.map(|i| format!("{}. ", i + 1)).unwrap_or_default(),
            clock(n.t),
            n.segment
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!(", {s}"))
                .unwrap_or_default()
        ),
        String::new(),
        n.text.clone(),
        String::new(),
        format!(
            "- Time: t={} s (frame {} at {} fps)",
            js_number(n.t),
            n.frame,
            js_number(n.fps)
        ),
        format!(
            "- Region in the 1920×1080 frame: {}",
            region_text(n.region.as_ref())
        ),
    ];
    lines.extend(n.inspect.iter().map(|l| format!("- {l}")));
    if n.region.is_some() {
        lines.push(format!(
            "- Element at the center: {}",
            n.element.as_deref().unwrap_or("none")
        ));
    }
    let what = match n.region {
        None => "",
        Some(Region::Point { .. }) => " with the point circled",
        Some(Region::Rect { .. }) => " of the region at 2x",
    };
    let path = match n.shot.status {
        ShotStatus::Failed { .. } => "not available".to_string(),
        _ => n.shot.path.display().to_string(),
    };
    lines.push(format!("- Screenshot{what}: {path}"));
    lines.join("\n")
}

fn header(what: &str, scene: &Path) -> String {
    format!(
        "{what} on {}. Times are in scene seconds; regions are in its 1920×1080 frame.",
        scene.display()
    )
}

/// One note for the clipboard. `index` is its place in the kept list, if
/// it's kept.
pub fn copy_one(n: &Annotation, index: Option<usize>, scene: &Path) -> String {
    [
        header("Annotation", scene),
        String::new(),
        note_text(n, index),
    ]
    .join("\n")
}

/// Every kept note for the clipboard.
pub fn copy_all(notes: &[Annotation], scene: &Path) -> String {
    let body = notes
        .iter()
        .enumerate()
        .map(|(i, n)| note_text(n, Some(i)))
        .collect::<Vec<_>>()
        .join("\n\n");
    [header("Annotations", scene), String::new(), body].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(region: Option<Region>) -> Annotation {
        Annotation {
            id: "abc".into(),
            t: 3.2,
            frame: 192,
            fps: 60.0,
            segment: Some("Intro".into()),
            region,
            text: "Make the title bigger".into(),
            inspect: vec!["Camera shot: wide".into()],
            element: Some("h1#title \"Hello\"".into()),
            shot: Shot {
                path: PathBuf::from("/tmp/scenemux/annotations/abc-t3.20.png"),
                status: ShotStatus::Rendering,
            },
            generation: 1,
        }
    }

    #[test]
    fn clock_and_numbers() {
        assert_eq!(clock(0.0), "00:00.00");
        assert_eq!(clock(3.2), "00:03.20");
        assert_eq!(clock(83.456), "01:23.46");
        assert_eq!(js_number(3.0), "3");
        assert_eq!(js_number(round3(1.23456)), "1.235");
        assert_eq!(shot_name("abc", 3.2), "abc-t3.20.png");
    }

    #[test]
    fn region_labels() {
        let r = Region::Rect { x: 520.0, y: 510.4, w: 700.0, h: 156.0 };
        assert_eq!(region_label(Some(&r)), "region 700×156 at 520, 510");
        assert_eq!(region_label(Some(&Region::Point { x: 5.0, y: 6.0 })), "point 5, 6");
        assert_eq!(region_label(None), "whole frame");
    }

    #[test]
    fn region_markdown() {
        let n = note(Some(Region::Rect {
            x: 100.0,
            y: 200.0,
            w: 300.0,
            h: 150.0,
        }));
        assert_eq!(
            copy_one(&n, None, Path::new("demo/scene.html")),
            "Annotation on demo/scene.html. Times are in scene seconds; regions are in its 1920×1080 frame.

### 00:03.20, Intro

Make the title bigger

- Time: t=3.2 s (frame 192 at 60 fps)
- Region in the 1920×1080 frame: x=100 y=200 w=300 h=150
- Camera shot: wide
- Element at the center: h1#title \"Hello\"
- Screenshot of the region at 2x: /tmp/scenemux/annotations/abc-t3.20.png"
        );
    }

    #[test]
    fn point_and_time_only_markdown() {
        let p = note(Some(Region::Point { x: 5.0, y: 6.0 }));
        let s = note_text(&p, Some(1));
        assert!(s.starts_with("### 2. 00:03.20, Intro\n"), "{s}");
        assert!(s.contains("- Region in the 1920×1080 frame: point x=5 y=6\n"));
        assert!(s.ends_with(
            "- Screenshot with the point circled: /tmp/scenemux/annotations/abc-t3.20.png"
        ));

        let mut t = note(None);
        t.segment = None;
        t.shot.status = ShotStatus::Failed {
            error: "boom".into(),
        };
        let s = note_text(&t, None);
        assert!(s.starts_with("### 00:03.20\n"), "{s}");
        assert!(s.contains("- Region in the 1920×1080 frame: none, the note is about the time\n"));
        assert!(!s.contains("Element at the center"));
        assert!(s.ends_with("- Screenshot: not available"));
    }

    #[test]
    fn copy_all_numbers_every_note() {
        let notes = vec![note(None), note(Some(Region::Point { x: 1.0, y: 2.0 }))];
        let s = copy_all(&notes, Path::new("scene.html"));
        assert!(s.starts_with("Annotations on scene.html. "));
        assert!(s.contains("\n\n### 1. 00:03.20, Intro\n"));
        assert!(s.contains("\n\n### 2. 00:03.20, Intro\n"));
    }

    #[test]
    fn records_round_trip_as_json() {
        let n = note(Some(Region::Point { x: 1.0, y: 2.0 }));
        let v = serde_json::to_value(&n).unwrap();
        assert_eq!(
            v["region"],
            serde_json::json!({"kind": "point", "x": 1.0, "y": 2.0})
        );
        assert_eq!(
            v["shot"]["status"],
            serde_json::json!({"state": "rendering"})
        );
        let back: Annotation = serde_json::from_value(v).unwrap();
        assert_eq!(back, n);
    }

    #[test]
    fn ids_are_short_and_distinct() {
        let a = new_id();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = new_id();
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()), "{a}");
    }
}
