# Storyboard

What the video shows, beat by beat. The scene implements this; keep the two in
step.

## Tooling

- Preview: `scenemux open` plays the scene in the desktop app. It reloads when
  the scene or anything it loads changes. Press ? in the player for keys.
- Annotate: press A in the player, drag over the frame (or click a point, or
  press Enter for just the time), write a note. Enter sends it to the app's
  chat with its screenshot; ⌘↵ copies it, and ⇧⌘↵ keeps it in the Notes list,
  where "Copy all for the agent" copies every note.
- Stills: `scenemux stills scene.html 1 4.5`
- Video: `scenemux video` (or `--start 4 --frames 90` for a test clip)
- Single file: `scenemux build`

## Beats

| t | Beat | Camera | Caption |
| - | ---- | ------ | ------- |
| 0 | | wide | |
