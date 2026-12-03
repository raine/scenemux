//! One scene, as the main window shows it: the scene in a webview, the
//! timeline and controls below it, and the chat column beside.
//!
//! The host page in the webview plays the scene and reports its time; this
//! view sends it commands, extrapolates the playhead between reports, runs
//! live reload as generations ([`Reload`]), and collects annotations.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine::scene::Served;
use engine::server::{LoadId, SceneServer};
use gpui::prelude::*;
use gpui::{
    App, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, Pixels, Point,
    SharedString, Subscription, Task, Window, actions, px,
};
use serde_json::{Value, json};

use crate::chat::feed::{self, Feed};
use crate::chat::frame::SceneInfo;
use crate::chat::host::{self as chat_host, FrameQuery, Host, Shown};
use crate::chat::record::{Backend, ChatRecord};
use crate::chat::view::{ChatPanel, PanelEvent};
use crate::errors::{self, ErrorLog, SceneError};
use crate::geometry::{Fit, PAD, Region, ViewRect, Zoom, snap_out};
use crate::host::{self, CAPTURE_JS, HOST_PATH};
use crate::notes::{self, Annotation, Shot, ShotStatus, clock, round3};
use crate::reload::{Failed, PAGE_TIMEOUT, Poll, Ready, Reload};
use crate::state::{ProjectState, SPEEDS};
use crate::store::Store;
use crate::watch::Watch;
use crate::webview::WebView;
use crate::capture;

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
        ReloadScene,
        ZoomFit,
        ZoomIn,
        ZoomOut,
        Zoom100,
        SetIn,
        SetOut,
        RenderScene,
        StartRender,
        Slower,
        Faster,
        FocusChat,
        StopAgent,
        NewChat,
    ]
);

/// The popover over the top of the column.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pop {
    Keys,
    Render,
}

/// The narrowest the player column gets: the transport at its most compact.
pub const MIN_PLAYER_W: f32 = 736.0;
/// How long the page may take to answer an inspect before the note is made
/// without its lines.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(2);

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
    /// `window.NAME`: what a render of the scene is called.
    name: Option<String>,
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
        name: v["name"]
            .as_str()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty()),
    }
}

#[derive(Clone)]
enum Mode {
    Watching,
    /// Annotating: waiting for a drag, a click or Enter.
    Drawing {
        drag: Option<(Point<Pixels>, Point<Pixels>)>,
    },
    /// Writing the note for a region (or the time) at frame time `t`, in
    /// the card on the scene.
    /// Writing a note in the card; `note` is the kept note being edited.
    Editing {
        region: Option<Region>,
        t: f64,
        note: Option<String>,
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

/// A drag that started on the timeline.
#[derive(Clone, Copy)]
enum TlDrag {
    /// Moving the playhead.
    Scrub,
    /// Drawing a range on the ruler from `anchor`; a press that doesn't
    /// move is a click, which seeks.
    Range {
        anchor: f64,
        from: Pixels,
        moved: bool,
    },
    /// Moving the range's start or end.
    End { start: bool },
}

/// An error for the status line.
struct Banner {
    /// The generation it belongs to, for closing it.
    generation: u64,
    headline: String,
    sub: Option<String>,
    detail: String,
}

/// The inspect request id for the status caption's line.
const STATUS_INSPECT: &str = "status";

/// A note waiting for the page's inspect answer.
struct Commit {
    note: Annotation,
    to: To,
}

pub struct SceneView {
    pub scene: PathBuf,
    root: PathBuf,
    server: SceneServer,
    web: Option<Rc<WebView>>,
    messages: async_channel::Sender<String>,
    focus: FocusHandle,
    slot: Rc<Cell<ViewRect>>,
    track: Rc<Cell<Bounds<Pixels>>>,
    bar: Rc<Cell<Bounds<Pixels>>>,

    meta: Option<Meta>,
    /// The page's last reported time, and when it arrived.
    t: f64,
    t_at: Instant,
    playing: bool,
    speed: f64,
    /// The looped range: a segment's bounds, or any span set on the ruler.
    range: Option<(f64, f64)>,
    /// The number of the last command sent; older reports are ignored.
    cmd: u64,
    page_up: bool,

    reload: Reload,
    /// When the shown version finished loading.
    loaded_at: Option<Instant>,
    /// The wall-clock time of that load, `14:02:11`.
    loaded_clock: Option<String>,
    /// The scene's `inspect` lines at the paused time.
    inspect_line: Option<SharedString>,
    /// The generation and frame the status caption's inspect line was last
    /// asked for.
    inspect_asked: Cell<Option<(u64, i64)>>,
    /// The frame the agent last asked to see during its turn, and its region.
    agent_look: Option<(f64, Option<Region>)>,
    /// The error details panel is open in the column.
    err_open: bool,
    /// The stage's zoom; `None` fits the scene.
    zoom: Option<Zoom>,
    /// Z is held: the stage shows 100% around the pointer.
    peek: bool,
    /// A pan drag: where it started and the zoom then.
    pan: Option<(gpui::Point<Pixels>, Zoom)>,
    /// The pointer's last position over the stage.
    stage_mouse: Option<gpui::Point<Pixels>>,
    /// The placement last sent to the page: `Some(None)` for fit.
    place_sent: Cell<Option<Option<Fit>>>,
    /// The stage message last sent to the page, as JSON.
    msg_sent: RefCell<String>,
    /// The monospace font family.
    mono: SharedString,
    /// The frame ring last sent to the page.
    ring_sent: Cell<&'static str>,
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
    /// Where the last jump left from, for the return chip.
    ret: Option<f64>,
    /// What a pointer drag that started on the timeline is doing.
    tl_drag: Option<TlDrag>,
    column: bool,
    /// The kept notes' list is shown under their header.
    tray_open: bool,
    /// The chat column's width, and the drag that is resizing it: the
    /// pointer's x and the width when it started.
    chat_w: f32,
    chat_drag: Option<(Pixels, f32)>,
    pop: Option<Pop>,
    /// The popover a click outside it just closed, and when: the click may
    /// be on the button that toggles it, which then leaves it closed.
    pop_dismissed: Option<(Pop, Instant)>,
    render: render::Settings,
    job: Option<render::Job>,
    flash: Option<SharedString>,
    flash_task: Option<Task<()>>,
    /// The title bar leaves room on its left for the window's traffic
    /// lights and the sidebar toggle: the sidebar is hidden.
    inset: bool,
    /// Whether the theme last sent to the page was the dark one.
    theme_sent: Option<bool>,
    chat: Entity<ChatPanel>,
    /// The scene as the agent's hooks and tools see it.
    feed: Feed,
    /// A region shown on the scene for a moment, from a chip in the chat.
    highlight: Option<Region>,
    highlight_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// What a scene is doing, for the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneStatus {
    Quiet,
    /// The agent is taking a turn.
    Working,
    /// The scene's last load or reload failed.
    Failed,
    /// A render is running.
    Rendering,
}

/// The backend of a new chat: `SCENEMUX_AGENT` (`claude` or `pi`), else
/// Claude Code.
pub fn default_backend() -> Backend {
    match std::env::var("SCENEMUX_AGENT").as_deref() {
        Ok("pi") => Backend::Pi,
        _ => Backend::Claude,
    }
}

impl SceneView {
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
                    .update(cx, |this, cx| this.show_frame(q.t, q.region, cx))
                    .unwrap_or_else(|_| Err("the scene has closed".into()));
                let _ = q.reply.send(shown);
            }
        })
        .detach();
        let data_dir =
            crate::state::data_dir().unwrap_or_else(|_| std::env::temp_dir().join("scenemux"));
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
        let owner = cx.weak_entity();
        let tray = cx.new(|_| column::Tray { owner });
        chat.update(cx, |c, _| c.set_slot(tray.into()));

        let subscriptions = vec![
            cx.subscribe(&chat, |this, _, e: &PanelEvent, cx| match e {
                PanelEvent::Seek { t, region } => this.show_chip(*t, *region, cx),
                PanelEvent::Changed => this.persist(cx),
            }),
            cx.on_release(|this, cx| {
                this.persist(cx);
                if let Some(j) = this.job.take() {
                    j.cancel();
                }
            }),
        ];
        let mut this = SceneView {
            scene: served.scene,
            root: served.root,
            server,
            web: None,
            messages,
            focus: cx.focus_handle(),
            slot: Rc::default(),
            track: Rc::default(),
            bar: Rc::default(),
            meta: None,
            t: state.t,
            t_at: Instant::now(),
            playing: false,
            speed: state.speed,
            range: state.range.map(|[a, b]| (a, b)),
            cmd: 0,
            page_up: false,
            reload: Reload::default(),
            loaded_at: None,
            loaded_clock: None,
            inspect_line: None,
            inspect_asked: Cell::new(None),
            agent_look: None,
            err_open: false,
            zoom: None,
            peek: false,
            pan: None,
            stage_mouse: None,
            place_sent: Cell::new(None),
            msg_sent: RefCell::new(String::new()),
            mono: crate::theme::mono(cx),
            ring_sent: Cell::new(""),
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
            ret: None,
            tl_drag: None,
            column: state.column,
            tray_open: true,
            chat_w: Store::app(cx).chat_width,
            chat_drag: None,
            pop: None,
            pop_dismissed: None,
            render: render::Settings::default(),
            job: None,
            flash: None,
            flash_task: None,
            inset: false,
            theme_sent: None,
            chat,
            feed,
            highlight: None,
            highlight_task: None,
            _subscriptions: subscriptions,
        };
        this.create_webview(window);
        this.refresh_watch();
        this
    }

    /// The window's title while this scene is shown.
    pub fn title(&self) -> String {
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
                self.place_sent.set(None);
                self.msg_sent.borrow_mut().clear();
                self.ring_sent.set("");
                let init = json!({ "pad": PAD, "t": self.t, "speed": self.speed, "loop": self.range.map(|(a, b)| [a, b]) });
                self.command(&format!("init({init})"));
                self.eval(&format!("host.icons({})", crate::assets::html_paths()));
                self.send_theme(cx);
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
                self.range = v["loop"]
                    .as_array()
                    .and_then(|r| Some((r.first()?.as_f64()?, r.get(1)?.as_f64()?)));
                if !self.playing || !was_playing {
                    self.persist(cx);
                }
            }
            "ready" => self.on_ready(generation, &v, cx),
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
            "card" => self.on_card(&v, window, cx),
            "hot" => {
                let rects: Vec<(f64, f64, f64, f64)> = v["rects"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| {
                                let n = |i: usize| r.get(i)?.as_f64();
                                Some((n(0)?, n(1)?, n(2)?, n(3)?))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(w) = &self.web {
                    w.set_hot(&rects);
                }
            }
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
        cx: &mut Context<Self>,
    ) {
        if let Ready::Commit { .. } = self.reload.ready(generation) {
            self.meta = Some(parse_meta(v));
            self.loaded_clock = Some(clock_now());
            if self.loaded_at.replace(Instant::now()).is_some() {
                self.eval("host.flash()");
            }
            self.dismissed = None;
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

    /// The `frame` tool's request. The player stays where the user left it;
    /// the status caption says which frame the agent is looking at.
    fn show_frame(
        &mut self,
        t: f64,
        region: Option<Region>,
        cx: &mut Context<Self>,
    ) -> Result<Shown, String> {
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
        self.agent_look = Some((shown.t, region));
        cx.notify();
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
        self.leave_range_for(t);
        self.seek(t);
        cx.notify();
    }

    /// A chip in the chat was clicked: its time, with its region shown.
    fn show_chip(&mut self, t: f64, region: Option<Region>, cx: &mut Context<Self>) {
        self.ret = Some(self.current_t());
        self.go_to(t, cx);
        self.highlight = region;
        self.send_marks();
        self.highlight_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2500))
                .await;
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
            s.take_report().unwrap_or_else(|| {
                feed::report(&s.scene.errors, s.scene.generation, s.scene.failed)
            })
        });
        let text = format!(
            "The scene in the app reports these errors. Fix them, or tell me why they can't be \
             fixed.\n\n{report}"
        );
        self.chat.update(cx, |c, cx| c.send_text(text, cx));
    }

    /// The error the status line shows: the newest failed load, or the
    /// shown scene's errors, unless closed.
    fn banner(&self) -> Option<Banner> {
        let describe = |list: Vec<&SceneError>| -> Option<String> {
            let first = list.iter().find(|e| e.kind != "load").or(list.first())?;
            let mut s = first.message.clone();
            if let Some(at) = first.location() {
                s = format!("{s} · {at}");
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
            let (headline, sub) = if self.reload.shown().is_some() {
                let at = self.loaded_clock.as_deref().map(|c| format!(" · {c}")).unwrap_or_default();
                ("Reload failed", format!("showing last good version{at}"))
            } else {
                ("Load failed", "no earlier version to show".into())
            };
            return Some(Banner {
                generation: f,
                headline: headline.into(),
                sub: Some(sub),
                detail,
            });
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
        Some(Banner {
            generation: shown,
            headline,
            sub: None,
            detail,
        })
    }

    /// The errors as the agent would get them, for the clipboard.
    fn error_report(&self) -> String {
        self.feed
            .with(|s| feed::report(&s.scene.errors, s.scene.generation, s.scene.failed))
    }

    // ---------- Playback ----------

    fn fps(&self) -> f64 {
        self.meta.as_ref().map_or(60.0, |m| m.fps)
    }

    /// Where playback runs: the looped range, else the whole scene.
    fn bounds(&self) -> (f64, f64) {
        let Some(m) = &self.meta else {
            return (0.0, 0.0);
        };
        self.range.unwrap_or((0.0, m.duration))
    }

    /// The segment whose bounds are the looped range.
    fn looped_segment(&self) -> Option<&Segment> {
        let (a, b) = self.range?;
        let half = 0.5 / self.fps();
        self.meta
            .as_ref()?
            .segments
            .iter()
            .find(|s| (s.start - a).abs() < half && (s.end - b).abs() < half)
    }

    /// Stops looping when `t` is outside the range.
    fn leave_range_for(&mut self, t: f64) {
        if let Some((a, b)) = self.range
            && (t < a || t > b)
        {
            self.set_range(None);
        }
    }

    /// The playhead time, extrapolated between the page's reports.
    fn current_t(&self) -> f64 {
        if !self.playing || self.meta.is_none() {
            return self.t;
        }
        let (a, b) = self.bounds();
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
        let (a, b) = self.bounds();
        let t = t.clamp(a, b.max(a));
        self.set_t(t);
        self.command(&format!("seek({})", notes::js_number(t)));
    }

    fn set_range(&mut self, r: Option<(f64, f64)>) {
        let r = r
            .map(|(a, b)| (a.min(b), a.max(b)))
            .filter(|(a, b)| b - a >= 0.5 / self.fps());
        self.range = r;
        self.command(&format!(
            "setLoop({})",
            json!(r.map(|(a, b)| [notes::round3(a), notes::round3(b)]))
        ));
    }

    /// Sets the range's start (`I`) or end (`O`) at the playhead. With no
    /// range the other end is the current segment's, else the scene's.
    fn set_range_end(&mut self, start: bool, cx: &mut Context<Self>) {
        let Some(m) = &self.meta else { return };
        let t = self.current_t();
        let (a, b) = self.range.unwrap_or_else(|| {
            self.segment_at(t)
                .map_or((0.0, m.duration), |s| (s.start, s.end))
        });
        let r = if start { (t, b.max(t)) } else { (a.min(t), t) };
        self.set_range(Some(r));
        cx.notify();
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
        let (a, b) = self.bounds();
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
        if self.looped_segment().is_some_and(|l| l.id != target.id) {
            self.set_range(Some((target.start, target.end)));
        } else {
            self.leave_range_for(target.start);
        }
        self.seek(target.start);
        cx.notify();
    }

    /// Loops a segment (the current one by default), or clears the range.
    fn toggle_loop_of(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if id.is_none() && self.range.is_some() {
            self.set_range(None);
            cx.notify();
            return;
        }
        let t = self.current_t();
        let Some(id) = id.or_else(|| self.segment_at(t).map(|s| s.id.clone())) else {
            return;
        };
        if self.looped_segment().is_some_and(|s| s.id == id) {
            self.set_range(None);
        } else if let Some(seg) = self
            .meta
            .as_ref()
            .and_then(|m| m.segments.iter().find(|s| s.id == id))
            .cloned()
        {
            self.set_range(Some((seg.start, seg.end)));
            if t < seg.start || t >= seg.end {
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
        let (a, b) = self.bounds();
        // Scrubbing outside the looped range stops the loop.
        if self.range.is_some() && (t < a || t > b) {
            self.set_range(None);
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
        if !matches!(self.mode, Mode::Editing { .. }) && self.meta.is_some() {
            self.open_editor(None, window, cx);
        }
    }

    fn open_editor(&mut self, region: Option<Region>, _: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Editing {
            region,
            t: round3(self.current_t()),
            note: None,
        };
        self.send_marks();
        self.send_card();
        if let Some(w) = &self.web {
            w.focus();
        }
        cx.notify();
    }

    /// Opens the card on a kept note, at its frame.
    fn edit_note(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(n) = self.notes.iter().find(|n| n.id == id) else {
            return;
        };
        let (t, region) = (n.t, n.region);
        if matches!(self.mode, Mode::Drawing { .. }) {
            self.stop_annotating(window, cx);
        }
        self.go_to(t, cx);
        self.mode = Mode::Editing {
            region,
            t,
            note: Some(id.to_string()),
        };
        self.send_marks();
        self.send_card();
        if let Some(w) = &self.web {
            w.focus();
        }
        cx.notify();
    }

    /// Sends kept notes to the chat: one, or all of them after what's in the
    /// composer.
    fn send_kept(&mut self, id: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let (sent, kept): (Vec<_>, Vec<_>) = self
            .notes
            .drain(..)
            .partition(|n| id.is_none_or(|id| n.id == id));
        self.notes = kept;
        if sent.is_empty() {
            return;
        }
        self.hover_note = None;
        self.chat
            .update(cx, |c, cx| c.send_notes(id.is_none(), sent, window, cx));
        self.send_marks();
        self.persist(cx);
        cx.notify();
    }

    /// Shows the note card for the note being written, or hides it.
    fn send_card(&self) {
        let card = match &self.mode {
            Mode::Editing { region, t, note } => {
                let (region, t) = (*region, *t);
                let text = note
                    .as_ref()
                    .and_then(|id| self.notes.iter().find(|n| &n.id == id))
                    .map(|n| n.text.clone())
                    .unwrap_or_default();
                let (kind, title) = match region {
                    Some(Region::Rect { .. }) => ("annot", "Region"),
                    Some(Region::Point { .. }) => ("target", "Point"),
                    None => ("clock", "This frame"),
                };
                json!({
                    "rect": region.map(|r| r.to_json()),
                    "kind": kind,
                    "title": title,
                    "t": transport::tc(t),
                    "frame": format!("f{}", (t * self.fps()).round() as i64),
                    "seg": self.segment_at(t).map(|s| s.name().to_string()).unwrap_or_default(),
                    "placeholder": "What should change here?",
                    "text": text,
                })
            }
            _ => Value::Null,
        };
        self.eval(&format!("host.card({card})"));
    }

    /// What the user did in the note card.
    fn on_card(&mut self, v: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let text = v["text"].as_str().unwrap_or("").trim().to_string();
        match v["act"].as_str() {
            Some("send") => self.commit(To::Chat, text, window, cx),
            Some("keep") => self.commit(To::Keep, text, window, cx),
            Some("copy") => self.commit(To::Copy, text, window, cx),
            Some("cancel") => self.stop_annotating(window, cx),
            Some("back") => {
                if let Mode::Editing { t, .. } = self.mode {
                    self.go_to(t, cx);
                }
            }
            _ => {}
        }
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.pop.is_some() {
            self.pop = None;
        } else if !matches!(self.mode, Mode::Watching) {
            self.stop_annotating(window, cx);
        } else if self.dismissed != self.banner().map(|b| b.generation) {
            self.dismissed = self.banner().map(|b| b.generation);
        } else if self.range.is_some() {
            self.set_range(None);
        }
        cx.notify();
    }

    fn stop_annotating(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_editing = matches!(self.mode, Mode::Editing { .. });
        self.mode = Mode::Watching;
        if was_editing {
            self.send_card();
            if let Some(w) = &self.web {
                w.blur();
            }
        }
        window.focus(&self.focus, cx);
        self.send_marks();
        cx.notify();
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
            .filter(|(_, n)| {
                !matches!(&self.mode, Mode::Editing { note: Some(id), .. } if *id == n.id)
            })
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
            Mode::Editing { region, .. } => (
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

    /// The frame's ring: what the player is in the middle of.
    fn ring(&self) -> &'static str {
        if matches!(self.mode, Mode::Drawing { .. }) {
            "annotate"
        } else if self
            .reload
            .last_failure()
            .is_some_and(|f| Some(f) != self.dismissed)
        {
            "error"
        } else if self.agent_look.is_some() {
            "agent"
        } else {
            ""
        }
    }

    /// The theme's colours for the page: the letterbox and the frame's ring.
    fn send_theme(&mut self, cx: &App) {
        let t = crate::theme::theme(cx);
        self.theme_sent = Some(t.dark);
        let css = crate::theme::Theme::css;
        let vars = json!({
            "--stage": css(t.stage),
            "--ring": css(t.frame_ring),
            "--accent": css(t.accent),
            "--err": css(t.err),
            "--agent": css(t.agent),
            "--ok": css(t.ok),
            "--tx": css(t.tx),
            "--tx2": css(t.tx2),
            "--tx3": css(t.tx3),
            "--note": css(t.note),
            "--note-ink": css(t.note_ink),
            "--raise": css(t.raise),
            "--raise2": css(t.raise2),
            "--line2": css(t.line2),
            "--panel": css(t.panel),
            "--accent-line": css(t.accent_line),
            "--accent-bg": css(t.accent_bg),
            "--accent-fill": css(t.accent_fill),
            "--fsh": if t.dark { "0 0 0 0 transparent" } else { "0 2px 12px rgba(0,0,0,.12)" },
        });
        self.eval(&format!("host.theme({vars})"));
    }

    /// What the stage says in place of a scene that never loaded.
    fn stage_message(&self) -> Value {
        if self.reload.shown().is_some() {
            return Value::Null;
        }
        let Some(f) = self.reload.last_failure() else {
            return Value::Null;
        };
        let name = self
            .scene
            .file_name()
            .map_or_else(|| "The scene".into(), |n| n.to_string_lossy().into_owned());
        let code = self.errors.of(f).next().map(|e| match e.location() {
            Some(at) => format!("{}\n    at {at}", e.message),
            None => e.message.clone(),
        });
        json!({
            "title": format!("{name} could not load"),
            "body": "There is no earlier version to show. The scene appears here on the next \
                     successful reload.",
            "code": code,
        })
    }

    /// Sends the stage message when it changed.
    fn sync_message(&self) {
        if !self.page_up {
            return;
        }
        let m = self.stage_message().to_string();
        if *self.msg_sent.borrow() != m {
            self.eval(&format!("host.message({m})"));
            *self.msg_sent.borrow_mut() = m;
        }
    }

    /// Sends the frame's ring when it changed.
    fn sync_ring(&self) {
        let ring = self.ring();
        if self.page_up && ring != self.ring_sent.get() {
            self.ring_sent.set(ring);
            self.eval(&format!("host.marks({})", json!({ "ring": ring })));
        }
    }

    /// Makes the note in the editor: asks the page what's under its region,
    /// starts its screenshot, then copies or keeps it once the page answers.
    fn commit(&mut self, to: To, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Mode::Editing { region, t, note } = self.mode.clone() else {
            return;
        };
        if text.is_empty() {
            self.show_flash("Write the note first", cx);
            return;
        }
        if let Some(id) = note {
            self.commit_edit(&id, to, text, window, cx);
            return;
        }
        let fps = self.fps();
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

    /// The zoom the stage shows: a peek at 100% around the pointer while Z
    /// is held, else the chosen zoom.
    fn view_zoom(&self) -> Option<Zoom> {
        if !self.peek {
            return self.zoom;
        }
        let v = ViewRect {
            zoom: self.zoom,
            ..self.slot.get()
        };
        let (mx, my) = self
            .stage_mouse
            .map_or((v.x + v.w / 2.0, v.y + v.h / 2.0), |p| {
                (f64::from(p.x), f64::from(p.y))
            });
        let s = v.to_scene(mx, my);
        Some(Zoom::anchored(1.0, s, (mx - v.x, my - v.y), v.w, v.h))
    }

    /// Tells the page where to put the scene when that changed.
    fn sync_place(&self) {
        if !self.page_up {
            return;
        }
        let v = ViewRect {
            zoom: self.view_zoom(),
            ..self.slot.get()
        };
        let want = v.zoom.map(|_| v.fit());
        if self.place_sent.get() != Some(want) {
            self.place_sent.set(Some(want));
            let p = want.map_or(Value::Null, |f| json!({ "k": f.k, "ox": f.ox, "oy": f.oy }));
            self.eval(&format!("host.place({p})"));
        }
    }

    /// Fit's scale for the stage as it is now.
    fn fit_k(&self) -> f64 {
        ViewRect {
            zoom: None,
            ..self.slot.get()
        }
        .fit()
        .k
    }

    /// Zooms to `k` about the stage's centre; at or below fit, fits.
    fn set_zoom(&mut self, k: Option<f64>, cx: &mut Context<Self>) {
        let v = ViewRect {
            zoom: self.zoom,
            ..self.slot.get()
        };
        self.zoom = k.filter(|k| *k > self.fit_k() + 1e-3).map(|k| {
            let (cx, cy) = v.to_scene(v.x + v.w / 2.0, v.y + v.h / 2.0);
            Zoom { k, cx, cy }.clamped(v.w, v.h, PAD)
        });
        cx.notify();
    }

    /// The next zoom step in or out from the current scale.
    fn zoom_step(&mut self, dir: i32, cx: &mut Context<Self>) {
        const STEPS: [f64; 8] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0];
        let cur = self.zoom.map_or(self.fit_k(), |z| z.k);
        let next = if dir > 0 {
            STEPS
                .iter()
                .find(|k| **k > cur + 1e-3)
                .copied()
                .or(self.zoom.map(|z| z.k))
        } else {
            STEPS.iter().rev().find(|k| **k < cur - 1e-3).copied()
        };
        self.set_zoom(next, cx);
    }

    /// Moves a zoomed scene by a pointer delta.
    fn pan_by(&mut self, from: Zoom, dx: f64, dy: f64, cx: &mut Context<Self>) {
        let v = self.slot.get();
        self.zoom = Some(
            Zoom {
                cx: from.cx - dx / from.k,
                cy: from.cy - dy / from.k,
                ..from
            }
            .clamped(v.w, v.h, PAD),
        );
        cx.notify();
    }

    /// Asks the page for the inspect line of the frame on screen, once per
    /// frame and version.
    fn ask_inspect(&self, now: f64) {
        let Some(generation) = self.reload.shown() else {
            return;
        };
        let key = (generation, (now * self.fps()).round() as i64);
        if self.inspect_asked.get() != Some(key) {
            self.inspect_asked.set(Some(key));
            self.eval(&format!("host.inspect({}, null)", json!(STATUS_INSPECT)));
        }
    }

    fn on_inspect(&mut self, v: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let id = v["id"].as_str().unwrap_or("");
        let generation = v["gen"].as_u64().unwrap_or(0);
        if id == STATUS_INSPECT {
            let lines: Vec<&str> = v["lines"]
                .as_array()
                .map(|a| a.iter().filter_map(|l| l.as_str()).collect())
                .unwrap_or_default();
            let line = (!lines.is_empty()).then(|| SharedString::from(lines.join(" · ")));
            if line != self.inspect_line {
                self.inspect_line = line;
                cx.notify();
            }
            return;
        }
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
                self.eval(&format!("host.pill({})", json!(format!("Kept note {}", self.notes.len()))));
                self.send_marks();
                self.persist(cx);
            }
            To::Chat => {
                self.chat
                    .update(cx, |c, cx| c.send_notes(false, vec![note], window, cx));
            }
        }
        cx.notify();
    }

    /// The card on a kept note closed with `to`: it keeps the new text, is
    /// copied with it, or leaves for the chat.
    fn commit_edit(&mut self, id: &str, to: To, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_annotating(window, cx);
        let Some(i) = self.notes.iter().position(|n| n.id == id) else {
            return;
        };
        self.notes[i].text = text;
        match to {
            To::Keep => {
                self.eval(&format!("host.pill({})", json!(format!("Updated note {}", i + 1))));
                self.persist(cx);
            }
            To::Copy => {
                let n = &self.notes[i];
                cx.write_to_clipboard(ClipboardItem::new_string(notes::copy_one(n, Some(i), &self.scene)));
                self.show_flash("Copied the note", cx);
                self.persist(cx);
            }
            To::Chat => self.send_kept(Some(id), window, cx),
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
            range: self.range.map(|(a, b)| [a, b]),
            column: self.column,
            notes: self.notes.clone(),
            chat: Some(self.chat.read(cx).record.clone()).filter(|r| r.started()),
        }
    }

    /// Shows or hides the scene's page, as the sidebar switches scenes. A
    /// hidden scene stops playing.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if shown {
            // Another scene may have resized the chat column.
            self.chat_w = Store::app(cx).chat_width;
        }
        if !shown && self.playing {
            let t = self.current_t();
            self.set_t(t);
            self.playing = false;
            self.command("pause()");
        }
        if !shown {
            self.peek = false;
            self.pan = None;
            self.tl_drag = None;
            self.chat_drag = None;
        }
        if let Some(w) = &self.web {
            if !shown {
                w.blur();
            }
            w.set_hidden(!shown);
        }
        cx.notify();
    }

    pub fn set_inset(&mut self, inset: bool, cx: &mut Context<Self>) {
        if self.inset != inset {
            self.inset = inset;
            cx.notify();
        }
    }

    pub fn focus_handle_of(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn chat(&self) -> &Entity<ChatPanel> {
        &self.chat
    }

    /// What the sidebar shows beside the scene.
    pub fn sidebar_status(&self, cx: &App) -> SceneStatus {
        if self.chat.read(cx).busy() {
            SceneStatus::Working
        } else if self.reload.last_failure().is_some() {
            SceneStatus::Failed
        } else if self.job.is_some() {
            SceneStatus::Rendering
        } else {
            SceneStatus::Quiet
        }
    }

    /// Whether nothing is going on that unloading the scene would stop: no
    /// agent turn and no render.
    pub fn idle(&self, cx: &App) -> bool {
        !self.chat.read(cx).busy() && self.job.is_none()
    }

    pub fn persist(&self, cx: &mut App) {
        let state = self.project_state(cx);
        Store::set(cx, &self.scene, state);
    }

    fn step_speed(&mut self, by: isize, cx: &mut Context<Self>) {
        let i = SPEEDS.iter().position(|s| *s == self.speed).unwrap_or(2) as isize;
        let next = (i + by).clamp(0, SPEEDS.len() as isize - 1) as usize;
        self.set_speed(SPEEDS[next], cx);
    }

    fn focus_chat(&mut self, _: &FocusChat, window: &mut Window, cx: &mut Context<Self>) {
        self.column = true;
        self.chat.update(cx, |c, cx| c.focus_composer(window, cx));
        cx.notify();
    }

    fn toggle_help(&mut self, _: &ToggleHelp, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_pop(Pop::Keys, cx);
    }

    fn render_scene(&mut self, _: &RenderScene, _: &mut Window, cx: &mut Context<Self>) {
        if !self.render_blocked() || self.pop == Some(Pop::Render) {
            self.toggle_pop(Pop::Render, cx);
        }
    }

    fn start_render_action(&mut self, _: &StartRender, _: &mut Window, cx: &mut Context<Self>) {
        if self.pop == Some(Pop::Render) {
            self.start_render(cx);
        }
    }

    /// Opens a popover, showing the column it opens in, or closes it.
    fn toggle_pop(&mut self, pop: Pop, cx: &mut Context<Self>) {
        let just_closed = self
            .pop_dismissed
            .take()
            .is_some_and(|(p, at)| p == pop && at.elapsed() < Duration::from_millis(500));
        if self.pop == Some(pop) || just_closed {
            self.pop = None;
        } else {
            self.pop = Some(pop);
            self.column = true;
        }
        cx.notify();
    }

    /// `scenemux open` for this open scene: applies its chat options.
    /// Returns what to tell the user.
    pub fn open_chat(
        &mut self,
        open: crate::ipc::ChatOpen,
        cx: &mut Context<Self>,
    ) -> Option<String> {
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
            cx.notify();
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

impl Focusable for SceneView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

mod chrome;
pub use chrome::{LIGHTS_W, TITLE_H};
pub use timeline::TIMELINE_H;
pub use transport::TRANSPORT_H;
mod column;
mod render;
mod timeline;
mod transport;

/// A view of the scene in `window`, with a server for its root and its
/// saved state.
pub fn new_view(
    served: Served,
    window: &mut Window,
    cx: &mut App,
) -> anyhow::Result<Entity<SceneView>> {
    let server = SceneServer::start_with(&served.root, Some(host::control_handler()))?;
    let state = Store::get(cx, &served.scene);
    Ok(cx.new(|cx| SceneView::new(served, server, state, window, cx)))
}

/// The local wall-clock time, `14:02:11`.
fn clock_now() -> String {
    use objc2_foundation::{NSDate, NSDateFormatter, NSString};
    let f = NSDateFormatter::new();
    f.setDateFormat(Some(&NSString::from_str("HH:mm:ss")));
    f.stringFromDate(&NSDate::now()).to_string()
}
