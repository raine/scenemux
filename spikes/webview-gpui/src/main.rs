//! Spike 0A: a WKWebView showing a scenemux scene inside a GPUI window.
//!
//! GPUI draws the chrome (timeline, side panel, text field); the webview
//! shows a host page that owns the scene iframe, the playback clock and the
//! annotation marks. See README.md.

mod selftest;
mod server;
mod text_input;
mod webview;

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, WindowBounds, WindowKind,
    WindowOptions, actions, anchored, canvas, deferred, div, point, px, rgb, size,
};
use serde_json::{Value, json};

use text_input::TextInput;
use webview::WebView;

actions!(
    player,
    [TogglePlay, StepBack, StepFwd, StepBackSec, StepFwdSec, Reload, SwapWebview, Fullscreen, Blur, Quit]
);

pub fn epoch_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() * 1000.
}

/// A rectangle in the scene's 1920×1080 frame.
#[derive(Clone, Copy, Debug)]
pub struct SceneRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub struct Args {
    pub root: PathBuf,
    pub scene: String,
    pub selftest: Option<String>,
    pub float: bool,
}

pub struct Player {
    focus: FocusHandle,
    pub input: Entity<TextInput>,
    pub web: Rc<WebView>,
    /// A second webview loading for a webview swap.
    pub candidate: Option<Rc<WebView>>,
    next_id: usize,
    base_url: String,
    tx: async_channel::Sender<(usize, String)>,
    pub slot: Rc<Cell<Bounds<Pixels>>>,
    timeline: Rc<Cell<Bounds<Pixels>>>,
    pub duration: f64,
    pub fps: f64,
    segments: Vec<(String, f64, f64)>,
    pub t: f64,
    pub playing: bool,
    t_at: Instant,
    speed: f64,
    log: VecDeque<String>,
    pub errors: Vec<Value>,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    pub marks: Vec<SceneRect>,
    popover: bool,
    popup: Option<gpui::WindowHandle<Popup>>,
    scrubbing: bool,
    pub waiters: Vec<(String, async_channel::Sender<Value>)>,
    pub seeks: HashMap<u64, Instant>,
    pub rust_timer: Option<Task<()>>,
    pub ready_gen: u64,
    pub keys: VecDeque<String>,
}

impl Player {
    fn new(args: &Args, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<(usize, String)>();
        let port = server::start(args.root.clone());
        let base_url = format!("http://127.0.0.1:{port}/__host.html?scene={}", args.scene);
        let web = Rc::new(WebView::new(window, 0, &base_url, tx.clone()));
        cx.spawn_in(window, async move |this, cx| {
            while let Ok((id, msg)) = rx.recv().await {
                let Ok(v) = serde_json::from_str::<Value>(&msg) else { continue };
                if this.update_in(cx, |p, window, cx| p.on_message(id, v, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.observe_keystrokes(move |p, ev, _, cx| {
            p.keys.push_front(ev.keystroke.unparse(gpui::OperatingSystem::Mac));
            p.keys.truncate(6);
            cx.notify();
        })
        .detach();
        Player {
            focus: cx.focus_handle(),
            input: cx.new(|cx| TextInput::new("GPUI text field: type here", cx)),
            web,
            candidate: None,
            next_id: 1,
            base_url,
            tx,
            slot: Rc::new(Cell::new(Bounds::default())),
            timeline: Rc::new(Cell::new(Bounds::default())),
            duration: 0.,
            fps: 60.,
            segments: vec![],
            t: 0.,
            playing: false,
            t_at: Instant::now(),
            speed: 1.,
            log: VecDeque::new(),
            errors: vec![],
            drag: None,
            marks: vec![],
            popover: false,
            popup: None,
            scrubbing: false,
            waiters: vec![],
            seeks: HashMap::new(),
            rust_timer: None,
            ready_gen: 0,
            keys: VecDeque::new(),
        }
    }

    pub fn log(&mut self, s: impl Into<String>) {
        let s = s.into();
        println!("{s}");
        self.log.push_front(s);
        self.log.truncate(200);
    }

    /// Resolves with the next message of type `kind`.
    pub fn wait(&mut self, kind: &str) -> async_channel::Receiver<Value> {
        let (tx, rx) = async_channel::bounded(1);
        self.waiters.push((kind.to_string(), tx));
        rx
    }

    fn on_message(&mut self, id: usize, v: Value, window: &mut Window, cx: &mut Context<Self>) {
        let kind = v["type"].as_str().unwrap_or("").to_string();
        // Messages from a webview being swapped in only matter for the swap.
        if id != self.web.id {
            if self.candidate.as_ref().is_some_and(|c| c.id == id) {
                self.on_candidate_message(&kind, &v, cx);
            }
            return;
        }
        match kind.as_str() {
            "t" => {
                self.t = v["t"].as_f64().unwrap_or(0.);
                self.playing = v["playing"].as_bool().unwrap_or(false);
                self.speed = v["speed"].as_f64().unwrap_or(1.);
                self.t_at = Instant::now();
            }
            "ready" => {
                self.duration = v["duration"].as_f64().unwrap_or(0.);
                self.fps = v["fps"].as_f64().unwrap_or(60.);
                self.ready_gen = v["gen"].as_u64().unwrap_or(0);
                self.segments = v["segments"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|s| {
                                (
                                    s["label"].as_str().or(s["id"].as_str()).unwrap_or("").to_string(),
                                    s["start"].as_f64().unwrap_or(0.),
                                    s["end"].as_f64().unwrap_or(0.),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.log(format!(
                    "ready gen={} duration={} fps={} readyMs={} swapMs={}",
                    v["gen"], v["duration"], v["fps"], v["readyMs"], v["swapMs"]
                ));
                // Marks are per scene load; re-send so the host page keeps them.
                self.send_marks(false);
            }
            "error" => {
                self.log(format!(
                    "ERROR {} gen={} t={} line={} : {}",
                    v["kind"].as_str().unwrap_or(""),
                    v["gen"],
                    v["t"],
                    v["line"],
                    v["message"].as_str().unwrap_or("")
                ));
                self.errors.push(v.clone());
            }
            "seeked" => {
                let id = v["id"].as_u64().unwrap_or(0);
                if let Some(at) = self.seeks.remove(&id) {
                    let rtt = at.elapsed().as_secs_f64() * 1000.;
                    let mut v = v.clone();
                    v["rtt"] = json!(rtt);
                    self.resolve("seeked", v);
                    return;
                }
            }
            "layout" | "hello" | "swapped" | "bench" | "marks" | "pong" => {
                if kind != "pong" && kind != "marks" {
                    self.log(format!("{kind} {v}"));
                }
            }
            _ => {}
        }
        self.resolve(&kind, v);
        let _ = window;
        cx.notify();
    }

    fn resolve(&mut self, kind: &str, v: Value) {
        if let Some(i) = self.waiters.iter().position(|(k, _)| k == kind) {
            let (_, tx) = self.waiters.remove(i);
            let _ = tx.try_send(v);
        }
    }

    /// Webview swap: the candidate is a whole second webview; once its
    /// scene is ready and seeked to the held frame, it replaces the old one.
    fn on_candidate_message(&mut self, kind: &str, v: &Value, cx: &mut Context<Self>) {
        let Some(c) = self.candidate.clone() else { return };
        match kind {
            "ready" => {
                let t = self.current_t();
                c.eval(&format!("host.seek({t}, 0, {})", epoch_ms()));
                if self.playing {
                    c.eval("host.play()");
                }
            }
            "seeked" => {
                // Shown now, behind the old one until the old one goes.
                let old = std::mem::replace(&mut self.web, c);
                self.candidate = None;
                self.web.set_alpha(1.);
                if let Some(b) = Some(self.slot.get()) {
                    self.web.set_frame(b);
                }
                drop(old);
                self.log("webview swap: swapped".to_string());
                self.send_marks(false);
                self.resolve("webview-swapped", json!({}));
                cx.notify();
            }
            "error" => self.log(format!("candidate error {v}")),
            _ => {}
        }
    }

    pub fn swap_webview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_id;
        self.next_id += 1;
        let url = format!("{}&t={}", self.base_url, self.current_t());
        let c = Rc::new(WebView::new(window, id, &url, self.tx.clone()));
        // Laid out but invisible until it has drawn the held frame.
        c.set_alpha(0.);
        c.set_frame(self.slot.get());
        // Below the current webview, so the old frame stays on top meanwhile.
        self.web.bring_to_front();
        self.candidate = Some(c);
        self.log("webview swap: loading second webview".to_string());
        cx.notify();
    }

    /// The playhead time, extrapolated between the page's reports.
    pub fn current_t(&self) -> f64 {
        if self.playing && self.duration > 0. {
            let t = self.t + self.t_at.elapsed().as_secs_f64() * self.speed;
            t % self.duration
        } else {
            self.t
        }
    }

    pub fn seek(&mut self, t: f64) -> u64 {
        let id = rand_id();
        self.seeks.insert(id, Instant::now());
        self.t = t;
        self.t_at = Instant::now();
        self.web.eval(&format!("host.seek({t}, {id}, {})", epoch_ms()));
        id
    }

    fn toggle_play(&mut self, _: &TogglePlay, _: &mut Window, cx: &mut Context<Self>) {
        self.web.eval("host.toggle()");
        self.log("key: toggle play");
        cx.notify();
    }
    fn step(&mut self, frames: f64) {
        self.web.eval(&format!("host.step({frames})"));
    }
    fn step_back(&mut self, _: &StepBack, _: &mut Window, _: &mut Context<Self>) {
        self.step(-1.);
    }
    fn step_fwd(&mut self, _: &StepFwd, _: &mut Window, _: &mut Context<Self>) {
        self.step(1.);
    }
    fn step_back_sec(&mut self, _: &StepBackSec, _: &mut Window, _: &mut Context<Self>) {
        self.step(-self.fps);
    }
    fn step_fwd_sec(&mut self, _: &StepFwdSec, _: &mut Window, _: &mut Context<Self>) {
        self.step(self.fps);
    }
    fn reload(&mut self, _: &Reload, _: &mut Window, _: &mut Context<Self>) {
        self.web.eval("host.reload()");
    }
    fn swap(&mut self, _: &SwapWebview, window: &mut Window, cx: &mut Context<Self>) {
        self.swap_webview(window, cx);
    }
    fn fullscreen(&mut self, _: &Fullscreen, window: &mut Window, _: &mut Context<Self>) {
        window.toggle_fullscreen();
    }
    fn blur(&mut self, _: &Blur, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
    }

    /// Window coordinates to the scene's 1920×1080 frame, using the same
    /// contain-fit the host page applies inside the webview.
    pub fn to_scene(&self, p: Point<Pixels>) -> (f64, f64) {
        let b = self.slot.get();
        let (w, h) = (f64::from(b.size.width), f64::from(b.size.height));
        let k = (w / 1920.).min(h / 1080.);
        let (ox, oy) = ((w - 1920. * k) / 2., (h - 1080. * k) / 2.);
        let x = (f64::from(p.x) - f64::from(b.origin.x) - ox) / k;
        let y = (f64::from(p.y) - f64::from(b.origin.y) - oy) / k;
        (x.clamp(0., 1920.), y.clamp(0., 1080.))
    }

    /// The scene rect's on-screen box, in window coordinates.
    pub fn from_scene(&self, r: SceneRect) -> (f64, f64, f64, f64) {
        let b = self.slot.get();
        let (w, h) = (f64::from(b.size.width), f64::from(b.size.height));
        let k = (w / 1920.).min(h / 1080.);
        let (ox, oy) = ((w - 1920. * k) / 2., (h - 1080. * k) / 2.);
        (f64::from(b.origin.x) + ox + r.x * k, f64::from(b.origin.y) + oy + r.y * k, r.w * k, r.h * k)
    }

    fn drag_rect(&self) -> Option<SceneRect> {
        let (a, b) = self.drag?;
        let (ax, ay) = self.to_scene(a);
        let (bx, by) = self.to_scene(b);
        Some(SceneRect { x: ax.min(bx).round(), y: ay.min(by).round(), w: (ax - bx).abs().round(), h: (ay - by).abs().round() })
    }

    pub fn send_marks(&self, with_live: bool) {
        let mut list: Vec<Value> = self.marks.iter().map(|m| json!({"x": m.x, "y": m.y, "w": m.w, "h": m.h})).collect();
        if with_live && let Some(r) = self.drag_rect() {
            list.push(json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h, "live": true}));
        }
        self.web.eval(&format!("host.marks({})", Value::Array(list)));
    }

    fn scrub_to(&mut self, x: Pixels) {
        let b = self.timeline.get();
        if b.size.width <= px(0.) || self.duration <= 0. {
            return;
        }
        let f = (f64::from(x - b.origin.x) / f64::from(b.size.width)).clamp(0., 1.);
        let t = (f * self.duration * self.fps).round() / self.fps;
        self.web.eval(&format!("host.pause(); host.seek({t})"));
        self.t = t;
        self.playing = false;
    }

    pub fn set_popover(&mut self, on: bool) {
        self.popover = on;
    }

    pub fn open_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.popup.take() {
            let _ = p.update(cx, |_, window, _| window.remove_window());
            return;
        }
        let wb = window.bounds();
        let slot = self.slot.get();
        let origin = wb.origin + slot.origin + point(px(40.), px(40.));
        let bounds = Bounds::new(origin, size(px(300.), px(140.)));
        let handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    focus: false,
                    show: true,
                    kind: WindowKind::PopUp,
                    is_movable: false,
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Popup),
            )
            .ok();
        self.popup = handle;
        self.log("opened popup window over the scene");
    }
}

fn rand_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

pub struct Popup;
impl Render for Popup {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0x2b6cb0))
            .text_color(rgb(0xffffff))
            .p_3()
            .child("Separate GPUI window (WindowKind::PopUp) over the scene")
    }
}

impl Focusable for Player {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x2a2e38))
        .hover(|s| s.bg(rgb(0x3a3f4b)))
        .cursor_pointer()
        .child(label)
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let slot = self.slot.clone();
        let timeline_cell = self.timeline.clone();
        let webs: Vec<Rc<WebView>> = std::iter::once(self.web.clone()).chain(self.candidate.clone()).collect();
        let t = self.current_t();
        if self.playing {
            window.request_animation_frame();
        }
        let frame = (t * self.fps).round() as i64;
        let (fx, fy, fw, fh) = self.web.frame_in_window();
        let sb = self.slot.get();
        let scale = window.scale_factor();

        // The scene slot: GPUI lays it out, the webview follows its bounds.
        let scene_slot = div()
            .id("slot")
            .flex_1()
            .relative()
            .m_3()
            .bg(rgb(0xff00ff))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, e: &MouseDownEvent, window, cx| {
                    window.focus(&p.focus, cx);
                    p.drag = Some((e.position, e.position));
                    p.send_marks(true);
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        // WebKit sizes its content in whole points; snap
                        // outward so a fractional GPUI layout never leaves
                        // an uncovered sliver.
                        let bounds = webview::snap_out(bounds);
                        slot.set(bounds);
                        for w in &webs {
                            w.set_frame(bounds);
                        }
                    },
                    move |_, _, window, _| {
                        let this2 = this.clone();
                        window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                            if phase != gpui::DispatchPhase::Bubble {
                                return;
                            }
                            this2.update(cx, |p, cx| {
                                if p.scrubbing && e.pressed_button == Some(MouseButton::Left) {
                                    p.scrub_to(e.position.x);
                                    cx.notify();
                                } else if let Some((a, _)) = p.drag
                                    && e.pressed_button == Some(MouseButton::Left)
                                {
                                    p.drag = Some((a, e.position));
                                    p.send_marks(true);
                                }
                            });
                        });
                        let this3 = this.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase != gpui::DispatchPhase::Bubble {
                                return;
                            }
                            this3.update(cx, |p, cx| {
                                p.scrubbing = false;
                                if let Some(r) = p.drag_rect() {
                                    p.drag = None;
                                    if r.w >= 8. || r.h >= 8. {
                                        p.marks.push(r);
                                        p.log(format!("mark {} at scene x={} y={} w={} h={}", p.marks.len(), r.x, r.y, r.w, r.h));
                                    }
                                    p.send_marks(false);
                                    cx.notify();
                                }
                            });
                        });
                    },
                )
                .absolute()
                .size_full(),
            );

        // Timeline: segments, progress and the playhead.
        let dur = self.duration.max(0.001);
        let mut track = div()
            .id("track")
            .relative()
            .h(px(28.))
            .w_full()
            .bg(rgb(0x1b1e26))
            .rounded_md()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, e: &MouseDownEvent, window, cx| {
                    window.focus(&p.focus, cx);
                    p.scrubbing = true;
                    p.scrub_to(e.position.x);
                    cx.notify();
                }),
            )
            .child(
                canvas(move |b, _, _| timeline_cell.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            );
        for (label, s, e) in &self.segments {
            track = track.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(gpui::relative((*s / dur) as f32))
                    .w(gpui::relative(((*e - *s) / dur) as f32))
                    .border_r_1()
                    .border_color(rgb(0x0b0c10))
                    .px_2()
                    .text_xs()
                    .text_color(rgb(0x8b90a0))
                    .child(SharedString::from(label.clone())),
            );
        }
        track = track
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(gpui::relative((t / dur).clamp(0., 1.) as f32))
                    .bg(gpui::rgba(0x5b9dff26)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(-3.))
                    .bottom(px(-3.))
                    .w(px(2.))
                    .left(gpui::relative((t / dur).clamp(0., 1.) as f32))
                    .bg(rgb(0x5b9dff)),
            );

        let popover = self.popover.then(|| {
            let b = self.slot.get();
            let at = point(b.origin.x + b.size.width - px(240.), b.origin.y + px(30.));
            deferred(
                anchored().position(at).child(
                    div()
                        .w(px(260.))
                        .h(px(130.))
                        .p_3()
                        .bg(rgb(0xf6c343))
                        .text_color(rgb(0x000000))
                        .rounded_md()
                        .child("GPUI popover (deferred + anchored), half over the scene"),
                ),
            )
            .with_priority(1)
        });

        let status = vec![
            format!("t {:.3}  frame {}  {}", t, frame, if self.playing { "playing" } else { "paused" }),
            format!(
                "slot {:.0},{:.0} {:.0}×{:.0}",
                f64::from(sb.origin.x),
                f64::from(sb.origin.y),
                f64::from(sb.size.width),
                f64::from(sb.size.height)
            ),
            format!("webview frame {fx:.0},{fy:.0} {fw:.0}×{fh:.0}  scale {scale}"),
            format!(
                "first responder: {}{}",
                self.web.first_responder_class(),
                if self.web.is_first_responder() { " (webview!)" } else { "" }
            ),
            format!("keys: {}", self.keys.iter().cloned().collect::<Vec<_>>().join(" ")),
            format!("errors: {}  marks: {}", self.errors.len(), self.marks.len()),
            format!("text field: {:?}", self.input.read(cx).content),
        ];

        div()
            .id("root")
            .key_context("Player")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::toggle_play))
            .on_action(cx.listener(Self::step_back))
            .on_action(cx.listener(Self::step_fwd))
            .on_action(cx.listener(Self::step_back_sec))
            .on_action(cx.listener(Self::step_fwd_sec))
            .on_action(cx.listener(Self::reload))
            .on_action(cx.listener(Self::swap))
            .on_action(cx.listener(Self::fullscreen))
            .on_action(cx.listener(Self::blur))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0b0c10))
            .text_color(rgb(0xe6e8ee))
            .text_sm()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(scene_slot)
                    .child(
                        div()
                            .w(px(360.))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_3()
                            .bg(rgb(0x121419))
                            .child(div().mt(px(24.)).text_xs().text_color(rgb(0x8b90a0)).child("Notes"))
                            .child(
                                div()
                                    .bg(rgb(0x0b0c10))
                                    .border_1()
                                    .border_color(rgb(0x2e323d))
                                    .rounded_md()
                                    .p_1()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|p, _, window, cx| {
                                            let h = p.input.focus_handle(cx);
                                            window.focus(&h, cx);
                                        }),
                                    )
                                    .child(self.input.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(button("pop", "Popover").on_click(cx.listener(|p, _, _, cx| {
                                        p.popover = !p.popover;
                                        cx.notify();
                                    })))
                                    .child(button("popwin", "Popup window").on_click(cx.listener(
                                        |p, _, window, cx| p.open_popup(window, cx),
                                    )))
                                    .child(button("reload", "Reload (R)").on_click(cx.listener(|p, _, _, _| {
                                        p.web.eval("host.reload()")
                                    })))
                                    .child(button("swapwv", "Webview swap (W)").on_click(cx.listener(
                                        |p, _, window, cx| p.swap_webview(window, cx),
                                    )))
                                    .child(button("fs", "Full screen (F)").on_click(cx.listener(
                                        |_, _, window, _| window.toggle_fullscreen(),
                                    )))
                                    .child(button("clear", "Clear marks").on_click(cx.listener(|p, _, _, cx| {
                                        p.marks.clear();
                                        p.send_marks(false);
                                        cx.notify();
                                    }))),
                            )
                            .children(status.into_iter().map(|s| div().text_xs().child(s)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .text_xs()
                                    .text_color(rgb(0x8b90a0))
                                    .children(self.log.iter().take(30).map(|l| div().child(l.clone()))),
                            ),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .py_3()
                    .bg(rgb(0x121419))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(track)
                    .child(div().text_xs().text_color(rgb(0x8b90a0)).child(
                        "space play · ←/→ frame · ⇧←/→ second · R reload · W webview swap · F full screen · drag over the scene to mark · esc leaves the text field",
                    )),
            )
            .children(popover)
    }
}

fn parse_args() -> Args {
    let mut scene_path: Option<PathBuf> = None;
    let mut selftest = None;
    let mut float = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--selftest" => selftest = Some(it.next().unwrap_or_else(|| "all".into())),
            "--float" => float = true,
            "--webview-events" => webview::PASS_THROUGH.store(false, std::sync::atomic::Ordering::Relaxed),
            _ => scene_path = Some(PathBuf::from(a)),
        }
    }
    let scene_path = scene_path
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../template/scene.html"));
    let scene_path = scene_path.canonicalize().expect("scene file");
    let root = scene_path.parent().unwrap().to_path_buf();
    let scene = scene_path.file_name().unwrap().to_string_lossy().into_owned();
    Args { root, scene, selftest, float }
}

fn main() {
    let args = parse_args();
    gpui_platform::application().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        let ctx = Some("Player && !TextInput");
        cx.bind_keys([
            KeyBinding::new("space", TogglePlay, ctx),
            KeyBinding::new("left", StepBack, ctx),
            KeyBinding::new("right", StepFwd, ctx),
            KeyBinding::new("shift-left", StepBackSec, ctx),
            KeyBinding::new("shift-right", StepFwdSec, ctx),
            KeyBinding::new("r", Reload, ctx),
            KeyBinding::new("w", SwapWebview, ctx),
            KeyBinding::new("f", Fullscreen, ctx),
            KeyBinding::new("escape", Blur, Some("TextInput")),
            KeyBinding::new("cmd-q", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        // Top-right of the primary display, out of the way of other work.
        let display = cx.primary_display().map(|d| d.bounds()).unwrap_or_default();
        let bounds = Bounds::new(
            point(display.origin.x + display.size.width - px(1420.), display.origin.y + px(40.)),
            size(px(1400.), px(860.)),
        );
        let selftest = args.selftest.clone();
        let float = args.float;
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("scenemux spike 0A".into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(px(12.), px(12.))),
                    }),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| Player::new(&args, window, cx)),
            )
            .unwrap();
        window
            .update(cx, |p, window, cx| {
                window.focus(&p.focus, cx);
                cx.activate(true);
                if float {
                    webview::float_window(window);
                }
                if let Some(which) = selftest {
                    selftest::run(which, window, cx);
                }
            })
            .unwrap();
        let _ = Duration::ZERO;
    });
}
