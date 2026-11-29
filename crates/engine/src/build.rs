//! `build`: one self-contained HTML file, the watch-only viewer with the
//! scene inlined, along with the scene's local stylesheets, scripts and
//! assets, so it opens from disk with no server.
//!
//! This is text substitution, not a bundler: `<link rel=stylesheet>` and
//! `<script src>` tags with local URLs are inlined, and relative asset paths
//! (quoted or in `url()`) become data URIs.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use regex::Regex;

use crate::scene::{self, normalize};

/// The watch-only player the scene is inlined into.
pub const VIEWER: &str = include_str!("../../../src/viewer.html");

/// Data URI types by extension; only these are inlined.
const MIME: [(&str, &str); 12] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
    ("ttf", "font/ttf"),
    ("otf", "font/otf"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("mp3", "audio/mpeg"),
    ("wav", "audio/wav"),
];
const FONTS: [&str; 4] = ["ttf", "otf", "woff", "woff2"];
/// The viewer's script starts with this; the scene goes just before it.
const MARKER: &str = "<script>\n// Plays any scene";

/// A relative path to an asset, quoted or inside `url()`.
pub fn asset_regex() -> fancy_regex::Regex {
    let exts: Vec<&str> = MIME.iter().map(|(e, _)| *e).collect();
    fancy_regex::Regex::new(&format!(
        r#"(?<=["'`(])((?:\.{{1,2}}/)?[A-Za-z0-9_@%.~-]+(?:/[A-Za-z0-9_@%.~-]+)*\.(?:{}))(?=["'`)?#])"#,
        exts.join("|")
    ))
    .expect("asset regex")
}

/// Whether a URL is a path on disk rather than `scheme:`, `//host` or `#id`.
pub fn is_local(url: &str) -> bool {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    !RE.get_or_init(|| Regex::new(r"(?i)^(?:[a-z]+:|//|#)").unwrap())
        .is_match(url)
}

#[derive(Clone, Debug, Default)]
pub struct BuildOptions {
    /// Output file; `out/<scene file name>` beside the scene by default.
    pub out: Option<PathBuf>,
    /// Subset fonts to the characters the scene's source uses (runs
    /// fonttools through `uvx`).
    pub subset: bool,
}

#[derive(Debug)]
pub struct Built {
    pub out: PathBuf,
    pub bytes: usize,
}

fn read(file: &Path) -> Result<String> {
    std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))
}

fn ext_of(file: &Path) -> String {
    file.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

struct Inliner {
    subset: bool,
    asset: fancy_regex::Regex,
    /// Fonts waiting to be subset; `@@FONT<i>@@` stands in for each.
    fonts: RefCell<Vec<PathBuf>>,
    /// References with no file, in the order found.
    unresolved: RefCell<Vec<String>>,
    error: RefCell<Option<anyhow::Error>>,
}

impl Inliner {
    fn data_uri(&self, file: &Path) -> Result<String> {
        let ext = ext_of(file);
        if self.subset && FONTS.contains(&ext.as_str()) {
            let mut fonts = self.fonts.borrow_mut();
            fonts.push(file.to_path_buf());
            return Ok(format!("@@FONT{}@@", fonts.len() - 1));
        }
        let mime = MIME
            .iter()
            .find(|(e, _)| *e == ext)
            .map(|(_, m)| *m)
            .unwrap_or("application/octet-stream");
        let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
        Ok(format!("data:{mime};base64,{}", BASE64.encode(bytes)))
    }

    /// Asset paths in `text`, resolved against `dir`, as data URIs.
    fn inline_assets(&self, text: &str, dir: &Path) -> String {
        self.asset
            .replace_all(text, |caps: &fancy_regex::Captures| {
                let r = &caps[0];
                let Some(decoded) = crate::server::percent_decode(r) else {
                    self.fail(anyhow!("{r}: malformed percent-encoding"));
                    return r.to_string();
                };
                let file = normalize(&dir.join(decoded));
                if !file.exists() {
                    let mut u = self.unresolved.borrow_mut();
                    if !u.iter().any(|x| x == r) {
                        u.push(r.to_string());
                    }
                    return r.to_string();
                }
                match self.data_uri(&file) {
                    Ok(uri) => uri,
                    Err(e) => {
                        self.fail(e);
                        r.to_string()
                    }
                }
            })
            .into_owned()
    }

    fn fail(&self, e: anyhow::Error) {
        self.error.borrow_mut().get_or_insert(e);
    }

    fn check(&self) -> Result<()> {
        match self.error.borrow_mut().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// Replaces each match of `re` with `f(captures)`, stopping at the first
/// error.
fn try_replace(
    re: &Regex,
    text: &str,
    mut f: impl FnMut(&regex::Captures) -> Result<String>,
) -> Result<String> {
    let mut err = None;
    let out = re.replace_all(text, |c: &regex::Captures| match f(c) {
        Ok(s) => s,
        Err(e) => {
            err.get_or_insert(e);
            c[0].to_string()
        }
    });
    match err {
        Some(e) => Err(e),
        None => Ok(out.into_owned()),
    }
}

/// The scene with its local stylesheets, scripts and assets inlined.
pub fn inline_scene(scene_file: &Path, subset: bool) -> Result<String> {
    let base = scene_file.parent().unwrap_or(Path::new("/"));
    let inl = Inliner {
        subset,
        asset: asset_regex(),
        fonts: RefCell::default(),
        unresolved: RefCell::default(),
        error: RefCell::default(),
    };
    let mut html = read(scene_file)?;

    // Stylesheets: their url()s resolve against the stylesheet's own
    // directory.
    let link = Regex::new(r#"(?i)<link\b[^>]*\brel=["']?stylesheet["']?[^>]*>"#)?;
    let href = Regex::new(r#"(?i)\bhref=["']([^"']+)["']"#)?;
    html = try_replace(&link, &html, |c| {
        let tag = &c[0];
        let Some(h) = href.captures(tag).map(|m| m[1].to_string()) else {
            return Ok(tag.to_string());
        };
        if !is_local(&h) {
            return Ok(tag.to_string());
        }
        let file = normalize(&base.join(&h));
        let css = read(&file)?;
        Ok(format!(
            "<style>{}</style>",
            inl.inline_assets(&css, file.parent().unwrap_or(base))
        ))
    })?;
    inl.check()?;

    // Scripts: asset paths in them are relative to the document, as at
    // runtime.
    let script = Regex::new(r#"(?i)<script\b([^>]*)\bsrc=["']([^"']+)["']([^>]*)></script>"#)?;
    html = try_replace(&script, &html, |c| {
        let src = &c[2];
        if !is_local(src) {
            return Ok(c[0].to_string());
        }
        let js = read(&normalize(&base.join(src)))?;
        Ok(format!(
            "<script{}{}>{}</script>",
            &c[1],
            &c[3],
            js.replace("</script", "<\\/script")
        ))
    })?;
    html = inl.inline_assets(&html, base);
    inl.check()?;
    let unresolved = inl.unresolved.borrow();
    if !unresolved.is_empty() {
        bail!(
            "asset references that don't resolve to files: {}",
            unresolved.join(", ")
        );
    }

    let fonts = inl.fonts.borrow();
    if !fonts.is_empty() {
        html = subset_fonts(&html, &fonts)?;
    }
    Ok(html)
}

/// Fonts cut down to the characters in the scene's source, plus printable
/// ASCII. Text the scene builds at runtime from other sources isn't covered.
fn subset_fonts(html: &str, fonts: &[PathBuf]) -> Result<String> {
    let tmp = tempfile::Builder::new().prefix("scenemux-").tempdir()?;
    let mut seen = HashSet::new();
    let ascii: String = (32u8..127).map(char::from).collect();
    let chars: String = html
        .chars()
        .chain(ascii.chars())
        .filter(|c| seen.insert(*c))
        .collect();
    let text = tmp.path().join("text.txt");
    std::fs::write(&text, chars)?;
    let mut html = html.to_string();
    for (i, font) in fonts.iter().enumerate() {
        let sub = tmp.path().join(format!("font{i}.woff2"));
        let status = Command::new("uvx")
            .args(["--from", "fonttools", "--with", "brotli", "pyftsubset"])
            .arg(font)
            .arg(format!("--text-file={}", text.display()))
            .arg("--flavor=woff2")
            .arg(format!("--output-file={}", sub.display()))
            .status()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    anyhow!("--subset needs uvx (from uv) on PATH")
                } else {
                    e.into()
                }
            })?;
        if !status.success() {
            bail!("subsetting {} failed ({status})", font.display());
        }
        let data = std::fs::read(&sub)?;
        html = html.replace(
            &format!("@@FONT{i}@@"),
            &format!("data:font/woff2;base64,{}", BASE64.encode(data)),
        );
    }
    Ok(html)
}

fn attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

/// The viewer with `scene_html` inlined, read at load from `#scene-src`.
pub fn player_page(scene_html: &str, scene_name: &str) -> Result<String> {
    if !VIEWER.contains(MARKER) {
        bail!("viewer.html: missing the script marker");
    }
    let mut player = VIEWER.to_string();
    let title = Regex::new(r"(?i)<title>([^<]*)</title>")?;
    if let Some(t) = title.captures(scene_html).map(|c| c[1].to_string())
        && !t.is_empty()
    {
        player = player.replacen(
            "<title>scenemux</title>",
            &format!("<title>{t}</title>"),
            1,
        );
    }
    // It goes before the viewer's script, which reads it. Its closing
    // script tags are renamed so they don't end this one.
    let inline = format!(
        "<script type=\"text/html\" id=\"scene-src\" data-path=\"{}\">{}</script>\n{MARKER}",
        attr(scene_name),
        scene_html.replace("</script", "</scenemux-script")
    );
    Ok(player.replacen(MARKER, &inline, 1))
}

/// Builds the single file for a scene.
pub fn build(scene_file: &Path, o: &BuildOptions) -> Result<Built> {
    let html = inline_scene(scene_file, o.subset)?;
    let name = scene_file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let page = player_page(&html, &name)?;
    let out = o
        .out
        .clone()
        .unwrap_or_else(|| scene::out_dir(scene_file).join(&name));
    let dir = out.parent().context("output has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = scene::output_tempfile(dir, ".scenemux-", ".html")?;
    std::fs::write(tmp.path(), &page)?;
    tmp.persist(&out)
        .with_context(|| format!("writing {}", out.display()))?;
    Ok(Built {
        out,
        bytes: page.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, body: &[u8]) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn b64(b: &[u8]) -> String {
        BASE64.encode(b)
    }

    #[test]
    fn asset_regex_matches_like_bun() {
        let re = asset_regex();
        let found = |s: &str| {
            re.find_iter(s)
                .map(|m| m.unwrap().as_str().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(found(r#"<img src="a.png">"#), ["a.png"]);
        assert_eq!(found("url(../mock/f.woff2)"), ["../mock/f.woff2"]);
        assert_eq!(
            found("url('./x/y z.png')"),
            Vec::<String>::new(),
            "spaces aren't matched"
        );
        assert_eq!(found("`img/a%20b.webp?v=2`"), ["img/a%20b.webp"]);
        assert_eq!(found(r#""f.woff2#x""#), ["f.woff2"]);
        assert_eq!(
            found(r#""x.PNG""#),
            Vec::<String>::new(),
            "extensions are case-sensitive"
        );
        assert_eq!(found(r#""a.png.txt""#), Vec::<String>::new());
        assert_eq!(found("data:image/png;base64,AAAA"), Vec::<String>::new());
        assert_eq!(
            found(r#""/abs/a.png""#),
            Vec::<String>::new(),
            "root-absolute paths stay"
        );
        assert_eq!(found(r#""https://x.com/a.png""#), Vec::<String>::new());
    }

    #[test]
    fn locality() {
        assert!(is_local("style.css"));
        assert!(is_local("../mock/style.css"));
        assert!(!is_local("https://x/y.css"));
        assert!(!is_local("//cdn/x.js"));
        assert!(!is_local("#frag"));
        assert!(!is_local("DATA:text/css,x"));
    }

    #[test]
    fn inlines_styles_scripts_and_assets() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(
            root,
            "mock/style.css",
            b"@font-face{src:url(fonts/f.woff2)} .bg{background:url('../scene/img/bg.png')}",
        );
        write(root, "mock/fonts/f.woff2", b"FONT");
        write(root, "scene/img/bg.png", b"PNG");
        write(root, "scene/img/logo.svg", b"<svg/>");
        write(
            root,
            "scene/app.js",
            b"const a = 'img/logo.svg'; document.write('</script>');",
        );
        write(
            root,
            "scene/s.html",
            br#"<html><head><title>My "video"</title>
<link rel="stylesheet" href="../mock/style.css">
<link rel=stylesheet href="https://fonts.example/x.css">
<script src="app.js"></script>
<script src="https://cdn.example/lib.js"></script>
</head><body><img src="img/logo.svg"><script>seek=()=>{}</script></body></html>"#,
        );
        let html = inline_scene(&root.join("scene/s.html"), false).unwrap();
        assert!(
            html.contains(&format!("url(data:font/woff2;base64,{})", b64(b"FONT"))),
            "{html}"
        );
        assert!(
            html.contains(&format!("url('data:image/png;base64,{}')", b64(b"PNG"))),
            "{html}"
        );
        assert!(html.contains(&format!(
            "<img src=\"data:image/svg+xml;base64,{}\">",
            b64(b"<svg/>")
        )));
        // Asset paths in inlined scripts resolve against the document.
        assert!(html.contains(&format!(
            "const a = 'data:image/svg+xml;base64,{}'",
            b64(b"<svg/>")
        )));
        assert!(html.contains("document.write('<\\/script>')"));
        assert!(html.contains(r#"<link rel=stylesheet href="https://fonts.example/x.css">"#));
        assert!(html.contains(r#"<script src="https://cdn.example/lib.js"></script>"#));
        assert!(!html.contains("../mock/style.css"));

        let page = player_page(&html, "s&\"x.html").unwrap();
        assert!(page.contains(r#"<title>My "video"</title>"#));
        assert!(page.contains(r#"id="scene-src" data-path="s&amp;&quot;x.html">"#));
        let src_start = page.find("id=\"scene-src\"").unwrap();
        let src_end = page[src_start..].find("</script>").unwrap() + src_start;
        let inlined = &page[src_start..src_end];
        assert!(
            !inlined.contains("</script"),
            "the scene's script tags are renamed"
        );
        assert!(inlined.contains("</scenemux-script>"));
        assert!(page[src_end..].starts_with("</script>\n<script>\n// Plays any scene"));
    }

    #[test]
    fn unresolved_assets_fail() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "s.html",
            br#"<img src="gone.png"><img src="also/gone.webp"><img src="gone.png">"#,
        );
        let err = inline_scene(&d.path().join("s.html"), false)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "asset references that don't resolve to files: gone.png, also/gone.webp"
        );
    }

    #[test]
    fn missing_stylesheet_fails() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "s.html",
            br#"<link rel="stylesheet" href="nope.css">"#,
        );
        assert!(
            inline_scene(&d.path().join("s.html"), false)
                .unwrap_err()
                .to_string()
                .contains("nope.css")
        );
    }

    #[test]
    fn build_writes_out_beside_scene() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "s.html",
            b"<title>T</title><script>window.seek=()=>{}</script>",
        );
        let b = build(&d.path().join("s.html"), &BuildOptions::default()).unwrap();
        assert_eq!(b.out, d.path().join("out/s.html"));
        let page = std::fs::read_to_string(&b.out).unwrap();
        assert_eq!(page.len(), b.bytes);
        assert!(page.contains("<title>T</title>"));
        // Only the output is left in out/.
        assert_eq!(std::fs::read_dir(d.path().join("out")).unwrap().count(), 1);
    }

    #[test]
    fn untitled_scene_keeps_viewer_title() {
        let page = player_page("<p>x</p>", "s.html").unwrap();
        assert!(page.contains("<title>scenemux</title>"));
        let page = player_page("<title></title>", "s.html").unwrap();
        assert!(page.contains("<title>scenemux</title>"));
    }
}
