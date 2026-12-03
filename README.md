# scenemux

Make videos from HTML. A scene is one page that can draw any moment on
request. scenemux plays it in a desktop app with a chat beside it for the
agent working on it, renders it frame by frame to MP4, and packs it into a
single HTML file.

It's built for product demos and release videos that reuse the product's own
UI: link the app's stylesheet or an HTML mock, animate it from a timeline, and
move a camera over it.

## Requirements

- macOS 13.3 or later. Rendering uses the system WebKit and has to run in a
  logged-in desktop session: a locked screen is fine, a bare SSH session
  isn't.
- [ffmpeg](https://ffmpeg.org) for `scenemux video`.
- [uv](https://docs.astral.sh/uv/) (`uvx`) for `scenemux build --subset`,
  which runs fonttools.
- [Claude Code](https://claude.com/claude-code) (`claude`) or
  [pi](https://github.com/badlogic/pi-mono) (`pi`) for the chat.
- Rust, to build it. rustup installs the version pinned in
  `rust-toolchain.toml`.

## Install

Build the app and install it:

```sh
git clone <this repo> ~/code/scenemux
cd ~/code/scenemux
just install-app        # or scripts/install
```

This builds a release `Scenemux.app`, copies it to `/Applications` and links
`~/.local/bin/scenemux` to the binary inside it, so the `scenemux` command
and the app are the same build. Put `~/.local/bin` on your PATH. The script
only replaces an earlier Scenemux install. `--app-dir` and `--bin-dir` pick
other places.

`just app` (or `scripts/bundle`) only builds the bundle, at
`target/release/Scenemux.app`. The bundle is ad-hoc signed, so it runs on the
Mac that built it but isn't meant to be copied to others.

Without the bundle, `cargo install --path crates/scenemux` installs the
command alone. `scenemux open` then runs the app from that binary, without
the app's name and icon in the Dock.

## Use

```sh
scenemux init my-video && cd my-video
scenemux open                          # open scene.html in the app
scenemux stills scene.html 2 4.5       # out/still-2.png, out/still-4.5.png
scenemux shot scene.html 4.5 out/x.png 100 200 640 360   # frame at 4.5 s with a region outlined
scenemux video                         # out/scene.mp4
scenemux video --start 4 --frames 90   # a short clip
scenemux build                         # out/scene.html: watch-only player + scene, opens from disk
```

`scenemux --help` and `scenemux <command> --help` list every flag.

## Scenes

A scene is a 1920×1080 HTML page that defines:

| Global                   | Required | Purpose                                                |
| ------------------------ | -------- | ------------------------------------------------------ |
| `seek(t)`                | yes      | Draw the frame at `t` seconds                          |
| `DURATION`               | yes      | Length in seconds                                      |
| `ready`                  |          | Promise: fonts and assets loaded, first frame drawn    |
| `FPS`                    |          | Frame rate for the player and render (60)              |
| `SEGMENTS`               |          | `[{ id, label, start, end }]` for the timeline         |
| `NAME`                   |          | The video's file name without `.mp4` (the scene's)     |
| `inspect(rect \| null)`  |          | Extra lines for annotations, e.g. the camera shot      |

`seek` must depend on `t` alone: the renderer seeks frames out of order
across several pages. `scenemux init` starts from a template with a
timeline, a camera with named shots, captions and typing.

The scene is served from the git repository that holds it (or from its
directory outside a repository), so it can link sibling directories such as an
app mock. The rendering commands take `--root` to serve another directory.

## Player

`scenemux open [scene]` shows the scene in the app's window, starting the
app if it isn't running. A sidebar lists your scenes, the newest on top, in
an order that switching doesn't change; ⌘1 to ⌘9 or ⌃Tab switch between
them, and ⌃⌘S hides the sidebar. A row's archive button or ⌘W moves the
scene to the Archived section at the bottom of the sidebar and stops its
agent; nothing on disk changes. Undo in the toast that follows, picking it in
Archived, or opening it again brings it back with its chat.
Opening the app from Finder or the Dock, or `scenemux open` from a folder
with no scene, brings the window back as it was. With no scene listed, drop
one on the window, choose one (⌘O), or start a new one from the `scenemux
init` template (⌘N).

A scene keeps going while another is shown: its agent works on and it
reloads when its files change. The row's second line says when the agent is
working, has finished while the scene was hidden, or the scene failed to
load. A scene left hidden for 15 minutes with
no agent turn or render running is unloaded until it's picked again; its
chat resumes where it was.

The app keeps each scene's time, speed, loop, notes and chat, and the
sidebar's scenes, in `~/Library/Application Support/scenemux/`.

- Space plays, ←/→ step a frame (⇧: a second), [ and ] jump between segments,
  L loops the current one (or double-click it on the timeline), and , and .
  slow playback down or speed it up.
- Drag on the timeline to scrub. Shift-drag loops any range, and dragging its
  ends on the ruler adjusts it. I and O set the range's start and end at the
  playhead; Esc clears it.
- ⌘= and ⌘− zoom the stage, ⌘0 fits it, and drag or scroll pans a zoomed
  scene. Hold Z to see the scene at 100% around the pointer.
- The scene reloads in place when it or any file it loaded changes, and lands
  on the same frame. If the new version fails to load, the app keeps showing
  the last one that worked, with the error beside it.
- Playback draws only the scene's own frames (60 a second by default), not
  every display refresh, and stops while paused. The player sets
  `data-scenemux="preview"` on the scene's `<html>`, so a scene can add hints
  that only suit live playback, such as `will-change: transform` on its
  camera layer.
- **Annotations:** press A, then drag a region, click a point or press ↵ for
  the time only (T notes the current frame from anywhere), and write the note in the card that opens beside the mark.
  ↵ sends it to the chat, ⌘⇧C copies it, and ⌥↵ keeps it. Kept notes wait
  above the chat's composer, where a click reopens a note's card, and Send all
  sends them as one message after whatever the composer holds. They mark their
  frame while the player is paused. A note is Markdown with its time, frame, segment, region,
  the element under it, the scene's `inspect` lines and a screenshot: the
  region at 2x, or the frame with the point circled, saved in
  `$TMPDIR/scenemux/annotations/`.
- **Render:** ⌘E renders the scene the way the CLI does: an MP4 of the
  whole scene, the current segment or the looped range, at the scene's rate
  or 30 fps, in 720p, 1080p or 4K; a PNG of the current frame; or the single-file HTML build. It
  writes to the scene's `out/` and shows its progress in the title bar.
  Rendering waits while the scene's latest version fails to load.
- **Shortcuts:** ? lists the keyboard shortcuts. ⌘L focuses the chat, ⌘.
  stops the agent and ⇧⌘N starts a new chat.

## Chat

The column beside the player has a chat with a Claude Code or pi agent
working on the scene. Each scene keeps one chat across restarts.

- `scenemux open` run from inside a Claude Code or pi session gives a scene
  that has no chat yet a fork of that session, so the agent that wrote the
  scene keeps its context. `--fork` replaces the scene's chat with a fork,
  and `--new-chat` starts an empty one.
- A new chat uses Claude Code. Set `SCENEMUX_AGENT=pi` for pi.
- The chip under the composer picks the model and effort. New chat asks
  first once the chat has started.
- Annotations sent to the chat carry their screenshots; a message waits for
  them to finish rendering. Errors from the scene
  have a "Send to agent" button.
- The agent sees the frames it works on through a `frame` tool, which renders
  a frame or a region of it. The player stays put; the status line names the
  frame and offers to jump to it.

The app looks for `claude` and `pi` on PATH, then in the usual install places
(`~/.local/bin`, `~/.claude/local`, `~/.bun/bin`, `~/.npm-global/bin`,
`~/.volta/bin`, `/opt/homebrew/bin`, `/usr/local/bin`), which also covers an
app started from Finder with a bare PATH. `SCENEMUX_CLAUDE` and
`SCENEMUX_PI` name the executables directly.

## Rendering

Each worker is a WebKit page (4 by default, `--workers`) that draws a
contiguous run of frames into its own ffmpeg segment. The segments are joined
without re-encoding. Frames are captured at 2x, downscaled at 16 bits per
channel and dithered to 8-bit, so dark gradients don't band. Output is H.264,
CRF 14, BT.709.

## Agents

The scenemux skill teaches a coding agent the scene contract and the
workflow. `scenemux skill` prints it, and `scenemux skill install` installs
it for Claude Code (`~/.claude/skills/scenemux`) and every pi profile
(`~/.pi*/agent/skills/scenemux`). The installed skill is a stub that runs
`scenemux skill`, so the instructions always match the installed binary. The
install leaves alone a `scenemux` skill it didn't create. The app's chat
gets the same instructions without it.
