# scenemux

Make videos from HTML. A scene is one page that can draw any moment on
request; scenemux plays it in a desktop player, renders it frame by frame to
MP4, and packs it into a single HTML file.

It's built for product demos and release videos that reuse the product's own
UI: link the app's stylesheet or an HTML mock, animate it from a timeline, and
move a camera over it.

## Install

```sh
git clone <this repo> ~/code/scenemux
cd ~/code/scenemux
cargo install --path crates/scenemux   # the scenemux command
bun install                             # for scenemux serve
```

Needs macOS, since rendering uses the system WebKit, run from a logged-in
desktop session (a locked screen is fine; a bare SSH session isn't). Also
needs Rust (rustup installs the version pinned in `rust-toolchain.toml`),
ffmpeg for video, and Bun 1.2+ for `serve`, which runs the Bun CLI in this
checkout. `build --subset` uses `uvx` to run fonttools.

## Use

```sh
scenemux init my-video && cd my-video
scenemux                       # open scene.html in the player app (same as scenemux open)
scenemux serve                 # browser player at http://localhost:4173/ (or the next free port)
scenemux stills scene.html 2   # out/still-2.png
scenemux video                 # out/scene.mp4
scenemux build                 # out/scene.html: watch-only player + scene, opens from disk
```

`scenemux --help` lists every flag.

## Scenes

A scene is a 1920×1080 HTML page that defines:

| Global                   | Required | Purpose                                                |
| ------------------------ | -------- | ------------------------------------------------------ |
| `seek(t)`                | yes      | Draw the frame at `t` seconds                          |
| `DURATION`               | yes      | Length in seconds                                      |
| `ready`                  |          | Promise: fonts and assets loaded, first frame drawn    |
| `FPS`                    |          | Frame rate for the player and render (60)              |
| `SEGMENTS`               |          | `[{ id, label, start, end }]` for the timeline         |
| `inspect(rect \| null)`  |          | Extra lines for annotations, e.g. the camera shot      |

`seek` must depend on `t` alone: the renderer seeks frames out of order
across several pages. `scenemux init` starts from a template with
a timeline, a camera with named shots, captions and typing.

## Player

`scenemux open [scene]` opens the scene in the scenemux app, or brings its
window forward if it's already open; each scene gets one window. The app
keeps each scene's time, speed, loop, window size and notes in
`~/Library/Application Support/scenemux/`. `scenemux serve` runs the same
player in a browser instead.

- Space plays, ←/→ step a frame (shift: a second), [ and ] jump between
  segments, L loops the current one (or double-click it), ? lists the keys.
- A reload lands on the same frame (in the browser the URL hash keeps the
  time, speed and loop). The scene reloads in place when it or any file it
  loaded changes; if the new version fails to load, the app keeps showing the
  last one that worked, with the error beside it.
- Playback draws only the scene's own frames (60 a second by default), not
  every display refresh, and the player stops its loop while paused. It sets
  `data-scenemux="preview"` on the scene's `<html>`, so a scene can add hints
  that only suit live playback, such as `will-change: transform` on its
  camera layer.
- **Annotations:** A, then drag a region, click a point or press Enter for the
  time only, and write a note. ⌘↵ copies it for the agent; ⇧⌘↵ keeps it in
  the Notes panel instead, where "Copy all for the agent" copies every kept
  note. Each is Markdown with its time, frame, segment, region,
  the element under it, the scene's `inspect` lines and a screenshot path.
  The region is rendered at 2x (or the frame with a point circled) into
  `$TMPDIR/scenemux/annotations/`, since the screenshots are working material
  for one review. The browser player keeps notes in local storage.

## Server

`scenemux serve` serves the git repository that holds the scene (or the
scene's directory outside a repository; `--root` overrides), so a scene can
link sibling directories such as an app mock. Player routes are under `/__`.

## Rendering

Each worker is a WebKit page (4 by default, `--workers`) that draws a
contiguous run of frames into its own ffmpeg segment; segments are joined
without re-encoding. Pages load the scene over a loopback server with the
same root as `serve` (`--root` overrides). Frames are captured at 2x,
downscaled at 16 bits per channel and dithered to 8-bit, so dark gradients
don't band. Output is H.264, CRF 14, BT.709.

## Agents

`skills/scenemux/SKILL.md` teaches a coding agent the scene contract and the
workflow. Link it into the agent's skills directory, for example
`ln -s ~/code/scenemux/skills/scenemux ~/.claude/skills/scenemux`.
