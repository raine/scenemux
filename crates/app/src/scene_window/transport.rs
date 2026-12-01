//! The transport row: the time on the left, stepping and play in the middle,
//! loop, speed and Annotate on the right. Under narrow windows it drops
//! detail in steps rather than wrapping.

use gpui::{ClickEvent, Div, FontWeight, MouseButton, canvas, div, px};

use super::*;
use crate::theme::{Theme, text};
use crate::ui;

pub const TRANSPORT_H: f32 = 44.0;

pub use crate::notes::tc;

/// About how wide a run of 12 px UI text is.
pub(super) fn text_w(s: &str) -> f32 {
    s.chars().count() as f32 * 6.6
}

/// How much the transport leaves out to fit: Annotate loses its label,
/// then speed becomes one cycling button, then the segment name goes. Each
/// side gets half of what the centred controls leave, and gives something
/// up only when its controls don't fit in that half.
fn compaction(width: f32, centre: f32, loop_w: f32, left_w: f32) -> u8 {
    const SPEED: f32 = 150.0;
    const ANNOTATE: (f32, f32) = (118.0, 54.0);
    // The gaps and the separator between the right side's controls.
    const GAPS: f32 = 25.0;
    let side = (width - 32.0 - centre) / 2.0;
    let level = if loop_w + SPEED + ANNOTATE.0 + GAPS <= side {
        0
    } else if loop_w + SPEED + ANNOTATE.1 + GAPS <= side {
        1
    } else {
        2
    };
    if left_w > side { 3 } else { level }
}

impl SceneWindow {
    /// The transport and the timeline under the stage, as one surface.
    pub(super) fn render_bands(&self, now: f64, t: &Theme, cx: &mut Context<Self>) -> Div {
        let bar_cell = self.bar.clone();
        let inert = self.meta.is_none();
        div()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .bg(t.panel)
            .when(inert, |d| d.opacity(0.35))
            .child(
                canvas(move |b, _, _| bar_cell.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(self.render_transport(now, t, cx))
            .child(self.render_timeline(now, t, cx))
            .children(self.render_hover_tip(t))
    }

    fn render_transport(&self, now: f64, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let fps = self.fps();
        let dur = self.meta.as_ref().map_or(0.0, |m| m.duration);
        let has_segments = self.meta.as_ref().is_some_and(|m| !m.segments.is_empty());
        let seg = self.segment_at(now).map(|s| {
            let n = self
                .meta
                .as_ref()
                .and_then(|m| m.segments.iter().position(|x| x.id == s.id))
                .unwrap_or(0);
            format!("{:02} · {}", n + 1, s.name())
        });
        let level = {
            // Seven 28 px buttons and the play button with their gaps, or
            // five without the segment jumps.
            let centre = if has_segments { 236.0 } else { 164.0 };
            let label = self.loop_label();
            let loop_w = 36.0 + text_w(&label) + if self.range.is_some() { 18.0 } else { 0.0 };
            let left_w = 10.2 * tc(now).len() as f32
                + text_w(&format!("/ {}", tc(dur)))
                + text_w(&format!("f {}", (now * fps).round() as i64))
                + 9.0
                + seg.as_deref().map_or(0.0, |s| text_w(s) + 17.0)
                + 16.0;
            compaction(f32::from(self.bar.get().size.width), centre, loop_w, left_w)
        };

        let left = div()
            .flex_1()
            .flex_basis(px(0.))
            .min_w_0()
            .flex()
            .items_baseline()
            .gap(px(8.))
            .overflow_hidden()
            .whitespace_nowrap()
            .child(
                div()
                    .flex_none()
                    .text_size(text::timecode())
                    .font_weight(FontWeight::MEDIUM)
                    .font_family(self.mono.clone())
                    .child(tc(now)),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(text::control())
                    .text_color(t.tx3)
                    .child(format!("/ {}", tc(dur))),
            )
            .child({
                // Tabular digits, in a box as wide as the last frame's
                // number, so what follows stays put while the frame counts.
                let last = (dur * fps).round().max(0.0) as i64;
                let widest = format!("f {}", "0".repeat(last.to_string().len()));
                div()
                    .flex_none()
                    .relative()
                    .pl(px(9.))
                    .border_l_1()
                    .border_color(t.line)
                    .text_size(text::control())
                    .font_features(ui::tabular_digits())
                    .child(div().text_color(gpui::transparent_black()).child(widest))
                    .child(
                        div()
                            .absolute()
                            .left(px(9.))
                            .top_0()
                            .text_color(t.tx2)
                            .child(format!("f {}", (now * fps).round() as i64)),
                    )
            })
            .when(level < 3, |d| {
                d.children(seg.map(|s| {
                    div()
                        .min_w_0()
                        .truncate()
                        .pl(px(9.))
                        .border_l_1()
                        .border_color(t.line)
                        .text_size(text::control())
                        .text_color(t.tx2)
                        .child(s)
                }))
            })
            .children(self.ret.map(|back| {
                ui::btn("ret", t)
                    .h(px(20.))
                    .pl(px(5.))
                    .pr(px(7.))
                    .gap(px(4.))
                    .rounded_full()
                    .text_size(text::meta())
                    .font_weight(FontWeight::NORMAL)
                    .child(ui::icon("back", 12., t.tx2))
                    .child(tc(back))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.ret = None;
                        this.seek(back);
                        cx.notify();
                    }))
            }));

        let gap = || div().flex_none().w(px(8.));
        let mid = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(8.))
            .when(has_segments, |d| {
                d.child(ui::ib("prevseg", "segPrevF", t).tooltip(ui::tip("Previous segment  [")).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.jump_segment(-1, cx)),
                ))
                .child(gap())
            })
            .child(ui::ib("secb", "secB", t).tooltip(ui::tip("Back a second  ⇧←")).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let f = this.fps();
                this.step(-f, cx)
            })))
            .child(
                ui::ib("back", "chevL", t).tooltip(ui::tip("Back a frame  ←"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.step(-1.0, cx))),
            )
            .child(
                div()
                    .id("play")
                    .tooltip(ui::tip("Play / pause  Space"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(34.))
                    .h(px(30.))
                    .mx(px(6.))
                    .rounded(px(6.))
                    .bg(t.accent_fill)
                    .hover(|s| s.opacity(0.9))
                    .child(ui::icon(if self.playing { "pause" } else { "play" }, 14., gpui::white()))
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, w, cx| this.toggle_play(&TogglePlay, w, cx)),
                    ),
            )
            .child(
                ui::ib("fwd", "chevR", t).tooltip(ui::tip("Forward a frame  →"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.step(1.0, cx))),
            )
            .child(ui::ib("secf", "secF", t).tooltip(ui::tip("Forward a second  ⇧→")).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let f = this.fps();
                this.step(f, cx)
            })))
            .when(has_segments, |d| {
                d.child(gap()).child(ui::ib("nextseg", "segNextF", t).tooltip(ui::tip("Next segment  ]")).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.jump_segment(1, cx)),
                ))
            });

        let right = div()
            .flex_1()
            .flex_basis(px(0.))
            .min_w_0()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .child(self.render_loop_button(t, cx))
            .child(self.render_speed(level >= 2, t, cx))
            .child(ui::vsep(t, 18.))
            .child(self.render_annotate_button(level >= 1, t, cx));

        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(TRANSPORT_H))
            .px(px(16.))
            .child(left)
            .child(mid)
            .child(right)
    }

    /// What the loop button says: the looped segment or range, or "Loop".
    fn loop_label(&self) -> String {
        match (self.looped_segment(), self.range) {
            (Some(s), _) => s.name().to_string(),
            (None, Some((a, b))) => format!("{}–{}", tc(a), tc(b)),
            (None, None) if self.meta.as_ref().is_some_and(|m| m.segments.is_empty()) => {
                "Whole scene".into()
            }
            (None, None) => "Loop".into(),
        }
    }

    fn render_loop_button(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.range.is_some();
        let label = self.loop_label();
        let (accent, accent_bg) = (t.accent, t.accent_bg);
        let b = if on {
            ui::ghost_in("loop", accent, accent_bg, accent).bg(accent_bg)
        } else {
            ui::ghost("loop", t)
        };
        b.flex_shrink(1.)
            .min_w_0()
            .child(ui::icon("loop", 14., if on { t.accent } else { t.tx2 }))
            .child(div().min_w_0().truncate().child(label))
            .when(on, |d| {
                d.child(
                    div()
                        .id("loopx")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .mr(px(-4.))
                        .rounded(px(4.))
                        .hover(move |s| s.bg(accent))
                        .child(ui::icon("x", 10., t.accent))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.set_range(None);
                            cx.notify();
                        })),
                )
            })
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_loop_of(None, cx)))
    }

    fn render_speed(&self, one: bool, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |s: f64| format!("{s}×");
        if one {
            return ui::btn("speed1", t)
                .min_w(px(46.))
                .child(label(self.speed))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let i = SPEEDS.iter().position(|s| *s == this.speed).unwrap_or(2);
                    this.set_speed(SPEEDS[(i + 1) % SPEEDS.len()], cx);
                }))
                .into_any_element();
        }
        let mut seg = ui::segmented(t, 26.);
        for (i, s) in SPEEDS.into_iter().enumerate() {
            seg = seg.child(
                ui::seg_item(format!("speed-{s}"), label(s), s == self.speed, i == 0, t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_speed(s, cx))),
            );
        }
        seg.into_any_element()
    }

    fn render_annotate_button(&self, compact: bool, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let on = matches!(self.mode, Mode::Drawing { .. });
        let b = if on {
            ui::primary("annotate", t)
        } else {
            ui::btn("annotate", t)
        };
        let fg = if on { gpui::white() } else { t.tx };
        b.when(compact, |d| d.px(px(8.)).gap(px(5.)))
            .child(ui::icon("annot", 14., fg))
            .when(!compact, |d| d.child("Annotate"))
            .child(if on {
                ui::keycap_on_fill("A")
            } else {
                ui::keycap("A", t)
            })
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.annotate(&Annotate, w, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::compaction;

    #[test]
    fn gives_up_only_what_does_not_fit() {
        // Loop 64 px wide, a 250 px left side, segment jumps in the centre.
        assert_eq!(compaction(1200.0, 236.0, 64.0, 250.0), 0);
        assert_eq!(compaction(965.0, 236.0, 64.0, 250.0), 1);
        // A range label is wider than "Loop".
        assert_eq!(compaction(965.0, 236.0, 150.0, 250.0), 2);
        assert_eq!(compaction(780.0, 236.0, 64.0, 300.0), 3);
    }
}
