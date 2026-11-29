//! The app's icons, embedded: the player's 16×16 glyphs.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

const ICONS: [(&str, &str); 9] = [
    ("play", "M5 3v10l8-5z"),
    ("pause", "M4 3h3v10H4zM9 3h3v10H9z"),
    ("back", "M11 3v10L4 8z"),
    ("fwd", "M5 3v10l7-5z"),
    ("prevseg", "M3 3h2v10H3zM13 3v10L6 8z"),
    ("nextseg", "M11 3h2v10h-2zM3 3v10l7-5z"),
    (
        "annotate",
        "M11.3 1.3a1 1 0 0 1 1.4 0l2 2a1 1 0 0 1 0 1.4L6 13.4 2 14l.6-4zM3.9 10.5l-.3 1.9 1.9-.3 6.9-6.9-1.6-1.6z",
    ),
    (
        "notes",
        "M3 2h10a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H7l-3 2.5V12H3a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zm1 3v1.5h8V5zm0 3v1.5h5V8z",
    ),
    (
        "loop",
        "M4 5h7V3l3 3-3 3V7H4a1 1 0 0 0-1 1v1H1V8a3 3 0 0 1 3-3zm8 6H5v2l-3-3 3-3v2h7a1 1 0 0 0 1-1V7h2v1a3 3 0 0 1-3 3z",
    ),
];

/// `icons/<name>.svg`
pub fn icon(name: &str) -> SharedString {
    format!("icons/{name}.svg").into()
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let name = path
            .strip_prefix("icons/")
            .and_then(|p| p.strip_suffix(".svg"));
        Ok(ICONS.iter().find(|(n, _)| Some(*n) == name).map(|(_, d)| {
            Cow::Owned(
                format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill="black" d="{d}"/></svg>"#)
                    .into_bytes(),
            )
        }))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .map(|(n, _)| icon(n))
            .filter(|p| p.starts_with(path))
            .collect())
    }
}
