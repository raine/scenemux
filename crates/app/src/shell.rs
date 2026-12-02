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
    [ToggleSidebar, ArchiveScene, NextScene, PrevScene, NewScene, ToggleFullScreen]
);

/// Shows the sidebar's `n`th open scene.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = shell, no_json)]
pub struct SelectScene(pub usize);

/// How long a hidden scene with nothing going on stays loaded.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(15 * 60);

/// How many recent scenes fill an empty sidebar.
const SEED: usize = 8;

/// How many archived scenes the app remembers.
const ARCHIVED_KEPT: usize = 50;

/// How long the toast offering Undo stays up.
const TOAST_FOR: Duration = Duration::from_secs(5);

/// The toast after a scene is archived, offering to undo it.
struct Toast {
    scene: PathBuf,
    /// Where the scene was in the list.
    index: usize,
    /// Hides the toast; dropped while the pointer is over it.
    dismiss: Option<Task<()>>,
}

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
    focus: FocusHandle,
    /// Why the last open or new scene failed.
    error: Option<String>,
    /// The window title last set.
    title: String,
    /// Scenes archived from the list, the most recently archived first.
    archived: Vec<PathBuf>,
    /// The Archived section lists its scenes.
    archived_open: bool,
    toast: Option<Toast>,
    /// Redraws the sidebar while a scene's dot pulses.
    ticker: ui::LoopTicker,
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
        let shown = current.and_then(|c| shell.index(&c)).unwrap_or(0);
        if restore && shown < shell.slots.len() {
            shell.select(shown, window, cx);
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
        // A sidebar that has never listed anything starts with the scenes
        // opened most recently.
        let open = if app.open.is_empty() {
            Store::recent(cx, SEED + app.archived.len())
                .into_iter()
                .map(|(p, _)| p)
                .filter(|p| !app.archived.contains(p))
                .take(SEED)
                .collect()
        } else {
            app.open
        };
        Shell {
            slots: open.into_iter().map(Slot::new).collect(),
            current: None,
            sidebar: app.sidebar,
            sidebar_w: app.sidebar_width,
            sidebar_drag: None,
            size: app.window,
            focus: cx.focus_handle(),
            error: None,
            title: String::new(),
            archived: app.archived,
            archived_open: false,
            toast: None,
            ticker: ui::LoopTicker::default(),
            _subscriptions: subscriptions,
            _sweep: sweep,
        }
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
        self.archived.retain(|p| *p != served.scene);
        let i = match self.index(&served.scene) {
            Some(i) => i,
            None => {
                // New scenes go on top; picking one never reorders the list,
                // so ⌘1–⌘9 keep pointing at the same scenes.
                self.slots.insert(0, Slot::new(served.scene.clone()));
                self.current = self.current.map(|c| c + 1);
                0
            }
        };
        let note = match self.slots[i].view.clone() {
            Some(view) => view.update(cx, |v, cx| v.open_chat(chat, cx)),
            None => {
                let note = Self::apply_chat(&served, chat, cx)?;
                if let Err(e) = self.load(i, served, window, cx) {
                    self.remove(i, window, cx);
                    return Err(e);
                }
                note
            }
        };
        self.error = None;
        self.select(i, window, cx);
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
        crate::webview::reclaim_keyboard(window);
        self.save(cx);
        cx.notify();
    }

    /// Moves the `i`th scene to the Archived section, stopping its agent,
    /// and offers to undo it.
    fn archive(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.slots.get(i).map(|s| s.scene.clone()) else {
            return;
        };
        self.remove(i, window, cx);
        self.archived.retain(|p| *p != scene);
        self.archived.insert(0, scene.clone());
        self.archived.truncate(ARCHIVED_KEPT);
        self.toast = Some(Toast {
            scene,
            index: i,
            dismiss: Some(self.dismiss_toast_later(cx)),
        });
        self.save(cx);
        cx.notify();
    }

    /// Puts the scene the toast is about back where it was, and shows it.
    fn undo_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(toast) = self.toast.take() else { return };
        self.archived.retain(|p| *p != toast.scene);
        let i = toast.index.min(self.slots.len());
        self.slots.insert(i, Slot::new(toast.scene));
        self.current = self.current.map(|c| if c >= i { c + 1 } else { c });
        self.select(i, window, cx);
    }

    fn dismiss_toast_later(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_FOR).await;
            this.update(cx, |this, cx| {
                this.toast = None;
                cx.notify();
            })
            .ok();
        })
    }

    /// Takes the `i`th scene out of the list, stopping its agent; the scene
    /// shown moves to a neighbour if it was this one.
    fn remove(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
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
                chat_width: Store::app(cx).chat_width,
                open: self.slots.iter().map(|s| s.scene.clone()).collect(),
                archived: self.archived.clone(),
                current: self.current.map(|i| self.slots[i].scene.clone()),
            },
        );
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
    path.parent().and_then(Path::parent).map(tilde).unwrap_or_default()
}

/// `path` with `~` for the home directory.
pub fn tilde(path: &Path) -> String {
    match std::env::home_dir().and_then(|h| path.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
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

        let mut list = div().flex().flex_col().gap(px(1.)).px(px(8.)).pt(px(4.)).pb(px(8.));
        for (i, slot) in self.slots.iter().enumerate() {
            list = list.child(self.render_slot(i, slot, t, cx));
        }
        let archived = if self.archived.is_empty() {
            None
        } else {
            Some(self.render_archived(t, cx).into_any_element())
        };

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
                    .flex()
                    .flex_col()
                    .child(list)
                    // Keeps the Archived section at the bottom of a short
                    // list.
                    .when_some(archived, |d, a| d.child(div().flex_1()).child(a)),
            )
            .children(self.render_toast(t, cx))
            .child(footer)
            .child(self.render_resizer(t, cx))
    }

    fn render_slot(&self, i: usize, slot: &Slot, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.current == Some(i);
        let status = slot.view.as_ref().map(|v| v.read(cx).sidebar_status(cx));
        let marker: Option<gpui::AnyElement> = match status {
            Some(SceneStatus::Working) => {
                self.ticker.request(cx);
                Some(crate::chat::view::pulse(7., t.agent))
            }
            Some(SceneStatus::Failed) => Some(dot(t.err)),
            Some(SceneStatus::Rendering) => Some(ui::icon("export", 12., t.tx2).into_any_element()),
            _ if slot.unseen => Some(dot(t.accent)),
            _ if slot.error.is_some() => Some(dot(t.err)),
            _ => None,
        };
        // Said in the row's second line: the scene's web view covers
        // anything drawn past the sidebar, tooltips included.
        let note = match (status, slot.unseen, slot.error.is_some()) {
            (Some(SceneStatus::Working), ..) => Some(("Agent working…", t.agent)),
            (Some(SceneStatus::Failed), ..) => Some(("Load failed", t.err)),
            (Some(SceneStatus::Rendering), ..) => Some(("Rendering…", t.tx2)),
            (_, true, _) => Some(("Agent finished", t.accent)),
            (_, _, true) => Some(("Couldn't open", t.err)),
            _ => None,
        };
        let group = format!("slot{i}");
        row(("slot", i), t)
            .group(group.clone())
            .when(selected, |d| d.bg(t.raise2))
            .child(label(&slot.scene, note, t))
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
                            .id(("archive", i))
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .invisible()
                            .group_hover(group, |s| s.visible())
                            .hover(|s| s.bg(t.line2))
                            .child(ui::icon("archive", 13., t.tx2))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.archive(i, window, cx);
                            })),
                    ),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select(i, window, cx)))
    }

    /// The collapsible list of archived scenes; picking one restores it.
    fn render_archived(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.archived_open;
        let header = div()
            .id("archived-header")
            .flex()
            .items_center()
            .gap(px(5.))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(6.))
            .text_size(text::meta())
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.tx3)
            .hover(|s| s.text_color(t.tx2))
            .child(ui::icon(if open { "chevD" } else { "chevR" }, 11., t.tx3))
            .child("Archived")
            .child(div().text_color(t.tx3).child(self.archived.len().to_string()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.archived_open = !this.archived_open;
                cx.notify();
            }));
        let mut section = div().flex().flex_col().gap(px(1.)).px(px(8.)).pb(px(8.)).child(header);
        if open {
            for (i, path) in self.archived.iter().enumerate() {
                let p = path.clone();
                let group = format!("arch{i}");
                section = section.child(
                    row(("archived", i), t)
                        .group(group.clone())
                        .opacity(0.75)
                        .child(label(path, None, t))
                        .child(
                            div()
                                .flex_none()
                                .invisible()
                                .group_hover(group, |s| s.visible())
                                .text_size(text::meta())
                                .text_color(t.tx2)
                                .child("Restore"),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_path(&p, window, cx)
                        })),
                );
            }
        }
        section
    }

    /// "Scene archived" with Undo, above the sidebar's buttons.
    fn render_toast(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.toast.as_ref()?;
        Some(
            div()
                .id("toast")
                .mx(px(8.))
                .mb(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(10.))
                .pr(px(4.))
                .py(px(4.))
                .rounded(px(8.))
                .bg(t.raise2)
                .border_1()
                .border_color(t.line2)
                .shadow(ui::float_shadow(t))
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    let dismiss = (!hovered).then(|| this.dismiss_toast_later(cx));
                    if let Some(toast) = &mut this.toast {
                        toast.dismiss = dismiss;
                    }
                }))
                .child(ui::icon("archive", 13., t.tx2))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(text::control())
                        .child("Scene archived"),
                )
                .child(
                    ui::ghost("undo", t)
                        .h(px(24.))
                        .text_color(t.accent)
                        .child("Undo")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.undo_archive(window, cx)
                        })),
                ),
        )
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
        // Only the empty state takes the keyboard: a click in the sidebar
        // leaves it with the scene shown.
        div()
            .track_focus(&self.focus)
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

/// A scene's name over where it is, or over `note` in its colour.
fn label(path: &Path, note: Option<(&str, gpui::Hsla)>, t: &Theme) -> impl IntoElement {
    let (second, color) = match note {
        Some((text, color)) => (text.to_string(), color),
        None => (place(path), t.tx3),
    };
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(name(path)),
        )
        .child(
            div()
                .truncate()
                .text_size(text::micro())
                .text_color(color)
                .child(second),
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
            if cfg!(debug_assertions) {
                window.set_window_title(&format!("[debug] {title}"));
            } else {
                window.set_window_title(&title);
            }
            self.title = title;
        }
        let main: gpui::AnyElement = match shown {
            Some(Slot { view: Some(v), .. }) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                // Cached, so redraws of the shell alone (the sidebar's
                // pulsing dots, its resizing) don't re-render the scene.
                .child(gpui::AnyView::from(v.clone()).cached(gpui::StyleRefinement::default().size_full()))
                .into_any_element(),
            Some(slot) => self.render_failed(slot, &t).into_any_element(),
            None => self.render_empty(&t, cx).into_any_element(),
        };
        div()
            .id("shell")
            .key_context("Shell")
            // A click that reaches GPUI takes the keyboard back from a page
            // that had it; clicks on a page's note card go to the page.
            .capture_any_mouse_down(|_, window, _| crate::webview::reclaim_keyboard(window))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::new_scene))
            .on_action(cx.listener(|this, _: &ArchiveScene, window, cx| match this.current {
                Some(i) => this.archive(i, window, cx),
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
