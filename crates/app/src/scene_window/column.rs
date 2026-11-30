//! The column beside the scene: the note being written, the kept notes and
//! the chat.

use gpui::{ClickEvent, ClipboardItem, ObjectFit, SharedString, div, img, px};

use super::*;
use crate::theme::{Theme, text};
use crate::ui;

fn muted(t: &Theme, s: impl Into<SharedString>) -> gpui::Div {
    div().text_color(t.tx3).child(s.into())
}

impl SceneWindow {
    pub(super) fn render_column(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div()
            .w(px(self.chat_w))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_l_1()
            .border_color(t.line)
            .text_size(text::body())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(40.))
                    .border_b_1()
                    .border_color(t.line)
                    .child("Notes")
                    .child(muted(
                        t,
                        if self.notes.is_empty() {
                            String::new()
                        } else {
                            self.notes.len().to_string()
                        },
                    ))
                    .child(div().flex_1())
                    // Every flash comes from the column. In the bar it would
                    // wrap the transport onto a second line and resize the
                    // scene.
                    .children(self.flash.clone().map(|f| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(text::meta())
                            .text_color(t.accent)
                            .child(f)
                    }))
                    .child(ui::btn_sm("closecol", t).child("✕").on_click(cx.listener(
                        |this, _: &ClickEvent, w, cx| this.toggle_notes(&ToggleNotes, w, cx),
                    ))),
            );

        if let Mode::Editing { region } = &self.mode {
            let at = round3(self.t);
            let mut meta = format!("{} · frame {}", clock(at), (at * self.fps()).round() as i64);
            if let Some(s) = self.segment_at(at) {
                meta = format!("{meta} · {}", s.name());
            }
            meta = format!("{meta} · {}", notes::region_text(region.as_ref()));
            col =
                col.child(
                    div()
                        .key_context("NoteEditor")
                        .on_action(
                            cx.listener(|this, _: &CopyNote, w, cx| this.commit(To::Copy, w, cx)),
                        )
                        .on_action(
                            cx.listener(|this, _: &AddNote, w, cx| this.commit(To::Keep, w, cx)),
                        )
                        .on_action(
                            cx.listener(|this, _: &AttachNote, w, cx| this.commit(To::Chat, w, cx)),
                        )
                        .on_action(cx.listener(Self::cancel))
                        .m_3()
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_lg()
                        .bg(t.raise)
                        .border_1()
                        .border_color(t.accent_line)
                        .child(div().text_size(text::meta()).text_color(t.tx3).child(meta))
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(t.win)
                                .border_1()
                                .border_color(t.line)
                                .child(self.input.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .justify_end()
                                .child(ui::btn_sm("ecancel", t).child("Cancel").on_click(
                                    cx.listener(|this, _: &ClickEvent, w, cx| {
                                        this.stop_annotating(w, cx)
                                    }),
                                ))
                                .child(ui::btn_sm("eadd", t).child("Keep ⇧⌘↵").on_click(
                                    cx.listener(|this, _: &ClickEvent, w, cx| {
                                        this.commit(To::Keep, w, cx)
                                    }),
                                ))
                                .child(ui::btn_sm("ecopy", t).child("Copy ⌘↵").on_click(
                                    cx.listener(|this, _: &ClickEvent, w, cx| {
                                        this.commit(To::Copy, w, cx)
                                    }),
                                ))
                                .child(ui::primary("echat", t).child("To chat ↵").on_click(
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
            list = list.child(muted(t, "Press A to annotate the frame: drag a region, click a point, or press ↵ for the time only."));
        }
        for (i, n) in self.notes.iter().enumerate() {
            let id = n.id.clone();
            let hover_id = n.id.clone();
            let (del_id, copy_id) = (n.id.clone(), n.id.clone());
            let at = n.t;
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
                    muted(t, "Rendering the screenshot…")
                        .text_size(text::meta())
                        .into_any_element(),
                ),
                ShotStatus::Failed { error } => Some(
                    div()
                        .text_size(text::meta())
                        .text_color(t.err)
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
                    .bg(if hovered { t.raise2 } else { t.raise })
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
                        this.ret = Some(this.current_t());
                        this.leave_range_for(at);
                        this.seek(at);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(text::meta())
                                    .text_color(t.note_tx)
                                    .child(head),
                            )
                            .child(div().flex_1())
                            .child(
                                ui::btn_sm(SharedString::from(format!("copy-{id}")), t)
                                    .child("Copy")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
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
                                    })),
                            )
                            .child(
                                ui::btn_sm(SharedString::from(format!("del-{id}")), t)
                                    .child("✕")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.delete_note(&del_id, cx);
                                    })),
                            ),
                    )
                    .child(div().child(n.text.clone()))
                    .child(
                        div()
                            .text_size(text::meta())
                            .text_color(t.tx3)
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
                    .border_color(t.line)
                    .child(ui::btn_sm("nclear", t).child("Clear").on_click(cx.listener(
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
                        ui::primary("ncopy", t)
                            .child("Copy all for the agent")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(notes::copy_all(
                                    &this.notes,
                                    &this.scene,
                                )));
                                this.show_flash(&format!("Copied {} notes", this.notes.len()), cx);
                            })),
                    ),
            );
        }
        col.child(div().flex_1().min_h_0().child(self.chat.clone()))
            .children(self.render_error_details(t, cx))
    }

    /// The full error report under the chat, while the status caption's
    /// Details is on.
    fn render_error_details(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let b = self.banner().filter(|_| self.err_open)?;
        let busy = self.chat.read(cx).busy();
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(t.err_line)
                .bg(t.err_bg)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(32.))
                        .pl(px(10.))
                        .pr(px(6.))
                        .text_size(text::control())
                        .text_color(t.err)
                        .child(ui::icon("warn", 13., t.err))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(b.headline),
                        )
                        .child(div().flex_1())
                        .child(
                            ui::ghost("errdcopy", t)
                                .h(px(22.))
                                .text_size(text::meta())
                                .child(ui::icon("copy", 12., t.tx2))
                                .child("Copy")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    let report = this.error_report();
                                    cx.write_to_clipboard(ClipboardItem::new_string(report));
                                    this.show_flash("Copied the error", cx);
                                })),
                        )
                        .when(!busy, |d| {
                            d.child(
                                ui::danger("errdsend", t)
                                    .h(px(22.))
                                    .px(px(8.))
                                    .text_size(text::meta())
                                    .child(ui::icon("arrowUp", 12., gpui::white()))
                                    .child("Send to agent")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.send_errors(cx)
                                    })),
                            )
                        })
                        .child(ui::ib_sm("errdx", "x", t).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.err_open = false;
                                cx.notify();
                            },
                        ))),
                )
                .child(
                    div()
                        .id("errdpre")
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .px(px(12.))
                        .pb(px(10.))
                        .pt(px(2.))
                        .font_family(self.mono.clone())
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(t.tx2)
                        .child(self.error_report()),
                ),
        )
    }
}
