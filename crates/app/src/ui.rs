//! Controls shared by the window and the chat: buttons, icon buttons,
//! keycaps, segmented controls, chips.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, Hsla, SharedString, Stateful, div, px, svg};

use crate::assets;
use crate::theme::{Theme, text};

/// How often a decorative loop (a pulsing dot, the activity wave) redraws.
/// A redraw re-renders the loop's view and every view around it, so loops
/// run well below the display's frame rate, which `with_animation` would
/// redraw at.
pub const LOOP_TICK: Duration = Duration::from_millis(33);

/// Seconds on a clock shared by every loop, so loops drawn in different
/// views stay in step.
pub fn loop_clock() -> f32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// Redraws a view every [`LOOP_TICK`] while its render asks for it.
#[derive(Default)]
pub struct LoopTicker {
    pending: Rc<Cell<bool>>,
}

impl LoopTicker {
    /// Schedules the view's next redraw, unless one is scheduled. Called
    /// from render while the view shows a loop.
    pub fn request<V: 'static>(&self, cx: &mut Context<V>) {
        if self.pending.replace(true) {
            return;
        }
        let pending = self.pending.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOOP_TICK).await;
            pending.set(false);
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }
}

pub fn icon(name: &str, size: f32, color: Hsla) -> gpui::Svg {
    svg()
        .path(assets::icon(name))
        .flex_none()
        .size(px(size))
        .text_color(color)
}

fn base(id: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .cursor_default()
}

/// A bordered 26 px button.
pub fn btn(id: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    bordered(id, t.raise, t.line2, t.tx, t.raise2)
}

/// A 26 px button with a 1 px border. GPUI allows one hover style per
/// element, so variants pass theirs here rather than overriding it.
fn bordered(id: impl Into<SharedString>, bg: Hsla, border: Hsla, fg: Hsla, hover: Hsla) -> Stateful<Div> {
    base(id)
        .h(px(26.))
        .px(px(10.))
        .gap(px(6.))
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(text::control())
        .font_weight(FontWeight::MEDIUM)
        .hover(move |s| s.bg(hover))
}

/// A 22 px bordered button.
pub fn btn_sm(id: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    btn(id, t).h(px(22.)).px(px(8.)).text_size(text::meta())
}

/// A borderless button that shows its background on hover.
pub fn ghost(id: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    ghost_in(id, t.tx2, t.raise2, t.tx)
}

/// A ghost button in given colours: text, hover background, hover text.
pub fn ghost_in(id: impl Into<SharedString>, fg: Hsla, hover: Hsla, hover_fg: Hsla) -> Stateful<Div> {
    base(id)
        .h(px(26.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(6.))
        .text_color(fg)
        .text_size(text::control())
        .font_weight(FontWeight::MEDIUM)
        .hover(move |s| s.bg(hover).text_color(hover_fg))
}

/// The solid accent button: the one action a surface is for.
pub fn primary(id: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    let fill = t.accent_fill;
    bordered(id, fill, fill, gpui::white(), fill.opacity(0.9))
}

/// A solid red button.
pub fn danger(id: impl Into<SharedString>, t: &Theme) -> Stateful<Div> {
    let fill = t.err_fill;
    bordered(id, fill, fill, gpui::white(), fill.opacity(0.9))
}

/// A 28×26 icon button.
pub fn ib(id: impl Into<SharedString>, name: &str, t: &Theme) -> Stateful<Div> {
    icon_button(id, name, t).w(px(28.)).h(px(26.))
}

/// A 22×22 icon button.
pub fn ib_sm(id: impl Into<SharedString>, name: &str, t: &Theme) -> Stateful<Div> {
    icon_button(id, name, t).size(px(22.))
}

fn icon_button(id: impl Into<SharedString>, name: &str, t: &Theme) -> Stateful<Div> {
    let (hover, tx) = (t.raise2, t.tx);
    base(id)
        .group("ib")
        .rounded(px(6.))
        .text_color(t.tx2)
        .hover(move |s| s.bg(hover).text_color(tx))
        .child(hover_icon(name, 14., t.tx2, tx, "ib"))
}

/// An icon that brightens while `group` is hovered.
pub fn hover_icon(name: &str, size: f32, color: Hsla, hover: Hsla, group: &str) -> gpui::Svg {
    icon(name, size, color).group_hover(SharedString::from(group.to_string()), move |s| {
        s.text_color(hover)
    })
}

/// A keycap label such as `A` or `⌘↵`.
pub fn keycap(label: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(16.))
        .min_w(px(16.))
        .px(px(4.))
        .rounded(px(4.))
        .bg(t.raise2)
        .text_color(t.tx2)
        .text_size(text::micro())
        .font_weight(FontWeight::NORMAL)
        .child(label.into())
}

/// A keycap on a solid accent fill.
pub fn keycap_on_fill(label: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(16.))
        .min_w(px(16.))
        .px(px(4.))
        .rounded(px(4.))
        .bg(gpui::white().opacity(0.18))
        .text_color(gpui::white())
        .text_size(text::micro())
        .font_weight(FontWeight::NORMAL)
        .child(label.into())
}

/// A segmented control's frame; add [`seg_item`]s.
pub fn segmented(t: &Theme, h: f32) -> Div {
    div()
        .flex()
        .flex_none()
        .h(px(h))
        .rounded(px(6.))
        .border_1()
        .border_color(t.line2)
        .bg(t.raise)
        .overflow_hidden()
}

pub fn seg_item(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    first: bool,
    t: &Theme,
) -> Stateful<Div> {
    let (hover, tx) = (t.raise2, t.tx);
    base(id)
        .h_full()
        .px(px(7.))
        .text_size(text::meta())
        .font_weight(FontWeight::MEDIUM)
        .when(!first, |d| d.border_l_1().border_color(t.line))
        .when(on, |d| d.bg(t.raise2).text_color(t.tx))
        .when(!on, |d| d.text_color(t.tx2).hover(move |s| s.text_color(tx).bg(hover)))
        .child(label.into())
}

/// A 1 px vertical divider.
pub fn vsep(t: &Theme, h: f32) -> Div {
    div().flex_none().w(px(1.)).h(px(h)).bg(t.line)
}

/// A tooltip's text, as `.tooltip(ui::tip("Render (⌘E)"))` shows it.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tip(text.clone())).into()
}

struct Tip(SharedString);

impl gpui::Render for Tip {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let t = crate::theme::current();
        div()
            .px(px(8.))
            .py(px(3.))
            .rounded(px(5.))
            .bg(t.tx)
            .text_color(t.panel)
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .shadow_md()
            .child(self.0.clone())
    }
}

/// The shadow under popovers and other floating surfaces.
pub fn float_shadow(t: &Theme) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: t.shadow,
        offset: gpui::point(px(0.), px(8.)),
        blur_radius: px(24.),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// Digits of one width, so changing numbers don't shift what's beside them.
pub fn tabular_digits() -> gpui::FontFeatures {
    gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}
