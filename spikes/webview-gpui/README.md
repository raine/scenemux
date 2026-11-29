# Spike 0A: WKWebView in a GPUI window

Throwaway feasibility spike for the scenemux desktop app (macOS only). GPUI
draws the chrome: timeline, side panel, text field, popover. A WKWebView,
added as a subview of GPUI's NSView, shows a host page
(`src/host.html`) that owns the scene iframe, the playback clock, the
annotation marks and the reload swap. Rust drives the page with
`evaluateJavaScript`; the page answers through a `WKScriptMessageHandler`.

## Run

```sh
cargo build -j 4                                    # debug only
./target/debug/webview-gpui-spike                   # template/scene.html
./target/debug/webview-gpui-spike path/to/scene.html
```

The scene's directory is served from a loopback HTTP server on a random
port (`src/server.rs`), with the host page at `/__host.html`.

Keys (when the text field isn't focused): space play/pause, ←/→ one frame,
⇧←/→ one second, R reload (iframe swap), W webview swap, F full screen.
Drag over the scene to draw a mark. Esc leaves the text field.

Flags:

- `--float`: floating window level on every Space, so it keeps painting
  while other apps are in front (GPUI and WebKit both stop drawing an
  occluded window).
- `--webview-events`: let the webview take mouse events, for comparison
  with the default pass-through container.
- `--selftest <frame|marks|seek|pace|reload|wvswap|errors|trace|all>`:
  scripted checks that print `RESULT` lines and quit (`SPIKE_STAY=1` keeps
  the window open; `SPIKE_BENCH_MS` sets the pacing run length).

Test scenes: `scenes/errors.html` (console.error, timer throw, seek throw,
unhandled rejection, missing image) and `scenes/syntax.html`.

## Layout

- `src/webview.rs`: the AppKit glue. A flipped, full-size container view
  whose `hitTest:` returns nil holds each WKWebView; a user script injected
  at document start in every frame captures errors.
- `src/main.rs`: the GPUI view. A `canvas` in the scene slot sets the
  webview frame from its layout bounds during prepaint.
- `src/selftest.rs`: the measurements.

Findings are in the scenemux repo's `history/2026-11-29-spike-0a-webview-gpui.md`
(not committed).
