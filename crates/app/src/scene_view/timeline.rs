//! The timeline: a ruler whose tick spacing follows the zoom, the segments
//! row, the kept notes and the playhead.

use gpui::{
    AnyElement, Div, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, canvas, div, px,
    relative,
};

use super::transport::{tc, text_w};
use super::*;
use crate::theme::{Theme, text};

pub const TIMELINE_H: f32 = 79.0;
/// The timeline without a segments row.
pub const TIMELINE_BARE_H: f32 = 44.0;
const RULER_H: f32 = 26.0;
const SEGS_TOP: f32 = 29.0;
const SEGS_H: f32 = 34.0;
/// The space between neighbouring segment blocks.
const SEG_GAP: f64 = 3.0;

/// The labelled and the minor tick step for a scale in px per second.
fn tick_steps(pps: f64) -> (f64, f64) {
    let major = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0]
        .into_iter()
        .find(|x| x * pps >= 100.0)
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

/// `12s` under a minute, then `1:05`, or `1:05:00` past an hour.
fn ruler_label(s: f64) -> String {
    let s = s.round() as i64;
    if s < 60 {
        format!("{s}s")
    } else if s >= 3600 {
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

impl SceneView {
    pub(super) fn render_timeline(
        &self,
        now: f64,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
                    this.on_timeline_press(e, cx);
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

        // The looped range: a shade on the ruler with a handle at each end.
        let ends: Vec<f64> = self
            .range
            .map_or(vec![], |(a, b)| vec![a / dur * width, b / dur * width]);
        if let Some((a, b)) = self.range {
            let shade = t.accent.opacity(if t.dark { 0.14 } else { 0.10 });
            let handle = |left: f64| {
                div()
                    .absolute()
                    .top_0()
                    .h(px(RULER_H))
                    .left(px(left as f32 - 1.5))
                    .w(px(3.))
                    .rounded(px(2.))
                    .bg(t.accent)
            };
            tl = tl
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .h(px(RULER_H))
                        .left(frac(a))
                        .w(relative(((b - a) / dur) as f32))
                        .rounded(px(2.))
                        .bg(shade),
                )
                .child(handle(a / dur * width))
                .child(handle(b / dur * width));
        }

        // Ruler. Labels under the playhead's head or a range handle are
        // hidden.
        let (major, minor) = tick_steps(width / dur);
        let head_x = now / dur * width;
        // Nothing to measure until the scene has loaded.
        let n = if self.meta.is_some() {
            (dur / minor).round() as i64
        } else {
            -1
        };
        for i in 0..=n {
            let s = i as f64 * minor;
            if s > dur + 1e-6 {
                break;
            }
            let is_major = ((s / major) - (s / major).round()).abs() < 1e-6;
            let x = s / dur * width;
            let covered = |p: f64, r: f64| p + r > x + 4.0 && p - r < x + 34.0;
            let label = (is_major
                && s < dur
                && !covered(head_x, 7.0)
                && !ends.iter().any(|e| covered(*e, 5.0)))
            .then(|| ruler_label(s));
            tl = tl.child(
                div()
                    .absolute()
                    .left(frac(s))
                    .top(px(RULER_H - if is_major { 10. } else { 6. }))
                    .w(px(1.))
                    .h(px(if is_major { 9. } else { 5. }))
                    .bg(if is_major { t.tx3 } else { t.tx3.opacity(0.45) })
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

        // Playhead: a 2 px line and its cap, each in a 1 px ring of the
        // panel's contrast colour so it shows on any segment fill.
        let ring = if t.dark {
            gpui::black().opacity(0.55)
        } else {
            gpui::white().opacity(0.85)
        };
        // A bar centred on the playhead: `w` wide, `top` to `bottom` px
        // from the timeline's edges, or `h` tall when given.
        let bar = |w: f32, top: f32, h: Option<f32>, c| {
            let d = div().absolute().top(px(top)).left(px(-w / 2.)).w(px(w)).bg(c);
            match h {
                Some(h) => d.h(px(h)),
                None => d.bottom_0(),
            }
        };
        let tl = tl.when(self.meta.is_some(), |tl| {
            tl.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(frac(now))
                    .child(bar(4., -1., None, ring))
                    .child(bar(2., 0., None, t.tx))
                    .child(bar(14., -1., Some(12.), ring).rounded_t(px(3.)).rounded_b(px(6.)))
                    .child(bar(12., 0., Some(10.), t.tx).rounded_t(px(2.)).rounded_b(px(5.))),
            )
        });
        div()
            .flex_none()
            .h(px(if has_segments {
                TIMELINE_H
            } else {
                TIMELINE_BARE_H
            }))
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
        let looped_id = self.looped_segment().map(|s| s.id.clone());
        // Each segment is its own block, a few px apart; the current and
        // looped ones are filled brighter.
        let mut row = div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(SEGS_TOP))
            .h(px(SEGS_H));
        for (i, s) in m.segments.iter().enumerate() {
            let looped = looped_id.as_deref() == Some(s.id.as_str());
            let here = current.as_ref() == Some(&s.id);
            let w = (s.end - s.start) / dur * width - SEG_GAP;
            let (bg, border, fg) = if looped {
                (t.accent_bg, t.accent, t.tx)
            } else if here {
                (t.seg_cur, t.line2, t.tx)
            } else {
                (t.seg_rest, t.line, t.tx2)
            };
            let d = seg_duration(s.end - s.start);
            row = row.child(
                div()
                    .id(("segment", i))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px((s.start / dur * width + SEG_GAP / 2.) as f32))
                    .w(px(w.max(1.0) as f32))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .when(!here && !looped, |d| d.hover(|d| d.bg(t.raise2)))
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
                            // The duration goes first when the name
                            // would need cutting: padding, gap, name, time.
                            .when(w as f32 >= 12.0 + 6.0 + text_w(s.name()) + text_w(&d) * 0.9, |row| {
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

    /// A press on the timeline. On the ruler it grabs a range handle, the
    /// playhead (within 7 px), or starts a range; on the segments it
    /// scrubs, and a double-click loops the segment.
    fn on_timeline_press(&mut self, e: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(at) = self.time_at(e.position.x) else {
            return;
        };
        let b = self.track.get();
        let on_ruler = e.position.y - b.origin.y < px(RULER_H + 2.);
        if !on_ruler && e.click_count == 2 {
            let id = self.segment_at(at).map(|s| s.id.clone());
            self.toggle_loop_of(id, cx);
            return;
        }
        self.ret = None;
        let dur = self.meta.as_ref().map_or(1.0, |m| m.duration.max(0.001));
        let x_of = |t: f64| b.origin.x + b.size.width * (t / dur) as f32;
        let near = |t: f64, r: f32| (e.position.x - x_of(t)).abs() <= px(r);
        let drag = match self.range {
            Some((a, _)) if on_ruler && near(a, 5.5) => TlDrag::End { start: true },
            Some((_, z)) if on_ruler && near(z, 5.5) => TlDrag::End { start: false },
            _ if !on_ruler || near(self.current_t(), 7.) => TlDrag::Scrub,
            _ => TlDrag::Range {
                anchor: at,
                from: e.position.x,
                moved: false,
            },
        };
        self.tl_drag = Some(drag);
        if let TlDrag::Scrub = drag {
            self.scrub_to(e.position.x, cx);
        }
    }

    pub(super) fn on_timeline_drag(&mut self, drag: TlDrag, x: Pixels, cx: &mut Context<Self>) {
        let Some(at) = self.time_at(x) else { return };
        match drag {
            TlDrag::Scrub => self.scrub_to(x, cx),
            TlDrag::Range {
                anchor,
                from,
                moved,
            } => {
                if !moved && (x - from).abs() < px(3.) {
                    return;
                }
                self.tl_drag = Some(TlDrag::Range {
                    anchor,
                    from,
                    moved: true,
                });
                self.set_range(Some((anchor, at)));
                let (a, b) = self.bounds();
                let t = self.current_t();
                if t < a || t > b {
                    self.seek(a);
                }
                cx.notify();
            }
            TlDrag::End { start } => {
                let Some((a, b)) = self.range else { return };
                let fr = 1.0 / self.fps();
                let r = if start {
                    (at.min(b - fr), b)
                } else {
                    (a, at.max(a + fr))
                };
                self.set_range(Some(r));
                let t = self.current_t();
                if t < r.0 || t > r.1 {
                    self.seek(r.0);
                }
                cx.notify();
            }
        }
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
