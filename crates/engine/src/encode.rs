//! ffmpeg encoding: one H.264 segment per render worker, fed raw RGBA, then
//! joined without re-encoding.
//!
//! Banding: frames are captured at 2x, downscaled at 16 bits per channel, and
//! error-diffusion dithered to 8-bit 4:2:0, so dark background gradients keep
//! their in-between shades as fine dither instead of rings. `-tune grain` and
//! `aq-mode=3` stop x264 from smoothing that dither away.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::thread::JoinHandle;

use anyhow::{Context as _, Result, anyhow, bail};

use crate::render::js_number;

/// The default filter chain for an output `width` pixels wide.
///
/// `setparams` tags the frames' primaries and transfer: the scale filter
/// sets only the matrix and range, and the encoder takes colour properties
/// from the frames, so `-color_primaries`/`-color_trc` alone leave them
/// unspecified in the stream.
pub fn default_vf(width: u32) -> String {
    [
        "format=rgb48le".to_string(),
        format!("scale={width}:-2:flags=lanczos+accurate_rnd"),
        "scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int:sws_dither=ed".to_string(),
        "format=yuv420p".to_string(),
        "setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv".to_string(),
    ]
    .join(",")
}

/// Encoder settings shared by every segment.
#[derive(Clone, Debug)]
pub struct Encoding {
    pub fps: f64,
    pub crf: f64,
    pub vf: String,
}

/// ffmpeg's arguments for one segment of `w`×`h` RGBA frames.
pub fn segment_args(e: &Encoding, w: u32, h: u32, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = [
        "-nostdin",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
    ]
    .map(String::from)
    .to_vec();
    a.extend([
        "-s".into(),
        format!("{w}x{h}"),
        "-framerate".into(),
        js_number(e.fps),
        "-i".into(),
        "-".into(),
    ]);
    a.extend(["-vf".into(), e.vf.clone()]);
    a.extend(["-c:v", "libx264", "-preset", "slow", "-crf"].map(String::from));
    a.push(js_number(e.crf));
    a.extend(
        [
            "-tune",
            "grain",
            "-x264-params",
            "aq-mode=3",
            "-pix_fmt",
            "yuv420p",
        ]
        .map(String::from),
    );
    a.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-f",
            "mp4",
        ]
        .map(String::from),
    );
    a.push(out.to_string_lossy().into_owned());
    a
}

fn spawn_ffmpeg(args: &[String], stdin: Stdio) -> Result<Child> {
    Command::new("ffmpeg")
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("ffmpeg isn't installed (or not on PATH)")
            } else {
                e.into()
            }
        })
}

/// Collects a child's stderr on a thread, so a full pipe can't block it.
fn drain(child: &mut Child) -> JoinHandle<String> {
    let mut err = child.stderr.take();
    std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    })
}

fn failure(what: &str, status: ExitStatus, stderr: &str) -> anyhow::Error {
    let tail: Vec<&str> = stderr
        .lines()
        .rev()
        .take(20)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.is_empty() {
        anyhow!("{what} exited with {status}")
    } else {
        anyhow!("{what} exited with {status}:\n{}", tail.join("\n"))
    }
}

/// One ffmpeg process encoding a segment. Dropped without
/// [`finish`](Self::finish), it kills ffmpeg.
pub struct SegmentEncoder {
    name: String,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stderr: Option<JoinHandle<String>>,
    size: (u32, u32),
}

impl SegmentEncoder {
    pub fn spawn(
        name: impl Into<String>,
        e: &Encoding,
        w: u32,
        h: u32,
        out: &Path,
    ) -> Result<Self> {
        let mut child = spawn_ffmpeg(&segment_args(e, w, h, out), Stdio::piped())?;
        let stdin = child.stdin.take();
        let stderr = Some(drain(&mut child));
        Ok(Self {
            name: name.into(),
            child: Some(child),
            stdin,
            stderr,
            size: (w, h),
        })
    }

    /// Writes one frame. If ffmpeg has exited, the error carries its output.
    pub fn write(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
        if (w, h) != self.size {
            bail!(
                "frame size changed from {}x{} to {w}x{h}",
                self.size.0,
                self.size.1
            );
        }
        let stdin = self.stdin.as_mut().context("encoder closed")?;
        if let Err(e) = stdin.write_all(rgba) {
            // Most likely ffmpeg exited; its status and output say why.
            self.stdin = None;
            return Err(self
                .wait()
                .err()
                .unwrap_or_else(|| anyhow!("{} stopped reading frames: {e}", self.name)));
        }
        Ok(())
    }

    /// Ends the input and waits for ffmpeg to succeed.
    pub fn finish(mut self) -> Result<()> {
        self.stdin = None;
        self.wait()
    }

    fn wait(&mut self) -> Result<()> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let status = child.wait()?;
        let stderr = self
            .stderr
            .take()
            .map(|t| t.join().unwrap_or_default())
            .unwrap_or_default();
        if status.success() {
            Ok(())
        } else {
            Err(failure(&self.name, status, &stderr))
        }
    }
}

impl Drop for SegmentEncoder {
    fn drop(&mut self) {
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Joins segments (in order) into `out` without re-encoding, with the index
/// at the front for streaming.
pub fn concat(segments: &[PathBuf], list: &Path, out: &Path) -> Result<()> {
    let text: Vec<String> = segments
        .iter()
        .map(|s| format!("file '{}'", s.to_string_lossy().replace('\'', r"'\''")))
        .collect();
    std::fs::write(list, text.join("\n"))?;
    let args: Vec<String> = [
        "-nostdin",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
    ]
    .map(String::from)
    .into_iter()
    .chain([list.to_string_lossy().into_owned()])
    .chain(["-c", "copy", "-movflags", "+faststart", "-f", "mp4"].map(String::from))
    .chain([out.to_string_lossy().into_owned()])
    .collect();
    let mut child = spawn_ffmpeg(&args, Stdio::null())?;
    let stderr = drain(&mut child);
    let status = child.wait()?;
    let stderr = stderr.join().unwrap_or_default();
    if !status.success() {
        return Err(failure("ffmpeg concat", status, &stderr));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_match_bun_with_colour_tags_fixed() {
        let e = Encoding {
            fps: 60.0,
            crf: 14.0,
            vf: default_vf(1920),
        };
        let a = segment_args(&e, 3840, 2160, Path::new("/o/seg.mp4"));
        let s = a.join(" ");
        assert!(
            s.contains("-f rawvideo -pix_fmt rgba -s 3840x2160 -framerate 60 -i -"),
            "{s}"
        );
        assert!(s.contains("-c:v libx264 -preset slow -crf 14 -tune grain -x264-params aq-mode=3 -pix_fmt yuv420p"), "{s}");
        assert!(
            s.contains("-colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv"),
            "{s}"
        );
        assert!(e.vf.starts_with(
            "format=rgb48le,scale=1920:-2:flags=lanczos+accurate_rnd,\
             scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int:sws_dither=ed,format=yuv420p,"
        ));
        assert!(e.vf.contains("color_primaries=bt709:color_trc=bt709"));
        assert_eq!(a.last().unwrap(), "/o/seg.mp4");
    }
}
