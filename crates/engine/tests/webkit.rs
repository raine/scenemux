//! Tests that render with WebKit.
//!
//! WebKit needs the process's main thread, and libtest runs tests on worker
//! threads, so this file has its own `main` (`harness = false`) and runs the
//! tests one after another. They need a macOS GUI login session; a locked
//! screen is fine. Over SSH without a login session, set
//! `SCENEMUX_SKIP_WEBKIT=1` to skip them.
//!
//! Golden frames live in `tests/goldens/`. After an intended rendering
//! change, look at the new frames and rewrite them with
//! `SCENEMUX_UPDATE_GOLDENS=1 cargo test -p engine --test webkit`
//! (and optionally `oxipng -o 4 --strip safe tests/goldens/*.png`).
//! On a mismatch, the rendered frame and a difference image are written to
//! `target/golden-diffs/`.

use std::hash::Hasher;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use engine::exec::{CancelToken, Cancelled};
use engine::imaging::Rect;
use engine::render::{self, Backend, Frame, FrameWriter, Renderer, Sink, Timeouts};
use engine::scene;
use engine::server::SceneServer;
use engine::stills::{RenderOptions, Shot};
use engine::video::VideoOptions;
use engine::webkit::WebKit;

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo() -> PathBuf {
    manifest().join("../..").canonicalize().unwrap()
}

fn template_scene() -> PathBuf {
    repo().join("template/scene.html")
}

fn fixture_scene() -> PathBuf {
    manifest().join("tests/fixtures/scene/scene.html")
}

/// The fixtures copied to a temp dir, served from the copy's root (it's
/// outside any repository, so the root is given explicitly).
struct FixtureCopy {
    _dir: tempfile::TempDir,
    root: PathBuf,
    scene: PathBuf,
}

fn fixture_copy() -> FixtureCopy {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("fixtures");
    for sub in ["scene", "mock"] {
        std::fs::create_dir_all(root.join(sub)).unwrap();
        for e in std::fs::read_dir(manifest().join("tests/fixtures").join(sub)).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_file() {
                std::fs::copy(e.path(), root.join(sub).join(e.file_name())).unwrap();
            }
        }
    }
    let scene = root.join("scene/scene.html");
    FixtureCopy {
        _dir: dir,
        root,
        scene,
    }
}

fn opts(root: &Path) -> RenderOptions {
    RenderOptions {
        root: Some(root.to_path_buf()),
        ..Default::default()
    }
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|d| {
            d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

// ---------- Golden frames ----------

/// How far a frame may drift from its golden: WebKit or font updates move
/// glyph antialiasing slightly, while a layout, font or colour regression
/// moves much more.
const MAX_MEAN_DIFF: f64 = 0.5;
const MAX_FAR_PIXELS: f64 = 0.002;
const FAR: u8 = 24;

fn compare(name: &str, got: &Path, golden: &Path) {
    if std::env::var_os("SCENEMUX_UPDATE_GOLDENS").is_some() {
        // Frames are opaque, so RGB at best compression keeps the repository
        // small (oxipng shrinks them further).
        use image::ImageEncoder;
        let rgb = image::open(got).unwrap().to_rgb8();
        let f = std::fs::File::create(golden).unwrap();
        image::codecs::png::PngEncoder::new_with_quality(
            std::io::BufWriter::new(f),
            image::codecs::png::CompressionType::Best,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(
            &rgb,
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
        eprintln!("    updated {}", golden.display());
        return;
    }
    let a = image::open(got).unwrap().to_rgba8();
    let b = image::open(golden)
        .unwrap_or_else(|e| {
            panic!(
                "{}: {e} (run with SCENEMUX_UPDATE_GOLDENS=1 to create it)",
                golden.display()
            )
        })
        .to_rgba8();
    assert_eq!(a.dimensions(), b.dimensions(), "{name}: size");
    let mut sum = 0u64;
    let mut far = 0usize;
    let mut diff = image::RgbaImage::new(a.width(), a.height());
    for ((pa, pb), pd) in a.pixels().zip(b.pixels()).zip(diff.pixels_mut()) {
        let d: Vec<u8> = (0..4).map(|i| pa.0[i].abs_diff(pb.0[i])).collect();
        sum += d.iter().map(|&x| x as u64).sum::<u64>();
        let m = *d.iter().max().unwrap();
        if m > FAR {
            far += 1;
        }
        let v = m.saturating_mul(4);
        *pd = image::Rgba([v, v, v, 255]);
    }
    let n = (a.width() * a.height()) as f64;
    let mean = sum as f64 / (n * 4.0);
    let far_frac = far as f64 / n;
    eprintln!(
        "    {name}: mean diff {mean:.3}, {:.3}% pixels off by more than {FAR}",
        far_frac * 100.0
    );
    if mean > MAX_MEAN_DIFF || far_frac > MAX_FAR_PIXELS {
        let out = repo().join("target/golden-diffs");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::copy(got, out.join(format!("{name}.png"))).unwrap();
        diff.save(out.join(format!("{name}-diff.png"))).unwrap();
        panic!(
            "{name} differs from {}: see {}",
            golden.display(),
            out.display()
        );
    }
}

fn golden_frames(wk: &WebKit) {
    let goldens = manifest().join("tests/goldens");
    // The template, copied out of the repository so its stills land in a
    // temp dir.
    let d = tempfile::tempdir().unwrap();
    let tpl = d.path().join("scene.html");
    std::fs::copy(template_scene(), &tpl).unwrap();
    // Mid camera move with typing, and the result card after the move.
    let times = [1.2, 5.0];
    let files = engine::stills::stills(
        wk,
        &tpl,
        &times,
        &RenderOptions::default(),
        &CancelToken::new(),
    )
    .unwrap();
    for (t, f) in times.iter().zip(&files) {
        assert!(f.ends_with(format!("out/still-{t}.png")), "{}", f.display());
        compare(
            &format!("template-{t}"),
            f,
            &goldens.join(format!("template-{t}.png")),
        );
    }
    let fx = fixture_copy();
    let times = [0.5, 1.3];
    let files = engine::stills::stills(wk, &fx.scene, &times, &opts(&fx.root), &CancelToken::new())
        .unwrap();
    for (t, f) in times.iter().zip(&files) {
        compare(
            &format!("fixture-{t}"),
            f,
            &goldens.join(format!("fixture-{t}.png")),
        );
    }
}

// ---------- Determinism ----------

struct Hashes(Arc<Mutex<Vec<(usize, u64)>>>);

impl FrameWriter for Hashes {
    fn write(&mut self, index: usize, frame: Frame) -> Result<()> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        h.write(&frame.rgba);
        self.0.lock().unwrap().push((index, h.finish()));
        Ok(())
    }
    fn finish(self) -> Result<()> {
        Ok(())
    }
}

/// Hashes of frames at `times`, drawn in each worker's given order.
fn hash_frames(wk: &WebKit, scene_file: &Path, times: &[f64], order: Vec<Vec<usize>>) -> Vec<u64> {
    // In place, with the default root: the repository.
    let served = scene::served(scene_file, None).unwrap();
    let server = SceneServer::start(&served.root).unwrap();
    let load = server.begin_load();
    let url = server.url(load, &served.scene).unwrap();
    let mut rs = (0..order.len())
        .map(|_| wk.renderer().unwrap())
        .collect::<Vec<_>>();
    let out = Arc::new(Mutex::new(vec![]));
    let sinks: Vec<Sink<<<WebKit as Backend>::Renderer as Renderer>::Capture>> = (0..order.len())
        .map(|k| Sink::spawn(&format!("hash-{k}"), Hashes(out.clone())).unwrap())
        .collect();
    let jobs: Vec<render::Jobs> = order
        .iter()
        .map(|o| o.iter().map(|&i| (i, times[i])).collect())
        .collect();
    let cancel = CancelToken::new();
    let r = wk.block_on(&cancel, async {
        render::open_all(&mut rs, &url, Timeouts::default()).await?;
        render::capture_all(&mut rs, jobs, &sinks, Timeouts::default(), &|| {}).await
    });
    render::finish(r, sinks).unwrap();
    // Everything the scene loaded came from the repository and was recorded.
    let files = server.files(load).unwrap();
    assert!(files.missing.is_empty(), "{:?}", files.missing);
    assert!(files.files.contains(&served.scene));
    let mut v = out.lock().unwrap().clone();
    v.sort();
    assert_eq!(v.len(), times.len());
    v.into_iter().map(|(_, h)| h).collect()
}

fn shuffled(n: usize, seed: u64) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    let mut s = seed;
    for i in (1..n).rev() {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        v.swap(i, ((s >> 33) as usize) % (i + 1));
    }
    v
}

fn out_of_order_determinism(wk: &WebKit) {
    for (scene_file, step, n) in [(template_scene(), 0.15, 50), (fixture_scene(), 0.05, 40)] {
        let times: Vec<f64> = (0..n).map(|i| i as f64 * step).collect();
        let ordered = hash_frames(wk, &scene_file, &times, vec![(0..n).collect()]);
        // Shuffled, dealt round-robin over three pages.
        let mut three = vec![vec![], vec![], vec![]];
        for (k, i) in shuffled(n, 7).into_iter().enumerate() {
            three[k % 3].push(i);
        }
        let mixed = hash_frames(wk, &scene_file, &times, three);
        let differing: Vec<f64> = (0..n)
            .filter(|&i| ordered[i] != mixed[i])
            .map(|i| times[i])
            .collect();
        assert!(
            differing.is_empty(),
            "{}: frames at {differing:?} depend on order",
            scene_file.display()
        );
        // Sanity: the frames aren't all the same picture.
        let distinct: std::collections::HashSet<_> = ordered.iter().collect();
        assert!(
            distinct.len() > n / 2,
            "{}: only {} distinct frames",
            scene_file.display(),
            distinct.len()
        );
    }
}

// ---------- Video ----------

fn ffprobe(file: &Path) -> serde_json::Value {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(file)
        .output()
        .expect("ffprobe");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    v["streams"][0].clone()
}

fn video_ffprobe(wk: &WebKit) {
    let fx = fixture_copy();
    let o = VideoOptions {
        render: opts(&fx.root),
        ..Default::default()
    };
    let progress = Mutex::new(vec![]);
    let out = engine::video::video(wk, &fx.scene, &o, &CancelToken::new(), &|done, total| {
        progress.lock().unwrap().push((done, total))
    })
    .unwrap();
    assert_eq!(out, fx.root.join("scene/out/scene.mp4"));
    let s = ffprobe(&out);
    // The scene's DURATION (2s) at its FPS (30).
    assert_eq!(s["codec_name"], "h264");
    assert_eq!(s["pix_fmt"], "yuv420p");
    assert_eq!(
        (s["width"].as_u64(), s["height"].as_u64()),
        (Some(1920), Some(1080))
    );
    assert_eq!(s["nb_read_frames"], "60");
    assert_eq!(s["r_frame_rate"], "30/1");
    assert_eq!(s["color_space"], "bt709");
    assert_eq!(s["color_primaries"], "bt709");
    assert_eq!(s["color_transfer"], "bt709");
    assert_eq!(s["color_range"], "tv");
    let p = progress.lock().unwrap();
    assert_eq!(p.len(), 60);
    assert_eq!(*p.last().unwrap(), (60, 60));
    // No segments or temporary files left beside it.
    assert_eq!(files_in(&fx.root.join("scene/out")), ["scene.mp4"]);
}

fn video_edge_cases(wk: &WebKit) {
    let fx = fixture_copy();
    let out_dir = fx.root.join("scene/out");
    let cancel = CancelToken::new();
    let run = |o: VideoOptions| {
        engine::video::video(
            wk,
            &fx.scene,
            &VideoOptions {
                render: opts(&fx.root),
                ..o
            },
            &cancel,
            &|_, _| {},
        )
    };

    // Fewer frames than workers.
    let out = run(VideoOptions {
        frames: Some(3),
        workers: Some(8),
        name: Some("few".into()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(ffprobe(&out)["nb_read_frames"], "3");

    // A range past the scene's end.
    let err = run(VideoOptions {
        start: Some(2.0),
        ..Default::default()
    })
    .unwrap_err();
    assert!(err.to_string().contains("past the scene's end"), "{err:#}");

    // ffmpeg exits at once: the error carries its output, and nothing is left.
    let err = run(VideoOptions {
        frames: Some(20),
        vf: Some("nosuchfilter".into()),
        name: Some("bad".into()),
        ..Default::default()
    })
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("ffmpeg segment") && msg.contains("nosuchfilter"),
        "{msg}"
    );
    assert_eq!(files_in(&out_dir), ["few.mp4"]);

    // A previous output isn't replaced by a failed render.
    std::fs::write(out_dir.join("bad.mp4"), "previous").unwrap();
    assert!(
        run(VideoOptions {
            frames: Some(5),
            vf: Some("nosuchfilter".into()),
            name: Some("bad".into()),
            ..Default::default()
        })
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(out_dir.join("bad.mp4")).unwrap(),
        "previous"
    );

    // Cancelled mid-render: an error, ffmpeg gone, nothing left.
    let cancel2 = CancelToken::new();
    let c = cancel2.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        c.cancel();
    });
    let started = Instant::now();
    let o = VideoOptions {
        frames: Some(100_000),
        name: Some("long".into()),
        render: opts(&fx.root),
        ..Default::default()
    };
    let err = engine::video::video(wk, &fx.scene, &o, &cancel2, &|_, _| {}).unwrap_err();
    t.join().unwrap();
    assert!(err.downcast_ref::<Cancelled>().is_some(), "{err:#}");
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(files_in(&out_dir), ["bad.mp4", "few.mp4"]);

    // A frame that takes too long times out.
    let slow = fx.root.join("scene/slow.html");
    std::fs::write(&slow, "<script>window.DURATION=1; window.seek=(t)=>new Promise((r)=>setTimeout(r, t > 0.5 ? 60000 : 0))</script>")
        .unwrap();
    let o = VideoOptions {
        render: RenderOptions {
            root: Some(fx.root.clone()),
            timeouts: Timeouts {
                open: Duration::from_secs(30),
                frame: Duration::from_secs(1),
            },
        },
        ..Default::default()
    };
    let err = engine::video::video(wk, &slow, &o, &cancel, &|_, _| {}).unwrap_err();
    assert!(format!("{err:#}").contains("timed out"), "{err:#}");
    assert!(!out_dir.join("slow.mp4").exists());

    // A scene that isn't one.
    let not = fx.root.join("scene/not.html");
    std::fs::write(&not, "<p>no seek here</p>").unwrap();
    let err = engine::stills::stills(wk, &not, &[0.0], &opts(&fx.root), &cancel).unwrap_err();
    assert!(
        err.to_string().contains("doesn't define window.seek"),
        "{err:#}"
    );
}

fn shots(wk: &WebKit) {
    let fx = fixture_copy();
    let cancel = CancelToken::new();
    let rect = Rect {
        x: 200.0,
        y: 240.0,
        w: 300.0,
        h: 100.0,
    };
    let marked = fx.root.join("marked.png");
    let shot = Shot {
        t: 1.0,
        out: marked.clone(),
        rect: Some(rect),
        crop: false,
        max_edge: None,
    };
    engine::stills::shot(wk, &fx.scene, &shot, &opts(&fx.root), &cancel).unwrap();
    let img = image::open(&marked).unwrap().to_rgba8();
    assert_eq!(img.dimensions(), (1920, 1080));
    assert_eq!(img.get_pixel(350, 240).0[..3], engine::imaging::MARK);

    let cropped = fx.root.join("crop.png");
    let shot = Shot {
        t: 1.0,
        out: cropped.clone(),
        rect: Some(rect),
        crop: true,
        max_edge: None,
    };
    engine::stills::shot(wk, &fx.scene, &shot, &opts(&fx.root), &cancel).unwrap();
    assert_eq!(
        image::open(&cropped).unwrap().to_rgba8().dimensions(),
        (600, 200)
    );

    let capped = fx.root.join("capped.png");
    let shot = Shot {
        t: 1.0,
        out: capped.clone(),
        rect: Some(rect),
        crop: true,
        max_edge: Some(300),
    };
    engine::stills::shot(wk, &fx.scene, &shot, &opts(&fx.root), &cancel).unwrap();
    assert_eq!(
        image::open(&capped).unwrap().to_rgba8().dimensions(),
        (300, 100)
    );
}

// ---------- Build ----------

fn build_opens_offline(wk: &WebKit) {
    let fx = fixture_copy();
    let built = engine::build::build(&fx.scene, &Default::default()).unwrap();
    let html = std::fs::read_to_string(&built.out).unwrap();
    // No local references left: everything the fixture links is inlined.
    assert!(engine::build::asset_regex().find(&html).unwrap().is_none());
    assert!(!html.contains("../mock"));
    assert!(
        !html.contains("http://") && !html.contains("https://"),
        "the fixture links nothing remote"
    );

    // Opened from disk with read access to its own directory only, so the
    // fixture's files can't be reached: the scene must play from the file.
    let out_dir = built.out.parent().unwrap();
    let r = wk.renderer().unwrap();
    let check = r#"
const f = document.getElementById('frame'), w = f?.contentWindow;
if (!w || typeof w.seek !== 'function') return null;
await w.ready;
await new Promise((r) => setTimeout(r, 100));
const d = w.document, logo = d.getElementById('logo');
return JSON.stringify({
  error: document.getElementById('err').style.display === 'block' ? document.getElementById('err').textContent : null,
  title: document.title,
  fonts: [...d.fonts].map((x) => `${x.family}:${x.status}`),
  logo: logo.complete && logo.naturalWidth > 0,
  badge: getComputedStyle(d.getElementById('badge')).backgroundImage.startsWith('url("data:image/svg+xml;base64,'),
  chapters: document.querySelectorAll('#rail .ch').length,
});"#;
    let cancel = CancelToken::new();
    let s = wk
        .block_on(&cancel, async {
            r.load_file(&built.out, out_dir);
            engine::exec::timeout("opening the build", Duration::from_secs(30), async {
                r.wait_for(check).await
            })
            .await
        })
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&s).unwrap();
    assert_eq!(v["error"], serde_json::Value::Null, "{v}");
    assert_eq!(v["title"], "Fixture");
    assert_eq!(
        v["fonts"],
        serde_json::json!(["Fixture Pixel:loaded"]),
        "{v}"
    );
    assert_eq!(v["logo"], true, "{v}");
    assert_eq!(v["badge"], true, "{v}");
    assert_eq!(v["chapters"], 2, "{v}");
}

// ---------- Runner ----------

type Test = (&'static str, fn(&WebKit));

const TESTS: &[Test] = &[
    ("golden_frames", golden_frames),
    ("out_of_order_determinism", out_of_order_determinism),
    ("video_ffprobe", video_ffprobe),
    ("video_edge_cases", video_edge_cases),
    ("shots", shots),
    ("build_opens_offline", build_opens_offline),
];

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        for (name, _) in TESTS {
            println!("{name}: test");
        }
        return std::process::ExitCode::SUCCESS;
    }
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let exact = args.iter().any(|a| a == "--exact");
    let selected: Vec<&Test> = TESTS
        .iter()
        .filter(|(name, _)| {
            filters.is_empty()
                || filters.iter().any(|f| {
                    if exact {
                        *name == f.as_str()
                    } else {
                        name.contains(f.as_str())
                    }
                })
        })
        .collect();
    if std::env::var_os("SCENEMUX_SKIP_WEBKIT").is_some() {
        println!(
            "\nrunning 0 tests (SCENEMUX_SKIP_WEBKIT is set; {} WebKit tests skipped)\n",
            selected.len()
        );
        return std::process::ExitCode::SUCCESS;
    }
    let wk = WebKit::new().expect("WebKit");
    println!("\nrunning {} tests", selected.len());
    let mut failed = vec![];
    for (name, f) in &selected {
        let t0 = Instant::now();
        let ok = std::panic::catch_unwind(AssertUnwindSafe(|| f(&wk))).is_ok();
        println!(
            "test {name} ... {} ({:.1}s)",
            if ok { "ok" } else { "FAILED" },
            t0.elapsed().as_secs_f64()
        );
        if !ok {
            failed.push(*name);
        }
    }
    let passed = selected.len() - failed.len();
    println!(
        "\ntest result: {}. {passed} passed; {} failed\n",
        if failed.is_empty() { "ok" } else { "FAILED" },
        failed.len()
    );
    if failed.is_empty() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
