//! Scene paths: the scene argument, its output directory, and the directory
//! the scene server serves.

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, bail};

/// The scene used when a command is given none.
pub const DEFAULT_SCENE: &str = "scene.html";

/// The scene argument as an absolute path, which must exist.
pub fn scene_arg(arg: Option<&Path>) -> Result<PathBuf> {
    let arg = arg.unwrap_or(Path::new(DEFAULT_SCENE));
    let file = absolute(arg)?;
    if !file.exists() {
        bail!("no scene at {}", arg.display());
    }
    Ok(file)
}

/// `out/` beside the scene, where every command writes by default.
pub fn out_dir(scene: &Path) -> PathBuf {
    scene.parent().unwrap_or(Path::new("/")).join("out")
}

/// The scene's file name without its `.html`/`.htm` extension.
pub fn scene_stem(scene: &Path) -> String {
    let name = scene
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for ext in [".html", ".htm"] {
        if let Some(stem) = name.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    name
}

/// `path` made absolute against the current directory, with `.` and `..`
/// resolved lexically (symlinks are left alone).
pub fn absolute(path: &Path) -> Result<PathBuf> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Ok(normalize(&joined))
}

/// Resolves `.` and `..` without touching the file system. `..` above the
/// root stays at the root.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The top of the git work tree holding `dir`, if any.
pub fn git_root(dir: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let s = s.trim();
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// What the scene server serves for a scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    /// The directory served, with symlinks resolved.
    pub root: PathBuf,
    /// The scene's real path, inside `root`.
    pub scene: PathBuf,
}

/// The served directory for a scene: `root` when given, else the git
/// repository holding the scene, else the scene's directory. Both paths are
/// real paths, so a scene reached through a symlinked directory is served
/// from the repository it lives in.
pub fn served(scene: &Path, root: Option<&Path>) -> Result<Served> {
    let scene =
        std::fs::canonicalize(scene).map_err(|e| anyhow::anyhow!("{}: {e}", scene.display()))?;
    let dir = scene.parent().unwrap_or(Path::new("/"));
    let root = match root {
        Some(r) => absolute(r)?,
        None => git_root(dir).unwrap_or_else(|| dir.to_path_buf()),
    };
    let root =
        std::fs::canonicalize(&root).map_err(|e| anyhow::anyhow!("{}: {e}", root.display()))?;
    if !scene.starts_with(&root) {
        bail!("the scene is outside the root {}", root.display());
    }
    Ok(Served { root, scene })
}

/// A temporary file in `dir` for an output that is renamed into place when
/// complete. It gets the permissions of an ordinary new file (0666 less the
/// umask), not a temporary file's 0600.
pub fn output_tempfile(dir: &Path, prefix: &str, suffix: &str) -> Result<tempfile::NamedTempFile> {
    use std::os::unix::fs::PermissionsExt;
    Ok(tempfile::Builder::new()
        .prefix(prefix)
        .suffix(suffix)
        .permissions(std::fs::Permissions::from_mode(0o666))
        .tempfile_in(dir)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_get_ordinary_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let f = output_tempfile(d.path(), ".x-", ".png").unwrap();
        // Readable by others under any usual umask, like a file from `>`.
        assert_eq!(
            f.path().metadata().unwrap().permissions().mode() & 0o644,
            0o644
        );
    }

    #[test]
    fn normalize_resolves_dots_lexically() {
        assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(normalize(Path::new("/../a")), PathBuf::from("/a"));
    }

    #[test]
    fn stem_drops_html_extensions() {
        assert_eq!(scene_stem(Path::new("/x/scene.html")), "scene");
        assert_eq!(scene_stem(Path::new("/x/a.htm")), "a");
        assert_eq!(scene_stem(Path::new("/x/a.b.html")), "a.b");
        assert_eq!(scene_stem(Path::new("/x/noext")), "noext");
    }

    #[test]
    fn served_defaults_to_scene_dir_outside_git() {
        let d = tempfile::tempdir().unwrap();
        let scene = d.path().join("s.html");
        std::fs::write(&scene, "").unwrap();
        let s = served(&scene, None).unwrap();
        let real = std::fs::canonicalize(d.path()).unwrap();
        // A temp dir isn't in a git repository.
        assert_eq!(s.root, real);
        assert_eq!(s.scene, real.join("s.html"));
    }

    #[test]
    fn served_rejects_scene_outside_root() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let scene = a.path().join("s.html");
        std::fs::write(&scene, "").unwrap();
        let err = served(&scene, Some(b.path())).unwrap_err().to_string();
        assert!(err.contains("outside the root"), "{err}");
    }

    #[test]
    fn served_resolves_symlinked_scene_dir() {
        let d = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(d.path()).unwrap();
        std::fs::create_dir(real.join("repo")).unwrap();
        std::fs::write(real.join("repo/s.html"), "").unwrap();
        std::os::unix::fs::symlink(real.join("repo"), real.join("link")).unwrap();
        let s = served(&real.join("link/s.html"), None).unwrap();
        assert_eq!(s.root, real.join("repo"));
        assert_eq!(s.scene, real.join("repo/s.html"));
    }
}
