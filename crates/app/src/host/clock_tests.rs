//! Tests for `clock.js`, run in JavaScriptCore against simulated WebKit
//! frame callbacks: a steady refresh, each callback landing 1–4 ms after
//! its vsync and quantised to 1 ms.

use objc2_foundation::NSString;
use objc2_javascript_core::JSContext;
use serde_json::Value;

const HARNESS: &str = r#"
function simulate({ hz = 60, fps = 60, speed = 1, n = 600, jitter = 3, missed = [], seed = 7 }) {
  let s = seed;
  const rand = () => (s = (s * 16807) % 2147483647) / 2147483647;
  const c = createClock();
  c.reset(0, speed);
  const period = 1000 / hz, shown = [];
  for (let i = 0; i < n; i++) {
    if (missed.includes(i)) continue;
    const now = Math.round(1000 + i * period + 1 + rand() * jitter);
    shown.push(Math.round(c.advance(now) * fps));
  }
  // How long each scene frame stayed up, in refreshes, and frames never shown.
  const runs = [];
  let skipped = 0, backwards = 0, run = 1;
  for (let i = 1; i < shown.length; i++) {
    const d = shown[i] - shown[i - 1];
    if (d === 0) { run++; continue; }
    runs.push(run); run = 1;
    if (d > 1) skipped += d - 1;
    if (d < 0) backwards++;
  }
  return JSON.stringify({ shown, runs, skipped, backwards, t: c.t, period: c.period });
}
"#;

fn run(opts: &str) -> Value {
    unsafe {
        let ctx = JSContext::new();
        for src in [include_str!("clock.js"), HARNESS] {
            ctx.evaluateScript(Some(&NSString::from_str(src)));
            if let Some(e) = ctx.exception() {
                panic!("{}", e.toString().unwrap());
            }
        }
        let out = ctx
            .evaluateScript(Some(&NSString::from_str(&format!("simulate({opts})"))))
            .and_then(|v| v.toString())
            .unwrap()
            .to_string();
        if let Some(e) = ctx.exception() {
            panic!("{}", e.toString().unwrap());
        }
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}"))
    }
}

fn runs(v: &Value) -> Vec<u64> {
    v["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_u64().unwrap())
        .collect()
}

#[test]
fn a_frame_per_refresh_despite_callback_jitter() {
    for (seed, jitter) in [(1, 3), (2, 4), (3, 2), (7, 3), (11, 4), (42, 1)] {
        check_one_per_refresh(&run(&format!(
            "{{ n: 3600, seed: {seed}, jitter: {jitter} }}"
        )));
    }
}

fn check_one_per_refresh(v: &Value) {
    let v = v.clone();
    // The first callback only anchors.
    let r = runs(&v);
    assert_eq!(v["skipped"], 0, "{v}");
    assert_eq!(v["backwards"], 0);
    let held = r.iter().skip(1).filter(|&&x| x != 1).count();
    assert!(held <= 1, "frames held: {held} of {}", r.len());
    // The period is the true 16.67 ms, not the quantised median of 17.
    let p = v["period"].as_f64().unwrap();
    assert!((p - 1000.0 / 60.0).abs() < 0.1, "period {p}");
    // A minute of refreshes is a minute of scene time, within a frame.
    let t = v["t"].as_f64().unwrap();
    assert!((t - 3599.0 / 60.0).abs() < 1.0 / 60.0, "t {t}");
}

#[test]
fn half_speed_and_fast_displays_hold_each_frame_evenly() {
    for opts in ["{ speed: 0.5, n: 1200 }", "{ hz: 120, n: 1200 }"] {
        let v = run(opts);
        let r = runs(&v);
        let uneven = r.iter().skip(1).filter(|&&x| x != 2).count();
        assert_eq!(v["skipped"], 0, "{opts}: {v}");
        assert!(uneven <= 2, "{opts}: {uneven} uneven runs of {}", r.len());
    }
}

#[test]
fn missed_refreshes_skip_the_frames_they_would_have_shown() {
    // The main thread stalls for three refreshes.
    let v = run("{ n: 600, missed: [300, 301, 302] }");
    assert_eq!(v["skipped"], 3, "{v}");
    assert_eq!(v["backwards"], 0);
    let r = runs(&v);
    assert!(r.iter().skip(1).all(|&x| x == 1), "{r:?}");
}

#[test]
fn quarter_speed_runs_four_refreshes_a_frame() {
    let v = run("{ speed: 0.25, n: 1200, jitter: 4 }");
    let r = runs(&v);
    let uneven = r.iter().skip(1).filter(|&&x| x != 4).count();
    assert!(uneven <= 2, "{uneven} uneven runs: {r:?}");
    assert_eq!(v["skipped"], 0);
}
