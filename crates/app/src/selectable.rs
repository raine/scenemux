//! Text the user can select and copy without editing it, such as the chat's
//! messages and tool output.
//!
//! A [`Selection`] covers one region, like a message, and its text is drawn
//! in pieces: [`Selection::text`] wraps a `StyledText` so it keeps its own
//! styling. One selection runs from piece to piece in the order they were
//! made, so a drag can span a message's paragraphs, and copying joins the
//! pieces with newlines. A region shows its selection only while it has
//! the focus, so regions clicked earlier don't keep theirs.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, CursorStyle, Div, Element, ElementId, FocusHandle, GlobalElementId,
    HitboxBehavior, InspectorElementId, IntoElement, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, StyledText,
    TextLayout, Window, actions, canvas, div, fill, point, prelude::*,
};

actions!(selectable, [Copy, SelectAll]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-c", Copy, Some("Selectable")),
        KeyBinding::new("cmd-a", SelectAll, Some("Selectable")),
    ]);
}

/// A place in a region's text: a piece and a byte offset in it.
type Pos = (usize, usize);

/// What the user selected in one region. Cloning shares it.
#[derive(Clone)]
pub struct Selection(Rc<RefCell<State>>);

struct State {
    focus: FocusHandle,
    anchor: Pos,
    head: Pos,
    dragging: bool,
    /// The pieces as last laid out, in order.
    pieces: Vec<Option<TextLayout>>,
    /// How many pieces this frame's render has made so far.
    made: usize,
}

impl Selection {
    pub fn new(cx: &mut App) -> Self {
        Selection(Rc::new(RefCell::new(State {
            focus: cx.focus_handle(),
            anchor: (0, 0),
            head: (0, 0),
            dragging: false,
            pieces: Vec::new(),
            made: 0,
        })))
    }

    /// The region's container, wrapping the elements that hold its pieces.
    /// Call it before making the pieces in each render.
    pub fn region(&self) -> Div {
        let focus = {
            let mut s = self.0.borrow_mut();
            s.made = 0;
            s.focus.clone()
        };
        let (down, copy, all, events) = (self.clone(), self.clone(), self.clone(), self.clone());
        div()
            .key_context("Selectable")
            .track_focus(&focus)
            .on_action(move |_: &Copy, _, cx| {
                if let Some(text) = copy.selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            })
            .on_action(move |_: &SelectAll, window, _| {
                let mut s = all.0.borrow_mut();
                let last = s.pieces.len().saturating_sub(1);
                let end = s
                    .pieces
                    .last()
                    .and_then(|p| p.as_ref())
                    .map_or(0, |l| l.len());
                s.anchor = (0, 0);
                s.head = (last, end);
                drop(s);
                window.refresh();
            })
            .on_mouse_down(MouseButton::Left, move |e, window, _| {
                down.mouse_down(e, window)
            })
            // Drags are followed past the region's edges.
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        let (moved, up) = (events.clone(), events.clone());
                        window.on_mouse_event(move |e: &MouseMoveEvent, _, window, _| {
                            moved.mouse_move(e, window)
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, _, _, _| {
                            up.0.borrow_mut().dragging = false;
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
    }

    /// The next piece of the region's text.
    pub fn text(&self, text: StyledText) -> Piece {
        let index = {
            let mut s = self.0.borrow_mut();
            s.made += 1;
            s.made - 1
        };
        Piece {
            selection: self.clone(),
            index,
            text,
            chips: Vec::new(),
        }
    }

    /// The next piece, as plain text in the surrounding style.
    pub fn plain(&self, text: impl Into<SharedString>) -> Piece {
        self.text(StyledText::new(text.into()))
    }

    fn range(&self) -> Option<(Pos, Pos)> {
        let s = self.0.borrow();
        let (a, b) = (s.anchor.min(s.head), s.anchor.max(s.head));
        (a != b).then_some((a, b))
    }

    fn selected_text(&self) -> Option<String> {
        let (a, b) = self.range()?;
        let s = self.0.borrow();
        let mut parts = Vec::new();
        for i in a.0..=b.0 {
            let Some(Some(layout)) = s.pieces.get(i) else {
                continue;
            };
            let text = layout.text();
            let from = if i == a.0 { a.1 } else { 0 };
            let to = if i == b.0 { b.1 } else { text.len() };
            parts.push(
                text.get(from.min(to)..to.min(text.len()))
                    .unwrap_or_default()
                    .to_string(),
            );
        }
        Some(parts.join("\n"))
    }

    /// The place in the region's text nearest `p`.
    fn pos_at(&self, p: Point<Pixels>) -> Option<Pos> {
        let s = self.0.borrow();
        let laid: Vec<(usize, &TextLayout, Bounds<Pixels>)> = s
            .pieces
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.as_ref().map(|l| (i, l, l.bounds())))
            .collect();
        let (first, last) = (laid.first()?, laid.last()?);
        if p.y < first.2.top() {
            return Some((first.0, 0));
        }
        // The pieces on the pointer's row, such as a table's cells; else
        // the end of the last piece above it.
        let row = laid
            .iter()
            .filter(|(_, _, b)| b.top() <= p.y && p.y <= b.bottom());
        let near = row.min_by(|x, y| x_distance(&x.2, p.x).total_cmp(&x_distance(&y.2, p.x)));
        let Some(&(i, layout, _)) = near else {
            let above = laid
                .iter()
                .rev()
                .find(|(_, _, b)| b.bottom() < p.y)
                .unwrap_or(last);
            return Some((above.0, above.1.len()));
        };
        let at = match layout.index_for_position(p) {
            Ok(i) | Err(i) => i,
        };
        Some((i, at.min(layout.len())))
    }

    fn mouse_down(&self, e: &MouseDownEvent, window: &mut Window) {
        let Some(at) = self.pos_at(e.position) else {
            return;
        };
        let mut s = self.0.borrow_mut();
        match e.click_count {
            2 | 3 => {
                let Some(Some(layout)) = s.pieces.get(at.0) else {
                    return;
                };
                let text = layout.text();
                let (from, to) = if e.click_count == 2 {
                    word_at(&text, at.1)
                } else {
                    line_at(&text, at.1)
                };
                s.anchor = (at.0, from);
                s.head = (at.0, to);
            }
            _ => {
                if !e.modifiers.shift {
                    s.anchor = at;
                }
                s.head = at;
            }
        }
        s.dragging = true;
        drop(s);
        window.refresh();
    }

    fn mouse_move(&self, e: &MouseMoveEvent, window: &mut Window) {
        if !self.0.borrow().dragging || e.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if let Some(at) = self.pos_at(e.position) {
            self.0.borrow_mut().head = at;
            window.refresh();
        }
    }
}

fn x_distance(b: &Bounds<Pixels>, x: Pixels) -> f32 {
    if x < b.left() {
        f32::from(b.left() - x)
    } else if x > b.right() {
        f32::from(x - b.right())
    } else {
        0.
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The word or run of other characters around `at`.
fn word_at(text: &str, at: usize) -> (usize, usize) {
    let at = at.min(text.len());
    let kind = text[at..]
        .chars()
        .next()
        .or_else(|| text[..at].chars().next_back())
        .map(is_word);
    let Some(kind) = kind else { return (at, at) };
    let start = text[..at]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c) == kind && *c != '\n')
        .last()
        .map_or(at, |(i, _)| i);
    let end = text[at..]
        .char_indices()
        .find(|(_, c)| is_word(*c) != kind || *c == '\n')
        .map_or(text.len(), |(i, _)| at + i);
    (start, end)
}

/// The line around `at`, without its newline.
fn line_at(text: &str, at: usize) -> (usize, usize) {
    let at = at.min(text.len());
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    (start, end)
}

/// A piece of a region's text, drawn with the selected part highlighted.
pub struct Piece {
    selection: Selection,
    index: usize,
    text: StyledText,
    /// Ranges drawn on a rounded chip, such as inline code.
    chips: Vec<Range<usize>>,
}

impl Piece {
    /// Draws `ranges` of the text on rounded chips.
    pub fn chips(mut self, ranges: Vec<Range<usize>>) -> Self {
        self.chips = ranges;
        self
    }

    /// Paints a chip behind each of `self.chips`, a box per visual line
    /// when one wraps.
    fn paint_chips(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        if self.chips.is_empty() {
            return;
        }
        let t = crate::theme::current();
        let layout = self.text.layout();
        let lh = layout.line_height();
        // The chip hugs the glyphs rather than filling the line's leading.
        let inset = (lh * 0.12).round();
        let pad = gpui::px(3.);
        for r in &self.chips {
            let (Some(mut p), Some(q)) = (layout.position_for_index(r.start), layout.position_for_index(r.end))
            else {
                continue;
            };
            // An index where a line wraps maps to the end of the line above,
            // but a chip starting there draws on the line below, where its
            // first glyph is.
            if let Some(next) = layout.position_for_index(r.start + 1)
                && next.y > p.y
            {
                p = point(bounds.left(), next.y);
            }
            let mut y = p.y;
            while y <= q.y {
                let x0 = if y == p.y { p.x - pad } else { bounds.left() };
                let x1 = if y == q.y { q.x + pad } else { bounds.right() };
                if x1 > x0 {
                    window.paint_quad(gpui::quad(
                        Bounds::from_corners(point(x0, y + inset), point(x1, y + lh - inset)),
                        gpui::px(4.),
                        t.raise2,
                        gpui::px(0.),
                        gpui::transparent_black(),
                        gpui::BorderStyle::default(),
                    ));
                }
                y += lh;
            }
        }
    }
}

impl IntoElement for Piece {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Piece {
    type RequestLayoutState = ();
    type PrepaintState = Option<gpui::Hitbox>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<gpui::Hitbox> {
        self.text
            .prepaint(id, inspector_id, bounds, state, window, cx);
        let mut s = self.selection.0.borrow_mut();
        if s.pieces.len() <= self.index {
            s.pieces.resize(self.index + 1, None);
        }
        s.pieces[self.index] = Some(self.text.layout().clone());
        Some(window.insert_hitbox(bounds, HitboxBehavior::Normal))
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        hitbox: &mut Option<gpui::Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(hitbox) = hitbox {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        }
        self.paint_chips(bounds, window);
        let focused = self.selection.0.borrow().focus.is_focused(window);
        if focused && let Some((a, b)) = self.selection.range() {
            let i = self.index;
            if a.0 <= i && i <= b.0 {
                let layout = self.text.layout();
                let from = if i == a.0 { a.1 } else { 0 };
                let to = if i == b.0 { b.1 } else { layout.len() };
                // A piece wholly inside the selection shows a sliver even
                // when empty, so a selected blank line reads as selected.
                let color = crate::theme::current().accent.opacity(0.33);
                if let (Some(p), Some(q)) = (
                    layout.position_for_index(from),
                    layout.position_for_index(to),
                ) {
                    let lh = layout.line_height();
                    let mut y = p.y;
                    while y <= q.y {
                        let x0 = if y == p.y { p.x } else { bounds.left() };
                        let mut x1 = if y == q.y { q.x } else { bounds.right() };
                        if y < q.y || (i < b.0 && x1 <= x0) {
                            x1 = x1.max(x0 + gpui::px(4.));
                        }
                        if x1 > x0 {
                            window.paint_quad(fill(
                                Bounds::from_corners(point(x0, y), point(x1, y + lh)),
                                color,
                            ));
                        }
                        y += lh;
                    }
                }
            }
        }
        self.text
            .paint(id, inspector_id, bounds, state, &mut (), window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_lines() {
        let t = "let foo_bar = 1;\nnext";
        assert_eq!(word_at(t, 6), (4, 11));
        assert_eq!(word_at(t, 3), (3, 4));
        assert_eq!(word_at(t, 18), (17, 21));
        assert_eq!(line_at(t, 6), (0, 16));
        assert_eq!(line_at(t, 19), (17, 21));
    }
}
