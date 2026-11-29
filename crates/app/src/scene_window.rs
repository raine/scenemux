//! One scene's window: the scene in a webview, the timeline and controls
//! below it, and the notes column beside.
//!
//! The host page in the webview plays the scene and reports its time; this
//! view sends it commands, extrapolates the playhead between reports, runs
//! live reload as generations ([`Reload`]), and collects annotations.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine::scene::Served;
use engine::server::{LoadId, SceneServer};
use gpui::prelude::*;
use gpui::{
    App, Bounds, ClickEvent, ClipboardItem, Context, CursorStyle, Entity, FocusHandle, Focusable,
    KeyContext, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels,
    Point, SharedString, Subscription, Task, Window, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, actions, canvas, div, img, point, px, relative, rgb, rgba, size, svg,
};
use serde_json::{Value, json};

use crate::assets::icon;
use crate::chat::feed::{self, Feed};
use crate::chat::frame::SceneInfo;
use crate::chat::host::{self as chat_host, FrameQuery, Host, Shown};
use crate::chat::record::{Backend, ChatRecord};
use crate::chat::view::{ChatPanel, PanelEvent};
use crate::errors::{self, ErrorLog, SceneError};
use crate::geometry::{PAD, Region, ViewRect, snap_out};
use crate::host::{self, CAPTURE_JS, HOST_PATH};
use crate::notes::{self, Annotation, Shot, ShotStatus, clock, round3};
use crate::reload::{Failed, PAGE_TIMEOUT, Poll, Ready, Reload};
use crate::state::{ProjectState, SPEEDS};
use crate::store::Store;
use crate::text_input::TextInput;
use crate::watch::Watch;
use crate::webview::WebView;
use crate::{capture, help};

actions!(
    scenemux,
    [
        TogglePlay,
        StepBack,
        StepFwd,
        StepBackSec,
        StepFwdSec,
        PrevSegment,
        NextSegment,
        ToggleLoop,
        GoToStart,
        ToggleHelp,
        Annotate,
        ToggleNotes,
        Cancel,
        TimeOnly,
        CopyNote,
        AddNote,
        AttachNote,
        ReloadScene,
        CloseWindow,
        ToggleFullScreen,
    ]
);

/// The right column's width.
const COLUMN_W: f32 = 420.0;
/// How long the page may take to answer an inspect before the note is made
/// without its lines.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(2);

pub mod color {
    pub const BG: u32 = 0x0b0c10;
    pub const STAGE: u32 = 0x050608;
    pub const PANEL: u32 = 0x121419;
    pub const RAISED: u32 = 0x1b1e26;
    pub const BUTTON: u32 = 0x242833;
    pub const HOVER: u32 = 0x2f3441;
    pub const BORDER: u32 = 0x2e323d;
    pub const TEXT: u32 = 0xe6e8ee;
    pub const MUTED: u32 = 0x8b90a0;
    pub const ACCENT: u32 = 0x5b9dff;
    pub const MARK: u32 = 0xff2d6f;
    pub const ERROR: u32 = 0xff6b6b;
}
use color::*;

#[derive(Clone, Debug)]
pub struct Segment {
    pub id: String,
    pub label: Option<String>,
    pub start: f64,
    pub end: f64,
}

impl Segment {
    pub fn name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.id)
    }
}

/// What the shown scene says about itself.
#[derive(Clone, Debug)]
struct Meta {
    duration: f64,
    fps: f64,
    segments: Vec<Segment>,
    title: String,
}

fn parse_meta(v: &Value) -> Meta {
    let segments = v["segments"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| Segment {
                    id: s["id"].as_str().unwrap_or("").to_string(),
                    label: s["label"].as_str().map(str::to_string),
                    start: s["start"].as_f64().unwrap_or(0.0),
                    end: s["end"].as_f64().unwrap_or(0.0),
                })
                .collect()
        })
        .unwrap_or_default();
    Meta {
        duration: v["duration"].as_f64().filter(|d| *d > 0.0).unwrap_or(1.0),
        fps: v["fps"].as_f64().filter(|f| *f > 0.0).unwrap_or(60.0),
        segments,
        title: v["title"].as_str().unwrap_or("").to_string(),
    }
}

enum Mode {
    Watching,
    /// Annotating: waiting for a drag, a click or Enter.
    Drawing {
        drag: Option<(Point<Pixels>, Point<Pixels>)>,
    },
    /// Writing the note for a region (or the time).
    Editing {
        region: Option<Region>,
    },
}

/// Where a finished note goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum To {
    /// The clipboard, as Markdown.
    Copy,
    /// The Notes list.
    Keep,
    /// The chat's next message, as a chip.
    Chat,
}

/// A note waiting for the page's inspect answer.
struct Commit {
    note: Annotation,
    to: To,
}

pub struct SceneWindow {
    pub scene: PathBuf,
    root: PathBuf,
    server: SceneServer,
    web: Option<Rc<WebView>>,
    messages: async_channel::Sender<String>,
    focus: FocusHandle,
    input: Entity<TextInput>,
    slot: Rc<Cell<ViewRect>>,
    track: Rc<Cell<Bounds<Pixels>>>,
    bar: Rc<Cell<Bounds<Pixels>>>,

    meta: Option<Meta>,
    /// The page's last reported time, and when it arrived.
    t: f64,
    t_at: Instant,
    playing: bool,
    speed: f64,
    loop_id: Option<String>,
    /// The number of the last command sent; older reports are ignored.
    cmd: u64,
    page_up: bool,

    reload: Reload,
    loads: HashMap<u64, LoadId>,
    watch: Option<Watch>,
    poll: Option<Task<()>>,
    watch_refresh: Option<Task<()>>,
    /// Every error the scene raised, for the banner and the agent.
    pub errors: ErrorLog,
    /// The generation whose banner was closed.
    dismissed: Option<u64>,

    mode: Mode,
    committing: Vec<Commit>,
    pub notes: Vec<Annotation>,
    hover_note: Option<String>,
    hover_t: Option<f64>,
    scrubbing: bool,
    column: bool,
    help: Option<WindowHandle<help::Help>>,
    flash: Option<SharedString>,
    flash_task: Option<Task<()>>,
    /// The content size to restore, last seen outside full screen.
    size: Option<[f32; 2]>,
    chat: Entity<ChatPanel>,
    /// The scene as the agent's hooks and tools see it.
    feed: Feed,
    /// A region shown on the scene for a moment, from a chip in the chat.
    highlight: Option<Region>,
    highlight_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// The backend of a new chat: `SCENEMUX_AGENT` (`claude` or `pi`), else
/// Claude Code.
pub fn default_backend() -> Backend {
    match std::env::var("SCENEMUX_AGENT").as_deref() {
        Ok("pi") => Backend::Pi,
        _ => Backend::Claude,
    }
}

impl SceneWindow {
    pub fn new(
        served: Served,
        server: SceneServer,
        state: ProjectState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (messages, rx) = async_channel::unbounded::<String>();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                let Ok(v) = serde_json::from_str::<Value>(&msg) else {
                    continue;
                };
                if this
                    .update_in(cx, |this, window, cx| this.on_message(v, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let (changed, changes) = async_channel::unbounded::<()>();
        let watch = match Watch::new(&served.root, changed) {
            Ok(w) => Some(w),
            Err(e) => {
                eprintln!("scenemux: live reload is off: {e:#}");
                None
            }
        };
        cx.spawn(async move |this, cx| {
            while changes.recv().await.is_ok() {
                if this.update(cx, |this, cx| this.on_change(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let feed = Feed::default();
        let (queries, query_rx) = async_channel::unbounded::<FrameQuery>();
        cx.spawn(async move |this, cx| {
            while let Ok(q) = query_rx.recv().await {
                let shown = this
                    .update(cx, |this, cx| this.show_frame(q.t, cx))
                    .unwrap_or_else(|_| Err("the scene's window has closed".into()));
                let _ = q.reply.send(shown);
            }
        })
        .detach();
        let data_dir = crate::state::data_dir()
            .unwrap_or_else(|_| std::env::temp_dir().join("scenemux"));
        let host = Arc::new(Host {
            feed: feed.clone(),
            scene: served.scene.clone(),
            root: served.root.clone(),
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("scenemux")),
            shots: notes::shot_dir(),
            queries,
        });
        let record = state
            .chat
            .clone()
            .filter(|r| !r.id.is_empty())
            .unwrap_or_else(|| ChatRecord::fresh(default_backend()));
        let (scene, root) = (served.scene.clone(), served.root.clone());
        let chat = cx.new(|cx| ChatPanel::new(scene, root, data_dir, host, record, cx));

        let subscriptions = vec![
            cx.subscribe(&chat, |this, _, e: &PanelEvent, cx| match e {
                PanelEvent::Seek { t, region } => this.show_chip(*t, *region, cx),
                PanelEvent::Changed => this.persist(cx),
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                this.close_help(cx);
                if !window.is_fullscreen() {
                    let s = window.viewport_size();
                    this.size = Some([f32::from(s.width), f32::from(s.height)]);
                }
                this.persist(cx);
            }),
            cx.on_release(|this, cx| {
                this.persist(cx);
                this.close_help(cx);
            }),
        ];
        let initial = window.viewport_size();
        let mut this = SceneWindow {
            scene: served.scene,
            root: served.root,
            server,
            web: None,
            messages,
            focus: cx.focus_handle(),
            input: cx.new(|cx| TextInput::new("What should change here?", cx)),
            slot: Rc::default(),
            track: Rc::default(),
            bar: Rc::default(),
            meta: None,
            t: state.t,
            t_at: Instant::now(),
            playing: false,
            speed: state.speed,
            loop_id: state.loop_segment,
            cmd: 0,
            page_up: false,
            reload: Reload::default(),
            loads: HashMap::new(),
            watch,
            poll: None,
            watch_refresh: None,
            errors: ErrorLog::default(),
            dismissed: None,
            mode: Mode::Watching,
            committing: vec![],
            notes: state.notes,
            hover_note: None,
            hover_t: None,
            scrubbing: false,
            column: state.column,
            help: None,
            flash: None,
            flash_task: None,
            size: state
                .window
                .or(Some([f32::from(initial.width), f32::from(initial.height)])),
            chat,
            feed,
            highlight: None,
            highlight_task: None,
            _subscriptions: subscriptions,
        };
        this.create_webview(window);
        this.refresh_watch();
        window.set_window_title(&this.title());
        #[cfg(debug_assertions)]
        crate::webview::float_window(window);
        this
    }

    fn title(&self) -> String {
        let name = self
            .scene
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = self
            .scene
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match self
            .meta
            .as_ref()
            .map(|m| m.title.as_str())
            .filter(|t| !t.is_empty())
        {
            Some(t) => format!("{t} — {dir}/{name}"),
            None => format!("{dir}/{name}"),
        }
    }

    fn create_webview(&mut self, window: &mut Window) {
        let url = format!("{}{HOST_PATH}", self.server.origin());
        match WebView::new(window, &url, CAPTURE_JS, self.messages.clone()) {
            Ok(w) => self.web = Some(Rc::new(w)),
            Err(e) => self.push_error(SceneError {
                kind: "webview".into(),
                message: format!("couldn't create the web view: {e:#}"),
                source: None,
                line: None,
                col: None,
                t: None,
                generation: 0,
                count: 1,
            }),
        }
    }

    // ---------- The page ----------

    /// Runs `js` in the host page.
    fn eval(&self, js: &str) {
        if let Some(w) = &self.web {
            w.eval(js);
        }
    }

    /// Sends a playback command, numbered so reports from before it are
    /// recognised as stale.
    fn command(&mut self, js: &str) {
        self.cmd += 1;
        self.eval(&format!("host.c({}).{js}", self.cmd));
    }

    fn on_message(&mut self, v: Value, window: &mut Window, cx: &mut Context<Self>) {
        if std::env::var_os("SCENEMUX_DEBUG").is_some() {
            eprintln!("scenemux: page: {v}");
        }
        let generation = v["gen"].as_u64().unwrap_or(0);
        match v["type"].as_str().unwrap_or("") {
            "hello" => {
                self.page_up = true;
                let init =
                    json!({ "pad": PAD, "t": self.t, "speed": self.speed, "loop": self.loop_id });
                self.command(&format!("init({init})"));
                self.start_load(cx);
            }
            "state" => {
                if v["cmd"].as_u64().unwrap_or(0) < self.cmd {
                    return;
                }
                self.t = v["t"].as_f64().unwrap_or(self.t);
                self.t_at = Instant::now();
                let was_playing = self.playing;
                self.playing = v["playing"].as_bool().unwrap_or(false);
                self.speed = v["speed"].as_f64().unwrap_or(self.speed);
                self.loop_id = v["loop"].as_str().map(str::to_string);
                if !self.playing || !was_playing {
                    self.persist(cx);
                }
            }
            "ready" => self.on_ready(generation, &v, window, cx),
            "load-error" => {
                if let Some(e) = errors::parse(&v, &self.server.origin()) {
                    self.load_failed(generation, e, cx);
                }
            }
            "error" => {
                if self.reload.is_current(generation)
                    && let Some(e) = errors::parse(&v, &self.server.origin())
                {
                    self.push_error(e);
                }
            }
            "inspect" => self.on_inspect(&v, window, cx),
            "crashed" => self.on_crash(window, cx),
            _ => {}
        }
        self.sync_feed();
        cx.notify();
    }

    fn on_ready(
        &mut self,
        generation: u64,
        v: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Ready::Commit { .. } = self.reload.ready(generation) {
            self.meta = Some(parse_meta(v));
            self.dismissed = None;
            window.set_window_title(&self.title());
            self.send_marks();
            self.refresh_watch();
            // Scenes fetch some files after they're ready; pick those up.
            self.watch_refresh = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                this.update(cx, |this, _| this.refresh_watch()).ok();
            }));
        }
        self.end_stale_loads();
        self.schedule(cx);
    }

    /// A WebContent crash takes the page with it: replace the webview and
    /// load the scene again at the held time.
    fn on_crash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.t = self.current_t();
        self.playing = false;
        self.page_up = false;
        self.reload.reset();
        self.end_stale_loads();
        self.push_error(SceneError {
            kind: "crash".into(),
            message: "the scene's web content process quit; it was restarted".into(),
            source: None,
            line: None,
            col: None,
            t: Some(self.t),
            generation: 0,
            count: 1,
        });
        self.web = None;
        self.create_webview(window);
        cx.notify();
    }

    // ---------- Reloading ----------

    fn start_load(&mut self, cx: &mut Context<Self>) {
        let generation = self.reload.start(Instant::now());
        self.begin(generation, cx);
    }

    fn begin(&mut self, generation: u64, cx: &mut Context<Self>) {
        let load = self.server.begin_load();
        match self.server.url(load, &self.scene) {
            Ok(url) => {
                self.loads.insert(generation, load);
                self.eval(&format!(
                    "host.load({generation}, {}, {})",
                    json!(url),
                    PAGE_TIMEOUT.as_millis()
                ));
            }
            Err(e) => {
                self.server.end_load(load);
                self.load_failed(generation, load_error(generation, format!("{e:#}")), cx);
            }
        }
        self.schedule(cx);
    }

    fn on_change(&mut self, cx: &mut Context<Self>) {
        if !self.page_up {
            return;
        }
        self.reload.changed(Instant::now());
        self.schedule(cx);
    }

    /// Wakes up when the reload machine next has something to do.
    fn schedule(&mut self, cx: &mut Context<Self>) {
        self.sync_feed();
        let Some(at) = self.reload.deadline() else {
            self.poll = None;
            return;
        };
        let wait = at.saturating_duration_since(Instant::now());
        self.poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| this.tick(cx)).ok();
        }));
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        match self.reload.poll(Instant::now()) {
            Poll::Load(generation) => self.begin(generation, cx),
            Poll::TimedOut(generation) => {
                let e = load_error(generation, "the page didn't answer the load".into());
                self.push_error(e);
                self.refresh_watch();
                self.end_stale_loads();
                self.schedule(cx);
            }
            Poll::Idle => self.schedule(cx),
        }
        cx.notify();
    }

    fn load_failed(&mut self, generation: u64, e: SceneError, cx: &mut Context<Self>) {
        if self.reload.failed(generation) == Failed::Current {
            self.push_error(e);
            self.refresh_watch();
        }
        self.end_stale_loads();
        self.schedule(cx);
    }

    /// Stops recording loads that are neither shown, in flight, nor the
    /// latest failure.
    fn end_stale_loads(&mut self) {
        let keep = [
            self.reload.shown(),
            self.reload.pending(),
            self.reload.last_failure(),
        ];
        let server = &self.server;
        self.loads.retain(|g, load| {
            let kept = keep.contains(&Some(*g));
            if !kept {
                server.end_load(*load);
            }
            kept
        });
    }

    /// Watches the scene file and what the shown and the last failed load
    /// requested.
    fn refresh_watch(&mut self) {
        let Some(watch) = &mut self.watch else { return };
        let mut paths = vec![self.scene.clone()];
        for g in [self.reload.shown(), self.reload.last_failure()]
            .into_iter()
            .flatten()
        {
            if let Some(files) = self.loads.get(&g).and_then(|l| self.server.files(*l)) {
                paths.extend(files.files);
                paths.extend(files.missing);
            }
        }
        watch.set(paths);
    }

    fn push_error(&mut self, e: SceneError) {
        self.errors.push(e);
    }

    /// What the agent's hooks and tools see of the scene: the newest load
    /// that ended, its errors, and whether a reload is due.
    fn sync_feed(&self) {
        let (generation, failed) = match (self.reload.last_failure(), self.reload.shown()) {
            (Some(f), _) => (Some(f), true),
            (None, shown) => (shown, false),
        };
        let scene = feed::Scene {
            generation,
            failed,
            errors: generation
                .map(|g| self.errors.of(g).cloned().collect())
                .unwrap_or_default(),
            busy: self.reload.pending().is_some() || self.reload.deadline().is_some(),
        };
        self.feed.with(|s| {
            if s.scene != scene {
                s.set_scene(scene);
            }
        });
    }

    /// The `frame` tool's request: pauses the player at the frame it will
    /// render.
    fn show_frame(&mut self, t: f64, cx: &mut Context<Self>) -> Result<Shown, String> {
        let Some(meta) = &self.meta else {
            return Err("the scene hasn't loaded yet; try again".into());
        };
        let info = SceneInfo {
            duration: meta.duration,
            fps: meta.fps,
            generation: self.reload.shown().unwrap_or(0),
        };
        let shown = chat_host::answer(t, info, |t| {
            self.segment_at(t).map(|s| s.name().to_string())
        })?;
        self.go_to(shown.t, cx);
        Ok(shown)
    }

    /// Pauses at `t`, leaving a loop that doesn't hold it.
    fn go_to(&mut self, t: f64, cx: &mut Context<Self>) {
        if self.meta.is_none() {
            return;
        }
        if self.playing {
            self.set_t(self.current_t());
            self.playing = false;
            self.command("pause()");
        }
        if self.loop_id.is_some() {
            let (a, b) = self.range();
            if t < a || t > b {
                self.set_loop(None);
            }
        }
        self.seek(t);
        cx.notify();
    }

    /// A chip in the chat was clicked: its time, with its region shown.
    fn show_chip(&mut self, t: f64, region: Option<Region>, cx: &mut Context<Self>) {
        self.go_to(t, cx);
        self.highlight = region;
        self.send_marks();
        self.highlight_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(2500)).await;
            this.update(cx, |this, _| {
                this.highlight = None;
                this.send_marks();
            })
            .ok();
        }));
    }

    /// The banner's "Send to agent": the errors it shows, as a message.
    fn send_errors(&mut self, cx: &mut Context<Self>) {
        let report = self.feed.with(|s| {
            s.take_report()
                .unwrap_or_else(|| feed::report(&s.scene.errors, s.scene.generation, s.scene.failed))
        });
        let text = format!(
            "The scene in the app reports these errors. Fix them, or tell me why they can't be \
             fixed.\n\n{report}"
        );
        self.chat.update(cx, |c, cx| c.send_text(text, cx));
    }

    /// The banner's text: the newest failed reload, or the shown scene's
    /// errors, unless closed. `(headline, detail)`.
    fn banner(&self) -> Option<(u64, String, String)> {
        let describe = |list: Vec<&SceneError>| -> Option<String> {
            let first = list.iter().find(|e| e.kind != "load").or(list.first())?;
            let mut s = first.message.clone();
            if let Some(at) = first.location() {
                s = format!("{s} ({at})");
            }
            let more = list.len().saturating_sub(1);
            if more > 0 {
                s = format!("{s} · {more} more");
            }
            Some(s)
        };
        if let Some(f) = self.reload.last_failure() {
            if Some(f) == self.dismissed {
                return None;
            }
            let detail = describe(self.errors.of(f).collect())
                .unwrap_or_else(|| "the scene didn't load".into());
            let headline = if self.reload.shown().is_some() {
                "Reload failed; showing the last version that loaded"
            } else {
                "The scene didn't load"
            };
            return Some((f, headline.into(), detail));
        }
        let shown = self.reload.shown()?;
        if Some(shown) == self.dismissed {
            return None;
        }
        let list: Vec<&SceneError> = self.errors.of(shown).collect();
        let n: u32 = list.iter().map(|e| e.count).sum();
        let detail = describe(list)?;
        let headline = if n == 1 {
            "The scene raised an error".to_string()
        } else {
            format!("The scene raised {n} errors")
        };
        Some((shown, headline, detail))
    }

    // ---------- Playback ----------

    fn fps(&self) -> f64 {
        self.meta.as_ref().map_or(60.0, |m| m.fps)
    }

    fn range(&self) -> (f64, f64) {
        let Some(m) = &self.meta else {
            return (0.0, 0.0);
        };
        self.loop_id
            .as_ref()
            .and_then(|id| m.segments.iter().find(|s| &s.id == id))
            .map_or((0.0, m.duration), |s| (s.start, s.end))
    }

    /// The playhead time, extrapolated between the page's reports.
    fn current_t(&self) -> f64 {
        if !self.playing || self.meta.is_none() {
            return self.t;
        }
        let (a, b) = self.range();
        let t = self.t + self.t_at.elapsed().as_secs_f64() * self.speed;
        if t >= b && b > a {
            a + (t - a) % (b - a)
        } else {
            t
        }
    }

    fn segment_at(&self, t: f64) -> Option<&Segment> {
        let segs = &self.meta.as_ref()?.segments;
        segs.iter()
            .find(|s| t >= s.start && t < s.end)
            .or(segs.last())
    }

    fn set_t(&mut self, t: f64) {
        self.t = t;
        self.t_at = Instant::now();
    }

    fn seek(&mut self, t: f64) {
        let (a, b) = self.range();
        let t = t.clamp(a, b.max(a));
        self.set_t(t);
        self.command(&format!("seek({})", notes::js_number(t)));
    }

    fn set_loop(&mut self, id: Option<String>) {
        self.loop_id = id;
        self.command(&format!("setLoop({})", json!(self.loop_id)));
    }

    fn toggle_play(&mut self, _: &TogglePlay, _: &mut Window, cx: &mut Context<Self>) {
        if self.meta.is_none() {
            return;
        }
        if self.playing {
            let t = self.current_t();
            self.set_t(t);
            self.playing = false;
            self.command("pause()");
        } else {
            self.set_t(self.t);
            self.playing = true;
            self.command("play()");
        }
        cx.notify();
    }

    fn step(&mut self, frames: f64, cx: &mut Context<Self>) {
        if self.meta.is_none() {
            return;
        }
        let fps = self.fps();
        let (a, b) = self.range();
        let t = (((self.current_t() * fps).round() + frames) / fps).clamp(a, b);
        self.set_t(t);
        self.playing = false;
        self.command(&format!("step({frames})"));
        cx.notify();
    }

    fn jump_segment(&mut self, d: isize, cx: &mut Context<Self>) {
        let t = self.current_t();
        let Some(m) = &self.meta else { return };
        if m.segments.is_empty() {
            return;
        }
        let cur = self
            .segment_at(t)
            .and_then(|s| m.segments.iter().position(|x| x.id == s.id))
            .unwrap_or(0) as isize;
        let target = m.segments[(cur + d).clamp(0, m.segments.len() as isize - 1) as usize].clone();
        if self.loop_id.as_ref().is_some_and(|l| *l != target.id) {
            self.set_loop(Some(target.id.clone()));
        }
        self.seek(target.start);
        cx.notify();
    }

    /// Loops a segment (the current one by default), or stops looping it.
    fn toggle_loop_of(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        let t = self.current_t();
        let Some(id) = id.or_else(|| self.segment_at(t).map(|s| s.id.clone())) else {
            return;
        };
        if self.loop_id.as_ref() == Some(&id) {
            self.set_loop(None);
        } else {
            let seg = self
                .meta
                .as_ref()
                .and_then(|m| m.segments.iter().find(|s| s.id == id))
                .cloned();
            self.set_loop(Some(id));
            if let Some(seg) = seg
                && (t < seg.start || t >= seg.end)
            {
                self.seek(seg.start);
            }
        }
        cx.notify();
    }

    fn set_speed(&mut self, s: f64, cx: &mut Context<Self>) {
        let t = self.current_t();
        self.set_t(t);
        self.speed = s;
        self.command(&format!("setSpeed({})", notes::js_number(s)));
        self.persist(cx);
        cx.notify();
    }

    /// The time at a window x over the track, snapped to a frame.
    fn time_at(&self, x: Pixels) -> Option<f64> {
        let b = self.track.get();
        let m = self.meta.as_ref()?;
        if b.size.width <= px(0.) {
            return None;
        }
        let f = (f64::from(x - b.origin.x) / f64::from(b.size.width)).clamp(0.0, 1.0);
        Some((f * m.duration * m.fps).round() / m.fps)
    }

    fn scrub_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(t) = self.time_at(x) else { return };
        let (a, b) = self.range();
        // Scrubbing outside the looped segment stops the loop.
        if self.loop_id.is_some() && (t < a || t > b) {
            self.set_loop(None);
        }
        self.seek(t);
        cx.notify();
    }

    // ---------- Annotations ----------

    fn annotate(&mut self, _: &Annotate, window: &mut Window, cx: &mut Context<Self>) {
        if self.meta.is_none() || !matches!(self.mode, Mode::Watching) {
            return;
        }
        if self.playing {
            self.toggle_play(&TogglePlay, window, cx);
        }
        self.mode = Mode::Drawing { drag: None };
        self.send_marks();
        cx.notify();
    }

    fn time_only(&mut self, _: &TimeOnly, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.mode, Mode::Drawing { .. }) {
            self.open_editor(None, window, cx);
        }
    }

    fn open_editor(&mut self, region: Option<Region>, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Editing { region };
        self.column = true;
        self.input.update(cx, |i, cx| i.reset(window, cx));
        let h = self.input.focus_handle(cx);
        window.focus(&h, cx);
        self.send_marks();
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.help.is_some() {
            self.close_help(cx);
        } else if !matches!(self.mode, Mode::Watching) {
            self.stop_annotating(window, cx);
        } else if self.dismissed != self.banner().map(|b| b.0) {
            self.dismissed = self.banner().map(|b| b.0);
        }
        cx.notify();
    }

    fn stop_annotating(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Watching;
        self.input.update(cx, |i, cx| i.reset(window, cx));
        window.focus(&self.focus, cx);
        self.send_marks();
    }

    fn drag_region(&self) -> Option<Region> {
        let Mode::Drawing { drag: Some((a, b)) } = self.mode else {
            return None;
        };
        let v = self.slot.get();
        let pa = v.to_scene(f64::from(a.x), f64::from(a.y));
        let pb = v.to_scene(f64::from(b.x), f64::from(b.y));
        Some(Region::from_drag(pa, pb))
    }

    fn send_marks(&self) {
        let list: Vec<Value> = self
            .notes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                n.region.map(|r| {
                    json!({ "id": n.id, "t": n.t, "rect": r.to_json(), "label": (i + 1).to_string() })
                })
            })
            .collect();
        let (drawing, live, pending) = match &self.mode {
            Mode::Watching => (
                false,
                Value::Null,
                self.highlight
                    .map_or(Value::Null, |r| json!({ "rect": r.to_json(), "label": "" })),
            ),
            Mode::Drawing { .. } => (
                true,
                self.drag_region().map_or(Value::Null, |r| r.to_json()),
                Value::Null,
            ),
            Mode::Editing { region } => (
                false,
                Value::Null,
                region.map_or(Value::Null, |r| json!({ "rect": r.to_json(), "label": "" })),
            ),
        };
        let marks = json!({
            "notes": list,
            "hover": self.hover_note,
            "live": live,
            "pending": pending,
            "drawing": drawing,
        });
        self.eval(&format!("host.marks({marks})"));
    }

    /// Makes the note in the editor: asks the page what's under its region,
    /// starts its screenshot, then copies or keeps it once the page answers.
    fn commit(&mut self, to: To, window: &mut Window, cx: &mut Context<Self>) {
        let Mode::Editing { region } = self.mode else {
            return;
        };
        let text = self.input.read(cx).text().trim().to_string();
        if text.is_empty() {
            self.show_flash("Write the note first", cx);
            return;
        }
        let fps = self.fps();
        let t = round3(self.t);
        let id = notes::new_id();
        let note = Annotation {
            id: id.clone(),
            t,
            frame: (t * fps).round() as u64,
            fps,
            segment: self.segment_at(t).map(|s| s.name().to_string()),
            region,
            text,
            inspect: vec![],
            element: None,
            shot: Shot {
                path: notes::shot_dir().join(notes::shot_name(&id, t)),
                status: ShotStatus::Rendering,
            },
            generation: self.reload.shown().unwrap_or(0),
        };
        self.start_shot(&note, cx);
        self.eval(&format!(
            "host.inspect({}, {})",
            json!(id),
            region.map_or(Value::Null, |r| r.to_json())
        ));
        self.committing.push(Commit { note, to });
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(INSPECT_TIMEOUT).await;
            this.update_in(cx, |this, window, cx| this.finish_commit(&id, window, cx))
                .ok();
        })
        .detach();
        self.stop_annotating(window, cx);
        cx.notify();
    }

    fn on_inspect(&mut self, v: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let id = v["id"].as_str().unwrap_or("");
        let generation = v["gen"].as_u64().unwrap_or(0);
        if let Some(c) = self.committing.iter_mut().find(|c| c.note.id == id) {
            // Lines about a newer version of the scene don't describe the note.
            if generation == c.note.generation {
                c.note.inspect = v["lines"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|l| l.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                c.note.element = v["element"].as_str().map(str::to_string);
            }
            let id = id.to_string();
            self.finish_commit(&id, window, cx);
        }
    }

    fn finish_commit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.committing.iter().position(|c| c.note.id == id) else {
            return;
        };
        let Commit { note, to } = self.committing.remove(i);
        match to {
            To::Copy => {
                cx.write_to_clipboard(ClipboardItem::new_string(notes::copy_one(
                    &note,
                    None,
                    &self.scene,
                )));
                self.show_flash("Copied the note", cx);
            }
            To::Keep => {
                self.notes.push(note);
                self.show_flash("Added to notes", cx);
                self.send_marks();
                self.persist(cx);
            }
            To::Chat => {
                self.chat.update(cx, |c, cx| c.attach(note, window, cx));
            }
        }
        cx.notify();
    }

    fn start_shot(&self, note: &Annotation, cx: &mut Context<Self>) {
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                eprintln!("scenemux: no screenshot: {e}");
                return;
            }
        };
        let req = capture::Request {
            scene: self.scene.clone(),
            root: self.root.clone(),
            t: note.t,
            region: note.region,
            out: note.shot.path.clone(),
            max_edge: capture::max_edge_for(note.region),
        };
        let id = note.id.clone();
        let generation = note.generation;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move { capture::render(&exe, &req) })
                .await;
            this.update(cx, |this, cx| this.shot_done(&id, generation, res, cx))
                .ok();
        })
        .detach();
    }

    fn shot_done(
        &mut self,
        id: &str,
        generation: u64,
        res: anyhow::Result<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let status = if generation != self.reload.shown().unwrap_or(0) {
            // The files on disk are no longer the scene the note was made on.
            ShotStatus::Failed {
                error: "the scene reloaded while the screenshot rendered".into(),
            }
        } else {
            match res {
                Ok(_) => ShotStatus::Done,
                Err(e) => ShotStatus::Failed {
                    error: format!("{e:#}").lines().next().unwrap_or("").to_string(),
                },
            }
        };
        let note = self
            .notes
            .iter_mut()
            .chain(self.committing.iter_mut().map(|c| &mut c.note))
            .find(|n| n.id == id);
        if let Some(n) = note {
            n.shot.status = status.clone();
            self.persist(cx);
            cx.notify();
        }
        let id = id.to_string();
        self.chat
            .update(cx, |c, cx| c.set_chip_status(&id, status, cx));
    }

    fn delete_note(&mut self, id: &str, cx: &mut Context<Self>) {
        self.notes.retain(|n| n.id != id);
        if self.hover_note.as_deref() == Some(id) {
            self.hover_note = None;
        }
        self.send_marks();
        self.persist(cx);
        cx.notify();
    }

    fn show_flash(&mut self, text: &str, cx: &mut Context<Self>) {
        self.flash = Some(text.to_string().into());
        self.flash_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            this.update(cx, |this, cx| {
                this.flash = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    // ---------- Window state ----------

    pub fn project_state(&self, cx: &App) -> ProjectState {
        ProjectState {
            t: round3(self.current_t()),
            speed: self.speed,
            loop_segment: self.loop_id.clone(),
            window: self.size,
            column: self.column,
            notes: self.notes.clone(),
            chat: Some(self.chat.read(cx).record.clone()).filter(|r| r.started()),
        }
    }

    pub fn persist(&self, cx: &mut App) {
        let state = self.project_state(cx);
        Store::set(cx, &self.scene, state);
    }

    fn toggle_help(&mut self, _: &ToggleHelp, window: &mut Window, cx: &mut Context<Self>) {
        if self.help.is_some() {
            self.close_help(cx);
            return;
        }
        // Above the bar at the right of the scene, where it may overlap the
        // scene: a separate window, which draws over the webview.
        let b = window.bounds();
        let view = window.viewport_size();
        let content = b.origin + point(px(0.), b.size.height - view.height);
        let bar = self.bar.get();
        let help_size = help::popup_size();
        let origin = content
            + point(
                (bar.origin.x + bar.size.width - help_size.width - px(12.)).max(px(0.)),
                (bar.origin.y - help_size.height - px(8.)).max(px(0.)),
            );
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, help_size))),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                ..Default::default()
            },
            |_, cx| cx.new(|_| help::Help),
        );
        self.help = opened.ok();
        cx.notify();
    }

    fn close_help(&mut self, cx: &mut App) {
        if let Some(h) = self.help.take() {
            cx.defer(move |cx| {
                h.update(cx, |_, window, _| window.remove_window()).ok();
            });
        }
    }

    /// `scenemux open` for this open scene: applies its chat options.
    /// Returns what to tell the user.
    pub fn open_chat(&mut self, open: crate::ipc::ChatOpen, cx: &mut Context<Self>) -> Option<String> {
        let data_dir = crate::state::data_dir().ok()?;
        let root = self.root.clone();
        let (replacement, note) = self.chat.update(cx, |c, cx| {
            let (r, note) = crate::chat::agent::on_open(
                Some(&c.record),
                open.fork,
                open.replace,
                open.new_chat,
                &root,
                &data_dir,
                default_backend(),
            );
            if let Some(r) = r.clone() {
                c.replace(r, cx);
            }
            (r, note)
        });
        if replacement.is_some() {
            self.column = true;
            self.persist(cx);
        }
        note
    }

    fn toggle_notes(&mut self, _: &ToggleNotes, _: &mut Window, cx: &mut Context<Self>) {
        self.column = !self.column;
        self.persist(cx);
        cx.notify();
    }
}

fn load_error(generation: u64, message: String) -> SceneError {
    SceneError {
        kind: "load".into(),
        message,
        source: None,
        line: None,
        col: None,
        t: None,
        generation,
        count: 1,
    }
}

impl Focusable for SceneWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

// ---------- Rendering ----------

fn icon_button(id: impl Into<SharedString>, name: &str, active: bool) -> gpui::Stateful<gpui::Div> {
    let id: SharedString = id.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .flex_none()
        .h(px(26.))
        .min_w(px(28.))
        .px_1p5()
        .rounded_md()
        .bg(rgb(if active { 0x24406b } else { BUTTON }))
        .hover(|s| s.bg(rgb(HOVER)))
        .cursor_pointer()
        .text_color(rgb(TEXT))
        .child(
            svg()
                .path(icon(name))
                .flex_none()
                .size(px(14.))
                .text_color(rgb(if active { ACCENT } else { TEXT })),
        )
}

fn text_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
) -> gpui::Stateful<gpui::Div> {
    let id: SharedString = id.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .flex_none()
        .h(px(26.))
        .px_2()
        .rounded_md()
        .bg(rgb(if primary { 0x2c5fb0 } else { BUTTON }))
        .hover(move |s| s.bg(rgb(if primary { 0x3a72cc } else { HOVER })))
        .cursor_pointer()
        .text_color(rgb(TEXT))
        .child(label.into())
}

fn muted(s: impl Into<SharedString>) -> gpui::Div {
    div().text_color(rgb(MUTED)).child(s.into())
}

impl SceneWindow {
    fn render_track(&self, t: f64, cx: &mut Context<Self>) -> impl IntoElement {
        let track_cell = self.track.clone();
        let dur = self.meta.as_ref().map_or(1.0, |m| m.duration.max(0.001));
        let frac = |x: f64| relative((x / dur).clamp(0.0, 1.0) as f32);
        let current = self.segment_at(t).map(|s| s.id.clone());
        let mut track = div()
            .id("track")
            .relative()
            .h(px(30.))
            .w_full()
            .bg(rgb(RAISED))
            .rounded_md()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    if e.click_count == 2
                        && let Some(t) = this.time_at(e.position.x)
                    {
                        let id = this.segment_at(t).map(|s| s.id.clone());
                        this.toggle_loop_of(id, cx);
                        return;
                    }
                    this.scrubbing = true;
                    this.scrub_to(e.position.x, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.hover_t = this.time_at(e.position.x);
                cx.notify();
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered {
                    this.hover_t = None;
                    cx.notify();
                }
            }))
            .child(
                canvas(move |b, _, _| track_cell.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            );
        if let Some(m) = &self.meta {
            for s in &m.segments {
                let looped = self.loop_id.as_ref() == Some(&s.id);
                let here = current.as_ref() == Some(&s.id);
                track = track.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(frac(s.start))
                        .w(relative(((s.end - s.start) / dur).max(0.0) as f32))
                        .border_r_1()
                        .border_color(rgb(BG))
                        .when(looped, |d| {
                            d.bg(rgba(0x5b9dff33)).border_1().border_color(rgb(ACCENT))
                        })
                        .overflow_hidden()
                        .px_2()
                        .flex()
                        .items_center()
                        .text_xs()
                        .text_color(rgb(if here { TEXT } else { MUTED }))
                        .child(SharedString::from(s.name().to_string())),
                );
            }
        }
        track = track.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(frac(t))
                .rounded_l_md()
                .bg(rgba(0x5b9dff26)),
        );
        for n in &self.notes {
            let hovered = self.hover_note.as_ref() == Some(&n.id);
            track = track.child(
                div()
                    .absolute()
                    .bottom(px(2.))
                    .left(frac(n.t))
                    .ml(px(-3.))
                    .size(px(6.))
                    .rounded_full()
                    .bg(rgb(if hovered { TEXT } else { MARK })),
            );
        }
        if let Some(h) = self.hover_t {
            track = track.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(frac(h))
                    .w(px(1.))
                    .bg(rgba(0xffffff40)),
            );
        }
        track.child(
            div()
                .absolute()
                .top(px(-3.))
                .bottom(px(-3.))
                .left(frac(t))
                .ml(px(-1.))
                .w(px(2.))
                .bg(rgb(ACCENT)),
        )
    }

    fn render_controls(&self, t: f64, cx: &mut Context<Self>) -> impl IntoElement {
        let fps = self.fps();
        let dur = self.meta.as_ref().map_or(0.0, |m| m.duration);
        let seg = self.segment_at(t).map(|s| s.name().to_string());
        let mut speeds = div().flex().gap_0p5();
        for s in SPEEDS {
            speeds = speeds.child(
                text_button(
                    SharedString::from(format!("speed-{s}")),
                    format!("{s}×"),
                    false,
                )
                .when(s == self.speed, |b| {
                    b.bg(rgb(0x24406b)).text_color(rgb(ACCENT))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_speed(s, cx))),
            );
        }
        let notes_label = if self.notes.is_empty() {
            "Notes".to_string()
        } else {
            format!("Notes {}", self.notes.len())
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .text_sm()
            .child(
                div()
                    .flex()
                    .gap_0p5()
                    .child(icon_button("prevseg", "prevseg", false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.jump_segment(-1, cx)),
                    ))
                    .child(
                        icon_button("back", "back", false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.step(-1.0, cx)),
                        ),
                    )
                    .child(
                        icon_button("play", if self.playing { "pause" } else { "play" }, false)
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                                this.toggle_play(&TogglePlay, w, cx)
                            })),
                    )
                    .child(
                        icon_button("fwd", "fwd", false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.step(1.0, cx)),
                        ),
                    )
                    .child(icon_button("nextseg", "nextseg", false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.jump_segment(1, cx)),
                    )),
            )
            .child(div().font_family("Menlo").text_xs().child(format!(
                "{} / {}",
                clock(t),
                clock(dur)
            )))
            .child(
                div()
                    .font_family("Menlo")
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("f{}", (t * fps).round() as i64)),
            )
            .children(seg.map(|s| {
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(RAISED))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(s)
            }))
            .child(div().flex_1())
            .child(
                icon_button(
                    "annotate",
                    "annotate",
                    matches!(self.mode, Mode::Drawing { .. }),
                )
                .child("Annotate")
                .on_click(
                    cx.listener(|this, _: &ClickEvent, w, cx| this.annotate(&Annotate, w, cx)),
                ),
            )
            .child(
                icon_button("notesbtn", "notes", self.column)
                    .child(notes_label)
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.toggle_notes(&ToggleNotes, w, cx)
                    })),
            )
            .child(
                icon_button("loop", "loop", self.loop_id.is_some())
                    .child("Loop")
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_loop_of(None, cx)),
                    ),
            )
            .child(speeds)
            .child(
                text_button("helpbtn", "?", false)
                    .when(self.help.is_some(), |b| b.bg(rgb(0x24406b)))
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.toggle_help(&ToggleHelp, w, cx)
                    })),
            )
    }

    /// The strip between the scene and the bar: what to do while
    /// annotating, or the error banner.
    fn render_strip(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if let Mode::Drawing { .. } = self.mode {
            return Some(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_1p5()
                    .bg(rgb(0x14243d))
                    .text_sm()
                    .child(div().text_color(rgb(ACCENT)).child("Annotating"))
                    .child(muted("Drag a region or click a point on the scene · ↵ for the time only · esc cancels"))
                    .child(div().flex_1())
                    .child(text_button("timeonly", "Just the time", false).on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.time_only(&TimeOnly, w, cx))))
                    .into_any_element(),
            );
        }
        let (generation, headline, detail) = self.banner()?;
        Some(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_1p5()
                .bg(rgb(0x3a1518))
                .text_sm()
                .child(div().text_color(rgb(ERROR)).flex_none().child(headline))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_color(rgb(TEXT))
                        .child(detail),
                )
                .when(!self.chat.read(cx).busy(), |d| {
                    d.child(text_button("senderrors", "Send to agent", true).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.send_errors(cx)),
                    ))
                })
                .child(text_button("dismiss", "✕", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.dismissed = Some(generation);
                        cx.notify();
                    },
                )))
                .into_any_element(),
        )
    }

    fn render_column(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div()
            .w(px(COLUMN_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(40.))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child("Notes")
                    .child(muted(if self.notes.is_empty() {
                        String::new()
                    } else {
                        self.notes.len().to_string()
                    }))
                    .child(div().flex_1())
                    // Every flash comes from the column. In the bar it would
                    // wrap the transport onto a second line and resize the
                    // scene.
                    .children(self.flash.clone().map(|f| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(ACCENT))
                            .child(f)
                    }))
                    .child(text_button("closecol", "✕", false).on_click(cx.listener(
                        |this, _: &ClickEvent, w, cx| this.toggle_notes(&ToggleNotes, w, cx),
                    ))),
            );

        if let Mode::Editing { region } = &self.mode {
            let t = round3(self.t);
            let mut meta = format!("{} · frame {}", clock(t), (t * self.fps()).round() as i64);
            if let Some(s) = self.segment_at(t) {
                meta = format!("{meta} · {}", s.name());
            }
            meta = format!("{meta} · {}", notes::region_text(region.as_ref()));
            col = col.child(
                div()
                    .key_context("NoteEditor")
                    .on_action(cx.listener(|this, _: &CopyNote, w, cx| this.commit(To::Copy, w, cx)))
                    .on_action(cx.listener(|this, _: &AddNote, w, cx| this.commit(To::Keep, w, cx)))
                    .on_action(cx.listener(|this, _: &AttachNote, w, cx| this.commit(To::Chat, w, cx)))
                    .on_action(cx.listener(Self::cancel))
                    .m_3()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_lg()
                    .bg(rgb(RAISED))
                    .border_1()
                    .border_color(rgb(MARK))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(meta))
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(BG))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .child(self.input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .justify_end()
                            .child(
                                text_button("ecancel", "Cancel", false).on_click(cx.listener(
                                    |this, _: &ClickEvent, w, cx| this.stop_annotating(w, cx),
                                )),
                            )
                            .child(text_button("eadd", "Keep ⇧⌘↵", false).on_click(
                                cx.listener(|this, _: &ClickEvent, w, cx| {
                                    this.commit(To::Keep, w, cx)
                                }),
                            ))
                            .child(text_button("ecopy", "Copy ⌘↵", false).on_click(
                                cx.listener(|this, _: &ClickEvent, w, cx| {
                                    this.commit(To::Copy, w, cx)
                                }),
                            ))
                            .child(text_button("echat", "To chat ↵", true).on_click(
                                cx.listener(|this, _: &ClickEvent, w, cx| {
                                    this.commit(To::Chat, w, cx)
                                }),
                            )),
                    ),
            );
        }

        let mut list = div()
            .id("notelist")
            .flex_none()
            .max_h(px(240.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3();
        if self.notes.is_empty() && !matches!(self.mode, Mode::Editing { .. }) {
            list = list.child(muted("Press A to annotate the frame: drag a region, click a point, or press ↵ for the time only."));
        }
        for (i, n) in self.notes.iter().enumerate() {
            let id = n.id.clone();
            let hover_id = n.id.clone();
            let (del_id, copy_id) = (n.id.clone(), n.id.clone());
            let t = n.t;
            let head = format!(
                "{}. {}{}",
                i + 1,
                clock(n.t),
                n.segment
                    .as_deref()
                    .map(|s| format!(" · {s}"))
                    .unwrap_or_default()
            );
            let thumb = match &n.shot.status {
                ShotStatus::Done => Some(
                    img(n.shot.path.clone())
                        .w_full()
                        .max_h(px(160.))
                        .object_fit(ObjectFit::Contain)
                        .rounded_md()
                        .into_any_element(),
                ),
                ShotStatus::Rendering => Some(
                    muted("Rendering the screenshot…")
                        .text_xs()
                        .into_any_element(),
                ),
                ShotStatus::Failed { error } => Some(
                    div()
                        .text_xs()
                        .text_color(rgb(ERROR))
                        .child(format!("No screenshot: {error}"))
                        .into_any_element(),
                ),
            };
            let hovered = self.hover_note.as_ref() == Some(&n.id);
            list = list.child(
                div()
                    .id(SharedString::from(format!("note-{id}")))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(if hovered { HOVER } else { RAISED }))
                    .cursor_pointer()
                    .on_hover(cx.listener(move |this, h: &bool, _, cx| {
                        let next = h.then(|| hover_id.clone());
                        if *h || this.hover_note.as_ref() == Some(&hover_id) {
                            this.hover_note = next;
                            this.send_marks();
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        if this.playing {
                            this.toggle_play(&TogglePlay, window, cx);
                        }
                        if this.loop_id.is_some() {
                            let (a, b) = this.range();
                            if t < a || t > b {
                                this.set_loop(None);
                            }
                        }
                        this.seek(t);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(MARK)).child(head))
                            .child(div().flex_1())
                            .child(
                                text_button(
                                    SharedString::from(format!("copy-{id}")),
                                    "Copy",
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        if let Some((i, n)) = this
                                            .notes
                                            .iter()
                                            .enumerate()
                                            .find(|(_, n)| n.id == copy_id)
                                        {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                notes::copy_one(n, Some(i), &this.scene),
                                            ));
                                            this.show_flash("Copied the note", cx);
                                        }
                                    },
                                )),
                            )
                            .child(
                                text_button(SharedString::from(format!("del-{id}")), "✕", false)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.delete_note(&del_id, cx);
                                    })),
                            ),
                    )
                    .child(div().child(n.text.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(notes::region_text(n.region.as_ref())),
                    )
                    .children(thumb),
            );
        }
        col = col.child(list);
        if !self.notes.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .gap_1()
                    .p_3()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(text_button("nclear", "Clear", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.notes.clear();
                            this.hover_note = None;
                            this.send_marks();
                            this.persist(cx);
                            cx.notify();
                        },
                    )))
                    .child(div().flex_1())
                    .child(
                        text_button("ncopy", "Copy all for the agent", true).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(notes::copy_all(
                                    &this.notes,
                                    &this.scene,
                                )));
                                this.show_flash(&format!("Copied {} notes", this.notes.len()), cx);
                            },
                        )),
                    ),
            );
        }
        col.child(div().flex_1().min_h_0().child(self.chat.clone()))
    }
}

impl Render for SceneWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.current_t();
        if self.playing {
            window.request_animation_frame();
        }
        let this = cx.entity();
        let slot = self.slot.clone();
        let web = self.web.clone();
        let bar_cell = self.bar.clone();
        let drawing = matches!(self.mode, Mode::Drawing { .. });

        // The scene's slot: GPUI lays it out and the webview follows it.
        let scene_slot = div()
            .id("slot")
            .flex_1()
            .min_h_0()
            .relative()
            .bg(rgb(STAGE))
            .when(drawing, |d| d.cursor(CursorStyle::Crosshair))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    if !matches!(this.mode, Mode::Editing { .. }) {
                        window.focus(&this.focus, cx);
                    }
                    if let Mode::Drawing { drag } = &mut this.mode {
                        *drag = Some((e.position, e.position));
                        this.send_marks();
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        // WebKit sizes its content in whole points; snap
                        // outward so a fractional layout never leaves an
                        // uncovered sliver.
                        let r = snap_out(
                            f64::from(bounds.origin.x),
                            f64::from(bounds.origin.y),
                            f64::from(bounds.size.width),
                            f64::from(bounds.size.height),
                        );
                        slot.set(ViewRect {
                            x: r.0,
                            y: r.1,
                            w: r.2,
                            h: r.3,
                        });
                        if let Some(w) = &web {
                            w.set_frame(r);
                        }
                    },
                    move |_, _, window, _| {
                        let on_move = this.clone();
                        window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                            if phase != gpui::DispatchPhase::Bubble
                                || e.pressed_button != Some(MouseButton::Left)
                            {
                                return;
                            }
                            on_move.update(cx, |this, cx| {
                                if this.scrubbing {
                                    this.scrub_to(e.position.x, cx);
                                } else if let Mode::Drawing { drag: Some((a, _)) } = this.mode {
                                    this.mode = Mode::Drawing {
                                        drag: Some((a, e.position)),
                                    };
                                    this.send_marks();
                                }
                            });
                        });
                        let on_up = this.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                            if phase != gpui::DispatchPhase::Bubble {
                                return;
                            }
                            on_up.update(cx, |this, cx| {
                                this.scrubbing = false;
                                if let Some(region) = this.drag_region() {
                                    this.open_editor(Some(region), window, cx);
                                }
                            });
                        });
                    },
                )
                .absolute()
                .size_full(),
            );

        let bar = div()
            .relative()
            .flex_none()
            .px_4()
            .pt_3()
            .pb_2()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                canvas(move |b, _, _| bar_cell.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(self.render_track(t, cx))
            .child(self.render_controls(t, cx));
        // Under the track, over the controls: never over the scene.
        let tip = self.hover_t.map(|h| {
            let tb = self.track.get();
            let bb = self.bar.get();
            let dur = self.meta.as_ref().map_or(1.0, |m| m.duration.max(0.001));
            let x = tb.origin.x - bb.origin.x + tb.size.width * (h / dur) as f32;
            let label = match self.segment_at(h) {
                Some(s) => format!("{} · {}", clock(h), s.name()),
                None => clock(h),
            };
            div()
                .absolute()
                .top(tb.origin.y - bb.origin.y + tb.size.height + px(4.))
                .left((x - px(60.)).max(px(4.)))
                .px_2()
                .py_0p5()
                .rounded_md()
                .bg(rgb(0x000000))
                .border_1()
                .border_color(rgb(BORDER))
                .text_xs()
                .child(label)
        });
        let bar = bar.children(tip);

        let mut key_context = KeyContext::default();
        key_context.add("Player");
        if drawing {
            key_context.add("Drawing");
        }
        div()
            .id("root")
            .key_context(key_context)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::toggle_play))
            .on_action(cx.listener(|this, _: &StepBack, _, cx| this.step(-1.0, cx)))
            .on_action(cx.listener(|this, _: &StepFwd, _, cx| this.step(1.0, cx)))
            .on_action(cx.listener(|this, _: &StepBackSec, _, cx| {
                let f = this.fps();
                this.step(-f, cx)
            }))
            .on_action(cx.listener(|this, _: &StepFwdSec, _, cx| {
                let f = this.fps();
                this.step(f, cx)
            }))
            .on_action(cx.listener(|this, _: &PrevSegment, _, cx| this.jump_segment(-1, cx)))
            .on_action(cx.listener(|this, _: &NextSegment, _, cx| this.jump_segment(1, cx)))
            .on_action(cx.listener(|this, _: &ToggleLoop, _, cx| this.toggle_loop_of(None, cx)))
            .on_action(cx.listener(|this, _: &GoToStart, _, cx| {
                this.seek(0.0);
                cx.notify();
            }))
            .on_action(cx.listener(Self::toggle_help))
            .on_action(cx.listener(Self::annotate))
            .on_action(cx.listener(Self::toggle_notes))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::time_only))
            .on_action(cx.listener(|this, _: &ReloadScene, _, cx| {
                if this.page_up {
                    this.start_load(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                this.persist(cx);
                window.remove_window();
            }))
            .on_action(cx.listener(|_, _: &ToggleFullScreen, window, _| window.toggle_fullscreen()))
            .size_full()
            .flex()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(scene_slot)
                    .children(self.render_strip(cx))
                    .child(bar),
            )
            .when(self.column, |d| d.child(self.render_column(cx)))
    }
}

/// Opens a window for a scene. `server` serves its root.
pub fn open(served: Served, cx: &mut App) -> anyhow::Result<WindowHandle<SceneWindow>> {
    let server = SceneServer::start_with(&served.root, Some(host::control_handler()))?;
    let state = Store::get(cx, &served.scene);
    let content = state
        .window
        .map(|[w, h]| size(px(w), px(h)))
        .unwrap_or_else(|| size(px(1320.), px(820.)));
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::centered(content, cx)),
            window_min_size: Some(size(px(720.), px(420.))),
            focus: true,
            show: true,
            ..Default::default()
        },
        |window, cx| cx.new(|cx| SceneWindow::new(served, server, state, window, cx)),
    )?;
    handle.update(cx, |this, window, cx| {
        window.focus(&this.focus, cx);
        window.activate_window();
    })?;
    Ok(handle)
}
