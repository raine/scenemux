//! `--selftest <name>`: scripted checks that print `RESULT` lines.
//! Names: frame, marks, seek, pace, reload, wvswap, errors, all.

use std::time::{Duration, Instant};

use gpui::{AsyncWindowContext, Context, Pixels, Point, WeakEntity, Window, point, px, size};
use serde_json::Value;

use crate::{Player, SceneRect, epoch_ms};

type Cx = AsyncWindowContext;

async fn sleep(cx: &mut Cx, ms: u64) {
    cx.background_executor().timer(Duration::from_millis(ms)).await;
}

async fn wait_msg(this: &WeakEntity<Player>, cx: &mut Cx, kind: &str, timeout_ms: u64) -> Option<Value> {
    let rx = this.update(cx, |p, _| p.wait(kind)).ok()?;
    let start = Instant::now();
    loop {
        if let Ok(v) = rx.try_recv() {
            return Some(v);
        }
        if start.elapsed() > Duration::from_millis(timeout_ms) {
            return None;
        }
        sleep(cx, 4).await;
    }
}

fn eval(this: &WeakEntity<Player>, cx: &mut Cx, js: &str) {
    let _ = this.update(cx, |p, _| p.web.eval(js));
}

fn log(this: &WeakEntity<Player>, cx: &mut Cx, s: String) {
    let _ = this.update(cx, |p, cx| {
        p.log(s);
        cx.notify();
    });
}

fn stats(xs: &mut [f64]) -> String {
    if xs.is_empty() {
        return "n=0".into();
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let q = |p: f64| xs[((xs.len() as f64 * p) as usize).min(xs.len() - 1)];
    let mean = xs.iter().sum::<f64>() / xs.len() as f64;
    format!("n={} mean={:.2} p50={:.2} p95={:.2} max={:.2} ms", xs.len(), mean, q(0.5), q(0.95), xs[xs.len() - 1])
}

pub fn run(which: String, window: &mut Window, cx: &mut Context<Player>) {
    cx.spawn_in(window, async move |this, cx| {
        if wait_msg(&this, cx, "ready", 10000).await.is_none() {
            log(&this, cx, "RESULT ready FAIL: scene never became ready".into());
        }
        sleep(cx, 500).await;
        let all = which == "all";
        if all || which == "frame" {
            frame(&this, cx).await;
        }
        if all || which == "marks" {
            marks(&this, cx).await;
        }
        if all || which == "seek" {
            seek(&this, cx).await;
        }
        if all || which == "pace" {
            pace(&this, cx).await;
        }
        if all || which == "reload" {
            reload(&this, cx).await;
        }
        if all || which == "wvswap" {
            wvswap(&this, cx).await;
        }
        if which == "trace" {
            eval(&this, cx, "host.seek(0); host.play(); host.trace()");
            if let Some(v) = wait_msg(&this, cx, "trace", 3000).await {
                for r in v["rows"].as_array().unwrap() {
                    log(&this, cx, format!("trace {r}"));
                }
            }
        }
        if which == "flash" {
            flash(&this, cx).await;
        }
        if which == "popover" {
            let _ = this.update_in(cx, |p, window, cx| {
                p.set_popover(true);
                p.open_popup(window, cx);
                cx.notify();
            });
            sleep(cx, 4000).await;
        }
        if which == "errors" {
            errors(&this, cx).await;
        }
        log(&this, cx, "RESULT done".into());
        if std::env::var("SPIKE_STAY").is_err() {
            sleep(cx, 300).await;
            let _ = cx.update(|_, cx| cx.quit());
        }
    })
    .detach();
}

/// Webview frame vs GPUI slot bounds vs the page's own viewport.
async fn check_frame(this: &WeakEntity<Player>, cx: &mut Cx, label: &str) -> bool {
    eval(this, cx, "host.layout()");
    let Some(layout) = wait_msg(this, cx, "layout", 2000).await else {
        log(this, cx, format!("RESULT frame {label} FAIL no layout"));
        return false;
    };
    let Ok((slot, wf, scale, bscale, fs)) = this.update_in(cx, |p, window, _| {
        (p.slot.get(), p.web.frame_in_window(), window.scale_factor(), p.web.backing_scale(), window.is_fullscreen())
    }) else {
        return false;
    };
    let (sx, sy, sw, sh) =
        (f64::from(slot.origin.x), f64::from(slot.origin.y), f64::from(slot.size.width), f64::from(slot.size.height));
    let lw = layout["w"].as_f64().unwrap_or(0.);
    let lh = layout["h"].as_f64().unwrap_or(0.);
    let ok_frame = (wf.0 - sx).abs() < 0.5 && (wf.1 - sy).abs() < 0.5 && (wf.2 - sw).abs() < 0.5 && (wf.3 - sh).abs() < 0.5;
    let ok_page = (lw - sw).abs() < 1. && (lh - sh).abs() < 1.;
    let k = layout["k"].as_f64().unwrap_or(0.);
    let ok_fit = (k - (sw / 1920.).min(sh / 1080.)).abs() < 1e-6;
    let ok = ok_frame && ok_page && ok_fit;
    log(
        this,
        cx,
        format!(
            "RESULT frame {label} {}: fullscreen={fs} slot={sx:.1},{sy:.1} {sw:.1}x{sh:.1} webview={:.1},{:.1} {:.1}x{:.1} page={lw}x{lh} k={k:.4} dpr={} gpui_scale={scale} backing={bscale}",
            if ok { "PASS" } else { "FAIL" },
            wf.0,
            wf.1,
            wf.2,
            wf.3,
            layout["dpr"]
        ),
    );
    ok
}

async fn frame(this: &WeakEntity<Player>, cx: &mut Cx) {
    check_frame(this, cx, "initial").await;
    for (w, h) in [(1280., 800.), (1700., 900.), (1000., 1000.), (2200., 1150.), (1400., 860.)] {
        let _ = this.update_in(cx, |_, window, _| window.resize(size(px(w), px(h))));
        sleep(cx, 700).await;
        check_frame(this, cx, &format!("resize {w}x{h}")).await;
    }
    let _ = this.update_in(cx, |_, window, _| window.toggle_fullscreen());
    sleep(cx, 2500).await;
    check_frame(this, cx, "fullscreen").await;
    let _ = this.update_in(cx, |_, window, _| window.toggle_fullscreen());
    sleep(cx, 2500).await;
    check_frame(this, cx, "exit fullscreen").await;
}

/// GPUI-side drag in window coords → scene coords → DOM mark → back.
async fn marks(this: &WeakEntity<Player>, cx: &mut Cx) {
    let Ok((a, b, rect)) = this.update(cx, |p, _| {
        let s = p.slot.get();
        let at = |fx: f32, fy: f32| -> Point<Pixels> {
            point(s.origin.x + s.size.width * fx, s.origin.y + s.size.height * fy)
        };
        let (a, b) = (at(0.3, 0.3), at(0.6, 0.65));
        let (ax, ay) = p.to_scene(a);
        let (bx, by) = p.to_scene(b);
        let r = SceneRect { x: ax.round(), y: ay.round(), w: (bx - ax).round(), h: (by - ay).round() };
        p.marks = vec![r];
        p.send_marks(false);
        (a, b, r)
    }) else {
        return;
    };
    check_marks(this, cx, "drawn", Some((a, b)), rect).await;
    for (w, h) in [(1100., 950.), (1900., 900.)] {
        let _ = this.update_in(cx, |_, window, _| window.resize(size(px(w), px(h))));
        sleep(cx, 700).await;
        let _ = this.update(cx, |p, _| p.send_marks(false));
        check_marks(this, cx, &format!("after resize {w}x{h}"), None, rect).await;
    }
    let _ = this.update_in(cx, |_, window, _| window.resize(size(px(1400.), px(860.))));
    sleep(cx, 700).await;
}

async fn check_marks(
    this: &WeakEntity<Player>,
    cx: &mut Cx,
    label: &str,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    rect: SceneRect,
) {
    let Some(m) = wait_msg(this, cx, "marks", 2000).await else {
        log(this, cx, format!("RESULT marks {label} FAIL no reply"));
        return;
    };
    let r = &m["rects"][0];
    let Ok((slot, expect)) = this.update(cx, |p, _| (p.slot.get(), p.from_scene(rect))) else { return };
    // The page reports viewport px; the viewport's origin is the slot's.
    let got = (
        r["x"].as_f64().unwrap_or(0.) + f64::from(slot.origin.x),
        r["y"].as_f64().unwrap_or(0.) + f64::from(slot.origin.y),
        r["w"].as_f64().unwrap_or(0.),
        r["h"].as_f64().unwrap_or(0.),
    );
    let mut err = (got.0 - expect.0).abs().max((got.1 - expect.1).abs()).max((got.2 - expect.2).abs()).max((got.3 - expect.3).abs());
    let mut drag_err = 0.;
    if let Some((a, b)) = drag {
        drag_err = (got.0 - f64::from(a.x))
            .abs()
            .max((got.1 - f64::from(a.y)).abs())
            .max((got.0 + got.2 - f64::from(b.x)).abs())
            .max((got.1 + got.3 - f64::from(b.y)).abs());
        err = err.max(drag_err);
    }
    // One scene px of rounding is up to 1/k screen px; allow 1.5 px.
    let ok = err < 1.5;
    log(
        this,
        cx,
        format!(
            "RESULT marks {label} {}: scene={:?} window_box=({:.1},{:.1} {:.1}x{:.1}) expected=({:.1},{:.1} {:.1}x{:.1}) max_err={err:.2}px drag_err={drag_err:.2}px",
            if ok { "PASS" } else { "FAIL" },
            rect,
            got.0,
            got.1,
            got.2,
            got.3,
            expect.0,
            expect.1,
            expect.2,
            expect.3
        ),
    );
}

async fn seek(this: &WeakEntity<Player>, cx: &mut Cx) {
    eval(this, cx, "host.pause()");
    sleep(cx, 200).await;
    // One-way IPC Rust → page and back with no drawing.
    let mut ping_to = vec![];
    for i in 0..20u64 {
        let sent = epoch_ms();
        let start = Instant::now();
        eval(this, cx, &format!("host.ping({i}, {sent})"));
        if let Some(v) = wait_msg(this, cx, "pong", 1000).await {
            ping_to.push(v["recv"].as_f64().unwrap_or(0.) - sent);
            let _ = start;
        }
        sleep(cx, 30).await;
    }
    log(this, cx, format!("RESULT ipc rust→page evaluateJavaScript one-way: {}", stats(&mut ping_to)));

    let Ok(duration) = this.update(cx, |p, _| p.duration) else { return };
    let (mut rtt, mut oneway, mut apply, mut raf1, mut raf2) = (vec![], vec![], vec![], vec![], vec![]);
    for i in 0..40 {
        let t = ((i as f64 * 0.6180339887) % 1.) * duration;
        let _ = this.update(cx, |p, _| p.seek(t));
        if let Some(v) = wait_msg(this, cx, "seeked", 2000).await {
            let f = |k: &str| v[k].as_f64().unwrap_or(0.);
            rtt.push(f("rtt"));
            oneway.push(f("recv") - f("sent"));
            apply.push(f("applied") - f("recv"));
            raf1.push(f("raf1") - f("sent"));
            raf2.push(f("raf2") - f("sent"));
        }
        sleep(cx, 120).await;
    }
    log(this, cx, format!("RESULT seek one-way rust→page: {}", stats(&mut oneway)));
    log(this, cx, format!("RESULT seek scene.seek() in page: {}", stats(&mut apply)));
    log(this, cx, format!("RESULT seek sent→next rAF (frame committed): {}", stats(&mut raf1)));
    log(this, cx, format!("RESULT seek sent→second rAF (≈ on screen): {}", stats(&mut raf2)));
    log(this, cx, format!("RESULT seek full round trip incl. post back: {}", stats(&mut rtt)));
}

fn bench_line(label: &str, b: &Value) -> String {
    format!(
        "RESULT pace {label}: refresh={}Hz refreshes={} late_refreshes={} refresh_p99={}ms refresh_max={}ms | scene frames expected={} distinct={} skipped={} held>1.5x={} run_p50={}ms run_p99={}ms run_max={}ms | seek_p50={}ms seek_p99={}ms | arrival_p50={}ms arrival_p99={}ms arrival_max={}ms",
        b["refreshHz"],
        b["refreshes"],
        b["lateRefreshes"],
        b["refreshP99"],
        b["refreshMax"],
        b["expectedFrames"],
        b["distinctFrames"],
        b["skippedFrames"],
        b["heldLong"],
        b["runP50"],
        b["runP99"],
        b["runMax"],
        b["seekCostP50"],
        b["seekCostP99"],
        b["arrivalP50"],
        b["arrivalP99"],
        b["arrivalMax"]
    )
}

async fn pace(this: &WeakEntity<Player>, cx: &mut Cx) {
    let ms = std::env::var("SPIKE_BENCH_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(10000u64);
    for busy in [false, true] {
        // Stands in for heavy GPUI work (e.g. a streaming chat): the main
        // thread is blocked 20 ms out of every 70 ms.
        let busy_task = busy.then(|| {
            cx.spawn(async move |cx| loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let _ = cx.update(|_, _| std::thread::sleep(Duration::from_millis(20)));
            })
        });
        let tag = if busy { "busy GPUI main thread" } else { "idle GPUI" };
        // In-page rAF clock: raw rAF deltas, then snapped to refresh periods.
        for clock in ["raw", "snap"] {
            eval(this, cx, &format!("host.seek(0); host.config({{postEvery: 16, clock: '{clock}'}}); host.play()"));
            sleep(cx, 300).await;
            eval(this, cx, &format!("host.bench({ms}, 'in-page')"));
            if let Some(b) = wait_msg(this, cx, "bench", ms + 3000).await {
                log(this, cx, bench_line(&format!("in-page rAF clock ({clock}), {tag}"), &b));
            } else {
                log(this, cx, format!("RESULT pace in-page ({clock}), {tag}: no result (window not visible?)"));
            }
            eval(this, cx, "host.pause()");
            sleep(cx, 300).await;
        }

        // Rust timer: a GPUI timer picks each frame and calls evaluateJavaScript.
        let Ok((fps, duration)) = this.update(cx, |p, _| (p.fps, p.duration)) else { return };
        eval(this, cx, &format!("host.bench({ms}, 'rust-timer')"));
        let weak = this.clone();
        let task = cx.spawn(async move |cx| {
            let start = Instant::now();
            let total = (duration * fps).floor() as i64;
            let mut last = -1;
            loop {
                let el = start.elapsed().as_secs_f64();
                let f = ((el * fps).floor() as i64) % total.max(1);
                if f != last {
                    last = f;
                    if weak.update(cx, |p, _| p.web.eval(&format!("host.showFrame({f}, {})", epoch_ms()))).is_err() {
                        break;
                    }
                }
                let next = ((el * fps).floor() + 1.) / fps;
                let wait = ((next - start.elapsed().as_secs_f64()) * 1000.).max(0.5);
                cx.background_executor().timer(Duration::from_secs_f64(wait / 1000.)).await;
            }
        });
        if let Some(b) = wait_msg(this, cx, "bench", ms + 3000).await {
            log(this, cx, bench_line(&format!("rust timer + evaluateJavaScript per frame, {tag}"), &b));
        } else {
            log(this, cx, format!("RESULT pace rust timer, {tag}: no result (window not visible?)"));
        }
        drop(task);
        drop(busy_task);
        sleep(cx, 300).await;
    }
}

async fn reload(this: &WeakEntity<Player>, cx: &mut Cx) {
    eval(this, cx, "host.seek(1.5); host.play()");
    sleep(cx, 300).await;
    let (mut ready, mut swap, mut painted) = (vec![], vec![], vec![]);
    let mut ok = 0;
    for _ in 0..10 {
        let Ok(gen_before) = this.update(cx, |p, _| p.ready_gen) else { return };
        let rx_ready = this.update(cx, |p, _| p.wait("ready")).ok();
        let rx_swapped = this.update(cx, |p, _| p.wait("swapped")).ok();
        let held = this.update(cx, |p, _| p.current_t()).unwrap_or(0.);
        eval(this, cx, "host.reload()");
        let start = Instant::now();
        let mut got_ready = None;
        let mut got_swapped = None;
        while start.elapsed() < Duration::from_secs(6) && (got_ready.is_none() || got_swapped.is_none()) {
            if let Some(rx) = &rx_ready
                && let Ok(v) = rx.try_recv()
            {
                got_ready = Some(v);
            }
            if let Some(rx) = &rx_swapped
                && let Ok(v) = rx.try_recv()
            {
                got_swapped = Some(v);
            }
            sleep(cx, 4).await;
        }
        if let (Some(r), Some(s)) = (got_ready, got_swapped) {
            ok += 1;
            ready.push(r["readyMs"].as_f64().unwrap_or(0.));
            swap.push(r["swapMs"].as_f64().unwrap_or(0.));
            painted.push(s["paintedMs"].as_f64().unwrap_or(0.));
            let drift = r["t"].as_f64().unwrap_or(0.) - held;
            let _ = gen_before;
            log(this, cx, format!("reload gen={} held t≈{held:.3} new t={} (drift {drift:.3}s while playing)", r["gen"], r["t"]));
        }
        sleep(cx, 600).await;
    }
    eval(this, cx, "host.pause()");
    log(this, cx, format!("RESULT reload iframe swap {ok}/10 swapped; reload→ready {}", stats(&mut ready)));
    log(this, cx, format!("RESULT reload iframe swap reload→swap {}", stats(&mut swap)));
    log(this, cx, format!("RESULT reload iframe swap reload→2nd rAF after swap {}", stats(&mut painted)));
}

async fn wvswap(this: &WeakEntity<Player>, cx: &mut Cx) {
    eval(this, cx, "host.seek(2.0)");
    sleep(cx, 300).await;
    let mut times = vec![];
    for _ in 0..5 {
        let rx = this.update(cx, |p, _| p.wait("webview-swapped")).ok();
        let start = Instant::now();
        let _ = this.update_in(cx, |p, window, cx| p.swap_webview(window, cx));
        let mut done = false;
        while start.elapsed() < Duration::from_secs(8) {
            if let Some(rx) = &rx
                && rx.try_recv().is_ok()
            {
                done = true;
                break;
            }
            sleep(cx, 4).await;
        }
        if done {
            times.push(start.elapsed().as_secs_f64() * 1000.);
        } else {
            log(this, cx, "RESULT wvswap FAIL: second webview never swapped".into());
        }
        sleep(cx, 800).await;
    }
    log(this, cx, format!("RESULT wvswap new WKWebView → ready+seeked+swapped {}", stats(&mut times)));
}

async fn errors(this: &WeakEntity<Player>, cx: &mut Cx) {
    sleep(cx, 800).await;
    eval(this, cx, "host.seek(2.2)");
    sleep(cx, 300).await;
    eval(this, cx, "host.seek(3.1)");
    sleep(cx, 500).await;
    // A reload replays the load-time errors with the new generation.
    eval(this, cx, "host.seek(1.0); host.reload()");
    sleep(cx, 1500).await;
    let Ok(errs) = this.update(cx, |p, _| p.errors.clone()) else { return };
    for e in &errs {
        log(
            this,
            cx,
            format!(
                "RESULT error kind={} gen={} t={} line={} col={} source={} message={:?}",
                e["kind"].as_str().unwrap_or(""),
                e["gen"],
                e["t"],
                e["line"],
                e["col"],
                e["source"].as_str().unwrap_or("").rsplit('/').next().unwrap_or(""),
                e["message"].as_str().unwrap_or("")
            ),
        );
    }
}

/// Paused on one frame, swaps the scene repeatedly so an external screen
/// recording can look for frames that differ from it.
async fn flash(this: &WeakEntity<Player>, cx: &mut Cx) {
    eval(this, cx, "host.pause(); host.seek(5.2)");
    sleep(cx, 1500).await;
    log(this, cx, "FLASH iframe reloads start".into());
    for _ in 0..8 {
        eval(this, cx, "host.reload()");
        sleep(cx, 600).await;
    }
    log(this, cx, "FLASH webview swaps start".into());
    for _ in 0..4 {
        let _ = this.update_in(cx, |p, window, cx| p.swap_webview(window, cx));
        sleep(cx, 1500).await;
    }
    log(this, cx, "FLASH end".into());
}
