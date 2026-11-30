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
use crate::start;

actions!(scenemux_app, [Open, Quit]);

/// The open scene windows.
#[derive(Default)]
struct Windows(Vec<(PathBuf, WindowHandle<SceneWindow>)>);

impl Global for Windows {}

/// The start window, while it's open.
struct StartWindow(WindowHandle<start::Start>);

impl Global for StartWindow {}

/// Runs the app, unless one is running already, in which case it is asked
/// to come forward.
pub fn run_app() -> ExitCode {
    complete_path();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("scenemux: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Whether macOS started this process to open the app (Finder, the Dock,
/// `open -a`): the executable is inside an app bundle and launchd is its
/// parent. `scenemux` run with no command from a shell or an agent has a
/// different parent and opens the scene through `scenemux open` instead.
pub fn launched_as_app() -> bool {
    std::os::unix::process::parent_id() == 1
        && std::env::current_exe()
            .is_ok_and(|exe| exe.parent().is_some_and(|d| d.ends_with("Contents/MacOS")))
}

/// An app started by macOS gets a bare PATH, which the agents and the
/// commands they run (`scenemux`, ffmpeg, node) inherit. Appends the usual
/// install directories and this executable's own directory to it.
fn complete_path() {
    let mut extra = crate::chat::exe::install_dirs(std::env::home_dir().as_deref());
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        extra.push(dir);
    }
    if let Some(path) = crate::chat::exe::extend_path(std::env::var_os("PATH"), &extra) {
        // SAFETY: called first thing in the app process, before any other
        // thread exists to read the environment.
        unsafe { std::env::set_var("PATH", path) };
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
            show_start(cx);
        }
    });
    application.run(move |cx: &mut App| {
        Store::init(cx);
        crate::theme::init(cx);
        cx.set_global(Windows::default());
        bind_keys(cx);
        set_menus(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Open, cx| prompt_for_scene(cx));
        cx.on_window_closed(|cx, id| {
            cx.global_mut::<Windows>()
                .0
                .retain(|(_, h)| h.window_id() != id);
            if cx.try_global::<StartWindow>().is_some_and(|s| s.0.window_id() == id) {
                cx.remove_global::<StartWindow>();
            }
            if nothing_open(cx) && !cx.has_global::<Prompting>() {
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
        // Nothing names a scene when macOS opens the app, so offer one, as
        // `scenemux open` without a scene does.
        if launched_as_app() {
            show_start(cx);
        }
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
                None => show_start(cx),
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
    Store::touch(cx, &key);
    cx.global_mut::<Windows>().0.push((key, handle));
    if let Some(s) = cx.try_global::<StartWindow>().map(|s| s.0) {
        cx.remove_global::<StartWindow>();
        // The start window may be what's opening the scene, so it closes
        // once that update is over.
        cx.defer(move |cx| {
            s.update(cx, |_, window, _| window.remove_window()).ok();
        });
    }
    Ok(note)
}

/// Whether no window is open: no scene, and no start window.
fn nothing_open(cx: &App) -> bool {
    cx.global::<Windows>().0.is_empty() && !cx.has_global::<StartWindow>()
}

/// Brings the start window forward, opening it if needed.
fn show_start(cx: &mut App) {
    if let Some(s) = cx.try_global::<StartWindow>().map(|s| s.0) {
        s.update(cx, |_, window, _| window.activate_window()).ok();
        return;
    }
    match start::open(cx) {
        Ok(h) => cx.set_global(StartWindow(h)),
        Err(e) => {
            eprintln!("scenemux: {e:#}");
            prompt_for_scene(cx);
        }
    }
}

/// Set while the open panel is up, so closing the last window then doesn't
/// quit.
struct Prompting;
impl Global for Prompting {}

pub fn prompt_for_scene(cx: &mut App) {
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
            if nothing_open(cx) {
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
        KeyBinding::new("cmd-\\", ToggleNotes, None),
        KeyBinding::new("home", GoToStart, player),
        KeyBinding::new("i", SetIn, player),
        KeyBinding::new("cmd-0", ZoomFit, Some("Player")),
        KeyBinding::new("cmd-=", ZoomIn, Some("Player")),
        KeyBinding::new("cmd-+", ZoomIn, Some("Player")),
        KeyBinding::new("cmd--", ZoomOut, Some("Player")),
        KeyBinding::new("o", SetOut, player),
        KeyBinding::new("t", TimeOnly, player),
        KeyBinding::new("escape", Cancel, player),
        KeyBinding::new("enter", TimeOnly, Some("Drawing && !TextInput")),
        KeyBinding::new("enter", crate::chat::view::Send, Some("Composer")),
        KeyBinding::new("escape", crate::chat::view::Stop, Some("Composer")),
        KeyBinding::new("cmd-r", ReloadScene, Some("Player")),
        KeyBinding::new("cmd-e", RenderScene, Some("Player")),
        KeyBinding::new(",", Slower, player),
        KeyBinding::new(".", Faster, player),
        KeyBinding::new("cmd-l", FocusChat, Some("Player")),
        KeyBinding::new("cmd-.", StopAgent, Some("Player")),
        KeyBinding::new("shift-cmd-n", NewChat, Some("Player")),
        KeyBinding::new("cmd-enter", StartRender, Some("Player")),
        KeyBinding::new("cmd-w", CloseWindow, Some("Player")),
        KeyBinding::new("cmd-w", CloseWindow, Some("Start")),
        KeyBinding::new("cmd-n", start::NewScene, Some("Start")),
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
            MenuItem::action("Render…", RenderScene),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("View").items([
            MenuItem::action("Show / Hide Chat", ToggleNotes),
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
