//! The column beside the scene: the chat, with the kept notes and the
//! scene's error details between its transcript and composer.

use gpui::{
    AnyElement, ClickEvent, ClipboardItem, ObjectFit, SharedString, WeakEntity, div, img, px,
    relative,
};

use super::*;
use crate::theme::{self, Theme, text};
use crate::ui;

/// What the column puts in the chat's slot.
pub(super) struct Tray {
    pub owner: WeakEntity<SceneWindow>,
}

impl Render for Tray {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.owner
            .update(cx, |sw, cx| sw.render_tray(window, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl SceneWindow {
    pub(super) fn render_column(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .w(px(self.chat_w))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_l_1()
            .border_color(t.line)
            .text_size(text::body())
            .child(div().flex_1().min_h_0().child(self.chat.clone()))
            .children(self.pop.map(|p| self.render_pop(p, t, cx)))
    }

    /// A popover over the top of the column, never over the scene.
    fn render_pop(&self, pop: Pop, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, body) = match pop {
            Pop::Keys => ("Keyboard shortcuts", self.render_pop_keys(t).into_any_element()),
            Pop::Render => ("Render", self.render_pop_render(t, cx).into_any_element()),
        };
        div()
            .id("pop")
            .absolute()
            .top(px(6.))
            .left(px(10.))
            .right(px(10.))
            .max_h(relative(0.96))
            .overflow_y_scroll()
            .occlude()
            .p(px(12.))
            .rounded(px(10.))
            .bg(t.raise)
            .border_1()
            .border_color(t.line2)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .mb(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(ui::ib_sm("popx", "x", t).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.pop = None;
                        cx.notify();
                    }))),
            )
            .child(body)
    }

    fn render_pop_keys(&self, t: &Theme) -> impl IntoElement {
        let mut grid = div().flex().flex_wrap();
        for (i, (section, rows)) in crate::help::SECTIONS.iter().enumerate() {
            grid = grid.child(
                div()
                    .w_full()
                    .mt(px(if i == 0 { 0. } else { 10. }))
                    .mb(px(3.))
                    .text_size(px(11.))
                    .text_color(t.tx3)
                    .child(section.to_uppercase()),
            );
            for (what, keys) in rows.iter() {
                grid = grid.child(
                    div()
                        .w(relative(0.5))
                        .h(px(23.))
                        .pr(px(9.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(text::meta())
                        .child(div().flex_1().min_w_0().truncate().text_color(t.tx2).child(*what))
                        .children(keys.iter().map(|k| ui::keycap(*k, t))),
                );
            }
        }
        grid
    }

    fn render_tray(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = &theme::current();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .children(self.render_error_details(t, cx))
            .children(self.render_kept(t, cx))
            .into_any_element()
    }

    /// The kept notes: a header with Copy all and Send all, and a row per
    /// note that opens its card.
    fn render_kept(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.notes.is_empty() {
            return None;
        }
        let with_message = self.chat.read(cx).has_draft(cx);
        let open = self.tray_open;
        let head = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(32.))
            .pl(px(6.))
            .pr(px(8.))
            .text_size(text::meta())
            .child(
                div()
                    .id("traytoggle")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.tray_open = !this.tray_open;
                        cx.notify();
                    }))
                    .child(ui::icon(if open { "chevD" } else { "chevR" }, 10., t.tx3))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.tx)
                            .child("Kept notes"),
                    )
                    .child(badge(t, self.notes.len().to_string())),
            )
            .child(div().flex_1())
            .child(
                ui::ghost("traycopy", t)
                    .h(px(22.))
                    .text_size(text::meta())
                    .child(ui::icon("copy", 12., t.tx2))
                    .child("Copy all")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(notes::copy_all(
                            &this.notes,
                            &this.scene,
                        )));
                        this.show_flash(&format!("Copied {} notes", this.notes.len()), cx);
                    })),
            )
            .child(
                ui::btn_sm("traysend", t)
                    .child(ui::icon("arrowUp", 12., t.tx2))
                    .child(if with_message { "Send all with message" } else { "Send all" })
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.send_kept(None, w, cx)
                    })),
            );
        let mut list = div()
            .id("traylist")
            .max_h(px(176.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px(px(6.))
            .pb(px(6.));
        if open {
            for (i, n) in self.notes.iter().enumerate() {
                list = list.child(self.render_kept_row(t, i, n, cx));
            }
        }
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(t.line)
                .bg(t.win)
                .child(head)
                .when(open, |d| d.child(list)),
        )
    }

    fn render_kept_row(&self, t: &Theme, i: usize, n: &Annotation, cx: &mut Context<Self>) -> impl IntoElement {
        let id = n.id.clone();
        let (hover_id, edit_id, send_id, copy_id, del_id) =
            (id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
        let hovered = self.hover_note.as_ref() == Some(&n.id);
        let kind = match n.region {
            Some(Region::Rect { w, h, .. }) => format!("{}×{}", notes::js_number(w), notes::js_number(h)),
            Some(Region::Point { .. }) => "point".into(),
            None => "frame".into(),
        };
        let seg = n.segment.as_deref().map(|s| format!(" · {s}")).unwrap_or_default();
        let thumb = div()
            .flex_none()
            .w(px(64.))
            .h(px(36.))
            .rounded(px(4.))
            .overflow_hidden()
            .bg(t.raise2)
            .flex()
            .items_center()
            .justify_center()
            .children(match &n.shot.status {
                ShotStatus::Done => Some(
                    img(n.shot.path.clone())
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                ),
                ShotStatus::Rendering => None,
                ShotStatus::Failed { .. } => Some(ui::icon("warn", 12., t.err).into_any_element()),
            });
        let act = |name: &'static str, icon: &str| {
            ui::ib_sm(SharedString::from(format!("{name}-{id}")), icon, t)
        };
        div()
            .id(SharedString::from(format!("kept-{id}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .py(px(5.))
            .rounded(px(6.))
            .when(hovered, |d| d.bg(t.raise))
            .cursor_pointer()
            .on_hover(cx.listener(move |this, h: &bool, _, cx| {
                if *h || this.hover_note.as_ref() == Some(&hover_id) {
                    this.hover_note = h.then(|| hover_id.clone());
                    this.send_marks();
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.edit_note(&edit_id, w, cx)))
            .child(badge(t, (i + 1).to_string()).w(px(16.)).px_0())
            .child(thumb)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .font_family(self.mono.clone())
                            .text_size(px(11.))
                            .text_color(t.tx3)
                            .truncate()
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.note_tx)
                                    .child(transport::tc(n.t)),
                            )
                            .child(format!("{seg} · {kind}")),
                    )
                    .child(div().text_size(text::meta()).text_color(t.tx).truncate().child(n.text.clone())),
            )
            .when(hovered, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(1.))
                        .rounded(px(6.))
                        .bg(t.raise)
                        .border_1()
                        .border_color(t.line2)
                        .child(act("ksend", "arrowUp").tooltip(ui::tip("Send to the chat")).on_click(cx.listener(
                            move |this, _: &ClickEvent, w, cx| {
                                cx.stop_propagation();
                                this.send_kept(Some(&send_id), w, cx);
                            },
                        )))
                        .child(act("kcopy", "copy").tooltip(ui::tip("Copy")).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some((i, n)) =
                                    this.notes.iter().enumerate().find(|(_, n)| n.id == copy_id)
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        notes::copy_one(n, Some(i), &this.scene),
                                    ));
                                    this.show_flash("Copied the note", cx);
                                }
                            },
                        )))
                        .child(act("kdel", "trash").tooltip(ui::tip("Delete")).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.delete_note(&del_id, cx);
                            },
                        ))),
                )
            })
    }

    /// The full error report above the composer, while the status caption's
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

/// An amber count or number.
fn badge(t: &Theme, label: String) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(18.))
        .h(px(16.))
        .px(px(5.))
        .rounded(px(9.))
        .bg(t.note)
        .text_color(t.note_ink)
        .text_size(px(10.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(label)
}
