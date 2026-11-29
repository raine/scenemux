//! The keyboard shortcuts, in a popup window above the bar.

use gpui::prelude::*;
use gpui::{Context, Pixels, Size, Window, div, px, rgb, size};

use crate::scene_window::color::*;

pub const KEYS: &[(&str, &str)] = &[
    ("space", "Play / pause"),
    ("← →", "Step one frame"),
    ("⇧← ⇧→", "Step one second"),
    ("[ ]", "Previous / next segment"),
    ("L", "Loop the current segment"),
    ("double-click", "Loop a segment on the timeline"),
    ("0", "Back to the start"),
    ("A", "Annotate this frame"),
    ("A  ↵", "Annotate just the time"),
    ("↵", "Send the note to the chat"),
    ("⌘↵", "Copy the note"),
    ("⇧⌘↵", "Add the note to Notes"),
    ("N", "Show / hide the notes column"),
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
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_lg()
            .text_color(rgb(TEXT))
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
                                .bg(rgb(BUTTON))
                                .font_family("Menlo")
                                .child(*k),
                        ),
                    )
                    .child(div().text_color(rgb(MUTED)).child(*what))
            }))
    }
}
