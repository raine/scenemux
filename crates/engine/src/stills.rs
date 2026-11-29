//! `stills` and `shot`: single frames as PNG.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::exec::CancelToken;
use crate::imaging::{self, Rect};
use crate::render::{self, Backend, Captured, Renderer, Sink, Timeouts, WriteFn, js_number};
use crate::scene;
use crate::server::{LoadId, SceneServer};

/// Options shared by the commands that render a scene.
#[derive(Clone, Debug, Default)]
pub struct RenderOptions {
    /// The directory served; by default the scene's git repository, or its
    /// directory outside one.
    pub root: Option<PathBuf>,
    pub timeouts: Timeouts,
}

/// A scene served for one render.
pub(crate) struct Served {
    pub server: SceneServer,
    pub load: LoadId,
    pub url: String,
}

impl Served {
    pub fn new(scene_file: &Path, root: Option<&Path>) -> Result<Self> {
        let s = scene::served(scene_file, root)?;
        let server = SceneServer::start(&s.root)?;
        let load = server.begin_load();
        let url = server.url(load, &s.scene)?;
        Ok(Self { server, load, url })
    }

    /// Warns about files the scene asked for that don't exist.
    pub fn warn_missing(&self) {
        let Some(files) = self.server.files(self.load) else {
            return;
        };
        for f in &files.missing {
            let rel = f.strip_prefix(self.server.root()).unwrap_or(f);
            eprintln!(
                "scenemux: the scene requested {}, which doesn't exist",
                rel.display()
            );
        }
    }
}

/// Renders frames at `times` as `out/still-<t>.png` beside the scene.
pub fn stills<B: Backend>(
    backend: &B,
    scene_file: &Path,
    times: &[f64],
    opts: &RenderOptions,
    cancel: &CancelToken,
) -> Result<Vec<PathBuf>> {
    if times.is_empty() {
        bail!("stills needs at least one time");
    }
    if let Some(t) = times.iter().find(|t| !t.is_finite()) {
        bail!("{t} isn't a time in seconds");
    }
    let dir = scene::out_dir(scene_file);
    let files: Vec<PathBuf> = times
        .iter()
        .map(|t| dir.join(format!("still-{}.png", js_number(*t))))
        .collect();
    let served = Served::new(scene_file, opts.root.as_deref())?;
    let mut r = [backend.renderer()?];
    let outs = files.clone();
    let sink = Sink::<<B::Renderer as Renderer>::Capture>::spawn(
        "stills",
        WriteFn(move |i: usize, frame| imaging::write_png(&imaging::downscale(frame)?, &outs[i])),
    )?;
    let sinks = vec![sink];
    let jobs = vec![times.iter().copied().enumerate().collect()];
    let captured = backend.block_on(cancel, async {
        render::open_all(&mut r, &served.url, opts.timeouts).await?;
        served.warn_missing();
        render::capture_all(&mut r, jobs, &sinks, opts.timeouts, &|| {}).await
    });
    drop(r);
    render::finish(captured, sinks)?;
    Ok(files)
}

/// What [`shot`] draws.
#[derive(Clone, Debug)]
pub struct Shot {
    pub t: f64,
    pub out: PathBuf,
    /// A region to outline, or a point to circle.
    pub rect: Option<Rect>,
    /// Cut the region out at 2x instead of outlining it, so small text
    /// stays legible. A point is circled as usual.
    pub crop: bool,
    /// Scale the image down so its longer edge is at most this many
    /// pixels.
    pub max_edge: Option<u32>,
}

/// One frame as a PNG: the 1920×1080 frame, with the shot's region marked
/// or cut out.
pub fn shot<B: Backend>(
    backend: &B,
    scene_file: &Path,
    shot: &Shot,
    opts: &RenderOptions,
    cancel: &CancelToken,
) -> Result<PathBuf> {
    let Shot {
        t,
        ref out,
        rect,
        crop,
        max_edge,
    } = *shot;
    if !t.is_finite() {
        bail!("{t} isn't a time in seconds");
    }
    let served = Served::new(scene_file, opts.root.as_deref())?;
    let mut r = backend.renderer()?;
    let cap = backend.block_on(cancel, async {
        crate::exec::timeout("loading the scene", opts.timeouts.open, r.open(&served.url)).await?;
        served.warn_missing();
        let cap = crate::exec::timeout("rendering the frame", opts.timeouts.frame, async {
            r.seek(t).await?;
            r.capture().await
        });
        cap.await
    })?;
    drop(r);
    let frame = cap.read()?;
    let img = match rect {
        Some(rect) if crop && !rect.is_point() => imaging::crop(frame, rect)?,
        Some(rect) => {
            let mut img = imaging::downscale(frame)?;
            imaging::mark(&mut img, rect)?;
            img
        }
        None => imaging::downscale(frame)?,
    };
    let img = match max_edge {
        Some(edge) => imaging::fit(img, edge)?,
        None => img,
    };
    imaging::write_png(&img, out)?;
    Ok(out.to_path_buf())
}
