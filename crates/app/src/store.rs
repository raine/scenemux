//! The app's copy of its saved state, written back in the background a
//! moment after it changes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, AppContext, Global, Task};

use crate::state::{self, AppState, ProjectState, Projects};

/// Changes within this long are written together.
const SAVE_DELAY: Duration = Duration::from_secs(1);

pub struct Store {
    /// None when there is no data directory; state then lasts the session.
    dir: Option<PathBuf>,
    projects: Projects,
    dirty: bool,
    saving: Option<Task<()>>,
}

impl Global for Store {}

impl Store {
    pub fn init(cx: &mut App) {
        let dir = match state::data_dir() {
            Ok(d) => Some(d),
            Err(e) => {
                eprintln!("scenemux: per-scene state won't be saved: {e:#}");
                None
            }
        };
        let projects = dir.as_deref().map(Projects::load).unwrap_or_default();
        cx.set_global(Store {
            dir,
            projects,
            dirty: false,
            saving: None,
        });
    }

    pub fn get(cx: &App, scene: &Path) -> ProjectState {
        cx.global::<Store>().projects.get(scene)
    }

    pub fn set(cx: &mut App, scene: &Path, state: ProjectState) {
        let store = cx.global_mut::<Store>();
        if !store.projects.set(scene, state) {
            return;
        }
        Self::mark_dirty(cx);
    }

    pub fn app(cx: &App) -> AppState {
        cx.global::<Store>().projects.app()
    }

    pub fn set_app(cx: &mut App, app: AppState) {
        if cx.global_mut::<Store>().projects.set_app(app) {
            Self::mark_dirty(cx);
        }
    }

    /// Sets the chat column's width for every scene.
    pub fn set_chat_width(cx: &mut App, width: f32) {
        let mut app = Self::app(cx);
        app.chat_width = width;
        Self::set_app(cx, app);
    }

    /// Saves the state a moment from now.
    fn mark_dirty(cx: &mut App) {
        let store = cx.global_mut::<Store>();
        store.dirty = true;
        if store.saving.is_some() {
            return;
        }
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            cx.update(|cx| {
                let store = cx.global_mut::<Store>();
                store.saving = None;
                if let Some((dir, bytes)) = store.take() {
                    cx.background_spawn(async move { report(state::save(&dir, &bytes)) })
                        .detach();
                }
            });
        });
        cx.global_mut::<Store>().saving = Some(task);
    }

    /// Records that `scene` was opened now, for the recent scenes.
    pub fn touch(cx: &mut App, scene: &Path) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        cx.global_mut::<Store>().projects.touch(scene, now);
        Self::mark_dirty(cx);
    }

    pub fn recent(cx: &App, n: usize) -> Vec<(PathBuf, u64)> {
        cx.global::<Store>().projects.recent(n)
    }

    /// Writes pending changes now, as the app quits.
    pub fn flush(cx: &mut App) {
        let store = cx.global_mut::<Store>();
        store.saving = None;
        if let Some((dir, bytes)) = store.take() {
            report(state::save(&dir, &bytes));
        }
    }

    fn take(&mut self) -> Option<(PathBuf, Vec<u8>)> {
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        Some((self.dir.clone()?, self.projects.to_json()))
    }
}

fn report(r: anyhow::Result<()>) {
    if let Err(e) = r {
        eprintln!("scenemux: saving per-scene state: {e:#}");
    }
}
