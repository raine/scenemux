//! The window shown while no scene is open: open or drop a scene, reopen a
//! recent one, or start a new one from the template.

use std::path::{Path, PathBuf};

use gpui::{
    App, AppContext, ClickEvent, Context, ExternalPaths, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, WindowBounds,
    WindowHandle, WindowOptions, actions, div, point, prelude::FluentBuilder, px, size,
};

use crate::theme::{self, Theme, text};
use crate::ui;

actions!(start, [NewScene]);

/// How many recent scenes the window lists.
const RECENT: usize = 6;

pub struct Start {
    focus: FocusHandle,
    _appearance: gpui::Subscription,
    recent: Vec<(PathBuf, u64)>,
    /// Why the last open or new scene failed.
    error: Option<String>,
}

pub fn open(cx: &mut App) -> anyhow::Result<WindowHandle<Start>> {
    let recent = crate::store::Store::recent(cx, RECENT);
    let h = 324. + 52. * recent.len().max(1) as f32;
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(560.), px(h)), cx)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("scenemux".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(13.), px(13.))),
            }),
            is_resizable: false,
            focus: true,
            show: true,
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Start {
                    focus,
                    // Render picks the theme; redraw when it changes.
                    _appearance: cx.observe_window_appearance(window, |_, window, _| window.refresh()),
                    recent,
                    error: None,
                }
            })
        },
    )?;
    handle.update(cx, |_, window, _| window.activate_window())?;
    Ok(handle)
}

/// The scene a dropped or chosen path stands for: a folder's `scene.html`.
fn scene_in(path: &Path) -> PathBuf {
    if path.is_dir() { path.join("scene.html") } else { path.to_path_buf() }
}

/// `~/…` for paths in the home directory.
fn tilde(path: &Path) -> String {
    match std::env::home_dir().and_then(|h| path.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The scene's folder after its parent's name, with the file name when
/// that isn't `scene.html`: `tideline / launch-video`.
fn title(path: &Path) -> String {
    let name = |p: Option<&Path>| p.and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string());
    let dir = path.parent();
    let mut parts: Vec<String> = [name(dir.and_then(Path::parent)), name(dir)].into_iter().flatten().collect();
    if let Some(s) = path.file_stem().map(|s| s.to_string_lossy()).filter(|s| s != "scene") {
        parts.push(s.to_string());
    }
    parts.join(" / ")
}

/// How long ago `then` was, in words.
fn ago(then: u64, now: u64) -> String {
    let s = now.saturating_sub(then);
    let (m, h, d) = (s / 60, s / 3600, s / 86400);
    match () {
        _ if m < 1 => "now".into(),
        _ if h < 1 => format!("{m} min ago"),
        _ if d < 1 => format!("{h} h ago"),
        _ if d < 2 => "yesterday".into(),
        _ if d < 7 => format!("{d} days ago"),
        _ if d < 14 => "last week".into(),
        _ => format!("{} weeks ago", d / 7),
    }
}

impl Start {
    fn open_scene(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Err(e) = crate::app::open_scene(&scene_in(path), Default::default(), cx) {
            self.error = Some(format!("{e:#}"));
            cx.notify();
        }
    }

    /// Asks where to put a new scene, writes the template there and opens it.
    fn new_scene(&mut self, _: &NewScene, _: &mut Window, cx: &mut Context<Self>) {
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let picked = cx.prompt_for_new_path(&home, Some("my-video"));
        cx.spawn(async move |this, cx| {
            let Some(dir) = picked.await.ok().and_then(|r| r.ok()).flatten() else {
                return;
            };
            this.update(cx, |this, cx| match engine::init::init(&dir) {
                Ok(_) => this.open_scene(&dir, cx),
                Err(e) => {
                    this.error = Some(format!("{e:#}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_recent(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mono = theme::mono(cx);
        let mut list = div().flex().flex_col();
        for (i, (path, when)) in self.recent.iter().enumerate() {
            let p = path.clone();
            list = list.child(
                div()
                    .id(("recent", i))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .hover(|s| s.bg(t.raise))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .w(px(64.))
                            .h(px(36.))
                            .rounded(px(4.))
                            .bg(t.stage)
                            .border_1()
                            .border_color(t.line)
                            .child(ui::icon("film", 15., t.tx3)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::MEDIUM).truncate().child(title(path)))
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_size(px(11.))
                                    .text_color(t.tx3)
                                    .truncate()
                                    .child(tilde(path)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(text::meta())
                            .text_color(t.tx3)
                            .child(ago(*when, now)),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_scene(&p, cx))),
            );
        }
        div()
            .mt(px(18.))
            .child(
                div()
                    .mb(px(6.))
                    .ml(px(8.))
                    .text_size(px(11.))
                    .text_color(t.tx3)
                    .child("RECENT"),
            )
            .child(list)
    }
}

impl Render for Start {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::sync(window, cx);
        let t = theme::theme(cx).clone();
        let accent = t.accent;
        let drop = div()
            .id("drop")
            .flex()
            .flex_col()
            .items_center()
            .px(px(20.))
            .pt(px(30.))
            .pb(px(26.))
            .rounded(px(14.))
            .border_2()
            .border_dashed()
            .border_color(t.line2)
            .bg(t.panel)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(p) = paths.paths().first() {
                    this.open_scene(&p.clone(), cx);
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
                        ui::primary("open", &t)
                            .child("Open scene…")
                            .child(ui::keycap_on_fill("⌘O"))
                            .on_click(|_, _, cx| crate::app::prompt_for_scene(cx)),
                    )
                    .child(
                        ui::btn("new", &t)
                            .child("New scene…")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.new_scene(&NewScene, w, cx))),
                    ),
            );
        div()
            .track_focus(&self.focus)
            .key_context("Start")
            .on_action(cx.listener(Self::new_scene))
            .on_action(cx.listener(|_, _: &crate::scene_window::CloseWindow, window, _| window.remove_window()))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.win)
            .text_color(t.tx)
            .text_size(text::body())
            .child(
                div()
                    .id("titlebar")
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(38.))
                    .pl(px(78.))
                    .bg(t.panel)
                    .border_b_1()
                    .border_color(t.line)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Scenemux")
                    .on_mouse_down(gpui::MouseButton::Left, |_, window, _| window.start_window_move()),
            )
            .child(
                div()
                    .flex_1()
                    .pt(px(24.))
                    .px(px(40.))
                    .pb(px(28.))
                    .child(drop)
                    .children(self.error.clone().map(|e| {
                        div()
                            .mt(px(10.))
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .bg(t.err_bg)
                            .text_color(t.err)
                            .text_size(text::meta())
                            .child(e)
                    }))
                    .when(!self.recent.is_empty(), |d| d.child(self.render_recent(&t, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_times() {
        assert_eq!(title(Path::new("/w/launch/scene.html")), "w / launch");
        assert_eq!(title(Path::new("/w/launch/teaser.html")), "w / launch / teaser");
        assert_eq!(ago(100, 110), "now");
        assert_eq!(ago(0, 3 * 3600), "3 h ago");
        assert_eq!(ago(0, 86400 + 5), "yesterday");
        assert_eq!(ago(0, 3 * 86400), "3 days ago");
        assert_eq!(ago(0, 9 * 86400), "last week");
    }
}
