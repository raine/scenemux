//! `video`: renders a scene to MP4.
//!
//! Each worker is a page drawing a contiguous run of frames into its own
//! ffmpeg segment; the segments are joined without re-encoding. Segments and
//! the joined file are written in a temporary directory and file inside the
//! output directory, and only a complete render is renamed into place, so a
//! failed or cancelled render never leaves a finished-looking MP4.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::encode::{self, Encoding, SegmentEncoder};
use crate::exec::CancelToken;
use crate::render::{self, Backend, DEFAULT_FPS, Frame, FrameWriter, Renderer, Sink, WIDTH};
use crate::scene;
use crate::stills::{RenderOptions, Served};

/// Render workers when the command doesn't say.
pub const DEFAULT_WORKERS: usize = 4;
/// x264 CRF when the command doesn't say.
pub const DEFAULT_CRF: f64 = 14.0;

#[derive(Clone, Debug, Default)]
pub struct VideoOptions {
    /// Output name without `.mp4`; by default the scene's `window.NAME`,
    /// else the scene file's name.
    pub name: Option<String>,
    /// Frames per second; the scene's `FPS`, else 60.
    pub fps: Option<f64>,
    pub crf: Option<f64>,
    /// Output width in pixels (1920); the height follows the aspect ratio.
    pub width: Option<u32>,
    pub workers: Option<usize>,
    /// First frame's time in seconds (0).
    pub start: Option<f64>,
    /// Number of frames; by default up to the scene's `DURATION`.
    pub frames: Option<usize>,
    /// ffmpeg filter chain replacing the default downscale and dither.
    pub vf: Option<String>,
    pub render: RenderOptions,
}

/// Checks the options that don't depend on the scene.
fn validate(o: &VideoOptions) -> Result<()> {
    if let Some(fps) = o.fps
        && !(fps.is_finite() && fps > 0.0)
    {
        bail!("--fps must be a positive number");
    }
    if let Some(crf) = o.crf
        && !(crf.is_finite() && crf >= 0.0)
    {
        bail!("--crf must be a number from 0");
    }
    if let Some(w) = o.width
        && w < 2
    {
        bail!("--width must be at least 2");
    }
    if o.workers == Some(0) {
        bail!("--workers must be at least 1");
    }
    if let Some(start) = o.start
        && !(start.is_finite() && start >= 0.0)
    {
        bail!("--start must be a time from 0");
    }
    if o.frames == Some(0) {
        bail!("--frames must be at least 1");
    }
    if let Some(n) = &o.name
        && !is_file_name(n)
    {
        bail!("--name must be a file name");
    }
    Ok(())
}

fn is_file_name(n: &str) -> bool {
    !(n.is_empty() || n.contains('/') || n == "." || n == "..")
}

/// How many frames to render: `--frames`, or up to the scene's end.
pub fn frame_count(
    frames: Option<usize>,
    duration: Option<f64>,
    start: f64,
    fps: f64,
) -> Result<usize> {
    if let Some(n) = frames {
        return Ok(n);
    }
    let Some(duration) = duration else {
        bail!("the scene doesn't define window.DURATION; pass --frames");
    };
    let n = ((duration - start) * fps).round();
    if n < 1.0 {
        bail!("nothing to render: --start {start} is at or past the scene's end ({duration}s)");
    }
    Ok(n as usize)
}

struct SegmentWriter {
    name: String,
    encoding: Encoding,
    out: PathBuf,
    encoder: Option<SegmentEncoder>,
}

impl FrameWriter for SegmentWriter {
    fn write(&mut self, _index: usize, frame: Frame) -> Result<()> {
        if self.encoder.is_none() {
            self.encoder = Some(SegmentEncoder::spawn(
                &self.name,
                &self.encoding,
                frame.width,
                frame.height,
                &self.out,
            )?);
        }
        self.encoder
            .as_mut()
            .unwrap()
            .write(frame.width, frame.height, &frame.rgba)
    }

    fn finish(self) -> Result<()> {
        match self.encoder {
            Some(e) => e.finish(),
            None => bail!("{} got no frames", self.name),
        }
    }
}

/// Renders the scene to `out/<name>.mp4` beside it. `progress(done, total)`
/// is called after every captured frame.
pub fn video<B: Backend>(
    backend: &B,
    scene_file: &Path,
    o: &VideoOptions,
    cancel: &CancelToken,
    progress: &dyn Fn(usize, usize),
) -> Result<PathBuf> {
    validate(o)?;
    let dir = scene::out_dir(scene_file);
    let start = o.start.unwrap_or(0.0);
    let timeouts = o.render.timeouts;
    let served = Served::new(scene_file, o.render.root.as_deref())?;

    // With --frames the worker count is known up front; otherwise extra
    // pages are closed once the scene's length is known.
    let wanted = o.workers.unwrap_or(DEFAULT_WORKERS);
    let opening = o.frames.map_or(wanted, |n| wanted.min(n));
    let mut renderers = (0..opening)
        .map(|_| backend.renderer())
        .collect::<Result<Vec<_>>>()?;
    let metas = backend.block_on(
        cancel,
        render::open_all(&mut renderers, &served.url, timeouts),
    )?;
    served.warn_missing();
    let meta = &metas[0];
    let name = match (&o.name, &meta.name) {
        (Some(n), _) => n.clone(),
        (None, Some(n)) if is_file_name(n) => n.clone(),
        (None, Some(n)) => bail!("the scene's window.NAME {n:?} isn't a file name"),
        (None, None) => scene::scene_stem(scene_file),
    };
    let out = dir.join(format!("{name}.mp4"));
    let fps = o.fps.or(meta.fps).unwrap_or(DEFAULT_FPS);
    let total = frame_count(o.frames, meta.duration, start, fps)?;
    let workers = opening.min(total);
    renderers.truncate(workers);

    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}-render-"))
        .tempdir_in(&dir)?;
    let encoding = Encoding {
        fps,
        crf: o.crf.unwrap_or(DEFAULT_CRF),
        vf: o
            .vf
            .clone()
            .unwrap_or_else(|| encode::default_vf(o.width.unwrap_or(WIDTH))),
    };
    let segments: Vec<PathBuf> = (0..workers)
        .map(|k| tmp.path().join(format!("seg{k}.mp4")))
        .collect();
    let mut sinks = Vec::with_capacity(workers);
    for (k, seg) in segments.iter().enumerate() {
        let writer = SegmentWriter {
            name: format!("ffmpeg segment {k}"),
            encoding: encoding.clone(),
            out: seg.clone(),
            encoder: None,
        };
        sinks.push(Sink::<<B::Renderer as Renderer>::Capture>::spawn(
            &format!("segment-{k}"),
            writer,
        )?);
    }
    let jobs: Vec<render::Jobs> = render::split(total, workers)
        .into_iter()
        .map(|range| range.map(|i| (i, start + i as f64 / fps)).collect())
        .collect();
    let done = Cell::new(0);
    let captured = backend.block_on(
        cancel,
        render::capture_all(&mut renderers, jobs, &sinks, timeouts, &|| {
            done.set(done.get() + 1);
            progress(done.get(), total);
        }),
    );
    drop(renderers);
    render::finish(captured, sinks)?;

    let joined = scene::output_tempfile(&dir, &format!(".{name}-"), ".mp4")?;
    encode::concat(&segments, &tmp.path().join("segments.txt"), joined.path())?;
    joined
        .persist(&out)
        .with_context(|| format!("writing {}", out.display()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_counts() {
        assert_eq!(frame_count(None, Some(7.5), 0.0, 60.0).unwrap(), 450);
        assert_eq!(frame_count(None, Some(7.5), 4.0, 60.0).unwrap(), 210);
        assert_eq!(frame_count(Some(3), None, 100.0, 60.0).unwrap(), 3);
        assert!(
            frame_count(None, Some(7.5), 7.5, 60.0)
                .unwrap_err()
                .to_string()
                .contains("past the scene's end")
        );
        assert!(frame_count(None, Some(7.5), 9.0, 60.0).is_err());
        assert!(
            frame_count(None, None, 0.0, 60.0)
                .unwrap_err()
                .to_string()
                .contains("DURATION")
        );
    }

    #[test]
    fn invalid_options() {
        for o in [
            VideoOptions {
                fps: Some(0.0),
                ..Default::default()
            },
            VideoOptions {
                fps: Some(f64::NAN),
                ..Default::default()
            },
            VideoOptions {
                workers: Some(0),
                ..Default::default()
            },
            VideoOptions {
                start: Some(-1.0),
                ..Default::default()
            },
            VideoOptions {
                frames: Some(0),
                ..Default::default()
            },
            VideoOptions {
                width: Some(1),
                ..Default::default()
            },
            VideoOptions {
                crf: Some(-1.0),
                ..Default::default()
            },
            VideoOptions {
                name: Some("a/b".into()),
                ..Default::default()
            },
        ] {
            assert!(validate(&o).is_err(), "{o:?}");
        }
        assert!(validate(&VideoOptions::default()).is_ok());
    }
}
