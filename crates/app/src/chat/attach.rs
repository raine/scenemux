//! Annotations attached to a chat message: the blocks that carry them in
//! the prompt, their screenshots as images, and their chips.
//!
//! The blocks are part of the user message the agent saves, so history
//! parses them back out, and a chip keeps working after a restart:
//!
//! ```text
//! {the user's message}
//!
//! <scenemux-note id="…" t="1.5" region="10,20,300,200">
//! {the note's Markdown, without its text when the message holds it}
//! </scenemux-note>
//! ```
//!
//! The scenemux context block sent ahead of a prompt is left out of what
//! history shows.

use std::path::Path;

use base64::Engine as _;
use draftmux_agent::{Content, Image};

use crate::geometry::Region;
use crate::notes::{self, Annotation, ShotStatus, clock, js_number};

use super::record::SentNote;

const OPEN: &str = "<scenemux-note ";
const CLOSE: &str = "</scenemux-note>";
/// Starts the context block sent ahead of prompts.
pub const CONTEXT_OPEN: &str = "<scenemux-context>";
pub const CONTEXT_CLOSE: &str = "</scenemux-context>";

/// The message for `text` with `chips` attached: one text block, then the
/// screenshots that rendered, in order.
pub fn message(text: &str, chips: &[Annotation], scene: &Path) -> Vec<Content> {
    let text = text.trim();
    let mut images = vec![];
    let mut blocks = vec![];
    for n in chips {
        let image = match n.shot.status {
            ShotStatus::Done => std::fs::read(&n.shot.path).ok().map(|png| Image {
                media_type: "image/png".into(),
                data: base64::engine::general_purpose::STANDARD.encode(png),
            }),
            _ => None,
        };
        let attached = image.as_ref().map(|_| images.len() + 1);
        if let Some(image) = image {
            images.push(Content::Image(image));
        }
        blocks.push(block(n, text, attached));
    }
    let mut body = text.to_string();
    if !blocks.is_empty() {
        let intro = if chips.len() == 1 {
            "An annotation on"
        } else {
            "Annotations on"
        };
        let header = format!(
            "{intro} {} in the scenemux app. Times are in scene seconds; regions are in its \
             1920×1080 frame.",
            scene.display()
        );
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&header);
        for b in blocks {
            body.push_str("\n\n");
            body.push_str(&b);
        }
    }
    let mut content = vec![Content::Text(body)];
    content.extend(images);
    content
}

/// One annotation's block. The note's own text is left out when the
/// message already holds it, as it does when the note was written into the
/// composer.
fn block(n: &Annotation, message: &str, image: Option<usize>) -> String {
    let mut md = notes::note_text(n, None);
    let text = n.text.trim();
    if !text.is_empty() && message.contains(text) {
        md = md.replacen(&format!("\n\n{}\n\n", n.text), "\n\n", 1);
    }
    let shot = match image {
        Some(i) => format!("- Screenshot: attached image {i}"),
        None => "- Screenshot: not available".to_string(),
    };
    let md = md
        .lines()
        .map(|l| {
            if l.starts_with("- Screenshot") {
                shot.as_str()
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let region = match n.region {
        Some(Region::Rect { x, y, w, h }) => {
            format!(" region=\"{}\"", [x, y, w, h].map(js_number).join(","))
        }
        Some(Region::Point { x, y }) => format!(" region=\"{}\"", [x, y].map(js_number).join(",")),
        None => String::new(),
    };
    format!(
        "{OPEN}id=\"{}\" t=\"{}\"{region}>\n{md}\n{CLOSE}",
        attr(&n.id),
        js_number(n.t)
    )
}

fn attr(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// A chip in a sent message.
#[derive(Debug, Clone, PartialEq)]
pub struct Chip {
    pub id: String,
    pub t: f64,
    pub region: Option<Region>,
}

impl Chip {
    pub fn label(&self) -> String {
        let what = match self.region {
            Some(Region::Rect { w, h, .. }) => format!(" · {}×{}", js_number(w), js_number(h)),
            Some(Region::Point { .. }) => " · point".to_string(),
            None => String::new(),
        };
        format!("{}{what}", clock(self.t))
    }

    pub fn of(n: &SentNote) -> Self {
        Chip {
            id: n.id.clone(),
            t: n.t,
            region: n.region,
        }
    }
}

/// A user message's text as the chat shows it: the user's words, and the
/// chips of the annotations it carried.
pub fn parse(text: &str) -> (String, Vec<Chip>) {
    let text = strip_context(text);
    let mut chips = vec![];
    let mut rest = String::new();
    let mut s = text.as_str();
    while let Some(start) = s.find(OPEN) {
        rest.push_str(&s[..start]);
        let tail = &s[start..];
        let Some(end) = tail.find(CLOSE) else {
            rest.push_str(tail);
            s = "";
            break;
        };
        let head_end = tail.find('>').unwrap_or(0);
        if let Some(chip) = chip(&tail[OPEN.len()..head_end]) {
            chips.push(chip);
        }
        s = &tail[end + CLOSE.len()..];
    }
    rest.push_str(s);
    // The header line that introduces the blocks.
    let rest = rest
        .lines()
        .filter(|l| {
            !((l.starts_with("An annotation on ") || l.starts_with("Annotations on "))
                && l.contains("in the scenemux app."))
        })
        .collect::<Vec<_>>()
        .join("\n");
    (rest.trim().to_string(), chips)
}

fn chip(attrs: &str) -> Option<Chip> {
    let get = |name: &str| {
        let key = format!("{name}=\"");
        let i = attrs.find(&key)? + key.len();
        let j = attrs[i..].find('"')? + i;
        Some(&attrs[i..j])
    };
    let id = get("id")?.to_string();
    let t = get("t")?.parse().ok()?;
    let nums: Vec<f64> = get("region")
        .map(|r| r.split(',').filter_map(|n| n.parse().ok()).collect())
        .unwrap_or_default();
    let region = match nums[..] {
        [x, y, w, h] => Some(Region::Rect { x, y, w, h }),
        [x, y] => Some(Region::Point { x, y }),
        _ => None,
    };
    Some(Chip { id, t, region })
}

/// `text` without the context blocks sent ahead of prompts.
pub fn strip_context(text: &str) -> String {
    let mut out = String::new();
    let mut s = text;
    while let Some(i) = s.find(CONTEXT_OPEN) {
        out.push_str(&s[..i]);
        match s[i..].find(CONTEXT_CLOSE) {
            Some(j) => s = &s[i + j + CONTEXT_CLOSE.len()..],
            None => {
                s = "";
            }
        }
    }
    out.push_str(s);
    out.trim_start().to_string()
}

/// A user message's content with the context blocks dropped, for history.
pub fn without_context(content: &[Content]) -> Vec<Content> {
    content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => {
                let t = strip_context(t);
                (!t.trim().is_empty()).then_some(Content::Text(t))
            }
            other => Some(other.clone()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::Shot;

    fn note(id: &str, text: &str, region: Option<Region>, shot: &Path, done: bool) -> Annotation {
        Annotation {
            id: id.into(),
            t: 1.5,
            frame: 90,
            fps: 60.0,
            segment: Some("intro".into()),
            region,
            text: text.into(),
            inspect: vec!["Text: \"Hello\"".into()],
            element: Some("h1".into()),
            shot: Shot {
                path: shot.to_path_buf(),
                status: if done {
                    ShotStatus::Done
                } else {
                    ShotStatus::Failed {
                        error: "x".into(),
                    }
                },
            },
            generation: 1,
        }
    }

    const RECT: Option<Region> = Some(Region::Rect {
        x: 10.0,
        y: 20.0,
        w: 300.0,
        h: 200.0,
    });

    #[test]
    fn chips_become_blocks_and_images() {
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("a.png");
        std::fs::write(&png, b"\x89PNG fake").unwrap();
        let a = note("n1", "make it bigger", RECT, &png, true);
        let b = note("n2", "too fast", None, &png, false);
        let content = message("make it bigger\nand fix the timing", &[a, b], Path::new("/r/s.html"));
        assert_eq!(content.len(), 2, "one image: the second shot failed");
        let Content::Text(text) = &content[0] else {
            panic!()
        };
        assert!(text.starts_with("make it bigger\nand fix the timing\n\nAnnotations on /r/s.html"));
        assert!(text.contains("<scenemux-note id=\"n1\" t=\"1.5\" region=\"10,20,300,200\">"));
        assert!(text.contains("- Screenshot: attached image 1"));
        assert!(text.contains("- Screenshot: not available"));
        // The first note's text is in the message, the second's isn't.
        assert_eq!(text.matches("make it bigger").count(), 1);
        assert!(text.contains("\n\ntoo fast\n\n"));
        let Content::Image(img) = &content[1] else {
            panic!()
        };
        assert_eq!(img.media_type, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&img.data)
                .unwrap(),
            b"\x89PNG fake"
        );
    }

    #[test]
    fn a_message_without_chips_is_its_text() {
        assert_eq!(
            message("  hi  ", &[], Path::new("/s.html")),
            vec![Content::Text("hi".into())]
        );
    }

    #[test]
    fn history_gets_the_chips_back() {
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("a.png");
        let a = note("n1", "bigger", RECT, &png, false);
        let b = note("n2", "here", Some(Region::Point { x: 5.0, y: 6.0 }), &png, false);
        let c = note("n3", "slow", None, &png, false);
        let content = message("bigger", &[a, b, c], Path::new("/s.html"));
        let Content::Text(text) = &content[0] else {
            panic!()
        };
        let sent = format!("{CONTEXT_OPEN}\nrules\n{CONTEXT_CLOSE}\n{text}");
        let (rest, chips) = parse(&sent);
        assert_eq!(rest, "bigger");
        assert_eq!(
            chips,
            vec![
                Chip {
                    id: "n1".into(),
                    t: 1.5,
                    region: RECT
                },
                Chip {
                    id: "n2".into(),
                    t: 1.5,
                    region: Some(Region::Point { x: 5.0, y: 6.0 })
                },
                Chip {
                    id: "n3".into(),
                    t: 1.5,
                    region: None
                },
            ]
        );
        assert_eq!(chips[0].label(), "00:01.50 · 300×200");
    }

    #[test]
    fn context_blocks_are_left_out_of_history() {
        let c = vec![
            Content::Text(format!("{CONTEXT_OPEN}x{CONTEXT_CLOSE}")),
            Content::Text(format!("{CONTEXT_OPEN}x{CONTEXT_CLOSE}\n\nhello")),
        ];
        assert_eq!(without_context(&c), vec![Content::Text("hello".into())]);
        assert_eq!(strip_context("plain"), "plain");
    }
}
