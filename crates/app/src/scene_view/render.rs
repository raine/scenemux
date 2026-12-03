//! The Render popover and the job it starts: `scenemux video`, `stills` or
//! `build` in a child process, with its progress.

use std::io::{BufRead, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{ClickEvent, SharedString, div, px, relative};

use super::*;
use crate::theme::{Theme, text};
use crate::ui;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Kind {
    #[default]
    Video,
    Still,
    Html,
}

/// What part of the scene a video covers.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Span {
    #[default]
    Whole,
    Segment,
    Range,
}

/// A video's frame size. Frames are captured at 3840×2160 and scaled down
/// to the width.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Size {
    P720,
    #[default]
    P1080,
    K4,
}

impl Size {
    fn width(self) -> u32 {
        match self {
            Size::P720 => 1280,
            Size::P1080 => 1920,
            Size::K4 => 3840,
        }
    }
}

#[derive(Default)]
pub(super) struct Settings {
    pub kind: Kind,
    pub span: Span,
    /// 30 fps instead of the scene's rate.
    pub half_rate: bool,
    pub size: Size,
}

pub(super) struct Job {
    child: Arc<Mutex<Option<Child>>>,
    pub done: usize,
    pub total: usize,
    pub state: JobState,
    started: std::time::Instant,
    _task: Task<()>,
}

pub(super) enum JobState {
    Running,
    Done(PathBuf),
    Failed(String),
}

impl Job {
    pub fn running(&self) -> bool {
        matches!(self.state, JobState::Running)
    }

    /// "frame 722 / 1680 · 0:17 elapsed · about 0:23 left", once frames
    /// are counted.
    fn progress_text(&self) -> String {
        if self.total == 0 || self.done == 0 {
            return "Rendering…".into();
        }
        let mmss = |s: f64| {
            let s = s.max(0.0).round() as u64;
            format!("{}:{:02}", s / 60, s % 60)
        };
        let elapsed = self.started.elapsed().as_secs_f64();
        let left = elapsed * (self.total.saturating_sub(self.done)) as f64 / self.done as f64;
        format!(
            "frame {} / {} · {} elapsed · about {} left",
            self.done,
            self.total,
            mmss(elapsed),
            mmss(left + 0.99)
        )
    }

    /// The share done, while running.
    pub fn fraction(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            (self.done as f64 / self.total as f64).min(1.0)
        }
    }

    pub fn cancel(&self) {
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }
}

enum Line {
    Progress(usize, usize),
    Out(String),
    Exit(Result<(), String>),
}

/// A `done/total` progress line.
fn progress(line: &str) -> Option<(usize, usize)> {
    let (a, b) = line.split_once('/')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// The file a finished command printed last: `video` and `stills` print the
/// path, `build` the path and its size.
fn output_path(kind: Kind, line: &str) -> PathBuf {
    let path = match kind {
        Kind::Html => line.rsplit_once(": ").map_or(line, |(p, _)| p),
        _ => line,
    };
    PathBuf::from(path.trim())
}

/// Shows `path` in Finder, or the nearest folder above it that exists.
fn reveal(path: &Path) {
    if path.exists() {
        let _ = Command::new("open").arg("-R").arg(path).spawn();
    } else if let Some(dir) = path.ancestors().skip(1).find(|d| d.is_dir()) {
        let _ = Command::new("open").arg(dir).spawn();
    }
}

fn slug(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

impl SceneView {
    /// The video's file name without `.mp4`: the scene's `window.NAME`, or
    /// the scene file's name, as `scenemux video` picks it.
    fn video_name(&self) -> String {
        self.meta.as_ref().and_then(|m| m.name.clone()).unwrap_or_else(|| {
            self.scene.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
        })
    }

    /// The span a video renders: its start, end and a suffix for its name.
    fn render_span(&self) -> (f64, f64, Option<String>) {
        let (dur, t) = (self.meta.as_ref().map_or(0.0, |m| m.duration), self.current_t());
        match self.render.span {
            Span::Whole => (0.0, dur, None),
            Span::Segment => match self.segment_at(t) {
                Some(s) => (s.start, s.end, Some(slug(s.name()))),
                None => (0.0, dur, None),
            },
            Span::Range => match self.range {
                Some((a, b)) => {
                    let f = |t: f64| (t * self.fps()).round() as i64;
                    (a, b, Some(format!("f{}-f{}", f(a), f(b))))
                }
                None => (0.0, dur, None),
            },
        }
    }

    fn render_fps(&self) -> f64 {
        if self.render.half_rate { 30.0 } else { self.fps() }
    }

    /// The command line for the chosen render.
    fn render_args(&self) -> Vec<String> {
        let scene = self.scene.display().to_string();
        match self.render.kind {
            Kind::Video => {
                let (a, b, suffix) = self.render_span();
                let fps = self.render_fps();
                let mut args = vec!["video".into(), scene];
                if let Some(s) = suffix {
                    args.extend(["--name".into(), format!("{}-{s}", self.video_name())]);
                    args.extend(["--start".into(), notes::js_number(a)]);
                    args.extend(["--frames".into(), (((b - a) * fps).round() as usize).max(1).to_string()]);
                }
                if self.render.half_rate {
                    args.extend(["--fps".into(), "30".into()]);
                }
                if self.render.size != Size::default() {
                    args.extend(["--width".into(), self.render.size.width().to_string()]);
                }
                args
            }
            Kind::Still => vec!["stills".into(), scene, notes::js_number(round3(self.current_t()))],
            Kind::Html => vec!["build".into(), scene],
        }
    }

    pub(super) fn start_render(&mut self, cx: &mut Context<Self>) {
        if self.job.as_ref().is_some_and(Job::running) || self.meta.is_none() || self.render_blocked() {
            return;
        }
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                self.show_flash(&format!("Can't render: {e}"), cx);
                return;
            }
        };
        let kind = self.render.kind;
        let args = self.render_args();
        let total = match kind {
            Kind::Video => {
                let (a, b, _) = self.render_span();
                ((b - a) * self.render_fps()).round() as usize
            }
            _ => 0,
        };
        let child = Arc::new(Mutex::new(None));
        let (tx, mut rx) = mpsc::unbounded::<Line>();
        {
            let child = child.clone();
            let dir = self.scene.parent().map(PathBuf::from).unwrap_or_default();
            std::thread::spawn(move || {
                let spawned = Command::new(exe)
                    .args(&args)
                    .current_dir(dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn();
                let mut c = match spawned {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.unbounded_send(Line::Exit(Err(e.to_string())));
                        return;
                    }
                };
                let (out, mut err) = (c.stdout.take(), c.stderr.take());
                *child.lock().unwrap() = Some(c);
                for line in out.into_iter().flat_map(|o| BufReader::new(o).lines().map_while(Result::ok)) {
                    let msg = match progress(&line) {
                        Some((d, t)) => Line::Progress(d, t),
                        None => Line::Out(line),
                    };
                    let _ = tx.unbounded_send(msg);
                }
                let mut stderr = String::new();
                if let Some(e) = err.as_mut() {
                    let _ = e.read_to_string(&mut stderr);
                }
                let status = child.lock().unwrap().take().map(|mut c| c.wait());
                let result = match status {
                    Some(Ok(s)) if s.success() => Ok(()),
                    Some(Ok(_)) | None => Err(stderr
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("The render stopped")
                        .trim_start_matches("Error: ")
                        .to_string()),
                    Some(Err(e)) => Err(e.to_string()),
                };
                let _ = tx.unbounded_send(Line::Exit(result));
            });
        }
        let task = cx.spawn(async move |this, cx| {
            let mut last = String::new();
            while let Some(line) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    let Some(job) = this.job.as_mut() else { return };
                    match line {
                        Line::Progress(d, t) => {
                            job.done = d;
                            job.total = t;
                        }
                        Line::Out(l) => last = l,
                        Line::Exit(Ok(())) => job.state = JobState::Done(output_path(kind, &last)),
                        Line::Exit(Err(e)) => job.state = JobState::Failed(e),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        self.job = Some(Job {
            child,
            done: 0,
            total,
            state: JobState::Running,
            started: std::time::Instant::now(),
            _task: task,
        });
        cx.notify();
    }

    /// Whether a render would use a scene file that failed to load: renders
    /// wait until the scene loads again.
    pub(super) fn render_blocked(&self) -> bool {
        self.reload.last_failure().is_some() && !self.job.as_ref().is_some_and(Job::running)
    }

    /// The title bar's Render button, with the job's progress while it runs.
    pub(super) fn render_button(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let blocked = self.render_blocked();
        let label = match self.job.as_ref().map(|j| (&j.state, j.fraction())) {
            Some((JobState::Running, f)) if self.job.as_ref().is_some_and(|j| j.total > 0) => {
                format!("Rendering {}%", (f * 100.0).round())
            }
            Some((JobState::Running, _)) => "Rendering…".into(),
            Some((JobState::Done(_), _)) => "Rendered".into(),
            Some((JobState::Failed(_), _)) => "Render failed".into(),
            None => "Render".into(),
        };
        let icon = match self.job.as_ref().map(|j| &j.state) {
            Some(JobState::Done(_)) => ui::icon("check", 13., t.ok),
            Some(JobState::Failed(_)) => ui::icon("warn", 13., t.err),
            _ => ui::icon("export", 13., t.tx2),
        };
        let button = ui::btn("renderbtn", t)
            .px(px(9.))
            .gap(px(6.))
            .text_size(text::control())
            .child(icon)
            .child(label);
        let button = if blocked {
            button.opacity(0.5).cursor_default()
        } else {
            button
                .tooltip(ui::tip("Render  ⌘E"))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_pop(Pop::Render, cx)))
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .when(blocked, |d| {
                d.child(div().text_size(text::meta()).text_color(t.tx3).child("Fix the reload error first"))
            })
            .child(button)
    }

    pub(super) fn cancel_render(&mut self, cx: &mut Context<Self>) {
        if let Some(j) = self.job.take() {
            j.cancel();
        }
        cx.notify();
    }

    pub(super) fn render_pop_render(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let s = &self.render;
        let fps = self.fps();
        let dur = self.meta.as_ref().map_or(0.0, |m| m.duration);
        let now = self.current_t();
        let seg = self.segment_at(now);
        let frames = |a: f64, b: f64| ((b - a) * fps).round() as i64;
        let label = |s: &'static str| {
            div()
                .mt(px(10.))
                .mb(px(5.))
                .text_size(px(11.))
                .text_color(t.tx3)
                .child(s.to_uppercase())
        };
        let seg_ctrl = |items: Vec<(SharedString, String, bool, Box<dyn Fn(&mut SceneView)>)>| {
            let mut row = ui::segmented(t, 26.).w_full().bg(t.panel);
            for (id, name, on, act) in items {
                row = row.child(ui::seg_item(id, name, on, false, t).flex_1().on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        act(this);
                        cx.notify();
                    },
                )));
            }
            row
        };
        let choice = |id: &'static str, name: String, meta: String, on: bool, span: Span| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(28.))
                .px(px(8.))
                .rounded(px(6.))
                .text_size(px(12.5))
                .hover(move |st| st.bg(t.raise2))
                .child(ui::icon("check", 12., if on { t.accent } else { gpui::transparent_black() }))
                .child(name)
                .child(div().flex_1())
                .child(div().text_size(text::meta()).text_color(t.tx3).child(meta))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.render.span = span;
                    cx.notify();
                }))
        };
        let mut body = div()
            .flex()
            .flex_col()
            .child(seg_ctrl(vec![
                ("rk-v".into(), "Video · MP4".into(), s.kind == Kind::Video, Box::new(|w| w.render.kind = Kind::Video)),
                ("rk-s".into(), "Still · PNG".into(), s.kind == Kind::Still, Box::new(|w| w.render.kind = Kind::Still)),
                ("rk-h".into(), "Single-file HTML".into(), s.kind == Kind::Html, Box::new(|w| w.render.kind = Kind::Html)),
            ]));
        match s.kind {
            Kind::Video => {
                body = body
                    .child(label("Range"))
                    .children(self.range.map(|(a, b)| {
                        choice(
                            "rs-range",
                            "Selected range".into(),
                            format!("{}–{} · {} f", notes::tc(a), notes::tc(b), frames(a, b)),
                            s.span == Span::Range,
                            Span::Range,
                        )
                    }))
                    .child(choice(
                        "rs-whole",
                        "Whole scene".into(),
                        format!("{} · {} f", notes::tc(dur), frames(0.0, dur)),
                        s.span == Span::Whole,
                        Span::Whole,
                    ))
                    .children(seg.map(|g| {
                        choice(
                            "rs-seg",
                            "Current segment".into(),
                            format!("{} · {} f", g.name(), frames(g.start, g.end)),
                            s.span == Span::Segment,
                            Span::Segment,
                        )
                    }))
                    .child(label("Frame rate"))
                    .child(seg_ctrl(vec![
                        ("rf-30".into(), "30 fps".into(), s.half_rate, Box::new(|w| w.render.half_rate = true)),
                        (
                            "rf-s".into(),
                            format!("{} fps · scene", notes::js_number(fps)),
                            !s.half_rate,
                            Box::new(|w| w.render.half_rate = false),
                        ),
                    ]))
                    .child(label("Size"))
                    .child(seg_ctrl(
                        [(Size::P720, "720p"), (Size::P1080, "1080p"), (Size::K4, "4K")]
                            .into_iter()
                            .map(|(size, name)| {
                                let act: Box<dyn Fn(&mut SceneView)> = Box::new(move |w| w.render.size = size);
                                (SharedString::from(format!("rz-{}", size.width())), name.to_string(), s.size == size, act)
                            })
                            .collect(),
                    ));
            }
            Kind::Still => {
                body = body.child(label("Frame")).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(8.))
                        .text_size(px(12.5))
                        .child(ui::icon("check", 12., t.accent))
                        .child(format!("Frame {}", notes::tc(now)))
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(text::meta())
                                .text_color(t.tx3)
                                .child(format!("f{} · the playhead", (now * fps).round() as i64)),
                        ),
                );
            }
            Kind::Html => {
                body = body.child(
                    div()
                        .mt(px(10.))
                        .px(px(2.))
                        .text_size(text::meta())
                        .text_color(t.tx2)
                        .child("One self-contained page with the whole scene. No range or frame rate to choose."),
                );
            }
        }
        let out = match s.kind {
            Kind::Video => {
                let (_, _, suffix) = self.render_span();
                let name = self.video_name();
                match suffix {
                    Some(x) => format!("out/{name}-{x}.mp4"),
                    None => format!("out/{name}.mp4"),
                }
            }
            Kind::Still => format!("out/still-{}.png", notes::js_number(round3(now))),
            Kind::Html => {
                let stem = self.scene.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                format!("out/{stem}.html")
            }
        };
        // The command writes `out` beside the scene.
        let full = self.scene.parent().map(|d| d.join(&out)).unwrap_or_else(|| PathBuf::from(&out));
        let (dir, file) = match (full.parent(), full.file_name()) {
            (Some(d), Some(f)) => (format!("{}/", crate::shell::tilde(d)), f.to_string_lossy().to_string()),
            _ => (String::new(), out.clone()),
        };
        body = body.child(label("Output")).child(
            div()
                .id("rout")
                .tooltip(ui::tip("Show in Finder"))
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(28.))
                .px(px(9.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.line)
                .bg(t.panel)
                .cursor_pointer()
                .font_family(self.mono.clone())
                .text_size(px(11.5))
                .text_color(t.tx2)
                .child(ui::icon("folder", 12., t.tx3))
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .child(div().min_w_0().truncate().text_color(t.tx3).child(dir))
                        .child(div().flex_none().child(file)),
                )
                .on_click(move |_, _, _| reveal(&full)),
        );
        let locked = self.job.as_ref().is_some_and(Job::running);
        let body = div().child(body.when(locked, |d| d.opacity(0.45)));
        let foot = match &self.job {
            None => div().child(
                ui::primary("rgo", t)
                    .w_full()
                    .gap(px(6.))
                    .child("Render")
                    .child(ui::keycap_on_fill("⌘↵"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_render(cx))),
            ),
            Some(j) => match &j.state {
                JobState::Running => div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(6.))
                            .mt(px(6.))
                            .mb(px(8.))
                            .rounded(px(3.))
                            .bg(t.line)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(j.fraction() as f32)).bg(t.accent)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(text::meta())
                            .child(div().text_color(t.tx2).child(j.progress_text()))
                            .child(div().flex_1())
                            .child(ui::ghost("rcancel", t).h(px(22.)).text_size(text::meta()).child("Cancel").on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_render(cx)),
                            )),
                    ),
                JobState::Done(path) => {
                    let p = path.clone();
                    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(text::meta())
                        .text_color(t.ok)
                        .child(ui::icon("check", 13., t.ok))
                        .child(div().min_w_0().truncate().text_color(t.tx).child(name))
                        .child(div().flex_1())
                        .child(ui::btn_sm("rreveal", t).child("Reveal in Finder").on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                let _ = Command::new("open").arg("-R").arg(&p).spawn();
                                this.job = None;
                                cx.notify();
                            },
                        )))
                }
                JobState::Failed(e) => div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .text_size(text::meta())
                    .child(ui::icon("warn", 13., t.err))
                    .child(div().flex_1().min_w_0().text_color(t.err).child(e.clone()))
                    .child(ui::btn_sm("rretry", t).child("Again").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.job = None;
                            this.start_render(cx);
                        },
                    ))),
            },
        };
        body.child(div().mt(px(14.)).child(foot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_progress_and_paths() {
        assert_eq!(progress("120/450"), Some((120, 450)));
        assert_eq!(progress("/a/b/out/s.mp4"), None);
        assert_eq!(output_path(Kind::Video, "/r/out/s.mp4"), PathBuf::from("/r/out/s.mp4"));
        assert_eq!(output_path(Kind::Html, "/r/out/s.html: 1.2 MB"), PathBuf::from("/r/out/s.html"));
        assert_eq!(slug("01 · Type it"), "01-type-it");
    }
}
