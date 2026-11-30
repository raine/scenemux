//! The timeline: a ruler whose tick spacing follows the zoom, the segments
//! row, the kept notes and the playhead.

use gpui::{AnyElement, Div, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, canvas, div, px, relative};

use super::transport::tc;
use super::*;
use crate::theme::{Theme, text};

pub const TIMELINE_H: f32 = 67.0;
/// The timeline without a segments row.
pub const TIMELINE_BARE_H: f32 = 36.0;
const RULER_H: f32 = 18.0;
const SEGS_TOP: f32 = 21.0;
const SEGS_H: f32 = 30.0;

/// The labelled and the minor tick step for a scale in px per second.
fn tick_steps(pps: f64) -> (f64, f64) {
    let major = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0]
        .into_iter()
        .find(|x| x * pps >= 60.0)
        .unwrap_or(600.0);
    let minor = match major as i64 {
        1 => 0.5,
        2 | 5 => 1.0,
        10 | 15 => 5.0,
        30 => 10.0,
        60 => 15.0,
        120 => 30.0,
        300 => 60.0,
        _ => major,
    };
    (major, if minor * pps < 5.0 { major } else { minor })
}

/// `0:12`, or `1:05:00` past an hour.
fn ruler_label(s: f64) -> String {
    let s = s.round() as i64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `3s`, `1.5s`, `2m 05s`.
fn seg_duration(d: f64) -> String {
    if d >= 60.0 {
        let s = d.round() as i64;
        return format!("{}m {:02}s", s / 60, s % 60);
    }
    if (d - d.round()).abs() < 0.05 {
        format!("{}s", d.round() as i64)
    } else {
        format!("{d:.1}s")
    }
}

impl SceneWindow {
    pub(super) fn render_timeline(&self, now: f64, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let track_cell = self.track.clone();
        let dur = self.meta.as_ref().map_or(1.0, |m| m.duration.max(0.001));
        let width = f64::from(f32::from(self.track.get().size.width)).max(1.0);
        let has_segments = self.meta.as_ref().is_some_and(|m| !m.segments.is_empty());
        let frac = move |x: f64| relative((x / dur).clamp(0.0, 1.0) as f32);

        let mut tl = div()
            .id("timeline")
            .relative()
            .size_full()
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
                    this.ret = None;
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

        // Ruler. Labels under the playhead's head are hidden.
        let (major, minor) = tick_steps(width / dur);
        let head_x = now / dur * width;
        let n = (dur / minor).round() as i64;
        for i in 0..=n {
            let s = i as f64 * minor;
            if s > dur + 1e-6 {
                break;
            }
            let is_major = ((s / major) - (s / major).round()).abs() < 1e-6;
            let x = s / dur * width;
            let label = (is_major && s < dur && !(head_x + 7.0 > x + 4.0 && head_x - 7.0 < x + 34.0))
                .then(|| ruler_label(s));
            tl = tl.child(
                div()
                    .absolute()
                    .left(frac(s))
                    .top(px(if is_major { 8. } else { 12. }))
                    .w(px(1.))
                    .h(px(if is_major { 9. } else { 5. }))
                    .bg(t.tx3)
                    .children(label.map(|l| {
                        div()
                            .absolute()
                            .top(px(-9.))
                            .left(px(4.))
                            .whitespace_nowrap()
                            .text_size(text::micro())
                            .line_height(px(10.))
                            .text_color(t.tx3)
                            .child(l)
                    })),
            );
        }

        // Kept notes, as dots on the ruler's baseline.
        for n in &self.notes {
            let hovered = self.hover_note.as_ref() == Some(&n.id);
            tl = tl.child(
                div()
                    .absolute()
                    .top(px(RULER_H - 3.))
                    .left(frac(n.t))
                    .ml(px(-3.))
                    .size(px(6.))
                    .rounded_full()
                    .border_1()
                    .border_color(t.panel)
                    .bg(if hovered { t.tx } else { t.note }),
            );
        }

        if has_segments {
            tl = tl.child(self.render_segments(now, width, t));
        }

        if let Some(h) = self.hover_t {
            tl = tl.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(frac(h))
                    .w(px(1.))
                    .bg(t.tx3.opacity(0.5)),
            );
        }

        // Playhead.
        let tl = tl.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(frac(now))
                .w(px(1.))
                .bg(t.tx)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(-5.))
                        .w(px(11.))
                        .h(px(9.))
                        .rounded_t(px(2.))
                        .rounded_b(px(5.))
                        .bg(t.tx),
                ),
        );
        div()
            .flex_none()
            .h(px(if has_segments { TIMELINE_H } else { TIMELINE_BARE_H }))
            .pt(px(4.))
            .pb(px(if has_segments { 12. } else { 10. }))
            .px(px(16.))
            .child(tl)
    }

    fn render_segments(&self, now: f64, width: f64, t: &Theme) -> Div {
        let Some(m) = &self.meta else {
            return div();
        };
        let dur = m.duration.max(0.001);
        let current = self.segment_at(now).map(|s| s.id.clone());
        let mut row = div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(SEGS_TOP))
            .h(px(SEGS_H));
        for s in &m.segments {
            let looped = self.loop_id.as_ref() == Some(&s.id);
            let here = current.as_ref() == Some(&s.id);
            let w = (s.end - s.start) / dur * width - 2.0;
            let (bg, line, fg) = if looped {
                (t.accent_bg, t.accent, t.tx)
            } else if here {
                (t.seg_cur, t.seg_cur_line, t.tx)
            } else {
                (t.seg_rest, if t.dark { t.line2 } else { t.line }, t.tx2)
            };
            let d = seg_duration(s.end - s.start);
            row = row.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px((s.start / dur * width) as f32 + 1.))
                    .w(px(w.max(1.0) as f32))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(line)
                    .bg(bg)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(8.))
                    .pr(px(4.))
                    .whitespace_nowrap()
                    .text_size(text::meta())
                    .text_color(fg)
                    .when(here || looped, |d| d.font_weight(FontWeight::MEDIUM))
                    .when(w >= 34.0, |row| {
                        row.child(div().min_w_0().truncate().child(s.name().to_string()))
                            .when(w >= 72.0, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_size(text::micro())
                                        .font_weight(FontWeight::NORMAL)
                                        .text_color(t.tx3)
                                        .child(d),
                                )
                            })
                    }),
            );
        }
        row
    }

    /// The time and segment under the pointer, over the transport: never
    /// over the scene.
    pub(super) fn render_hover_tip(&self, t: &Theme) -> Option<AnyElement> {
        let h = self.hover_t?;
        let tb = self.track.get();
        let bb = self.bar.get();
        let dur = self.meta.as_ref().map_or(1.0, |m| m.duration.max(0.001));
        let x = tb.origin.x - bb.origin.x + tb.size.width * (h / dur) as f32;
        let label = match self.segment_at(h) {
            Some(s) => format!("{} · {}", tc(h), s.name()),
            None => tc(h),
        };
        Some(
            div()
                .absolute()
                .bottom(bb.size.height - (tb.origin.y - bb.origin.y) + px(2.))
                .left((x - px(50.)).max(px(4.)))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(t.tx)
                .text_color(t.panel)
                .text_size(text::meta())
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .child(label)
                .into_any_element(),
        )
    }
}
