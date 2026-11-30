//! Colours, type sizes and radii, in a dark and a light variant that follow
//! the system appearance.

use gpui::{App, Global, Hsla, Pixels, SharedString, Window, WindowAppearance, px, rgb};

#[derive(Clone, Debug)]
pub struct Theme {
    pub dark: bool,
    /// Window background: title bar, transport, timeline.
    pub win: Hsla,
    /// The chat column and raised bands.
    pub panel: Hsla,
    /// Behind the scene and the status caption.
    pub stage: Hsla,
    /// Buttons, cards, inputs.
    pub raise: Hsla,
    /// Hover on raised surfaces, idle send button.
    pub raise2: Hsla,
    /// The user's messages in the chat.
    pub bubble: Hsla,
    pub line: Hsla,
    pub line2: Hsla,
    pub tx: Hsla,
    pub tx2: Hsla,
    pub tx3: Hsla,
    pub accent: Hsla,
    /// Solid accent fills that carry white text.
    pub accent_fill: Hsla,
    pub accent_bg: Hsla,
    pub accent_line: Hsla,
    pub agent: Hsla,
    pub agent_bg: Hsla,
    pub agent_line: Hsla,
    /// Kept-note badges and marks.
    pub note: Hsla,
    /// Text on a `note` fill.
    pub note_ink: Hsla,
    /// Kept-note text on the window background.
    pub note_tx: Hsla,
    pub note_bg: Hsla,
    pub err: Hsla,
    /// Solid error fills that carry white text.
    pub err_fill: Hsla,
    pub err_bg: Hsla,
    pub err_line: Hsla,
    pub ok: Hsla,
    pub add: Hsla,
    pub del: Hsla,
    pub seg_cur: Hsla,
    pub seg_cur_line: Hsla,
    pub seg_rest: Hsla,
    /// Ring around the scene frame when idle.
    pub frame_ring: Hsla,
    pub shadow: Hsla,
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(hex).into();
    h.a = alpha;
    h
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            dark: true,
            win: c(0x18191c),
            panel: c(0x1c1d21),
            stage: c(0x0c0d0f),
            raise: c(0x25272c),
            raise2: c(0x2e3137),
            bubble: c(0x25272c),
            line: c(0x2a2c32),
            line2: c(0x3a3d45),
            tx: c(0xe8e9ec),
            tx2: c(0xa3a6ae),
            tx3: c(0x878a94),
            accent: c(0x5b9dff),
            accent_fill: c(0x2f6fe4),
            accent_bg: c(0x232f45),
            accent_line: ca(0x5b9dff, 0.5),
            agent: c(0xa98bff),
            agent_bg: c(0x2a2740),
            agent_line: ca(0xa98bff, 0.5),
            note: c(0xf2b544),
            note_ink: c(0x1b1403),
            note_tx: c(0xf2b544),
            note_bg: c(0x2f2a20),
            err: c(0xff6a5c),
            err_fill: c(0xd43a2c),
            err_bg: c(0x32211f),
            err_line: ca(0xff6a5c, 0.45),
            ok: c(0x43c78a),
            add: c(0x57c98f),
            del: c(0xff7d72),
            seg_cur: c(0x3a3d45),
            seg_cur_line: c(0x4b4f59),
            seg_rest: c(0x25272c),
            frame_ring: c(0x3a3d45),
            shadow: ca(0x000000, 0.55),
        }
    }

    pub fn light() -> Self {
        Self {
            dark: false,
            win: c(0xf3f3f1),
            panel: c(0xfafaf9),
            stage: c(0xe1e2e6),
            raise: c(0xffffff),
            raise2: c(0xececea),
            bubble: c(0xefefed),
            line: c(0xdcdde2),
            line2: c(0xc6c8cf),
            tx: c(0x1b1c1f),
            tx2: c(0x5b5e66),
            tx3: c(0x70737b),
            accent: c(0x2f6fe4),
            accent_fill: c(0x2f6fe4),
            accent_bg: c(0xe6ecf7),
            accent_line: ca(0x2f6fe4, 0.45),
            agent: c(0x7450dc),
            agent_bg: c(0xede9f6),
            agent_line: ca(0x7450dc, 0.45),
            note: c(0xf2b544),
            note_ink: c(0x1b1403),
            note_tx: c(0x8a5a00),
            note_bg: c(0xf4eddb),
            err: c(0xd43a2c),
            err_fill: c(0xd43a2c),
            err_bg: c(0xf7e9e7),
            err_line: ca(0xd43a2c, 0.4),
            ok: c(0x1f9a63),
            add: c(0x1f8f5b),
            del: c(0xcf3a2d),
            seg_cur: c(0xffffff),
            seg_cur_line: c(0xc6c8cf),
            seg_rest: c(0xf3f3f1),
            frame_ring: c(0xc6c8cf),
            shadow: ca(0x000000, 0.18),
        }
    }

    pub fn for_appearance(a: WindowAppearance) -> Self {
        match a {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
        }
    }

    /// A colour as `#rrggbb` or `rgba(…)` for the host page's CSS.
    pub fn css(h: Hsla) -> String {
        let r = gpui::Rgba::from(h);
        let b = |v: f32| (v * 255.0).round() as u8;
        if r.a >= 1.0 {
            format!("#{:02x}{:02x}{:02x}", b(r.r), b(r.g), b(r.b))
        } else {
            format!("rgba({},{},{},{:.3})", b(r.r), b(r.g), b(r.b), r.a)
        }
    }
}

impl Global for Theme {}

thread_local! {
    static CURRENT: std::cell::RefCell<Theme> = std::cell::RefCell::new(Theme::dark());
}

/// The current theme, for render code that has no `App` at hand.
pub fn current() -> Theme {
    CURRENT.with(|c| c.borrow().clone())
}

fn set(cx: &mut App, theme: Theme) {
    CURRENT.with(|c| *c.borrow_mut() = theme.clone());
    cx.set_global(theme);
}

/// The current theme.
pub fn theme(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

/// Sets the theme from the window's appearance. Returns whether it changed.
pub fn sync(window: &Window, cx: &mut App) -> bool {
    let next = Theme::for_appearance(window.appearance());
    let changed = !cx.has_global::<Theme>() || cx.global::<Theme>().dark != next.dark;
    if changed {
        set(cx, next);
    }
    changed
}

/// Type sizes.
pub mod text {
    use super::*;
    pub fn body() -> Pixels {
        px(13.)
    }
    pub fn control() -> Pixels {
        px(12.)
    }
    pub fn meta() -> Pixels {
        px(11.5)
    }
    pub fn micro() -> Pixels {
        px(10.5)
    }
    pub fn timecode() -> Pixels {
        px(17.)
    }
}

/// The monospace family: the system's SF Mono, loaded from its file, else
/// Menlo.
struct Mono(SharedString);

impl Global for Mono {}

const SF_MONO: &str = "/System/Library/Fonts/SFNSMono.ttf";

/// Sets the theme from the system appearance and loads the monospace font.
pub fn init(cx: &mut App) {
    let theme = Theme::for_appearance(cx.window_appearance());
    set(cx, theme);
    let loaded = std::fs::read(SF_MONO)
        .is_ok_and(|bytes| cx.text_system().add_fonts(vec![bytes.into()]).is_ok());
    let family = if loaded { ".SF NS Mono" } else { "Menlo" };
    cx.set_global(Mono(family.into()));
}

pub fn mono(cx: &App) -> SharedString {
    cx.try_global::<Mono>()
        .map_or_else(|| "Menlo".into(), |m| m.0.clone())
}
