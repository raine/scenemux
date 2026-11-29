//! Annotation screenshots, rendered by the engine's offscreen WebKit
//! renderer rather than read off the live view, so they show the frame
//! exactly as a video render would, without the app's marks.
//!
//! The render runs as `scenemux shot` in a child process: the renderer
//! wants the main thread and its own NSApplication run loop, which GPUI
//! owns here, and a child keeps the PNG encoding off the app's threads.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::geometry::Region;
use crate::notes::js_number;

/// Longest a screenshot may take; scenes that load slowly still fit.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The longest image edge Claude reads without scaling the image down
/// itself; crops are capped at it so the model sees what was rendered.
pub const MODEL_MAX_EDGE: u32 = 1568;

/// The cap for a shot of `region`: 2x crops of a rectangle can exceed what
/// the model reads, whole frames are 1x and are left alone.
pub fn max_edge_for(region: Option<Region>) -> Option<u32> {
    matches!(region, Some(Region::Rect { .. })).then_some(MODEL_MAX_EDGE)
}

pub struct Request {
    pub scene: PathBuf,
    pub root: PathBuf,
    pub t: f64,
    pub region: Option<Region>,
    pub out: PathBuf,
    /// Caps the image's longer edge, in pixels.
    pub max_edge: Option<u32>,
}

/// `shot`'s arguments: a rectangle is cropped at 2x, a point is circled on
/// the whole frame, and no region is the plain frame.
pub fn args(r: &Request) -> Vec<String> {
    let mut a = vec![
        "shot".to_string(),
        r.scene.display().to_string(),
        js_number(r.t),
        r.out.display().to_string(),
    ];
    match r.region {
        Some(Region::Point { x, y }) => a.extend([js_number(x), js_number(y)]),
        Some(Region::Rect { x, y, w, h }) => {
            a.extend([x, y, w, h].map(js_number));
            a.push("--crop".into());
        }
        None => {}
    }
    if let Some(edge) = r.max_edge {
        a.extend(["--max-edge".into(), edge.to_string()]);
    }
    a.extend(["--root".into(), r.root.display().to_string()]);
    a
}

/// Renders the screenshot with `exe` (this scenemux binary), blocking until
/// it's written. Call it off the main thread.
pub fn render(exe: &Path, r: &Request) -> Result<PathBuf> {
    if let Some(dir) = r.out.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut child = Command::new(exe)
        .args(args(r))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {}", exe.display()))?;
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the screenshot took over {}s", TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if !status.success() {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut err);
        }
        let err = err.trim().trim_start_matches("scenemux: ");
        bail!(
            "{}",
            if err.is_empty() {
                format!("shot exited with {status}")
            } else {
                err.to_string()
            }
        );
    }
    Ok(r.out.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(region: Option<Region>) -> Request {
        Request {
            scene: "/r/s.html".into(),
            root: "/r".into(),
            t: 1.5,
            region,
            out: "/tmp/a.png".into(),
            max_edge: None,
        }
    }

    #[test]
    fn regions_become_shot_arguments() {
        assert_eq!(
            args(&req(Some(Region::Rect {
                x: 10.0,
                y: 20.0,
                w: 300.0,
                h: 200.0
            }))),
            [
                "shot",
                "/r/s.html",
                "1.5",
                "/tmp/a.png",
                "10",
                "20",
                "300",
                "200",
                "--crop",
                "--root",
                "/r"
            ]
        );
        assert_eq!(
            args(&req(Some(Region::Point { x: 5.0, y: 6.0 }))),
            [
                "shot",
                "/r/s.html",
                "1.5",
                "/tmp/a.png",
                "5",
                "6",
                "--root",
                "/r"
            ]
        );
        assert_eq!(
            args(&req(None)),
            ["shot", "/r/s.html", "1.5", "/tmp/a.png", "--root", "/r"]
        );
    }

    #[test]
    fn failures_carry_the_commands_error() {
        let err = render(Path::new("/bin/sh"), &req(None))
            .unwrap_err()
            .to_string();
        // sh can't open a script named "shot".
        assert!(err.contains("shot"), "{err}");
    }
}
