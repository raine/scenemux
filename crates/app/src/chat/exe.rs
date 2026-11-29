//! Finding the agents' executables. The app inherits the environment of
//! the `scenemux open` that launched it, usually a terminal's, but an app
//! started some other way may have a bare PATH, so the usual install
//! places are searched as well.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::record::Backend;

/// The variable that names a backend's executable outright.
pub fn override_var(backend: Backend) -> &'static str {
    match backend {
        Backend::Claude => "SCENEMUX_CLAUDE",
        Backend::Pi => "SCENEMUX_PI",
    }
}

fn program(backend: Backend) -> &'static str {
    match backend {
        Backend::Claude => "claude",
        Backend::Pi => "pi",
    }
}

/// The executable for `backend`: the override variable, then PATH, then
/// the install places of the usual installers.
pub fn find(backend: Backend, var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    if let Some(p) = var(override_var(backend)).filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return if is_executable(&p) {
            Ok(p)
        } else {
            Err(format!(
                "{} names {}, which isn't an executable",
                override_var(backend),
                p.display()
            ))
        };
    }
    let name = program(backend);
    let home = var("HOME").map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = var("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = &home {
        dirs.extend(
            [".local/bin", ".claude/local", ".bun/bin", ".npm-global/bin", ".volta/bin"]
                .map(|d| home.join(d)),
        );
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    dirs.iter()
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
        .ok_or_else(|| {
            format!(
                "couldn't find `{name}` on PATH or in the usual install places; install {} or \
                 set {} to its path",
                backend.name(),
                override_var(backend)
            )
        })
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn exe(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn path_then_install_places() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        exe(&home.join(".local/bin/claude"));
        let bin = d.path().join("bin");
        let vars = |path: &Path| {
            let path = path.as_os_str().to_owned();
            let home = home.clone().into_os_string();
            move |k: &str| match k {
                "PATH" => Some(path.clone()),
                "HOME" => Some(home.clone()),
                _ => None,
            }
        };
        assert_eq!(
            find(Backend::Claude, vars(&bin)).unwrap(),
            home.join(".local/bin/claude")
        );
        exe(&bin.join("claude"));
        assert_eq!(find(Backend::Claude, vars(&bin)).unwrap(), bin.join("claude"));
        assert!(find(Backend::Pi, vars(&bin)).unwrap_err().contains("SCENEMUX_PI"));
    }

    #[test]
    fn the_override_must_be_executable() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("pi");
        std::fs::write(&p, "").unwrap();
        let var = |k: &str| (k == "SCENEMUX_PI").then(|| p.clone().into_os_string());
        assert!(find(Backend::Pi, var).unwrap_err().contains("isn't an executable"));
        exe(&p);
        assert_eq!(find(Backend::Pi, var).unwrap(), p);
    }
}
