//! The keyboard shortcuts, in a popup window above the bar.

use gpui::prelude::*;
use gpui::{Context, Pixels, Size, Window, div, px, size};

use crate::theme::current;

pub const KEYS: &[(&str, &str)] = &[
    ("space", "Play / pause"),
    ("← →", "Step one frame"),
    ("⇧← ⇧→", "Step one second"),
    ("[ ]", "Previous / next segment"),
    ("L", "Loop the current segment"),
    ("double-click", "Loop a segment on the timeline"),
    ("I  O", "Loop from / to here"),
    ("drag ruler", "Loop a range"),
    ("home", "Back to the start"),
    ("⌘= ⌘−", "Zoom in / out"),
    ("⌘0", "Fit the stage"),
    ("hold Z", "Peek at 100%"),
    ("A", "Annotate this frame"),
    ("A  ↵", "Annotate just the time"),
    ("↵", "Send the note to the chat"),
    ("⌘↵", "Copy the note"),
    ("⇧⌘↵", "Add the note to Notes"),
    ("⌘\\", "Show / hide the chat column"),
    ("esc", "Cancel"),
    ("⌘R", "Reload the scene"),
    ("?", "These shortcuts"),
];

const ROW: f32 = 22.0;

pub fn popup_size() -> Size<Pixels> {
    size(px(340.), px(ROW * KEYS.len() as f32 + 24.))
}

pub struct Help;

impl Render for Help {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_3()
            .flex()
            .flex_col()
            .bg(current().panel)
            .border_1()
            .border_color(current().line)
            .rounded_lg()
            .text_color(current().tx)
            .text_xs()
            .children(KEYS.iter().map(|(k, what)| {
                div()
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div().w(px(108.)).flex().child(
                            div()
                                .px_1p5()
                                .rounded_sm()
                                .bg(current().raise2)
                                .font_family("Menlo")
                                .child(*k),
                        ),
                    )
                    .child(div().text_color(current().tx3).child(*what))
            }))
    }
}
