//! The app process: one window per scene, keyed by the scene's real path,
//! and the IPC server that `scenemux open` talks to.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use gpui::{
    App, Global, KeyBinding, Menu, MenuItem, PathPromptOptions, SystemMenuType, WindowHandle,
    actions,
};

use crate::assets::Assets;
use crate::chat::agent;
use crate::ipc::{self, ChatOpen, Incoming, Reply, Request};
use crate::scene_window::{self, *};
use crate::store::Store;
use crate::text_input;

actions!(scenemux_app, [Open, Quit]);

/// The open scene windows.
#[derive(Default)]
struct Windows(Vec<(PathBuf, WindowHandle<SceneWindow>)>);

impl Global for Windows {}

/// Runs the app, unless one is running already, in which case it is asked
/// to come forward.
pub fn run_app() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("scenemux: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let server = match ipc::claim()? {
        ipc::Claim::Owner(server) => server,
        ipc::Claim::Taken => return ipc::activate_running(&Request::open(None)),
    };
    let (requests, incoming) = async_channel::unbounded::<Incoming>();
    server.serve(requests);

    let application = gpui_platform::application().with_assets(Assets);
    application.on_reopen(|cx| {
        if windows(cx).is_empty() {
            prompt_for_scene(cx);
        }
    });
    application.run(move |cx: &mut App| {
        Store::init(cx);
        cx.set_global(Windows::default());
        bind_keys(cx);
        set_menus(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Open, cx| prompt_for_scene(cx));
        cx.on_window_closed(|cx, id| {
            cx.global_mut::<Windows>()
                .0
                .retain(|(_, h)| h.window_id() != id);
            if cx.global::<Windows>().0.is_empty() && !cx.has_global::<Prompting>() {
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            for h in windows(cx) {
                h.update(cx, |w, _, cx| w.persist(cx)).ok();
            }
            Store::flush(cx);
            async {}
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Ok((request, reply)) = incoming.recv().await {
                let r = cx.update(|cx| handle(request, cx));
                let _ = reply.try_send(r);
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}

fn windows(cx: &App) -> Vec<WindowHandle<SceneWindow>> {
    cx.try_global::<Windows>()
        .map(|w| w.0.iter().map(|(_, h)| *h).collect())
        .unwrap_or_default()
}

fn handle(request: Request, cx: &mut App) -> Reply {
    let Request::Open { scene, chat } = request;
    let result = match scene {
        Some(scene) => open_scene(&scene, chat, cx),
        None => {
            cx.activate(true);
            match windows(cx).first() {
                Some(h) => {
                    let h = *h;
                    cx.defer(move |cx| {
                        h.update(cx, |_, window, _| window.activate_window()).ok();
                    });
                }
                None => prompt_for_scene(cx),
            }
            Ok(None)
        }
    };
    match result {
        Ok(note) => Reply { error: None, note },
        Err(e) => Reply::failed(format!("{e:#}")),
    }
}

/// Brings the scene's window forward, opening one if it has none, and
/// applies `chat` to the scene's chat. Returns what to tell the user.
pub fn open_scene(scene: &Path, chat: ChatOpen, cx: &mut App) -> Result<Option<String>> {
    let served = engine::scene::served(scene, None)?;
    cx.activate(true);
    let existing = cx
        .global::<Windows>()
        .0
        .iter()
        .find(|(p, _)| *p == served.scene)
        .map(|(_, h)| *h);
    if let Some(h) = existing {
        let note = h.update(cx, |w, _, cx| w.open_chat(chat, cx))?;
        cx.defer(move |cx| {
            h.update(cx, |_, window, _| window.activate_window()).ok();
        });
        return Ok(note);
    }
    let mut state = Store::get(cx, &served.scene);
    let (replacement, note) = agent::on_open(
        state.chat.as_ref(),
        chat.fork,
        chat.replace,
        chat.new_chat,
        &served.root,
        &crate::state::data_dir()?,
        scene_window::default_backend(),
    );
    if let Some(r) = replacement {
        state.chat = Some(r);
        Store::set(cx, &served.scene, state);
    }
    let key = served.scene.clone();
    let handle = scene_window::open(served, cx)?;
    cx.global_mut::<Windows>().0.push((key, handle));
    Ok(note)
}

/// Set while the open panel is up, so closing the last window then doesn't
/// quit.
struct Prompting;
impl Global for Prompting {}

fn prompt_for_scene(cx: &mut App) {
    if cx.has_global::<Prompting>() {
        return;
    }
    cx.set_global(Prompting);
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Open Scene".into()),
    });
    cx.spawn(async move |cx| {
        let picked = paths.await.ok().and_then(|r| r.ok()).flatten();
        cx.update(|cx| {
            cx.remove_global::<Prompting>();
            if let Some(p) = picked.and_then(|p| p.into_iter().next())
                && let Err(e) = open_scene(&p, ChatOpen::default(), cx)
            {
                eprintln!("scenemux: {e:#}");
            }
            if windows(cx).is_empty() {
                cx.quit();
            }
        });
    })
    .detach();
}

fn bind_keys(cx: &mut App) {
    text_input::bind_keys(cx);
    let player = Some("Player && !TextInput");
    cx.bind_keys([
        KeyBinding::new("space", TogglePlay, player),
        KeyBinding::new("left", StepBack, player),
        KeyBinding::new("right", StepFwd, player),
        KeyBinding::new("shift-left", StepBackSec, player),
        KeyBinding::new("shift-right", StepFwdSec, player),
        KeyBinding::new("[", PrevSegment, player),
        KeyBinding::new("]", NextSegment, player),
        KeyBinding::new("l", ToggleLoop, player),
        KeyBinding::new("0", GoToStart, player),
        KeyBinding::new("?", ToggleHelp, player),
        KeyBinding::new("shift-/", ToggleHelp, player),
        KeyBinding::new("a", Annotate, player),
        KeyBinding::new("n", ToggleNotes, player),
        KeyBinding::new("escape", Cancel, player),
        KeyBinding::new("enter", TimeOnly, Some("Drawing && !TextInput")),
        KeyBinding::new("enter", AttachNote, Some("NoteEditor")),
        KeyBinding::new("cmd-enter", CopyNote, Some("NoteEditor")),
        KeyBinding::new("enter", crate::chat::view::Send, Some("Composer")),
        KeyBinding::new("escape", crate::chat::view::Stop, Some("Composer")),
        KeyBinding::new("shift-cmd-enter", AddNote, Some("NoteEditor")),
        KeyBinding::new("escape", Cancel, Some("NoteEditor")),
        KeyBinding::new("cmd-r", ReloadScene, Some("Player")),
        KeyBinding::new("cmd-w", CloseWindow, Some("Player")),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, Some("Player")),
        KeyBinding::new("cmd-o", Open, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

fn set_menus(cx: &mut App) {
    cx.set_menus([
        Menu::new("scenemux").items([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit scenemux", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("Open Scene…", Open),
            MenuItem::separator(),
            MenuItem::action("Reload Scene", ReloadScene),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("View").items([
            MenuItem::action("Show / Hide Notes", ToggleNotes),
            MenuItem::action("Toggle Full Screen", ToggleFullScreen),
        ]),
        Menu::new("Help").items([MenuItem::action("Keyboard Shortcuts", ToggleHelp)]),
    ]);
}

/// `scenemux open`: hands the scene to the running app, launching it
/// first if needed.
pub fn open(scene: Option<PathBuf>, chat: ChatOpen) -> Result<()> {
    ipc::send(&Request::Open { scene, chat }, &["app"])
}
