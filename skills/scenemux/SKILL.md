---
name: scenemux
description: Build demo and release videos as HTML scenes with scenemux - a live player with annotations, frame-exact rendering to MP4, and a single-file build. Use when making or editing a product demo video, a release video, an animated walkthrough, or when the user pastes scenemux annotations.
---

# scenemux

A video is one HTML file, `scene.html`, that draws any moment on request.
scenemux plays it, renders it, and packs it into a single file.

```
scenemux init [dir]                  scene.html, storyboard.md, .gitignore from the template
scenemux open [scene.html]           the scene in the desktop app, with a chat that continues this session
scenemux serve [scene.html]          player at http://localhost:4173/ (or the next free port) with live reload
scenemux stills scene.html 1 4.5     out/still-<t>.png
scenemux shot scene.html 4.5 out/x.png [x y w h]
scenemux video [scene.html]          out/<name>.mp4 (--start 4 --frames 90 for a test clip)
scenemux build [scene.html]          out/scene.html: watch-only player + scene, opens from disk (--subset fonts)
```

Run `scenemux --help` for every flag. Rendering uses macOS WebKit and
ffmpeg; `serve` runs on Bun.

Keep video work in the project's agent docs location (for example
`history/YYYY-MM-DD-<name>-video/`): `scene.html`, `assets/`, `storyboard.md`.
Output goes to `out/` beside the scene.

## The scene contract

The scene is a 1920×1080 page that defines:

- `window.seek(t)`: draws the frame at `t` seconds. Required.
- `window.DURATION`: length in seconds. Required.
- `window.ready`: a promise resolved once fonts and assets are loaded and the
  first frame is drawn. The player and renderer wait for it.
- `window.FPS`: frames per second for the player and the render (60).
- `window.SEGMENTS`: `[{ id, label, start, end }]`, the beats shown on the
  player's timeline.
- `window.inspect(rect | null)`: extra lines for annotations, such as the
  camera shot. `rect` is `{ x, y, w, h }` in frame coordinates. The player
  adds the element under the region itself.

## Writing a scene

- **A pure function of t.** `seek(t)` sets every style and text from `t`
  alone, so any frame renders identically in any order. Turn off CSS motion
  globally (`*, *::before, *::after { animation: none !important; transition:
  none !important; }`) and compute fades, typing and moves from `t`.
- **One timeline object.** Put every beat time in `const T = {...}` and derive
  everything else from it, so retiming is one edit.
- **Reuse the real UI.** Link the app's stylesheet or an HTML mock with a
  relative path (`../mock/style.css`); the server's root is the git repository,
  so sibling directories resolve. Real markup beats redrawn imitations.
- **A camera over a world.** Put the UI in `#world` and move it with one
  transform. Name shots as functions returning world rects measured live
  with `getBoundingClientRect`, and list moves as
  `[start, duration, shot, drift]`. Ease zoom in log space. Lay the content
  out before computing the camera, since shots measure it.
- **Measure untransformed.** Reset the camera transform
  (`world.style.transform = 'none'`) before measuring shots, or measure once
  at `ready`. A rect read under the previous frame's transform carries its
  rounding into this frame, so `seek(t)` would depend on the frame drawn
  before it and renders would differ from run to run.
- **Screen-space overlays** (captions, key badges, cursor) sit outside
  `#world`. Keep zoomed shots clear of the caption band. A cursor inside the
  world should scale by `1 / zoom` to stay a constant size.
- **Bookend.** If the video may loop, make the first frame match the last.
- **Cheap preview.** The player sets `data-scenemux="preview"` on the
  scene's `<html>`. Use it for hints that only suit live playback, such as
  `html[data-scenemux=preview] #world { will-change: transform; }`, which
  moves the camera without repainting. Renders don't set it, so frames keep
  full raster quality.
- The template's `scene.html` has these helpers (clamp, ease, win, typed,
  W, the camera) ready to extend.

## Workflow

1. Write `storyboard.md`: beats with times, camera, captions. For a bigger
   video, get a second opinion on the story before building.
2. Build the scene beat by beat. Check each with `scenemux stills` and read
   the PNGs; look at transitions mid-move, not only the holds.
3. Open the scene for the user with `scenemux open` (or `scenemux serve`
   for a browser player). They scrub, loop segments
   (double-click a timeline block), and annotate. The player is the review
   surface: while the user is reviewing, check your changes with stills and
   do not render the video.
4. Render only when the user says the draft is ready or asks for the MP4.
   A full render takes minutes. A short clip (`--start --frames`) is for
   the user to judge motion when the player cannot keep up in real time;
   you cannot see motion in a clip, so do not render one to check your
   own work.
5. For a website, ship the MP4; `scenemux build` gives a single HTML file
   for review without a server.

## Annotations from the user

The user marks frames in the player (A, drag a region or press Enter for the
time only) and pastes one note, copied as they write it, or all their kept notes. Each
note has the time and frame, the segment, the region, the scene's `inspect`
lines, the element under the region, and a screenshot path in the temp
directory. Read the screenshot, find the code from the element and camera
lines, fix it, then render a still at that time to confirm.

## Inside the app

`scenemux open` run from a Claude Code or pi session opens the scene with a
chat beside it that continues that session, if the scene has no chat yet
(`--fork` replaces its chat, `--new-chat` starts a fresh one). An agent in that
chat works on the open scene:

- The app is already playing the scene and reloads it when files change. Do
  not run `scenemux serve` or `scenemux open`, or open a browser.
- The `frame` tool renders the frame at `t`, or a region of it at 2x, and
  moves the user's player there. Use it instead of `scenemux stills` to look
  at your work.
- Errors from the scene (exceptions, failed loads) arrive on their own after
  an edit, or before the turn ends. Fix them; there is no need to check for
  them.
- The user's annotations arrive as `<scenemux-note>` blocks with their
  screenshots attached as images.
