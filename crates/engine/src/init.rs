//! `init`: starts a scene from the template.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

/// The template's files, embedded in the binary.
pub const TEMPLATE: [(&str, &str); 3] = [
    (".gitignore", include_str!("../../../template/.gitignore")),
    ("scene.html", include_str!("../../../template/scene.html")),
    (
        "storyboard.md",
        include_str!("../../../template/storyboard.md"),
    ),
];

/// Writes the template into `dir`, keeping any of its files already there,
/// and returns the template's paths in `dir`. Fails if `dir` already has a
/// `scene.html`.
pub fn init(dir: &Path) -> Result<Vec<PathBuf>> {
    let scene = dir.join("scene.html");
    if scene.exists() {
        bail!("{} already exists", scene.display());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut paths = vec![];
    for (name, body) in TEMPLATE {
        let path = dir.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => f
                .write_all(body.as_bytes())
                .with_context(|| format!("writing {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
        }
        paths.push(path);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_every_template_file() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../template");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        on_disk.sort();
        let embedded: Vec<&str> = TEMPLATE.iter().map(|(n, _)| *n).collect();
        assert_eq!(on_disk, embedded);
    }

    #[test]
    fn writes_template_and_keeps_existing_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("my-video");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("storyboard.md"), "mine").unwrap();
        let paths = init(&dir).unwrap();
        assert_eq!(paths, TEMPLATE.map(|(n, _)| dir.join(n)).to_vec());
        assert_eq!(
            std::fs::read_to_string(dir.join("storyboard.md")).unwrap(),
            "mine"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("scene.html")).unwrap(),
            TEMPLATE[1].1
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(".gitignore")).unwrap(),
            "out/\n"
        );
        let err = init(&dir).unwrap_err().to_string();
        assert!(err.ends_with("scene.html already exists"), "{err}");
    }
}
