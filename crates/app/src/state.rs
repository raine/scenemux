//! What the app remembers, per scene and across them, and where it keeps it.
//!
//! One JSON file in the data directory maps each scene's real path to its
//! [`ProjectState`], beside the main window's [`AppState`]. Only the app process (which holds the app lock) writes
//! it, replacing it atomically.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::chat::record::ChatRecord;
use crate::notes::Annotation;

/// Overrides [`data_dir`], so a development build can keep its own state
/// and socket.
pub const DATA_DIR_VAR: &str = "SCENEMUX_DATA_DIR";

const STATE_FILE: &str = "projects.json";

/// `$SCENEMUX_DATA_DIR`, else `~/Library/Application Support/scenemux`.
pub fn data_dir() -> Result<PathBuf> {
    data_dir_from(std::env::var_os(DATA_DIR_VAR), std::env::home_dir())
}

fn data_dir_from(var: Option<std::ffi::OsString>, home: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(dir) = var.filter(|v| !v.is_empty()).map(PathBuf::from) {
        if !dir.is_absolute() {
            bail!("{DATA_DIR_VAR} must be an absolute path: {}", dir.display());
        }
        return Ok(dir);
    }
    let home = home.context("can't find the home directory")?;
    Ok(home.join("Library/Application Support/scenemux"))
}

/// The chat column's narrowest, default and widest width in points.
pub const CHAT_WIDTH: (f32, f32, f32) = (340.0, 412.0, 560.0);

/// Playback speeds offered.
pub const SPEEDS: [f64; 4] = [0.25, 0.5, 1.0, 2.0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectState {
    pub t: f64,
    pub speed: f64,
    /// The looped range in seconds.
    pub range: Option<[f64; 2]>,
    /// Whether the side column is open.
    pub column: bool,
    /// Kept annotations.
    pub notes: Vec<Annotation>,
    /// The scene's agent chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatRecord>,
}

impl Default for ProjectState {
    fn default() -> Self {
        Self {
            t: 0.0,
            speed: 1.0,
            range: None,
            column: true,
            notes: vec![],
            chat: None,
        }
    }
}

impl ProjectState {
    /// The state with out-of-range values replaced by defaults.
    pub fn sanitized(mut self) -> Self {
        if !self.t.is_finite() || self.t < 0.0 {
            self.t = 0.0;
        }
        if !SPEEDS.contains(&self.speed) {
            self.speed = 1.0;
        }
        if let Some([a, b]) = self.range
            && !(a.is_finite() && b.is_finite() && a >= 0.0 && b > a)
        {
            self.range = None;
        }
        self
    }
}

/// The sidebar's narrowest, default and widest width in points.
pub const SIDEBAR_WIDTH: (f32, f32, f32) = (180.0, 232.0, 360.0);

/// What the app remembers across scenes: the main window and its sidebar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    /// The main window's content size in points.
    pub window: Option<[f32; 2]>,
    /// Whether the sidebar is shown.
    pub sidebar: bool,
    /// The sidebar's width in points.
    pub sidebar_width: f32,
    /// The chat column's width in points, the same for every scene.
    pub chat_width: f32,
    /// The scenes listed as open, in the sidebar's order.
    pub open: Vec<PathBuf>,
    /// Scenes archived from the sidebar, the most recently archived first.
    pub archived: Vec<PathBuf>,
    /// The scene shown.
    pub current: Option<PathBuf>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            window: None,
            sidebar: true,
            sidebar_width: SIDEBAR_WIDTH.1,
            chat_width: CHAT_WIDTH.1,
            open: vec![],
            archived: vec![],
            current: None,
        }
    }
}

impl AppState {
    /// The state with out-of-range values replaced by defaults, and scenes
    /// that no longer exist left out.
    pub fn sanitized(mut self) -> Self {
        if let Some([w, h]) = self.window
            && !(w.is_finite() && h.is_finite() && w >= 200.0 && h >= 150.0)
        {
            self.window = None;
        }
        self.sidebar_width = if self.sidebar_width.is_finite() {
            self.sidebar_width.clamp(SIDEBAR_WIDTH.0, SIDEBAR_WIDTH.2)
        } else {
            SIDEBAR_WIDTH.1
        };
        self.chat_width = if self.chat_width.is_finite() {
            self.chat_width.clamp(CHAT_WIDTH.0, CHAT_WIDTH.2)
        } else {
            CHAT_WIDTH.1
        };
        self.open.retain(|p| p.is_file());
        self.archived.retain(|p| p.is_file());
        if self.current.as_ref().is_some_and(|c| !self.open.contains(c)) {
            self.current = None;
        }
        self
    }
}

/// Every scene's state, keyed by its real path.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Projects {
    #[serde(default)]
    projects: BTreeMap<PathBuf, ProjectState>,
    /// When each scene was last opened, in seconds since the epoch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    opened: BTreeMap<PathBuf, u64>,
    #[serde(default)]
    app: AppState,
}

impl Projects {
    pub fn file(dir: &Path) -> PathBuf {
        dir.join(STATE_FILE)
    }

    /// Reads the state file. A missing file is empty; an unreadable one is
    /// set aside as `projects.json.bad` and replaced by an empty one, so a
    /// corrupt file never stops the app from opening.
    pub fn load(dir: &Path) -> Self {
        let path = Self::file(dir);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                eprintln!("scenemux: reading {}: {e}", path.display());
                return Self::default();
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(e) => {
                eprintln!(
                    "scenemux: {} is unreadable ({e}); starting afresh",
                    path.display()
                );
                let _ = std::fs::rename(&path, path.with_extension("json.bad"));
                Self::default()
            }
        }
    }

    pub fn get(&self, scene: &Path) -> ProjectState {
        self.projects
            .get(scene)
            .cloned()
            .unwrap_or_default()
            .sanitized()
    }

    /// Sets a scene's state; returns whether it changed.
    pub fn set(&mut self, scene: &Path, state: ProjectState) -> bool {
        if self.projects.get(scene) == Some(&state) {
            return false;
        }
        self.projects.insert(scene.to_path_buf(), state);
        true
    }

    pub fn app(&self) -> AppState {
        self.app.clone().sanitized()
    }

    /// Sets the app's state; returns whether it changed.
    pub fn set_app(&mut self, app: AppState) -> bool {
        if self.app == app {
            return false;
        }
        self.app = app;
        true
    }

    /// Records that `scene` was opened at `now`.
    pub fn touch(&mut self, scene: &Path, now: u64) {
        self.opened.insert(scene.to_path_buf(), now);
    }

    /// Up to `n` scenes that still exist, the most recently opened first,
    /// with when they were opened.
    pub fn recent(&self, n: usize) -> Vec<(PathBuf, u64)> {
        let mut v: Vec<_> = self
            .opened
            .iter()
            .filter(|(p, _)| p.is_file())
            .map(|(p, t)| (p.clone(), *t))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.truncate(n);
        v
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("state serializes")
    }
}

/// Writes `bytes` to `dir/projects.json` through a temporary file, so a
/// reader never sees half a file.
pub fn save(dir: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".projects-")
        .suffix(".json")
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_data()?;
    tmp.persist(Projects::file(dir))
        .map_err(|e| e.error)
        .context("saving the app state")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_override_and_default() {
        assert_eq!(
            data_dir_from(Some("/x/y".into()), Some("/home".into())).unwrap(),
            PathBuf::from("/x/y")
        );
        assert!(data_dir_from(Some("rel".into()), None).is_err());
        assert_eq!(
            data_dir_from(Some("".into()), Some("/Users/a".into())).unwrap(),
            PathBuf::from("/Users/a/Library/Application Support/scenemux")
        );
    }

    #[test]
    fn state_round_trips_per_scene() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Projects::load(dir.path());
        let a = Path::new("/r/a/scene.html");
        let b = Path::new("/r/b/scene.html");
        assert_eq!(p.get(a), ProjectState::default());
        let s = ProjectState {
            t: 4.25,
            speed: 0.5,
            range: Some([1.5, 4.0]),
            column: false,
            notes: vec![],
            chat: None,
        };
        assert!(p.set(a, s.clone()));
        assert!(!p.set(a, s.clone()), "unchanged");
        save(dir.path(), &p.to_json()).unwrap();
        let p = Projects::load(dir.path());
        assert_eq!(p.get(a), s);
        assert_eq!(p.get(b), ProjectState::default());
    }

    #[test]
    fn recent_lists_existing_scenes_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.html"), dir.path().join("b.html"));
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        let mut p = Projects::default();
        p.touch(&a, 10);
        p.touch(&b, 20);
        p.touch(Path::new("/gone/scene.html"), 30);
        save(dir.path(), &p.to_json()).unwrap();
        let p = Projects::load(dir.path());
        assert_eq!(p.recent(5), vec![(b, 20), (a, 10)]);
    }

    #[test]
    fn missing_fields_default_and_bad_values_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            Projects::file(dir.path()),
            r#"{"projects": {"/s.html": {"t": -3, "speed": 7, "window": [10, 10], "future": 1}}}"#,
        )
        .unwrap();
        let p = Projects::load(dir.path()).get(Path::new("/s.html"));
        assert_eq!(p, ProjectState::default());
    }

    #[test]
    fn app_state_round_trips_and_drops_missing_scenes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.html");
        std::fs::write(&a, "").unwrap();
        let gone = dir.path().join("gone.html");
        let mut p = Projects::default();
        assert!(p.set_app(AppState {
            window: Some([1400.0, 900.0]),
            sidebar: false,
            sidebar_width: 9000.0,
            chat_width: 10.0,
            open: vec![gone.clone(), a.clone()],
            archived: vec![gone.clone()],
            current: Some(gone),
        }));
        save(dir.path(), &p.to_json()).unwrap();
        let app = Projects::load(dir.path()).app();
        assert_eq!(app.window, Some([1400.0, 900.0]));
        assert!(!app.sidebar);
        assert_eq!(app.sidebar_width, SIDEBAR_WIDTH.2);
        assert_eq!(app.chat_width, CHAT_WIDTH.0);
        assert_eq!(app.open, vec![a]);
        assert_eq!(app.current, None);
        assert!(app.archived.is_empty());
    }

    #[test]
    fn a_corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Projects::file(dir.path()), "{nope").unwrap();
        let p = Projects::load(dir.path());
        assert_eq!(p.get(Path::new("/s.html")), ProjectState::default());
        assert!(dir.path().join("projects.json.bad").exists());
    }
}
