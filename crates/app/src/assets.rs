//! The app's icons, embedded: 16×16 glyphs, where a path prefixed `F:` is
//! filled and the rest are 1.5 px strokes with round caps and joins, and the
//! agents' marks from their SVG files.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

const ICONS: &[(&str, &str)] = &[
    ("play", "F:M5 3.2v9.6l8-4.8z"),
    ("pause", "F:M4.2 3.2h2.6v9.6H4.2zM9.2 3.2h2.6v9.6H9.2z"),
    ("stop", "F:M4.5 4.5h7v7h-7z"),
    ("chevR", "M6 3.5l4.5 4.5L6 12.5"),
    ("chevL", "M10 3.5L5.5 8l4.5 4.5"),
    ("chevD", "M3.5 6l4.5 4.5L12.5 6"),
    ("frF", "M5 3.5l4.5 4.5L5 12.5M12 3.5v9"),
    ("frB", "M11 3.5L6.5 8l4.5 4.5M4 3.5v9"),
    ("secF", "M3.5 3.5L8 8l-4.5 4.5M8.5 3.5L13 8l-4.5 4.5"),
    ("secB", "M12.5 3.5L8 8l4.5 4.5M7.5 3.5L3 8l4.5 4.5"),
    ("segNext", "M3.5 4v8l6-4zM12.5 4v8"),
    ("segPrev", "M12.5 4v8l-6-4zM3.5 4v8"),
    ("segNextF", "F:M3.5 3.5v9l6.5-4.5zM11.5 3.5h1.5v9h-1.5z"),
    ("segPrevF", "F:M12.5 3.5v9L6 8zM3 3.5h1.5v9H3z"),
    ("cam", "M2.5 5.5h8v6h-8zM10.5 7.5l3-1.5v5l-3-1.5"),
    ("loop", "M3 7V6a2 2 0 0 1 2-2h7m0 0l-2-2m2 2l-2 2M13 9v1a2 2 0 0 1-2 2H4m0 0l2 2m-2-2l2-2"),
    ("annot", "M2.5 5V3.5a1 1 0 0 1 1-1H5M11 2.5h1.5a1 1 0 0 1 1 1V5M13.5 11v1.5a1 1 0 0 1-1 1H11M5 13.5H3.5a1 1 0 0 1-1-1V11M8 6v4M6 8h4"),
    ("eye", "M1.5 8s2.4-4.5 6.5-4.5S14.5 8 14.5 8s-2.4 4.5-6.5 4.5S1.5 8 1.5 8zM8 6a2 2 0 1 0 0 4a2 2 0 0 0 0-4z"),
    ("arrowUp", "M8 13V3.5M4 7.5l4-4 4 4"),
    ("newchat", "M13.5 8.5V12a1.5 1.5 0 0 1-1.5 1.5H4A1.5 1.5 0 0 1 2.5 12V4A1.5 1.5 0 0 1 4 2.5h3.5M10.5 2.8l2.7 2.7-4.7 4.7-3 .3.3-3z"),
    ("copy", "M5.5 5.5h7a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-6a1 1 0 0 1 1-1zM11 5.5v-2a1 1 0 0 0-1-1H3.5a1 1 0 0 0-1 1V10a1 1 0 0 0 1 1h1"),
    ("keep", "M4.5 2.5h7a.5.5 0 0 1 .5.5v10.5l-4-3-4 3V3a.5.5 0 0 1 .5-.5z"),
    ("x", "M4 4l8 8M12 4l-8 8"),
    ("pencil", "M10.5 2.8l2.7 2.7L6 12.7l-3.2.5.5-3.2z"),
    ("terminal", "M2.5 3.5h11v9h-11zM5 6.5L7 8l-2 1.5M8.5 9.5H11"),
    ("sparkle", "M8 2l1.3 3.7L13 7 9.3 8.3 8 12 6.7 8.3 3 7l3.7-1.3z"),
    ("export", "M8 10V2.5M5 5.5l3-3 3 3M3 9.5v3a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1v-3"),
    ("keyboard", "M1.5 4.5h13v7h-13zM4 7h.01M6.5 7h.01M9 7h.01M11.5 7h.01M5 9.5h6"),
    ("warn", "M8 2.5l6 10.5H2zM8 6.5v3M8 11.2v.01"),
    ("check", "M3.5 8.5l3 3 6-7"),
    ("target", "M8 3a5 5 0 1 0 0 10A5 5 0 0 0 8 3zM8 7.5v1"),
    ("clock", "M8 2.5a5.5 5.5 0 1 0 0 11a5.5 5.5 0 0 0 0-11zM8 5v3l2 1.5"),
    ("back", "M5.5 3l-3 3 3 3M2.5 6h7a3.5 3.5 0 0 1 0 7H7"),
    ("file", "M4 2.5h5l3 3v8H4zM9 2.5v3h3"),
    ("trash", "M3 4.5h10M6 4.5V3h4v1.5M4.5 4.5l.5 8.5h6l.5-8.5"),
    ("sidebarL", "M2.5 3.5h11v9h-11zM6 3.5v9"),
    ("archive", "M2.5 3.5h11v3h-11zM3.5 6.5v6h9v-6M6.5 9h3"),
    ("plus", "M8 3.5v9M3.5 8h9"),
    ("folder", "M2.5 4.5a1 1 0 0 1 1-1h3l1.5 1.5h4.5a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1h-9a1 1 0 0 1-1-1z"),
    ("film", "M2.5 3.5h11v9h-11zM5.5 3.5v9M10.5 3.5v9M2.5 8h3M10.5 8h3"),
    ("sidebar", "M2.5 3.5h11v9h-11zM10 3.5v9"),
    ("arrowDown", "M8 3v9.5M4 8.5l4 4 4-4"),
];

/// Marks drawn from their own SVG files: the agents' logos.
const FILES: &[(&str, &[u8])] = &[
    ("claude-code", include_bytes!("../assets/icons/claude-code.svg")),
    ("pi", include_bytes!("../assets/icons/pi.svg")),
];

/// `icons/<name>.svg`
pub fn icon(name: &str) -> SharedString {
    format!("icons/{name}.svg").into()
}

fn svg(d: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">{}</svg>"#,
        path(d, "black")
    )
}

fn path(d: &str, color: &str) -> String {
    match d.strip_prefix("F:") {
        Some(d) => format!(r#"<path fill="{color}" d="{d}"/>"#),
        None => format!(
            r#"<path fill="none" stroke="{color}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" d="{d}"/>"#
        ),
    }
}

/// Every icon's `<path>`, painted in `currentColor`, for the host page.
pub fn html_paths() -> serde_json::Value {
    ICONS
        .iter()
        .map(|(n, d)| (n.to_string(), serde_json::Value::String(path(d, "currentColor"))))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let name = path
            .strip_prefix("icons/")
            .and_then(|p| p.strip_suffix(".svg"));
        if let Some((_, bytes)) = FILES.iter().find(|(n, _)| Some(*n) == name) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        Ok(ICONS
            .iter()
            .find(|(n, _)| Some(*n) == name)
            .map(|(_, d)| Cow::Owned(svg(d).into_bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .map(|(n, _)| n)
            .chain(FILES.iter().map(|(n, _)| n))
            .map(|n| icon(n))
            .filter(|p| p.starts_with(path))
            .collect())
    }
}
