//! What a scene window serves its agent, on the agent's threads: the
//! scene's errors ([`Feed`]) and the `frame` tool. Both backends call in
//! here, Claude Code through its hooks and in-process MCP server, pi
//! through the extension's socket.

use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use draftmux_agent::{Content, Image};
use futures::channel::oneshot;
use serde_json::Value;

use super::feed::{self, Feed};
use super::frame::{self, SceneInfo};
use crate::capture;
use crate::geometry::Region;

/// How long a frame waits for the scene to finish loading.
const LOAD_WAIT: Duration = Duration::from_secs(10);

/// A frame the agent wants: the window checks it against the scene, shows
/// that the agent is looking at it, and answers.
pub struct FrameQuery {
    pub t: f64,
    pub region: Option<Region>,
    pub reply: oneshot::Sender<Result<Shown, String>>,
}

/// The window's answer to a [`FrameQuery`].
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub info: SceneInfo,
    /// The frame time, snapped to a frame.
    pub t: f64,
    pub frame: u64,
    pub segment: Option<String>,
}

/// The window's side of the tool, as the window answers it: `t` checked
/// against the scene and snapped to a frame.
pub fn answer(t: f64, info: SceneInfo, segment_at: impl Fn(f64) -> Option<String>) -> Result<Shown, String> {
    let (t, frame) = frame::frame_time(t, &info)?;
    Ok(Shown {
        segment: segment_at(t),
        info,
        t,
        frame,
    })
}

pub struct Host {
    pub feed: Feed,
    pub scene: PathBuf,
    pub root: PathBuf,
    /// The scenemux executable that renders shots.
    pub exe: PathBuf,
    /// Where frames are rendered before they are read.
    pub shots: PathBuf,
    pub queries: async_channel::Sender<FrameQuery>,
}

/// What the `frame` tool returns: text, then the image.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameOutput {
    pub content: Vec<Content>,
    pub is_error: bool,
}

impl FrameOutput {
    fn error(message: String) -> Self {
        FrameOutput {
            content: vec![Content::Text(message)],
            is_error: true,
        }
    }
}

impl Host {
    /// Runs the `frame` tool. Blocks: call it on a thread of its own.
    pub fn frame(&self, args: &Value) -> FrameOutput {
        match self.try_frame(args) {
            Ok(out) => out,
            Err(e) => FrameOutput::error(e),
        }
    }

    fn try_frame(&self, args: &Value) -> Result<FrameOutput, String> {
        let args = frame::parse(args)?;
        // A render can race a reload; a second try sees the scene settled.
        let mut last = String::new();
        for _ in 0..2 {
            match self.render(args.t, args.region)? {
                Rendered::Done(out) => return Ok(out),
                Rendered::Reloaded(why) => last = why,
            }
        }
        Err(last)
    }

    fn render(&self, t: f64, region: Option<Region>) -> Result<Rendered, String> {
        if !self.feed.wait_settled(LOAD_WAIT) {
            return Err(format!(
                "the scene is still loading after {} s; try again",
                LOAD_WAIT.as_secs()
            ));
        }
        let scene = self.feed.with(|s| s.scene.clone());
        let Some(generation) = scene.generation else {
            return Err("the scene hasn't loaded yet; try again".into());
        };
        if scene.failed {
            return Err(format!(
                "the scene's latest version failed to load, so there is no frame of it to \
                 show:\n{}",
                feed::report(&scene.errors, Some(generation), true)
            ));
        }
        let (tx, rx) = oneshot::channel();
        self.queries
            .send_blocking(FrameQuery { t, region, reply: tx })
            .map_err(|_| "the scene's window has closed".to_string())?;
        let shown = futures::executor::block_on(rx)
            .map_err(|_| "the scene's window has closed".to_string())??;
        let out = self.shots.join(format!("frame-{}.png", super::record::new_uuid()));
        let req = capture::Request {
            scene: self.scene.clone(),
            root: self.root.clone(),
            t: shown.t,
            region,
            out: out.clone(),
            max_edge: capture::max_edge_for(region),
        };
        let rendered = capture::render(&self.exe, &req).map_err(|e| format!("{e:#}"));
        let png = rendered.and_then(|p| std::fs::read(&p).map_err(|e| e.to_string()));
        let _ = std::fs::remove_file(&out);
        let png = png.map_err(|e| format!("the frame didn't render: {e}"))?;
        // The files changed while it rendered: the image may be of neither
        // version.
        self.feed.wait_settled(LOAD_WAIT);
        let now = self.feed.with(|s| s.scene.generation);
        if now != Some(generation) {
            return Ok(Rendered::Reloaded(
                "the scene kept reloading while the frame rendered; try again once your edits \
                 are done"
                    .into(),
            ));
        }
        let size = frame::png_size(&png).unwrap_or((0, 0));
        let text = frame::describe(
            shown.t,
            shown.frame,
            &SceneInfo {
                generation,
                ..shown.info
            },
            shown.segment.as_deref(),
            region,
            size,
        );
        Ok(Rendered::Done(FrameOutput {
            content: vec![
                Content::Text(text),
                Content::Image(Image {
                    media_type: "image/png".into(),
                    data: base64::engine::general_purpose::STANDARD.encode(png),
                }),
            ],
            is_error: false,
        }))
    }
}

enum Rendered {
    Done(FrameOutput),
    Reloaded(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_snaps_and_names_the_segment() {
        let info = SceneInfo {
            duration: 3.0,
            fps: 30.0,
            generation: 2,
        };
        let shown = answer(1.01, info.clone(), |t| (t >= 1.0).then(|| "b".into())).unwrap();
        assert_eq!((shown.t, shown.frame, shown.segment.as_deref()), (1.0, 30, Some("b")));
        assert!(answer(9.0, info, |_| None).is_err());
    }
}
