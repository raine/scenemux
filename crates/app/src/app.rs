//! The app process: the main window with its scenes, and the IPC server
//! that `scenemux open` talks to.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use gpui::{App, Global, KeyBinding, Menu, MenuItem, OsAction, PathPromptOptions, SystemMenuType, actions};

use crate::assets::Assets;
use crate::ipc::{self, ChatOpen, Incoming, Reply, Request};
use crate::scene_view::*;
use crate::shell::{self, *};
use crate::store::Store;
use crate::text_input;

actions!(scenemux_app, [Open, Quit]);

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
        if shell::main(cx).is_none() {
            show_main(cx);
        }
    });
    application.run(move |cx: &mut App| {
        Store::init(cx);
        crate::theme::init(cx);
        bind_keys(cx);
        set_menus(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Open, cx| prompt_for_scene(cx));
        cx.on_window_closed(|cx, id| {
            shell::closed(id, cx);
            if shell::main(cx).is_none() && !cx.has_global::<Prompting>() {
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            if let Some(h) = shell::main(cx) {
                h.update(cx, |s, _, cx| s.persist_all(cx)).ok();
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
        // Nothing names a scene when macOS opens the app: show the window
        // as it was, as `scenemux open` without a scene does.
        if launched_as_app() {
            show_main(cx);
        }
    });
    Ok(())
}

fn handle(request: Request, cx: &mut App) -> Reply {
    let Request::Open { scene, chat } = request;
    let result = match scene {
        Some(scene) => open_scene(&scene, chat, cx),
        None => {
            show_main(cx);
            Ok(None)
        }
    };
    match result {
        Ok(note) => Reply { error: None, note },
        Err(e) => Reply::failed(format!("{e:#}")),
    }
}

/// Shows the scene in the main window, opening the window if needed, and
/// applies `chat` to the scene's chat. Returns what to tell the user.
pub fn open_scene(scene: &Path, chat: ChatOpen, cx: &mut App) -> Result<Option<String>> {
    cx.activate(true);
    let main = shell::main_window(false, cx)?;
    let note = main.update(cx, |s, window, cx| s.open(scene, chat, window, cx))??;
    cx.defer(move |cx| {
        main.update(cx, |_, window, _| window.activate_window()).ok();
    });
    Ok(note)
}

/// Brings the main window forward, opening it as it was if needed.
fn show_main(cx: &mut App) {
    cx.activate(true);
    match shell::main_window(true, cx) {
        Ok(h) => {
            cx.defer(move |cx| {
                h.update(cx, |_, window, _| window.activate_window()).ok();
            });
        }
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
            if shell::main(cx).is_none() {
                cx.quit();
            }
        });
    })
    .detach();
}

fn bind_keys(cx: &mut App) {
    text_input::bind_keys(cx);
    crate::selectable::bind_keys(cx);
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
        KeyBinding::new("cmd-w", ArchiveScene, None),
        KeyBinding::new("cmd-n", NewScene, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        KeyBinding::new("ctrl-cmd-s", ToggleSidebar, None),
        KeyBinding::new("ctrl-tab", NextScene, None),
        KeyBinding::new("ctrl-shift-tab", PrevScene, None),
        KeyBinding::new("cmd-}", NextScene, None),
        KeyBinding::new("cmd-{", PrevScene, None),
        KeyBinding::new("cmd-o", Open, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
    let digits = ["cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9"];
    cx.bind_keys(digits.iter().enumerate().map(|(i, k)| KeyBinding::new(k, SelectScene(i), None)));
}

fn set_menus(cx: &mut App) {
    cx.set_menus([
        Menu::new("scenemux").items([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit scenemux", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Scene…", NewScene),
            MenuItem::action("Open Scene…", Open),
            MenuItem::separator(),
            MenuItem::action("Reload Scene", ReloadScene),
            MenuItem::action("Render…", RenderScene),
            MenuItem::action("Archive Scene", ArchiveScene),
        ]),
        // Native cut:, copy:, paste: and selectAll: for the first
        // responder, which is how a page's fields (the note card) get them;
        // GPUI's own fields take the keys through their bindings first.
        Menu::new("Edit").items([
            MenuItem::os_action("Cut", text_input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", text_input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", text_input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", text_input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Show / Hide Sidebar", ToggleSidebar),
            MenuItem::action("Show / Hide Chat", ToggleNotes),
            MenuItem::separator(),
            MenuItem::action("Next Scene", NextScene),
            MenuItem::action("Previous Scene", PrevScene),
            MenuItem::separator(),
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
