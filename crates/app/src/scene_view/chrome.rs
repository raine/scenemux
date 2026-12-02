//! The window's frame: the title bar, the stage the webview covers, the
//! status caption under it, and the resizable chat column.

use gpui::{
    AnyElement, ClickEvent, CursorStyle, Div, FontWeight, KeyContext, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Window, WindowControlArea, canvas, div, px,
};

use super::*;
use crate::state::CHAT_WIDTH;
use crate::theme::{Theme, text, theme};
use crate::ui;

/// The title bar's height.
pub const TITLE_H: f32 = 38.0;
/// The status caption's height.
pub const STATUS_H: f32 = 28.0;
/// Room for the traffic lights at the title bar's left.
pub const LIGHTS_W: f32 = 78.0;

/// What the status caption shows, most urgent first.
enum Status {
    Annotate,
    Error(Banner),
    /// The agent asked for this frame during its turn.
    Agent(f64, Option<Region>),
    Draft,
    Normal,
}

impl SceneView {
    /// The scene's folder, for the title.
    fn folder_name(&self) -> String {
        self.scene
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "scenemux".into())
    }

    /// The scene's path with `~` for the home directory.
    fn short_path(&self) -> String {
        let p = self.scene.to_string_lossy().into_owned();
        match std::env::home_dir().map(|h| h.to_string_lossy().into_owned()) {
            Some(h) if !h.is_empty() && p.starts_with(&h) => format!("~{}", &p[h.len()..]),
            _ => p,
        }
    }

    /// The scene's load state while it needs attention: loading, reloading
    /// or failed. A scene that loaded shows nothing; the stage flashes when
    /// it reloads.
    fn live_pill(&self, t: &Theme) -> Option<Div> {
        let pill = |dot: gpui::Hsla, label: String, fg: gpui::Hsla, bg: Option<gpui::Hsla>| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h(px(20.))
                .text_size(text::meta())
                .text_color(fg)
                .when_some(bg, |d, bg| d.px(px(8.)).rounded_full().bg(bg))
                .child(div().size(px(7.)).rounded_full().bg(dot))
                .child(label)
        };
        if self.reload.pending().is_some() && self.reload.shown().is_some() {
            return Some(pill(t.note, "Reloading…".into(), t.tx2, Some(t.raise2)));
        }
        if self.reload.last_failure().is_some() {
            let label = match (self.reload.shown(), &self.loaded_clock) {
                (Some(_), Some(c)) => format!("Reload failed · showing {c}"),
                (Some(_), None) => "Reload failed".into(),
                (None, _) => "Load failed".into(),
            };
            return Some(pill(t.err, label, t.err, Some(t.err_bg)));
        }
        (self.loaded_at.is_none() && self.reload.pending().is_some())
            .then(|| pill(t.note, "Loading…".into(), t.tx2, Some(t.raise2)))
    }

    fn render_titlebar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let agent_dot = (!self.column).then(|| {
            let busy = self.chat.read(cx).busy();
            div()
                .size(px(6.))
                .rounded_full()
                .bg(if busy { t.agent } else { t.tx3 })
        });
        div()
            .id("titlebar")
            .window_control_area(WindowControlArea::Drag)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(TITLE_H))
            .pl(px(if self.inset { LIGHTS_W } else { 14. }))
            .pr(px(8.))
            .bg(t.panel)
            .border_b_1()
            .border_color(t.line)
            .on_click(|e: &ClickEvent, window, _| {
                if e.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .when(self.inset, |d| d.child(crate::shell::sidebar_toggle(t)))
            // Tells a development build apart from the installed app.
            .when(cfg!(debug_assertions), |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .rounded(px(4.))
                        .bg(t.note)
                        .text_color(gpui::black())
                        .text_size(text::meta())
                        .font_weight(FontWeight::BOLD)
                        .child("DEBUG"),
                )
            })
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(text::body())
                    .child(self.folder_name()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(text::control())
                    .text_color(t.tx3)
                    .child(self.short_path()),
            )
            .children(self.live_pill(t))
            .child(div().flex_1())
            .child(self.render_button(t, cx))
            .child(
                ui::ib("chattog", "sidebar", t)
                    .tooltip(ui::tip("Show / hide the chat  ⌘\\"))
                    .w_auto()
                    .min_w(px(28.))
                    .px(px(6.))
                    .gap(px(5.))
                    .children(agent_dot)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.toggle_notes(&ToggleNotes, w, cx)
                    })),
            )
    }

    fn status(&self) -> Status {
        match &self.mode {
            Mode::Drawing { .. } => Status::Annotate,
            _ if self.banner().is_some() => Status::Error(self.banner().unwrap()),
            _ if self.agent_look.is_some() => {
                let (at, region) = self.agent_look.unwrap();
                Status::Agent(at, region)
            }
            Mode::Editing { .. } => Status::Draft,
            Mode::Watching => Status::Normal,
        }
    }

    fn render_status(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let bar = |tint: Option<(gpui::Hsla, gpui::Hsla)>| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(9.))
                .h(px(STATUS_H))
                .px(px(16.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(text::meta())
                .map(|d| match tint {
                    Some((bg, line)) => d.bg(bg).border_t_1().border_color(line).text_color(t.tx),
                    None => d.bg(t.stage).text_color(t.tx2),
                })
        };
        let label = |icon: &str, s: &str, color: gpui::Hsla| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(ui::icon(icon, 14., color))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(s.to_string()),
                )
        };
        let dim = |s: String| div().min_w_0().truncate().text_color(t.tx2).child(s);
        match self.status() {
            Status::Annotate => bar(Some((t.accent_bg, t.accent_line)))
                .child(label("annot", "Annotate", t.accent))
                .child(dim("Drag a region or click a point on the scene".into()))
                .child(div().flex_1())
                .child(
                    ui::btn_sm("timeonly", t)
                        .child(ui::icon("clock", 12., t.tx2))
                        .child("Note on this frame")
                        .child(ui::keycap("T", t))
                        .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                            this.time_only(&TimeOnly, w, cx)
                        })),
                )
                .child(
                    ui::ghost("cancelann", t)
                        .h(px(22.))
                        .text_size(text::meta())
                        .child("Cancel")
                        .child(ui::keycap("Esc", t))
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, w, cx| this.stop_annotating(w, cx)),
                        ),
                )
                .into_any_element(),
            Status::Error(b) => {
                let generation = b.generation;
                bar(Some((t.err_bg, t.err_line)))
                    .child(label("warn", &b.headline, t.err))
                    .children(b.sub.map(dim))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_family(self.mono.clone())
                            .text_color(t.tx)
                            .child(b.detail),
                    )
                    .child(
                        ui::ghost("errdetails", t)
                            .h(px(22.))
                            .text_size(text::meta())
                            .child(if self.err_open {
                                "Hide details"
                            } else {
                                "Details"
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.err_open = !this.err_open;
                                if this.err_open {
                                    this.column = true;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        ui::ghost("errcopy", t)
                            .h(px(22.))
                            .text_size(text::meta())
                            .child("Copy")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                let report = this.error_report();
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(report));
                                this.show_flash("Copied the error", cx);
                            })),
                    )
                    .when(!self.chat.read(cx).busy(), |d| {
                        d.child(
                            ui::danger("senderrors", t)
                                .h(px(22.))
                                .px(px(8.))
                                .text_size(text::meta())
                                .child(ui::icon("arrowUp", 12., gpui::white()))
                                .child("Send to agent")
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.send_errors(cx)),
                                ),
                        )
                    })
                    .child(ui::ib_sm("dismiss", "x", t).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.dismissed = Some(generation);
                            cx.notify();
                        },
                    )))
                    .into_any_element()
            }
            Status::Agent(at, region) => {
                let name = self.chat.read(cx).agent_name();
                let here = (at - self.current_t()).abs() < 0.5 / self.fps();
                let mut what = format!("{} · f {}", clock(at), (at * self.fps()).round() as i64);
                if let Some(Region::Rect { w, h, .. }) = region {
                    what.push_str(&format!(" · region {}×{}", w.round(), h.round()));
                }
                bar(Some((t.agent_bg, t.agent_line)))
                    .child(label(
                        "eye",
                        &if here {
                            format!("{name} is looking at this frame")
                        } else {
                            format!("{name} is looking at")
                        },
                        t.agent,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(self.mono.clone())
                            .text_color(t.tx2)
                            .child(what),
                    )
                    .child(div().flex_1())
                    .when(!here, |d| {
                        d.child(
                            ui::btn_sm("jump", t)
                                .child(ui::icon("eye", 12., t.tx2))
                                .child(format!("Jump to {}", clock(at)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.ret = Some(this.current_t());
                                    this.go_to(at, cx);
                                })),
                        )
                    })
                    .into_any_element()
            }
            Status::Draft => bar(Some((t.accent_bg, t.accent_line)))
                .child(label(self.draft_icon(), &self.draft_title(), t.accent))
                .child(dim(self.draft_label()))
                .child(div().flex_1())
                .child(
                    ui::ghost("discard", t)
                        .h(px(22.))
                        .text_size(text::meta())
                        .child("Discard")
                        .child(ui::keycap("Esc", t))
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, w, cx| this.stop_annotating(w, cx)),
                        ),
                )
                .into_any_element(),
            Status::Normal => {
                let fmt = self
                    .meta
                    .as_ref()
                    .map(|m| format!("1920×1080 · {} fps", m.fps.round() as i64));
                bar(None)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .text_color(t.tx3)
                            .child(ui::icon("eye", 13., t.tx3))
                            .child("inspect"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_family(self.mono.clone())
                            .text_color(t.tx2)
                            .child(self.inspect_line.clone().unwrap_or_default()),
                    )
                    .children(
                        self.flash
                            .clone()
                            .map(|f| div().flex_none().text_color(t.accent).child(f)),
                    )
                    .children(fmt.map(|f| div().flex_none().text_color(t.tx2).child(f)))
                    .when(self.meta.is_some(), |d| d.child(self.render_zoom(t, cx)))
                    .into_any_element()
            }
        }
    }

    /// Fit and 100%, with the scale each shows; a zoom other than 100%
    /// shows its own.
    fn render_zoom(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let pct = |k: f64| format!("{}%", (k * 100.0).round());
        let z = self.view_zoom().map(|z| z.k);
        ui::segmented(t, 20.)
            .child(
                ui::seg_item(
                    "zfit",
                    format!("Fit {}", pct(self.fit_k())),
                    z.is_none(),
                    true,
                    t,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_zoom(None, cx))),
            )
            .child(
                ui::seg_item("z100", pct(z.unwrap_or(1.0)), z.is_some(), false, t).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.set_zoom(Some(1.0), cx)),
                ),
            )
    }

    /// The note's kind: a region, a point or the whole frame.
    fn draft_icon(&self) -> &'static str {
        match &self.mode {
            Mode::Editing { region: Some(Region::Rect { .. }), .. } => "annot",
            Mode::Editing { region: Some(Region::Point { .. }), .. } => "target",
            _ => "clock",
        }
    }

    fn draft_title(&self) -> String {
        match &self.mode {
            Mode::Editing { note: Some(id), .. } => self
                .notes
                .iter()
                .position(|n| &n.id == id)
                .map_or("Editing a note".into(), |i| format!("Editing note {}", i + 1)),
            _ => "Writing a note".into(),
        }
    }

    fn draft_label(&self) -> String {
        let at = match self.mode {
            Mode::Editing { t, .. } => t,
            _ => round3(self.t),
        };
        let kind = match &self.mode {
            Mode::Editing { region, .. } => notes::region_label(region.as_ref()),
            _ => String::new(),
        };
        format!("{} · {kind}", super::transport::tc(at))
    }

    /// The scene's slot: GPUI lays it out and the webview follows it.
    fn render_stage(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let slot = self.slot.clone();
        let web = self.web.clone();
        let drawing = matches!(self.mode, Mode::Drawing { .. });
        let zoom = self.view_zoom();
        let cursor = if drawing {
            Some(CursorStyle::Crosshair)
        } else if self.pan.is_some() {
            Some(CursorStyle::ClosedHand)
        } else if self.zoom.is_some() {
            Some(CursorStyle::OpenHand)
        } else {
            None
        };
        div()
            .id("slot")
            .flex_1()
            .min_h_0()
            .relative()
            .bg(t.stage)
            .when_some(cursor, |d, c| d.cursor(c))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    if !matches!(this.mode, Mode::Editing { .. }) {
                        window.focus(&this.focus, cx);
                    }
                    if let Mode::Drawing { drag } = &mut this.mode {
                        *drag = Some((e.position, e.position));
                        this.send_marks();
                    } else if let Some(z) = this.zoom {
                        this.pan = Some((e.position, z));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.stage_mouse = Some(e.position);
                if this.peek {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|this, e: &gpui::ScrollEvent, _, cx| {
                if let Some(z) = this.zoom {
                    let d = e.delta.pixel_delta(px(20.));
                    this.pan_by(z, -f64::from(d.x), -f64::from(d.y), cx);
                }
            }))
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
                            zoom,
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
                            on_move.update(cx, |this, cx| this.on_drag_move(e.position, cx));
                        });
                        let on_up = this.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                            if phase != gpui::DispatchPhase::Bubble {
                                return;
                            }
                            on_up.update(cx, |this, cx| this.on_drag_end(window, cx));
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
    }

    /// A pointer drag anywhere in the window: scrubbing, drawing a region,
    /// or resizing the chat column.
    fn on_drag_move(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if let Some((p0, z0)) = self.pan {
            self.pan_by(z0, f64::from(at.x - p0.x), f64::from(at.y - p0.y), cx);
        } else if let Some((x0, w0)) = self.chat_drag {
            self.chat_w = (w0 - f32::from(at.x - x0)).clamp(CHAT_WIDTH.0, CHAT_WIDTH.2);
            cx.notify();
        } else if let Some(drag) = self.tl_drag {
            self.on_timeline_drag(drag, at.x, cx);
        } else if let Mode::Drawing { drag: Some((a, _)) } = self.mode {
            self.mode = Mode::Drawing {
                drag: Some((a, at)),
            };
            self.send_marks();
        }
    }

    fn on_drag_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pan.take().is_some() {
            cx.notify();
        }
        if let Some(TlDrag::Range {
            from, moved: false, ..
        }) = self.tl_drag.take()
        {
            self.scrub_to(from, cx);
        }
        if self.chat_drag.take().is_some() {
            Store::set_chat_width(cx, self.chat_w);
        }
        if let Some(region) = self.drag_region() {
            self.open_editor(Some(region), window, cx);
        }
    }

    /// The 9 px grab zone on the chat column's left edge.
    fn render_splitter(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = t.accent;
        let dragging = self.chat_drag.is_some();
        div().relative().flex_none().w(px(0.)).h_full().child(
            div()
                .id("split")
                .group("split")
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(-4.))
                .w(px(9.))
                .cursor(CursorStyle::ResizeColumn)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &MouseDownEvent, _, cx| {
                        if e.click_count == 2 {
                            this.chat_w = CHAT_WIDTH.1;
                            Store::set_chat_width(cx, this.chat_w);
                        } else {
                            this.chat_drag = Some((e.position.x, this.chat_w));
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
                        .group_hover("split", move |s| s.bg(accent)),
                ),
        )
    }
}

impl Render for SceneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::theme::sync(window, cx);
        // A scene hidden while the appearance changed catches up here.
        if self.page_up && self.theme_sent != Some(theme(cx).dark) {
            self.send_theme(cx);
        }
        // The agent's look lasts as long as its turn.
        if self.agent_look.is_some() && !self.chat.read(cx).busy() {
            self.agent_look = None;
        }
        self.sync_ring();
        if self.peek && !window.is_window_active() {
            self.peek = false;
        }
        self.sync_place();
        self.sync_message();
        let t = theme(cx).clone();
        let now = self.current_t();
        self.ask_inspect(now);
        if self.playing {
            window.request_animation_frame();
        }
        let drawing = matches!(self.mode, Mode::Drawing { .. });

        let mut key_context = KeyContext::default();
        key_context.add("Player");
        if drawing {
            key_context.add("Drawing");
        }
        let player = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_stage(&t, cx))
            .child(self.render_status(&t, cx))
            .child(self.render_bands(now, &t, cx));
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
            .on_action(cx.listener(|this, _: &SetIn, _, cx| this.set_range_end(true, cx)))
            .on_action(cx.listener(|this, _: &ZoomFit, _, cx| this.set_zoom(None, cx)))
            .on_action(cx.listener(|this, _: &Zoom100, _, cx| this.set_zoom(Some(1.0), cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_step(1, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_step(-1, cx)))
            .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                if k.key == "z" && !k.modifiers.modified() && this.focus.is_focused(window) {
                    if !this.peek {
                        this.peek = true;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
            }))
            .on_key_up(cx.listener(|this, e: &gpui::KeyUpEvent, _, cx| {
                if e.keystroke.key == "z" && this.peek {
                    this.peek = false;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &SetOut, _, cx| this.set_range_end(false, cx)))
            .on_action(cx.listener(|this, _: &GoToStart, _, cx| {
                this.seek(0.0);
                cx.notify();
            }))
            .on_action(cx.listener(Self::toggle_help))
            .on_action(cx.listener(Self::render_scene))
            .on_action(cx.listener(|this, _: &Slower, _, cx| this.step_speed(-1, cx)))
            .on_action(cx.listener(|this, _: &Faster, _, cx| this.step_speed(1, cx)))
            .on_action(cx.listener(Self::focus_chat))
            .on_action(cx.listener(|this, _: &StopAgent, window, cx| {
                this.chat.update(cx, |c, cx| c.stop_agent(window, cx));
            }))
            .on_action(cx.listener(|this, _: &NewChat, _, cx| {
                this.column = true;
                this.chat.update(cx, |c, cx| c.ask_new_chat(cx));
                cx.notify();
            }))
            .on_action(cx.listener(Self::start_render_action))
            .on_action(cx.listener(Self::annotate))
            .on_action(cx.listener(Self::toggle_notes))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::time_only))
            .on_action(cx.listener(|this, _: &ReloadScene, _, cx| {
                if this.page_up {
                    this.start_load(cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.win)
            .text_color(t.tx)
            .text_size(text::body())
            .child(self.render_titlebar(&t, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(player)
                    .when(self.column, |d| {
                        d.child(self.render_splitter(&t, cx))
                            .child(self.render_column(&t, cx))
                    }),
            )
    }
}
