//! Watching the files a scene load used.
//!
//! The watch set is what the scene server recorded for the shown load (and
//! the last failed one, so fixing a file it broke on reloads too): the files
//! it served and the paths it asked for that didn't exist, plus the scene
//! file itself. Events are filtered on the watcher's thread, so the window
//! only hears about changes that matter.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

pub struct Watch {
    watcher: RecommendedWatcher,
    root: PathBuf,
    set: Arc<Mutex<HashSet<PathBuf>>>,
    /// Directories outside the root holding watched files (reached through
    /// symlinks), watched on their own.
    outside: BTreeSet<PathBuf>,
}

/// Whether an event can change what the scene shows.
fn matters(kind: &EventKind, paths: &[PathBuf], set: &HashSet<PathBuf>) -> bool {
    !matches!(kind, EventKind::Access(_)) && paths.iter().any(|p| set.contains(p))
}

impl Watch {
    /// Watches `root`; each relevant change sends `()` to `changed`.
    pub fn new(root: &Path, changed: async_channel::Sender<()>) -> Result<Self> {
        let set = Arc::new(Mutex::new(HashSet::new()));
        let filter = set.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            if matters(&event.kind, &event.paths, &filter.lock().unwrap()) {
                let _ = changed.try_send(());
            }
        })
        .context("starting the file watcher")?;
        watcher
            .watch(root, RecursiveMode::Recursive)
            .with_context(|| format!("watching {}", root.display()))?;
        Ok(Watch {
            watcher,
            root: root.to_path_buf(),
            set,
            outside: BTreeSet::new(),
        })
    }

    /// Replaces the watched paths.
    pub fn set(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let paths: HashSet<PathBuf> = paths.into_iter().collect();
        let outside: BTreeSet<PathBuf> = paths
            .iter()
            .filter(|p| !p.starts_with(&self.root))
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        for gone in self.outside.difference(&outside) {
            let _ = self.watcher.unwatch(gone);
        }
        for new in outside.difference(&self.outside) {
            if let Err(e) = self.watcher.watch(new, RecursiveMode::NonRecursive) {
                eprintln!("scenemux: watching {}: {e}", new.display());
            }
        }
        self.outside = outside;
        *self.set.lock().unwrap() = paths;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use notify::event::{AccessKind, CreateKind, ModifyKind};

    use super::*;

    #[test]
    fn only_watched_paths_matter() {
        let set: HashSet<PathBuf> = [PathBuf::from("/r/scene.html")].into_iter().collect();
        let modify = EventKind::Modify(ModifyKind::Any);
        assert!(matters(&modify, &["/r/scene.html".into()], &set));
        assert!(!matters(&modify, &["/r/other.js".into()], &set));
        // A file created where a missing one was asked for.
        assert!(matters(
            &EventKind::Create(CreateKind::File),
            &["/r/x".into(), "/r/scene.html".into()],
            &set
        ));
        assert!(!matters(
            &EventKind::Access(AccessKind::Any),
            &["/r/scene.html".into()],
            &set
        ));
    }

    #[test]
    fn changes_to_watched_files_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (a, b) = (root.join("a.js"), root.join("b.js"));
        std::fs::write(&a, "1").unwrap();
        std::fs::write(&b, "1").unwrap();
        let (tx, rx) = async_channel::unbounded();
        let mut w = Watch::new(&root, tx).unwrap();
        w.set([a.clone()]);
        // FSEvents can deliver the files' creation late; let it settle.
        std::thread::sleep(Duration::from_millis(300));
        while rx.try_recv().is_ok() {}

        std::fs::write(&b, "2").unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(rx.try_recv().is_err(), "unwatched b.js was reported");

        std::fs::write(&a, "2").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while rx.try_recv().is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "a.js's change wasn't reported"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
