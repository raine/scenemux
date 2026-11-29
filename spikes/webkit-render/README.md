# WebKit render spike

Throwaway spike: can a WKWebView render scenemux frames (seek → snapshot →
ffmpeg) as well as the Chrome/CDP path in `src/render.mjs`? macOS only; needs
a GUI login session (it runs an accessory `NSApplication`, no Dock icon).

## Build

```sh
cargo build --release -j 4
```

## Run

```sh
B=./target/release/webkit-render-spike

# 2x PNGs at the given times: out/<scene dir>/webkit-<t>.png
$B stills path/to/scene.html 0 1.5 4

# Encode like render.mjs (16-bit lanczos downscale, error diffusion, x264 CRF 14, BT.709)
$B video path/to/scene.html --start 0 --frames 300 --workers 4 --out /abs/path/out.mp4

# Seek + snapshot + readback only, no encode
$B bench path/to/scene.html --frames 240 --workers 4

# One hash per frame, frames rendered in a shuffled order
$B hashes path/to/scene.html --frames 120 --seed 1
```

Options: `--host offscreen|unparented|window` (borderless window far
off-screen, no window, or a visible window), `--serve file|http|scheme` (file
URL, loopback HTTP, or a `scenemux://` `WKURLSchemeHandler`), `--scale <f>`
(`_overrideDeviceScaleFactor`), `--after 0|1` (`afterScreenUpdates`),
`--occlusion 0|1`, `--cs srgb|screen` (host window colour space), `--depth 8|16`
(readback depth fed to ffmpeg), `--out <path>`.

Timing lines go to stderr: `ms/frame wall` is capture throughput across all
workers; the per-frame fields are averages per worker.

## Helpers

```sh
# Chrome capture cost without encoding, same launch/seek/capture as render.mjs
bun chrome-bench.mjs /abs/scene.html <start> <frames> <workers>

# Chrome stills (out/still-<t>.png beside the scene) vs WebKit 2x stills
bun diff.mjs <chrome-out-dir> <webkit-out-dir> <diff-out-dir> <t>...
```

`diff.mjs` downscales the WebKit still with sharp's lanczos3 (as `stills`
does) and writes Chrome | WebKit | |difference|×4 side by side.
