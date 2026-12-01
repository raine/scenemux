//! The main window: a sidebar of scenes, and the scene picked in it.
//!
//! Every open scene keeps its page, server, file watcher and agent while
//! another is shown, so an agent can work on one scene while the user looks
//! at the next. A scene left hidden and idle for [`UNLOAD_AFTER`] is
//! unloaded: it stays in the sidebar and loads again when picked, its chat
//! resuming from the saved session.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use gpui::prelude::*;
use gpui::{
    App, ClickEvent, Context, CursorStyle, Entity, ExternalPaths, FocusHandle, FontWeight,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Subscription, Task, Window,
    WindowBounds, WindowControlArea, WindowHandle, WindowOptions, actions, div, point, px, size,
};

use crate::chat::agent;
use crate::ipc::ChatOpen;
use crate::scene_view::{self, LIGHTS_W, MIN_PLAYER_W, SceneStatus, SceneView, TITLE_H};
use crate::state::{AppState, SIDEBAR_WIDTH};
use crate::store::Store;
use crate::theme::{self, Theme, text};
use crate::ui;

actions!(
    shell,
    [ToggleSidebar, CloseScene, NextScene, PrevScene, NewScene, ToggleFullScreen]
);

/// Shows the sidebar's `n`th open scene.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = shell, no_json)]
pub struct SelectScene(pub usize);

/// How long a hidden scene with nothing going on stays loaded.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(15 * 60);

/// How many recent scenes the sidebar lists below the open ones.
const RECENT: usize = 8;

/// The main window, while it's open.
struct Main(WindowHandle<Shell>);

impl gpui::Global for Main {}

/// A scene in the sidebar.
struct Slot {
    scene: PathBuf,
    /// The loaded scene; `None` until it's first shown, and after it's
    /// unloaded.
    view: Option<Entity<SceneView>>,
    /// When the scene was hidden, while it is.
    hidden_at: Option<Instant>,
    /// The agent finished a turn while the scene was hidden.
    unseen: bool,
    /// The agent was taking a turn when last looked at.
    busy: bool,
    /// Why the scene couldn't load.
    error: Option<String>,
    _watch: Vec<Subscription>,
}

impl Slot {
    fn new(scene: PathBuf) -> Self {
        Slot {
            scene,
            view: None,
            hidden_at: None,
            unseen: false,
            busy: false,
            error: None,
            _watch: vec![],
        }
    }
}

pub struct Shell {
    slots: Vec<Slot>,
    current: Option<usize>,
    sidebar: bool,
    sidebar_w: f32,
    /// A drag resizing the sidebar: the pointer's x and the width when it
    /// started.
    sidebar_drag: Option<(Pixels, f32)>,
    /// The content size to restore, last seen outside full screen.
    size: Option<[f32; 2]>,
    recent: Vec<(PathBuf, u64)>,
    focus: FocusHandle,
    /// Why the last open or new scene failed.
    error: Option<String>,
    /// The window title last set.
    title: String,
    _subscriptions: Vec<Subscription>,
    _sweep: Task<()>,
}

/// The main window, opened if needed. A new window lists the scenes open
/// when the app last ran and, with `restore`, shows the one that was shown.
pub fn main_window(restore: bool, cx: &mut App) -> Result<WindowHandle<Shell>> {
    if let Some(h) = cx.try_global::<Main>().map(|m| m.0) {
        return Ok(h);
    }
    let app = Store::app(cx);
    let content = app
        .window
        .map(|[w, h]| size(px(w), px(h)))
        .unwrap_or_else(|| size(px(1320. + SIDEBAR_WIDTH.1), px(840.)));
    let current = app.current.clone();
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::centered(content, cx)),
            window_min_size: Some(size(px(MIN_PLAYER_W), px(520.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: None,
                appears_transparent: true,
                traffic_light_position: Some(point(px(13.), px(13.))),
            }),
            focus: true,
            show: true,
            ..Default::default()
        },
        |window, cx| cx.new(|cx| Shell::new(app, window, cx)),
    )?;
    cx.set_global(Main(handle));
    handle.update(cx, |shell, window, cx| {
        if restore && let Some(i) = current.and_then(|c| shell.index(&c)) {
            shell.select(i, window, cx);
        } else {
            window.focus(&shell.focus, cx);
        }
        window.activate_window();
    })?;
    Ok(handle)
}

/// The main window, if it's open.
pub fn main(cx: &App) -> Option<WindowHandle<Shell>> {
    cx.try_global::<Main>().map(|m| m.0)
}

/// Forgets the main window once it has closed.
pub fn closed(id: gpui::WindowId, cx: &mut App) {
    if main(cx).is_some_and(|h| h.window_id() == id) {
        cx.remove_global::<Main>();
    }
}

impl Shell {
    fn new(app: AppState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            // Render picks the theme; redraw everything when it changes.
            cx.observe_window_appearance(window, |_, window, _| window.refresh()),
            cx.observe_window_bounds(window, |this, window, cx| {
                if !window.is_fullscreen() {
                    let s = window.viewport_size();
                    this.size = Some([f32::from(s.width), f32::from(s.height)]);
                }
                this.save(cx);
            }),
        ];
        let sweep = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(60)).await;
                if this.update(cx, |this, cx| this.unload_idle(cx)).is_err() {
                    break;
                }
            }
        });
        #[cfg(debug_assertions)]
        crate::webview::float_window(window);
        let mut shell = Shell {
            slots: app.open.into_iter().map(Slot::new).collect(),
            current: None,
            sidebar: app.sidebar,
            sidebar_w: app.sidebar_width,
            sidebar_drag: None,
            size: app.window,
            recent: vec![],
            focus: cx.focus_handle(),
            error: None,
            title: String::new(),
            _subscriptions: subscriptions,
            _sweep: sweep,
        };
        shell.refresh_recent(cx);
        shell
    }

    fn index(&self, scene: &Path) -> Option<usize> {
        self.slots.iter().position(|s| s.scene == scene)
    }

    /// Shows `scene`, adding it to the sidebar and loading it if needed, and
    /// applies `chat` to its chat. Returns what to tell the user.
    pub fn open(
        &mut self,
        scene: &Path,
        chat: ChatOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>> {
        let served = engine::scene::served(scene, None)?;
        let i = match self.index(&served.scene) {
            Some(i) => i,
            None => {
                self.slots.push(Slot::new(served.scene.clone()));
                self.slots.len() - 1
            }
        };
        let note = match self.slots[i].view.clone() {
            Some(view) => view.update(cx, |v, cx| v.open_chat(chat, cx)),
            None => {
                let note = Self::apply_chat(&served, chat, cx)?;
                if let Err(e) = self.load(i, served, window, cx) {
                    self.slots.remove(i);
                    self.current = self.current.filter(|c| *c < self.slots.len());
                    return Err(e);
                }
                note
            }
        };
        self.error = None;
        self.select(i, window, cx);
        self.refresh_recent(cx);
        Ok(note)
    }

    /// Applies `chat` to the saved chat of a scene that isn't loaded.
    fn apply_chat(
        served: &engine::scene::Served,
        chat: ChatOpen,
        cx: &mut App,
    ) -> Result<Option<String>> {
        let mut state = Store::get(cx, &served.scene);
        let (replacement, note) = agent::on_open(
            state.chat.as_ref(),
            chat.fork,
            chat.replace,
            chat.new_chat,
            &served.root,
            &crate::state::data_dir()?,
            scene_view::default_backend(),
        );
        if let Some(r) = replacement {
            state.chat = Some(r);
            Store::set(cx, &served.scene, state);
        }
        Ok(note)
    }

    /// Loads the `i`th scene.
    fn load(
        &mut self,
        i: usize,
        served: engine::scene::Served,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let view = scene_view::new_view(served, window, cx)?;
        let chat = view.read(cx).chat().clone();
        let slot = &mut self.slots[i];
        slot.error = None;
        slot.busy = false;
        slot._watch = vec![
            cx.observe(&view, |this, view, cx| this.watch(view.entity_id(), cx)),
            cx.observe(&chat, {
                let id = view.entity_id();
                move |this, _, cx| this.watch(id, cx)
            }),
        ];
        slot.view = Some(view);
        Store::touch(cx, &self.slots[i].scene);
        Ok(())
    }

    /// Notes a hidden scene's agent finishing its turn, for the sidebar.
    fn watch(&mut self, id: gpui::EntityId, cx: &mut Context<Self>) {
        let current = self.current;
        let Some((i, slot)) = self
            .slots
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.view.as_ref().is_some_and(|v| v.entity_id() == id))
        else {
            return;
        };
        let busy = slot
            .view
            .as_ref()
            .is_some_and(|v| v.read(cx).sidebar_status(cx) == SceneStatus::Working);
        if slot.busy && !busy && current != Some(i) {
            slot.unseen = true;
        }
        slot.busy = busy;
        // A hidden scene isn't drawn, so its changes reach the sidebar here.
        if current != Some(i) {
            cx.notify();
        }
    }

    /// Shows the `i`th scene, loading it if needed.
    pub fn select(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.slots.len() {
            return;
        }
        if self.slots[i].view.is_none() {
            let loaded = engine::scene::served(&self.slots[i].scene.clone(), None)
                .and_then(|served| self.load(i, served, window, cx));
            self.slots[i].error = loaded.err().map(|e| format!("{e:#}"));
        }
        if let Some(prev) = self.current.filter(|p| *p != i)
            && let Some(slot) = self.slots.get_mut(prev)
        {
            slot.hidden_at = Some(Instant::now());
            if let Some(v) = &slot.view {
                v.update(cx, |v, cx| v.set_shown(false, cx));
            }
        }
        self.current = Some(i);
        let sidebar = self.sidebar;
        let slot = &mut self.slots[i];
        slot.hidden_at = None;
        slot.unseen = false;
        match &slot.view {
            Some(v) => {
                v.update(cx, |v, cx| {
                    v.set_inset(!sidebar, cx);
                    v.set_shown(true, cx);
                });
                window.focus(&v.read(cx).focus_handle_of(), cx);
            }
            None => window.focus(&self.focus, cx),
        }
        self.save(cx);
        cx.notify();
    }

    /// Removes the `i`th scene from the sidebar, stopping its agent, and
    /// shows a neighbour.
    fn close(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.slots.len() {
            return;
        }
        let slot = self.slots.remove(i);
        if let Some(v) = &slot.view {
            v.update(cx, |v, cx| v.persist(cx));
        }
        drop(slot);
        match self.current {
            Some(c) if c == i => {
                self.current = None;
                if !self.slots.is_empty() {
                    self.select(i.min(self.slots.len() - 1), window, cx);
                } else {
                    window.focus(&self.focus, cx);
                }
            }
            Some(c) if c > i => self.current = Some(c - 1),
            _ => {}
        }
        self.refresh_recent(cx);
        self.save(cx);
        cx.notify();
    }

    /// Unloads scenes left hidden and idle for [`UNLOAD_AFTER`].
    fn unload_idle(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for slot in &mut self.slots {
            let stale = slot.hidden_at.is_some_and(|t| t.elapsed() >= UNLOAD_AFTER);
            if let Some(v) = slot.view.as_ref().filter(|v| stale && v.read(cx).idle(cx)) {
                v.update(cx, |v, cx| v.persist(cx));
                slot.view = None;
                slot._watch.clear();
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Saves every loaded scene's state, as the app quits.
    pub fn persist_all(&self, cx: &mut App) {
        for v in self.slots.iter().filter_map(|s| s.view.clone()) {
            v.update(cx, |v, cx| v.persist(cx));
        }
        self.save(cx);
    }

    fn save(&self, cx: &mut App) {
        Store::set_app(
            cx,
            AppState {
                window: self.size,
                sidebar: self.sidebar,
                sidebar_width: self.sidebar_w,
                open: self.slots.iter().map(|s| s.scene.clone()).collect(),
                current: self.current.map(|i| self.slots[i].scene.clone()),
            },
        );
    }

    fn refresh_recent(&mut self, cx: &App) {
        self.recent = Store::recent(cx, RECENT + self.slots.len())
            .into_iter()
            .filter(|(p, _)| self.index(p).is_none())
            .take(RECENT)
            .collect();
    }

    fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.open(&scene_in(path), ChatOpen::default(), window, cx) {
            self.error = Some(format!("{e:#}"));
            cx.notify();
        }
    }

    /// Asks where to put a new scene, writes the template there and opens it.
    fn new_scene(&mut self, _: &NewScene, window: &mut Window, cx: &mut Context<Self>) {
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let picked = cx.prompt_for_new_path(&home, Some("my-video"));
        cx.spawn_in(window, async move |this, cx| {
            let Some(dir) = picked.await.ok().and_then(|r| r.ok()).flatten() else {
                return;
            };
            this.update_in(cx, |this, window, cx| match engine::init::init(&dir) {
                Ok(_) => this.open_path(&dir, window, cx),
                Err(e) => {
                    this.error = Some(format!("{e:#}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar = !self.sidebar;
        let inset = !self.sidebar;
        for v in self.slots.iter().filter_map(|s| s.view.clone()) {
            v.update(cx, |v, cx| v.set_inset(inset, cx));
        }
        self.save(cx);
        cx.notify();
    }

    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.slots.len() as isize;
        if n == 0 {
            return;
        }
        let at = self.current.map_or(0, |c| c as isize);
        self.select((at + by).rem_euclid(n) as usize, window, cx);
    }

    /// The sidebar is drawn whenever there's no scene to show: it holds
    /// the way to one.
    fn sidebar_shown(&self) -> bool {
        self.sidebar || self.current.is_none()
    }
}

/// The button that shows or hides the sidebar.
pub fn sidebar_toggle(t: &Theme) -> impl IntoElement {
    ui::ib("sidebartog", "sidebarL", t)
        .tooltip(ui::tip("Show / hide the sidebar  ⌃⌘S"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx))
}

/// The scene a dropped or chosen path stands for: a folder's `scene.html`.
fn scene_in(path: &Path) -> PathBuf {
    if path.is_dir() { path.join("scene.html") } else { path.to_path_buf() }
}

/// A scene's name in the sidebar: its folder, with the file name when that
/// isn't `scene.html`.
fn name(path: &Path) -> String {
    let dir = path
        .parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match path.file_stem().map(|s| s.to_string_lossy()).filter(|s| s != "scene") {
        Some(stem) => format!("{dir} / {stem}"),
        None => dir,
    }
}

/// Where a scene's folder is: its parent, with `~` for the home directory.
fn place(path: &Path) -> String {
    let Some(dir) = path.parent().and_then(Path::parent) else {
        return String::new();
    };
    match std::env::home_dir().and_then(|h| dir.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    }
}

impl Shell {
    fn render_sidebar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let header = div()
            .id("sidebar-title")
            .window_control_area(WindowControlArea::Drag)
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .h(px(TITLE_H))
            .pl(px(LIGHTS_W))
            .pr(px(8.))
            .on_click(|e: &ClickEvent, window, _| {
                if e.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .when(self.current.is_some(), |d| d.child(sidebar_toggle(t)));

        let mut list = div().flex().flex_col().px(px(8.)).pb(px(8.));
        if !self.slots.is_empty() {
            list = list.child(section("Open", t));
            for (i, slot) in self.slots.iter().enumerate() {
                list = list.child(self.render_slot(i, slot, t, cx));
            }
        }
        if !self.recent.is_empty() {
            list = list.child(section("Recent", t));
            for (i, (path, _)) in self.recent.iter().enumerate() {
                let p = path.clone();
                list = list.child(
                    row(("recent", i), t)
                        .child(label(path, t.tx2, t))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_path(&p, window, cx)
                        })),
                );
            }
        }

        let footer = div()
            .flex()
            .flex_none()
            .gap(px(2.))
            .p(px(8.))
            .border_t_1()
            .border_color(t.line)
            .child(
                ui::ghost("new-scene", t)
                    .flex_1()
                    .child(ui::icon("plus", 13., t.tx2))
                    .child("New")
                    .tooltip(ui::tip("New scene…  ⌘N"))
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.new_scene(&NewScene, w, cx))),
            )
            .child(
                ui::ghost("open-scene", t)
                    .flex_1()
                    .child(ui::icon("folder", 13., t.tx2))
                    .child("Open")
                    .tooltip(ui::tip("Open scene…  ⌘O"))
                    .on_click(|_, _, cx| crate::app::prompt_for_scene(cx)),
            );

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.sidebar_w))
            .h_full()
            .bg(t.panel)
            .border_r_1()
            .border_color(t.line)
            .child(header)
            .child(
                div()
                    .id("sidebar-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
            .child(footer)
            .child(self.render_resizer(t, cx))
    }

    fn render_slot(&self, i: usize, slot: &Slot, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.current == Some(i);
        let status = slot.view.as_ref().map(|v| v.read(cx).sidebar_status(cx));
        let marker: Option<gpui::AnyElement> = match status {
            Some(SceneStatus::Working) => Some(crate::chat::view::pulse("busy", 7., t.agent)),
            Some(SceneStatus::Failed) => Some(dot(t.err)),
            Some(SceneStatus::Rendering) => Some(ui::icon("export", 12., t.tx2).into_any_element()),
            _ if slot.unseen => Some(dot(t.accent)),
            _ if slot.error.is_some() => Some(dot(t.err)),
            _ => None,
        };
        let tip = match (status, slot.unseen, &slot.error) {
            (Some(SceneStatus::Working), ..) => Some("The agent is working".to_string()),
            (Some(SceneStatus::Failed), ..) => Some("The scene failed to load".into()),
            (Some(SceneStatus::Rendering), ..) => Some("Rendering".into()),
            (_, true, _) => Some("The agent finished while you were away".into()),
            (_, _, Some(e)) => Some(e.clone()),
            _ => None,
        };
        let group = format!("slot{i}");
        let fg = if slot.view.is_some() || selected { t.tx } else { t.tx2 };
        row(("slot", i), t)
            .group(group.clone())
            .when(selected, |d| d.bg(t.raise2))
            .child(label(&slot.scene, fg, t))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(18.))
                    .children(marker.map(|m| {
                        div()
                            .group_hover(group.clone(), |s| s.invisible())
                            .child(m)
                    }))
                    .child(
                        div()
                            .id(("close", i))
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .invisible()
                            .group_hover(group, |s| s.visible())
                            .hover(|s| s.bg(t.line2))
                            .tooltip(ui::tip("Close the scene  ⌘W"))
                            .child(ui::icon("x", 10., t.tx2))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.close(i, window, cx);
                            })),
                    ),
            )
            .when_some(tip, |d, tip| d.tooltip(ui::tip(tip)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select(i, window, cx)))
    }

    fn render_resizer(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = t.accent;
        let dragging = self.sidebar_drag.is_some();
        div()
            .id("sidebar-resize")
            .group("sidebar-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(-5.))
            .w(px(9.))
            .cursor(CursorStyle::ResizeColumn)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    if e.click_count == 2 {
                        this.sidebar_w = SIDEBAR_WIDTH.1;
                        this.save(cx);
                    } else {
                        this.sidebar_drag = Some((e.position.x, this.sidebar_w));
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(3.))
                    .w(px(3.))
                    .when(dragging, |d| d.bg(accent))
                    .group_hover("sidebar-resize", move |s| s.bg(accent)),
            )
    }

    fn render_empty(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = t.accent;
        let drop = div()
            .id("drop")
            .flex()
            .flex_col()
            .items_center()
            .w(px(440.))
            .px(px(20.))
            .pt(px(30.))
            .pb(px(26.))
            .rounded(px(14.))
            .border_2()
            .border_dashed()
            .border_color(t.line2)
            .bg(t.panel)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if let Some(p) = paths.paths().first() {
                    this.open_path(&p.clone(), window, cx);
                }
            }))
            .child(ui::icon("film", 30., t.tx2))
            .child(
                div()
                    .mt(px(12.))
                    .mb(px(4.))
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Open a scene"),
            )
            .child(
                div()
                    .mb(px(16.))
                    .flex()
                    .text_color(t.tx2)
                    .child("Drop a ")
                    .child(div().font_family(theme::mono(cx)).child("scene.html"))
                    .child(" here, or choose one."),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        ui::primary("open", t)
                            .child("Open scene…")
                            .child(ui::keycap_on_fill("⌘O"))
                            .on_click(|_, _, cx| crate::app::prompt_for_scene(cx)),
                    )
                    .child(
                        ui::btn("new", t)
                            .child("New scene…")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.new_scene(&NewScene, w, cx))),
                    ),
            );
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("empty-title")
                    .window_control_area(WindowControlArea::Drag)
                    .flex_none()
                    .h(px(TITLE_H))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move()),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .pb(px(TITLE_H))
                    .child(drop)
                    .children(self.error.clone().map(|e| {
                        div()
                            .mt(px(10.))
                            .max_w(px(440.))
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .bg(t.err_bg)
                            .text_color(t.err)
                            .text_size(text::meta())
                            .child(e)
                    })),
            )
    }

    /// A scene that couldn't load, in place of the scene.
    fn render_failed(&self, slot: &Slot, t: &Theme) -> impl IntoElement {
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("failed-title")
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .h(px(TITLE_H))
                    .pl(px(if self.sidebar { 14. } else { LIGHTS_W }))
                    .when(!self.sidebar, |d| d.child(sidebar_toggle(t)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name(&slot.scene))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move()),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .pb(px(TITLE_H))
                    .child(ui::icon("warn", 22., t.err))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("The scene couldn't open"))
                    .child(
                        div()
                            .max_w(px(520.))
                            .text_color(t.tx2)
                            .text_size(text::meta())
                            .child(slot.error.clone().unwrap_or_default()),
                    ),
            )
    }
}

fn section(title: &'static str, t: &Theme) -> impl IntoElement {
    div()
        .mt(px(10.))
        .mb(px(4.))
        .px(px(8.))
        .text_size(text::micro())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.tx3)
        .child(title.to_uppercase())
}

fn row(id: impl Into<gpui::ElementId>, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = t.raise;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.))
        .pl(px(8.))
        .pr(px(4.))
        .py(px(5.))
        .rounded(px(6.))
        .cursor_default()
        .hover(move |s| s.bg(hover))
}

/// A scene's name over where it is.
fn label(path: &Path, fg: gpui::Hsla, t: &Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .truncate()
                .text_color(fg)
                .font_weight(FontWeight::MEDIUM)
                .child(name(path)),
        )
        .child(
            div()
                .truncate()
                .text_size(text::micro())
                .text_color(t.tx3)
                .child(place(path)),
        )
}

fn dot(color: gpui::Hsla) -> gpui::AnyElement {
    div()
        .flex_none()
        .size(px(7.))
        .rounded_full()
        .bg(color)
        .into_any_element()
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::sync(window, cx);
        let t = theme::theme(cx).clone();
        let shown = self.current.and_then(|i| self.slots.get(i));
        let title = match shown {
            Some(s) => s.view.as_ref().map_or_else(|| name(&s.scene), |v| v.read(cx).title()),
            None => "Scenemux".into(),
        };
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        let main: gpui::AnyElement = match shown {
            Some(Slot { view: Some(v), .. }) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(v.clone())
                .into_any_element(),
            Some(slot) => self.render_failed(slot, &t).into_any_element(),
            None => self.render_empty(&t, cx).into_any_element(),
        };
        div()
            .id("shell")
            .key_context("Shell")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::new_scene))
            .on_action(cx.listener(|this, _: &CloseScene, window, cx| match this.current {
                Some(i) => this.close(i, window, cx),
                None => window.remove_window(),
            }))
            .on_action(cx.listener(|this, _: &NextScene, window, cx| this.step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevScene, window, cx| this.step(-1, window, cx)))
            .on_action(cx.listener(|this, a: &SelectScene, window, cx| this.select(a.0, window, cx)))
            .on_action(cx.listener(|_, _: &ToggleFullScreen, window, _| window.toggle_fullscreen()))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if let Some((x0, w0)) = this.sidebar_drag {
                    if !e.dragging() {
                        this.sidebar_drag = None;
                        this.save(cx);
                    } else {
                        let w = (w0 + f32::from(e.position.x - x0))
                            .clamp(SIDEBAR_WIDTH.0, SIDEBAR_WIDTH.2);
                        this.sidebar_w = w;
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.sidebar_drag.take().is_some() {
                        this.save(cx);
                        cx.notify();
                    }
                }),
            )
            .size_full()
            .flex()
            .bg(t.win)
            .text_color(t.tx)
            .text_size(text::body())
            .when(self.sidebar_shown(), |d| d.child(self.render_sidebar(&t, cx)))
            .child(main)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_places() {
        assert_eq!(name(Path::new("/w/launch/scene.html")), "launch");
        assert_eq!(name(Path::new("/w/launch/teaser.html")), "launch / teaser");
        assert_eq!(place(Path::new("/w/launch/scene.html")), "/w");
        if let Some(home) = std::env::home_dir() {
            assert_eq!(place(&home.join("code/demo/v/scene.html")), "~/code/demo");
        }
    }
}
