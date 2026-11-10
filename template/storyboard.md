# Storyboard

What the video shows, beat by beat. The scene implements this; keep the two in
step.

## Tooling

- Preview: `scenemux serve`, then http://localhost:4173/. It reloads when the
  scene or anything it loads changes. Press ? in the player for keys.
- Annotate: press A in the player, drag over the frame (or click a point, or
  press Enter for just the time), write a note. "Copy all for the agent"
  copies every note with its time, region, element and screenshot path.
- Stills: `scenemux stills scene.html 1 4.5`
- Video: `scenemux video` (or `--start 4 --frames 90` for a test clip)
- Single file: `scenemux build`

## Beats

| t | Beat | Camera | Caption |
| - | ---- | ------ | ------- |
| 0 | | wide | |
