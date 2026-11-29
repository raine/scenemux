//! `build` on the real template and the fixture scene, without WebKit.
//! (`tests/webkit.rs` opens a build from disk and checks it plays.)

use std::path::{Path, PathBuf};

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The fixtures copied to a temp dir, so the build's out/ lands there.
fn fixture_copy() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["scene", "mock"] {
        let to = dir.path().join(sub);
        std::fs::create_dir_all(&to).unwrap();
        for e in std::fs::read_dir(manifest().join("tests/fixtures").join(sub)).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
    let scene = dir.path().join("scene/scene.html");
    (dir, scene)
}

/// No local asset, stylesheet or script reference is left.
fn assert_self_contained(html: &str) {
    assert!(
        engine::build::asset_regex().find(html).unwrap().is_none(),
        "a relative asset path is left"
    );
    let link = regex::Regex::new(r#"(?i)<link\b[^>]*\bhref=["']([^"']+)["']"#).unwrap();
    let script = regex::Regex::new(r#"(?i)<script\b[^>]*\bsrc=["']([^"']+)["']"#).unwrap();
    for re in [link, script] {
        for c in re.captures_iter(html) {
            assert!(
                !engine::build::is_local(&c[1]),
                "local reference left: {}",
                &c[0]
            );
        }
    }
}

fn base64_of(file: &Path) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(std::fs::read(file).unwrap())
}

#[test]
fn fixture_build_is_self_contained() {
    let (dir, scene) = fixture_copy();
    let built = engine::build::build(&scene, &Default::default()).unwrap();
    assert_eq!(built.out, dir.path().join("scene/out/scene.html"));
    let html = std::fs::read_to_string(&built.out).unwrap();
    assert_self_contained(&html);
    assert!(html.contains("<title>Fixture</title>"));
    // The font, reached through the sibling directory's stylesheet, and both
    // ways the logo is used.
    assert!(html.contains(&format!(
        "url(data:font/woff2;base64,{})",
        base64_of(&dir.path().join("mock/pixel.woff2"))
    )));
    let logo = format!(
        "data:image/svg+xml;base64,{}",
        base64_of(&dir.path().join("mock/logo.svg"))
    );
    assert!(html.contains(&format!("src=\"{logo}\"")));
    assert!(html.contains(&format!("url({logo})")));
    // The scene is in the viewer, before its script.
    assert!(html.contains("id=\"scene-src\" data-path=\"scene.html\""));
    assert!(html.find("id=\"scene-src\"").unwrap() < html.find("// Plays any scene").unwrap());
}

#[test]
fn template_build_is_self_contained() {
    let dir = tempfile::tempdir().unwrap();
    let scene = dir.path().join("scene.html");
    std::fs::copy(manifest().join("../../template/scene.html"), &scene).unwrap();
    let out = dir.path().join("shared/video.html");
    let built = engine::build::build(
        &scene,
        &engine::build::BuildOptions {
            out: Some(out.clone()),
            subset: false,
        },
    )
    .unwrap();
    assert_eq!(built.out, out);
    let html = std::fs::read_to_string(&out).unwrap();
    assert_self_contained(&html);
    assert!(html.contains("<title>Scene</title>"));
}

#[test]
fn subset_fonts_with_uvx() {
    if std::process::Command::new("uvx")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: uvx isn't installed");
        return;
    }
    let (dir, scene) = fixture_copy();
    let built = engine::build::build(
        &scene,
        &engine::build::BuildOptions {
            out: None,
            subset: true,
        },
    )
    .unwrap();
    let html = std::fs::read_to_string(&built.out).unwrap();
    assert_self_contained(&html);
    assert!(!html.contains("@@FONT"));
    assert!(
        !html.contains(&base64_of(&dir.path().join("mock/pixel.woff2"))),
        "the font was subset, not copied"
    );
    assert!(
        html.contains("url(data:font/woff2;base64,d09GMg"),
        "a woff2 font is inlined"
    );
}
