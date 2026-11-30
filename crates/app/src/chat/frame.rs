//! The `frame` tool: the agent looks at one rendered frame of the scene, or
//! a region of it, as the engine's offscreen renderer draws it for a video.
//! A whole frame is 1920×1080 at 1x; a region is cut out at 2x, its longer
//! edge capped at [`MODEL_MAX_EDGE`](crate::capture::MODEL_MAX_EDGE).
//!
//! This module reads the arguments and words the result; the window seeks
//! the player and the capture runs `scenemux shot`.

use serde_json::{Value, json};

use crate::geometry::Region;
use crate::notes::js_number;

pub const NAME: &str = "frame";

/// The frame's size in CSS pixels.
const WIDTH: f64 = 1920.0;
const HEIGHT: f64 = 1080.0;

pub const DESCRIPTION: &str = "Render one frame of the scene open in the scenemux app and look at it, \
     exactly as the video render draws it. Pass `t` in seconds; pass `region` ({x, y, w, h} in the \
     1920×1080 frame's CSS pixels) to see that part at 2x, for small text and fine detail. The \
     user's player stays where it is and offers to jump to that time. Renders the files as they are on disk, after the app \
     has loaded your latest edits; reports scene errors and load failures instead of a stale \
     frame.";

/// The tool's input schema.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "t": {"type": "number", "minimum": 0, "description": "Scene time in seconds."},
            "region": {
                "type": "object",
                "description": "A rectangle of the 1920×1080 frame to look at closely.",
                "properties": {
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                    "w": {"type": "number", "exclusiveMinimum": 0},
                    "h": {"type": "number", "exclusiveMinimum": 0}
                },
                "required": ["x", "y", "w", "h"]
            }
        },
        "required": ["t"]
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Args {
    pub t: f64,
    /// A rectangle, clamped to the frame.
    pub region: Option<Region>,
}

/// Reads the tool's arguments. Numbers given as strings are accepted, since
/// models sometimes quote them.
pub fn parse(v: &Value) -> Result<Args, String> {
    let num = |v: &Value, name: &str| -> Result<f64, String> {
        let n = match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().trim_end_matches('s').trim().parse().ok(),
            _ => None,
        };
        n.filter(|n| n.is_finite())
            .ok_or_else(|| format!("`{name}` must be a number, got {v}"))
    };
    if !v.is_object() {
        return Err("the arguments must be an object like {\"t\": 1.5}".into());
    }
    let t = match v.get("t") {
        None | Some(Value::Null) => return Err("`t` (the time in seconds) is required".into()),
        Some(t) => num(t, "t")?,
    };
    if t < 0.0 {
        return Err(format!("`t` must be 0 or more, got {}", js_number(t)));
    }
    let region = match v.get("region") {
        None | Some(Value::Null) => None,
        Some(r) if r.is_object() => {
            let get = |k: &str| match r.get(k) {
                Some(v) => num(v, &format!("region.{k}")),
                None => Err(format!("`region` needs x, y, w and h; `{k}` is missing")),
            };
            let (x, y, w, h) = (get("x")?, get("y")?, get("w")?, get("h")?);
            if w <= 0.0 || h <= 0.0 {
                return Err("`region.w` and `region.h` must be more than 0".into());
            }
            let (x0, y0) = (x.max(0.0), y.max(0.0));
            let (x1, y1) = ((x + w).min(WIDTH), (y + h).min(HEIGHT));
            if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
                return Err(format!(
                    "the region {} is outside the 1920×1080 frame",
                    region_text(x, y, w, h)
                ));
            }
            Some(Region::Rect {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            })
        }
        Some(r) => return Err(format!("`region` must be an object {{x, y, w, h}}, got {r}")),
    };
    Ok(Args { t, region })
}

fn region_text(x: f64, y: f64, w: f64, h: f64) -> String {
    format!(
        "x={} y={} w={} h={}",
        js_number(x),
        js_number(y),
        js_number(w),
        js_number(h)
    )
}

/// What the window says about the shown scene.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneInfo {
    pub duration: f64,
    pub fps: f64,
    pub generation: u64,
}

/// The frame time the capture renders: `t` snapped to a frame, checked
/// against the scene's length.
pub fn frame_time(t: f64, info: &SceneInfo) -> Result<(f64, u64), String> {
    let last = ((info.duration * info.fps).ceil() as u64).saturating_sub(1);
    let frame = (t * info.fps).round() as u64;
    if frame > last {
        return Err(format!(
            "t={} is past the scene's end: it is {} s long (frames 0 to {last} at {} fps)",
            js_number(t),
            js_number(info.duration),
            js_number(info.fps)
        ));
    }
    Ok((frame as f64 / info.fps, frame))
}

/// The text that comes with the image.
pub fn describe(
    t: f64,
    frame: u64,
    info: &SceneInfo,
    segment: Option<&str>,
    region: Option<Region>,
    size: (u32, u32),
) -> String {
    let segment = segment
        .filter(|s| !s.is_empty())
        .map(|s| format!(", segment \"{s}\""))
        .unwrap_or_default();
    let what = match region {
        Some(Region::Rect { x, y, w, h }) => format!(
            "The region {} of the 1920×1080 frame, rendered at 2x: {}×{} px.",
            region_text(x, y, w, h),
            size.0,
            size.1
        ),
        _ => format!("The whole frame, {}×{} px.", size.0, size.1),
    };
    format!(
        "Frame {frame} at t={} s ({} fps){segment}, scene reload {}. {what} The user's player is \
         now at this time.",
        js_number((t * 1000.0).round() / 1000.0),
        js_number(info.fps),
        info.generation
    )
}

/// A PNG's width and height, from its header.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let be = |i: usize| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
    Some((be(16), be(20)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_time_and_region() {
        assert_eq!(
            parse(&json!({"t": 1.5})).unwrap(),
            Args {
                t: 1.5,
                region: None
            }
        );
        assert_eq!(
            parse(&json!({"t": "2s", "region": {"x": 10, "y": 20, "w": 300, "h": "200"}}))
                .unwrap(),
            Args {
                t: 2.0,
                region: Some(Region::Rect {
                    x: 10.0,
                    y: 20.0,
                    w: 300.0,
                    h: 200.0
                })
            }
        );
        assert_eq!(parse(&json!({"t": 0, "region": null})).unwrap().region, None);
    }

    #[test]
    fn regions_are_clamped_to_the_frame() {
        let a = parse(&json!({"t": 0, "region": {"x": -10, "y": 1000, "w": 100, "h": 200}}))
            .unwrap();
        assert_eq!(
            a.region,
            Some(Region::Rect {
                x: 0.0,
                y: 1000.0,
                w: 90.0,
                h: 80.0
            })
        );
    }

    #[test]
    fn bad_arguments_say_what_is_wrong() {
        let e = |v: Value| parse(&v).unwrap_err();
        assert!(e(json!({})).contains("`t`"));
        assert!(e(json!([1])).contains("object"));
        assert!(e(json!({"t": -1})).contains("0 or more"));
        assert!(e(json!({"t": "soon"})).contains("number"));
        assert!(e(json!({"t": 1, "region": {"x": 0, "y": 0, "w": 10}})).contains("`h`"));
        assert!(e(json!({"t": 1, "region": {"x": 0, "y": 0, "w": 0, "h": 5}})).contains("more than 0"));
        assert!(e(json!({"t": 1, "region": {"x": 3000, "y": 0, "w": 10, "h": 5}})).contains("outside"));
        assert!(e(json!({"t": 1, "region": [1, 2]})).contains("object"));
    }

    #[test]
    fn times_snap_to_frames_within_the_scene() {
        let info = SceneInfo {
            duration: 2.0,
            fps: 30.0,
            generation: 4,
        };
        assert_eq!(frame_time(1.01, &info).unwrap(), (1.0, 30));
        assert_eq!(frame_time(1.98, &info).unwrap().1, 59);
        assert!(frame_time(2.0, &info).unwrap_err().contains("past the scene's end"));
    }

    #[test]
    fn the_text_identifies_the_frame() {
        let info = SceneInfo {
            duration: 2.0,
            fps: 60.0,
            generation: 7,
        };
        let s = describe(1.5, 90, &info, Some("intro"), None, (1920, 1080));
        assert!(s.starts_with("Frame 90 at t=1.5 s (60 fps), segment \"intro\", scene reload 7."));
        assert!(s.contains("whole frame, 1920×1080"));
        let r = Region::Rect {
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 100.0,
        };
        let s = describe(1.5, 90, &info, None, Some(r), (600, 200));
        assert!(s.contains("x=10 y=20 w=300 h=100") && s.contains("2x: 600×200"));
    }

    #[test]
    fn reads_png_sizes() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(600u32.to_be_bytes());
        png.extend(200u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((600, 200)));
        assert_eq!(png_size(b"nope"), None);
    }
}
