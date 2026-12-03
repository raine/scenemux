//! The renderer interface and the frame pipeline shared by `stills`, `shot`
//! and `video`.
//!
//! A [`Backend`] makes renderers and runs their futures; each [`Renderer`]
//! is one page. Captures are handed to a per-worker sink thread, which reads
//! the pixels back and writes them out, so readback overlaps the next seek.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;

use crate::exec::{self, CancelToken, LocalBoxFuture};

/// The scene's size in CSS pixels.
pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1080;
/// Device pixels per CSS pixel in captures.
pub const SCALE: u32 = 2;
/// Frame rate when neither the command nor the scene sets one.
pub const DEFAULT_FPS: f64 = 60.0;

/// What a scene declares about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneMeta {
    /// `window.DURATION`, if it's a number.
    pub duration: Option<f64>,
    /// `window.FPS`, if it's a number.
    pub fps: Option<f64>,
    /// `window.SEGMENTS`, the entries that parse.
    pub segments: Vec<Segment>,
    /// `window.NAME`, the video's file name without `.mp4`, if it's a
    /// non-empty string.
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Segment {
    #[serde(default, deserialize_with = "string_or_number")]
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub start: f64,
    pub end: f64,
}

fn string_or_number<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<String, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        v => v.to_string(),
    })
}

impl SceneMeta {
    /// Parses the `{duration, fps, segments}` JSON the page reports.
    pub fn from_json(v: &serde_json::Value) -> Self {
        let num = |k: &str| v.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite());
        let segments = v
            .get("segments")
            .and_then(|s| s.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| Segment::deserialize(s).ok())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            duration: num("duration"),
            fps: num("fps").filter(|f| *f > 0.0),
            segments,
            name: v
                .get("name")
                .and_then(|n| n.as_str())
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty()),
        }
    }
}

/// A captured frame: tightly packed 8-bit sRGB RGBA, premultiplied alpha
/// (captures are opaque, so in practice straight RGBA).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A capture not yet read back. Reading back may be slow, so it happens on
/// a sink thread.
pub trait Captured: Send + 'static {
    fn read(self) -> Result<Frame>;
}

/// One page that draws a scene's frames.
#[allow(async_fn_in_trait)]
pub trait Renderer {
    type Capture: Captured;
    /// Loads `url` and waits for the scene's `ready`.
    async fn open(&mut self, url: &str) -> Result<SceneMeta>;
    /// Calls the scene's `seek(t)` and waits for it.
    async fn seek(&mut self, t: f64) -> Result<()>;
    /// The current frame at [`SCALE`]x.
    async fn capture(&mut self) -> Result<Self::Capture>;
}

/// Makes renderers and runs their futures to completion.
pub trait Backend {
    type Renderer: Renderer;
    fn renderer(&self) -> Result<Self::Renderer>;
    fn block_on<T>(&self, cancel: &CancelToken, fut: impl Future<Output = Result<T>>) -> Result<T>;
}

/// Time limits for page operations.
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// Loading the page until `ready` resolves.
    pub open: Duration,
    /// One seek plus capture.
    pub frame: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            open: Duration::from_secs(60),
            frame: Duration::from_secs(30),
        }
    }
}

/// Splits frames `0..total` into `workers` contiguous, non-empty runs (the
/// first ones a frame longer). `workers` must be at most `total`.
pub fn split(total: usize, workers: usize) -> Vec<std::ops::Range<usize>> {
    (0..workers)
        .map(|k| k * total / workers..(k + 1) * total / workers)
        .collect()
}

/// Writes a worker's frames on its sink thread.
pub trait FrameWriter: Send + 'static {
    fn write(&mut self, index: usize, frame: Frame) -> Result<()>;
    /// Called once every frame was written.
    fn finish(self) -> Result<()>;
}

/// A [`FrameWriter`] from a closure, with nothing to finish.
pub struct WriteFn<F>(pub F);

impl<F: FnMut(usize, Frame) -> Result<()> + Send + 'static> FrameWriter for WriteFn<F> {
    fn write(&mut self, index: usize, frame: Frame) -> Result<()> {
        (self.0)(index, frame)
    }
    fn finish(self) -> Result<()> {
        Ok(())
    }
}

/// A sink thread fed with captures: it reads each back and hands it to a
/// [`FrameWriter`].
pub struct Sink<C> {
    tx: Option<SyncSender<(usize, C)>>,
    abort: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
}

/// Captures queued per worker before the worker waits.
const SINK_QUEUE: usize = 2;

impl<C: Captured> Sink<C> {
    pub fn spawn(name: &str, mut writer: impl FrameWriter) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<(usize, C)>(SINK_QUEUE);
        let abort = Arc::new(AtomicBool::new(false));
        let abort2 = abort.clone();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for (i, c) in rx {
                    if abort2.load(Ordering::SeqCst) {
                        break;
                    }
                    writer.write(i, c.read()?)?;
                }
                if abort2.load(Ordering::SeqCst) {
                    // Dropping the writer discards its partial output.
                    return Err(crate::exec::Cancelled.into());
                }
                writer.finish()
            })?;
        Ok(Self {
            tx: Some(tx),
            abort,
            thread: Some(thread),
        })
    }

    /// Queues a capture, waiting while the queue is full. Fails if the sink
    /// thread has stopped; [`close`](Self::close) then has its error.
    pub async fn send(&self, index: usize, capture: C) -> Result<()> {
        let tx = self.tx.as_ref().ok_or_else(|| anyhow!("sink closed"))?;
        let mut item = (index, capture);
        loop {
            match tx.try_send(item) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(back)) => {
                    item = back;
                    exec::sleep(Duration::from_millis(2)).await;
                }
                Err(TrySendError::Disconnected(_)) => return Err(SinkStopped.into()),
            }
        }
    }

    /// Ends the input, lets the writer finish, and returns its result.
    pub fn close(mut self) -> Result<()> {
        self.join()
    }

    /// Ends the input without finishing the writer.
    pub fn abort(mut self) {
        self.abort.store(true, Ordering::SeqCst);
        let _ = self.join();
    }

    fn join(&mut self) -> Result<()> {
        self.tx = None;
        match self.thread.take().map(|t| t.join()) {
            Some(Ok(r)) => r,
            Some(Err(_)) => bail!("a frame writer panicked"),
            None => Ok(()),
        }
    }
}

impl<C> Drop for Sink<C> {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            self.abort.store(true, Ordering::SeqCst);
            self.tx = None;
            let _ = t.join();
        }
    }
}

/// A sink thread stopped before its input ended (its own error says why).
#[derive(Debug)]
pub struct SinkStopped;

impl std::fmt::Display for SinkStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a frame writer stopped early")
    }
}

impl std::error::Error for SinkStopped {}

/// Opens `n` renderers on `url` at once.
pub async fn open_all<R: Renderer>(
    renderers: &mut [R],
    url: &str,
    timeouts: Timeouts,
) -> Result<Vec<SceneMeta>> {
    let futs: Vec<LocalBoxFuture<'_, Result<SceneMeta>>> = renderers
        .iter_mut()
        .map(|r| -> LocalBoxFuture<'_, Result<SceneMeta>> {
            Box::pin(exec::timeout(
                "loading the scene",
                timeouts.open,
                r.open(url),
            ))
        })
        .collect();
    exec::try_join_all(futs).await
}

/// One worker's frames: `(index, t)` in the order to draw them.
pub type Jobs = Vec<(usize, f64)>;

/// Draws each worker's jobs on its renderer and sends the captures to its
/// sink; `progress` is called after every capture.
pub async fn capture_all<R: Renderer>(
    renderers: &mut [R],
    jobs: Vec<Jobs>,
    sinks: &[Sink<R::Capture>],
    timeouts: Timeouts,
    progress: &dyn Fn(),
) -> Result<()> {
    assert!(renderers.len() >= jobs.len() && sinks.len() >= jobs.len());
    let futs: Vec<LocalBoxFuture<'_, Result<()>>> = renderers
        .iter_mut()
        .zip(jobs)
        .zip(sinks)
        .map(|((r, jobs), sink)| -> LocalBoxFuture<'_, Result<()>> {
            Box::pin(async move {
                for (i, t) in jobs {
                    let what = format!("frame {i} (t={t})");
                    let cap = exec::timeout(what.clone(), timeouts.frame, async {
                        r.seek(t).await.with_context(|| format!("seek({t})"))?;
                        r.capture()
                            .await
                            .with_context(|| format!("capturing t={t}"))
                    })
                    .await?;
                    sink.send(i, cap).await?;
                    progress();
                }
                Ok(())
            })
        })
        .collect();
    exec::try_join_all(futs).await.map(|_| ())
}

/// Closes every sink after a capture. When the capture failed, the sinks
/// are aborted; if it failed because a sink stopped, that sink's own error
/// explains why and is returned instead.
pub fn finish<C: Captured>(captured: Result<()>, sinks: Vec<Sink<C>>) -> Result<()> {
    match captured {
        Ok(()) => {
            let mut first = Ok(());
            for s in sinks {
                let r = s.close();
                if first.is_ok() {
                    first = r;
                }
            }
            first
        }
        Err(e) => {
            let stopped = e.downcast_ref::<SinkStopped>().is_some();
            let mut sink_err = None;
            for s in sinks {
                // A stopped sink has already exited with its error.
                if stopped && s.thread.as_ref().is_some_and(|t| t.is_finished()) {
                    if let Err(se) = s.close()
                        && sink_err.is_none()
                    {
                        sink_err = Some(se);
                    }
                } else {
                    s.abort();
                }
            }
            Err(sink_err.unwrap_or(e))
        }
    }
}

/// A frame time as JavaScript prints a number, for file names like
/// `still-1.5.png`.
pub fn js_number(t: f64) -> String {
    if t == 0.0 {
        return "0".into();
    }
    format!("{t}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_is_even_and_contiguous() {
        assert_eq!(split(10, 4), vec![0..2, 2..5, 5..7, 7..10]);
        assert_eq!(split(5, 4), vec![0..1, 1..2, 2..3, 3..5]);
        assert_eq!(split(3, 3), vec![0..1, 1..2, 2..3]);
        assert_eq!(split(7, 1), vec![0..7]);
        for (total, w) in [(1, 1), (13, 4), (300, 4), (4, 4)] {
            let s = split(total, w);
            assert_eq!(s.len(), w);
            assert!(s.iter().all(|r| !r.is_empty()));
            assert_eq!(s.first().unwrap().start, 0);
            assert_eq!(s.last().unwrap().end, total);
            assert!(s.windows(2).all(|p| p[0].end == p[1].start));
        }
    }

    #[test]
    fn meta_parses_leniently() {
        let v = serde_json::json!({
            "duration": 7.5, "fps": null,
            "segments": [{"id": "a", "label": "A", "start": 0, "end": 1}, {"id": 2, "start": 1, "end": 2}, {"bad": true}]
        });
        let m = SceneMeta::from_json(&v);
        assert_eq!(m.duration, Some(7.5));
        assert_eq!(m.fps, None);
        assert_eq!(m.segments.len(), 2);
        assert_eq!(m.segments[1].id, "2");
        assert_eq!(
            SceneMeta::from_json(&serde_json::json!({"fps": 0})).fps,
            None
        );
        assert_eq!(m.name, None);
        let named = |v| SceneMeta::from_json(&serde_json::json!({ "name": v })).name;
        assert_eq!(named(serde_json::json!(" release-0.41 ")), Some("release-0.41".into()));
        assert_eq!(named(serde_json::json!("")), None);
        assert_eq!(named(serde_json::json!(3)), None);
    }

    #[test]
    fn js_numbers() {
        assert_eq!(js_number(1.0), "1");
        assert_eq!(js_number(4.5), "4.5");
        assert_eq!(js_number(-0.0), "0");
        assert_eq!(js_number(0.1), "0.1");
    }
}
