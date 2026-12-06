# scenemux

Make product demos and release videos from HTML. Reuse your app's own
stylesheets or HTML mocks, animate them on a timeline, and move a camera
over them.

You describe and iterate on the video with an AI coding agent while watching
it live in a macOS desktop app. When it looks right, export an MP4 or pack
the video into a single standalone HTML file.

## Requirements

- **macOS 13.3+** — rendering uses the system WebKit.
- **[ffmpeg](https://ffmpeg.org)** — for MP4 export (`scenemux video`).
- **[uv](https://docs.astral.sh/uv/)** (`uvx`) — for `scenemux build --subset`
  (runs `fonttools`).
- **[Claude Code](https://claude.com/claude-code)** (`claude`) or
  **[pi](https://github.com/badlogic/pi-mono)** (`pi`) — for the built-in
  agent chat.
- **Rust** — to build from source (`rustup` installs the version pinned in
  `rust-toolchain.toml`).

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/raine/scenemux/main/install.sh | sh
```

Release builds need an Apple silicon Mac. The script installs
`Scenemux.app` in `/Applications` (or `~/Applications` when `/Applications`
isn't writable) and links the `scenemux` command into `~/.local/bin`; make
sure that directory is on your `PATH`. Run it again to update. With Homebrew,
instead:

```sh
brew install --cask raine/scenemux/scenemux
```

To install from the disk image, download the `.dmg` from the
[latest release](https://github.com/raine/scenemux/releases/latest) and drag
Scenemux into Applications. The disk image doesn't install the `scenemux`
command; link it yourself:

```sh
ln -s /Applications/Scenemux.app/Contents/MacOS/scenemux ~/.local/bin/scenemux
```

### From source

```sh
git clone https://github.com/raine/scenemux ~/code/scenemux
cd ~/code/scenemux
just install-app        # or scripts/install
```

This builds `Scenemux.app`, copies it to `/Applications`, and symlinks
`~/.local/bin/scenemux` to the binary inside the bundle so the CLI and app
stay in sync.

Use `--app-dir` and `--bin-dir` to install elsewhere (the script only
overwrites an existing Scenemux install).

Other build options:

- **Bundle only:** `just app` (or `scripts/bundle`) builds
  `target/release/Scenemux.app`. It is ad-hoc signed, so it runs on the Mac
  that built it rather than being copied to others.
- **CLI only:** `cargo install --path crates/scenemux` installs just the
  binary. `scenemux open` still launches the desktop window, without the
  Dock name and icon.

## Quick start

Two ways to start a video:

- **In the app:** Open `Scenemux.app`, press `⌘N` to create a scene, and
  describe the video in the chat pane.
- **From your repo:** Run `scenemux skill install` once, then ask Claude
  Code or pi in your project to create a video. It builds the scene and runs
  `scenemux open`, opening the app with a fork of that chat session.

As the agent edits the scene, the player reloads in place. Scrub the
timeline, press `A` to annotate frames that need changes, and press `⌘E`
when you're ready to export.

## Using the app

Run `scenemux open [scene]` to open a scene in the app (launching it if
needed). Opening the app from Finder or the Dock—or running `scenemux open`
in a folder with no scene—restores your previous window. From an empty
window, drop a scene file onto it, open one (`⌘O`), or start from the
template (`⌘N`).

Press `?` anywhere in the app to see all keyboard shortcuts.

### Playback and live reload

- **Transport:** `Space` plays or pauses, `←`/`→` steps a frame (`⇧` for a
  second), `Home` jumps to the start, `[` and `]` jump between segments, and
  `,` / `.` adjust playback speed.
- **Looping:** Press `L` (or double-click a segment) to loop the current
  segment. Shift-drag on the timeline to loop any range, drag its handles on
  the ruler to adjust it, or press `I` / `O` to set in/out points (`Esc`
  clears the range). Drag anywhere on the timeline to scrub.
- **Zoom:** `⌘+` / `⌘−` zoom the stage, `⌘0` fits it to the window, and
  dragging or scrolling pans while zoomed. Hold `Z` to inspect at 100%
  around the pointer.
- **Live reload:** Editing the scene or any file it loads reloads in place on
  the same frame (`⌘R` reloads manually). If the new version fails to load,
  the last working version stays on screen with the error beside it.

### Annotations

Press `A` to annotate the current frame—drag a region, click a point, or
press `↵` for a timestamp-only note (`T` annotates the current frame from
anywhere). Write your feedback in the card that opens:

- `↵` sends the note straight to the agent chat.
- `⌥↵` queues it above the composer so you can batch several notes, reopen
  any of them by clicking, and send them together with **Send all** (after
  any text in the composer). Queued notes stay marked on their frame while
  paused.
- `⌘⇧C` copies the note as Markdown.

Each note includes the timestamp, frame number, segment, region, the DOM
element under it, any `inspect()` lines from the scene, and a screenshot
(the region at 2x, or the full frame with the point circled) saved under
`$TMPDIR/scenemux/annotations/`.

### Agent chat

Each scene has a persistent chat pane backed by Claude Code (default) or pi
(`SCENEMUX_AGENT=pi`).

- **Session continuity:** Running `scenemux open` from inside a Claude Code
  or pi session forks that session for a scene that doesn't have a chat yet,
  carrying over the agent's context. Pass `--fork` to replace an existing
  chat with a fork, or `--new-chat` to start fresh.
- **Visual and error feedback:** Annotations sent to the chat carry their
  screenshots (messages wait for screenshots to finish rendering). Errors
  raised after an agent's edit are sent to it automatically during its turn,
  and load errors also have a **Send to agent** button. The agent can inspect
  frames on its own via a `frame` tool without moving your playhead; the
  status line names the frame and lets you jump to it.
- **Controls:** Pick the model and effort from the chip below the composer.
  `⌘L` focuses the chat, `⌘\` hides or shows the chat pane, `⌘.` stops the
  agent, and `⇧⌘N` starts a new chat (prompting for confirmation once a chat
  has started).

The app searches `PATH` and common install locations (`~/.local/bin`,
`~/.claude/local`, `~/.bun/bin`, `~/.npm-global/bin`, `~/.volta/bin`,
`/opt/homebrew/bin`, `/usr/local/bin`) for `claude` and `pi`, so it works
even when launched from Finder. Set `SCENEMUX_CLAUDE` or `SCENEMUX_PI` to
point to a specific executable.

### Exporting

Press `⌘E` to render from the app using the same pipeline as the CLI: an MP4
of the full scene, current segment, or looped range (at the scene's frame
rate or 30 fps, in 720p, 1080p, or 4K), a PNG of the current frame, or the
single-file HTML build. Output goes to the scene's `out/` directory, with
progress in the title bar. If the latest version of the scene fails to load,
rendering waits until it is fixed.

### Managing scenes

The sidebar lists your scenes newest-first in a stable order (`⌘1`–`⌘9` or
`⌃Tab` / `⌃⇧Tab` to switch, `⌃⌘S` to hide the sidebar). Scenes keep running
in the background when you switch away—their agents continue working and
files keep reloading—with a status line showing whether an agent is working,
finished while hidden, or hit a load error.

- **Archiving:** Click a row's archive button or press `⌘W` to move a scene
  to **Archived** at the bottom of the sidebar and stop its agent. Nothing on
  disk is deleted. Restore it—along with its chat—from the undo toast, from
  Archived, or by opening it again.
- **Idle cleanup:** A hidden scene with no active agent turn or render is
  unloaded after 15 minutes and resumes where you left off when selected.
- **Saved state:** Playback position, speed, loops, notes, chats, and the
  sidebar list are stored in `~/Library/Application Support/scenemux/`.

## CLI

Most commands are run by the agent or from scripts, though you can run any of
them directly:

```sh
scenemux init my-video && cd my-video
scenemux open                          # open scene.html in the app
scenemux stills scene.html 2 4.5       # out/still-2.png, out/still-4.5.png
scenemux shot scene.html 4.5 out/x.png 100 200 640 360   # frame at 4.5 s with a region outlined
scenemux video                         # out/scene.mp4
scenemux video --start 4 --frames 90   # a short clip
scenemux build                         # out/scene.html: standalone watch-only player
```

Run `scenemux --help` or `scenemux <command> --help` for all flags.

## Scene format

A scene is a 1920×1080 HTML page that can draw any moment on demand by
defining a small set of globals:

| Global                  | Required | Purpose                                                        |
| ----------------------- | -------- | -------------------------------------------------------------- |
| `seek(t)`               | yes      | Draw the frame at `t` seconds                                  |
| `DURATION`              | yes      | Total length in seconds                                        |
| `ready`                 |          | Promise that resolves once fonts, assets, and frame 0 are ready |
| `FPS`                   |          | Frame rate for preview and rendering (default `60`)            |
| `SEGMENTS`              |          | `[{ id, label, start, end }]` for timeline navigation          |
| `NAME`                  |          | Output filename without `.mp4` (defaults to the scene's name)  |
| `inspect(rect \| null)` |          | Extra context lines for annotations, e.g. the camera shot      |

`seek(t)` must depend on `t` alone—the renderer seeks frames out of order
across parallel pages. `scenemux init` scaffolds a starting template with a
timeline, named camera shots, captions, and typing animations.

Scenes are served from the root of their git repository (or their own
directory if not in a repo), so they can link sibling files like an app mock
or stylesheet. Pass `--root` to rendering commands to serve another directory.

Preview playback only draws at the scene's own frame rate (60 fps by default)
and stops while paused. The app sets `data-scenemux="preview"` on `<html>`,
so a scene can scope live-preview hints like `will-change: transform` to the
player without affecting renders.

## Rendering

`scenemux video` splits the timeline across parallel WebKit workers (4 by
default, configurable with `--workers`). Each worker renders a contiguous
range into its own `ffmpeg` segment, and the segments are joined without
re-encoding. Frames are captured at 2x, downscaled at 16 bits per channel,
and dithered to 8-bit so dark gradients don't band. Output is H.264, CRF 14,
BT.709.

## Agent skill

scenemux ships a skill that teaches coding agents the scene contract and
workflow:

- `scenemux skill` prints the skill instructions.
- `scenemux skill install` installs it for Claude Code
  (`~/.claude/skills/scenemux`, or `$CLAUDE_CONFIG_DIR`) and every pi
  profile (`~/.pi*/agent/skills/scenemux`).

The installed skill is a small stub that runs `scenemux skill`, so it stays
in sync with your installed binary (and won't overwrite a `scenemux` skill
it didn't create). The app's built-in chat gets the same instructions
automatically.
