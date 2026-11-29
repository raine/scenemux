//! Spike: WKWebView as scenemux's frame renderer.
//!
//! Modes:
//!   stills <scene> <t>...                 2x PNGs, out/<name>/webkit-<t>.png
//!   hashes <scene> --frames n --seed s    one hash per frame, frames in shuffled order
//!   video  <scene> --frames n --workers k encode like src/render.mjs
//!   bench  <scene> --frames n --workers k seek + snapshot + readback, no encode
//!
//! Options:
//!   --start <s> (0)  --frames <n>  --workers <k> (1)  --seed <n>
//!   --host window|offscreen|unparented (offscreen)
//!   --serve file|http|scheme (file)
//!   --cs srgb|screen       colour space of the host window (srgb)
//!   --after 0|1            WKSnapshotConfiguration.afterScreenUpdates (1)
//!   --occlusion 0|1        leave WebKit's window occlusion detection on (0)
//!   --scale <f>            _overrideDeviceScaleFactor (unset)
//!   --depth 8|16           readback bit depth fed to ffmpeg (8)
//!   --out <path>
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::ffi::c_void;
use std::hash::Hasher;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColorSpace, NSEventMask, NSImage,
    NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextGetData, CGBlendMode, CGColorSpace, CGContext, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGInterpolationQuality, kCGColorSpaceSRGB,
};
use objc2_foundation::{
    NSActivityOptions, NSData, NSDate, NSDefaultRunLoopMode, NSError, NSNumber, NSPoint, NSProcessInfo, NSRect,
    NSSize, NSString, NSURL, NSURLResponse,
};
use objc2_web_kit::{
    WKContentWorld, WKSnapshotConfiguration, WKURLSchemeHandler, WKURLSchemeTask, WKWebView, WKWebViewConfiguration,
};

const W: f64 = 1920.0;
const H: f64 = 1080.0;

#[derive(Clone, Debug)]
struct Opts {
    mode: String,
    scene: PathBuf,
    times: Vec<f64>,
    start: f64,
    frames: Option<usize>,
    workers: usize,
    seed: u64,
    host: String,
    serve: String,
    cs: String,
    after: bool,
    occlusion: bool,
    scale: Option<f64>,
    depth: usize,
    out: Option<PathBuf>,
}

fn parse_opts() -> Opts {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| die("usage: webkit-render-spike <stills|hashes|video|bench> <scene> ..."));
    let mut o = Opts {
        mode,
        scene: PathBuf::new(),
        times: vec![],
        start: 0.0,
        frames: None,
        workers: 1,
        seed: 1,
        host: "offscreen".into(),
        serve: "file".into(),
        cs: "srgb".into(),
        after: true,
        occlusion: false,
        scale: None,
        depth: 8,
        out: None,
    };
    let mut pos = vec![];
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| die(&format!("{a} needs a value")));
        match a.as_str() {
            "--start" => o.start = val().parse().unwrap(),
            "--frames" => o.frames = Some(val().parse().unwrap()),
            "--workers" => o.workers = val().parse().unwrap(),
            "--seed" => o.seed = val().parse().unwrap(),
            "--host" => o.host = val(),
            "--serve" => o.serve = val(),
            "--cs" => o.cs = val(),
            "--after" => o.after = val() == "1",
            "--occlusion" => o.occlusion = val() == "1",
            "--scale" => o.scale = Some(val().parse().unwrap()),
            "--depth" => o.depth = val().parse().unwrap(),
            "--out" => o.out = Some(val().into()),
            _ => pos.push(a),
        }
    }
    let scene = pos.first().unwrap_or_else(|| die("no scene"));
    o.scene = std::fs::canonicalize(scene).unwrap_or_else(|e| die(&format!("{scene}: {e}")));
    o.times = pos[1..].iter().map(|s| s.parse().unwrap()).collect();
    o
}

fn die(msg: &str) -> ! {
    eprintln!("webkit-render-spike: {msg}");
    std::process::exit(1)
}

// ---------- Serving ----------

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "otf" => "font/otf",
        "ttf" => "font/ttf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve(root: &Path, url_path: &str) -> Option<PathBuf> {
    let p = percent_decode(url_path.split(['?', '#']).next().unwrap_or(""));
    let full = root.join(p.trim_start_matches('/'));
    let full = std::fs::canonicalize(full).ok()?;
    full.starts_with(root).then_some(full)
}

/// A loopback HTTP/1.0 file server on an ephemeral port. Returns the port.
fn http_server(root: PathBuf) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let root = root.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    return;
                }
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                let mut s = s;
                match resolve(&root, &path).and_then(|f| std::fs::read(&f).ok().map(|b| (f, b))) {
                    Some((f, body)) => {
                        let _ = write!(
                            s,
                            "HTTP/1.0 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                            mime(&f),
                            body.len()
                        );
                        let _ = s.write_all(&body);
                    }
                    None => {
                        eprintln!("http 404 {path}");
                        let _ = s.write_all(b"HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            });
        }
    });
    port
}

define_class!(
    // Serves scenemux://scene/<path> from the scene's directory.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SpikeSceneSchemeHandler"]
    #[ivars = PathBuf]
    struct SchemeHandler;

    unsafe impl NSObjectProtocol for SchemeHandler {}

    unsafe impl WKURLSchemeHandler for SchemeHandler {
        #[unsafe(method(webView:startURLSchemeTask:))]
        fn start(&self, _wv: &WKWebView, task: &ProtocolObject<dyn WKURLSchemeTask>) {
            unsafe {
                let req = task.request();
                let url = req.URL().unwrap();
                let path = url.path().map(|p| p.to_string()).unwrap_or_default();
                match resolve(self.ivars(), &path).and_then(|f| std::fs::read(&f).ok().map(|b| (f, b))) {
                    Some((f, body)) => {
                        let resp = NSURLResponse::initWithURL_MIMEType_expectedContentLength_textEncodingName(
                            NSURLResponse::alloc(),
                            &url,
                            Some(&NSString::from_str(mime(&f))),
                            body.len() as isize,
                            None,
                        );
                        task.didReceiveResponse(&resp);
                        task.didReceiveData(&NSData::with_bytes(&body));
                        task.didFinish();
                    }
                    None => {
                        eprintln!("scheme 404 {path}");
                        let err = NSError::new(-1100, &NSString::from_str("NSURLErrorDomain"));
                        task.didFailWithError(&err);
                    }
                }
            }
        }

        #[unsafe(method(webView:stopURLSchemeTask:))]
        fn stop(&self, _wv: &WKWebView, _task: &ProtocolObject<dyn WKURLSchemeTask>) {}
    }
);

impl SchemeHandler {
    fn new(mtm: MainThreadMarker, root: PathBuf) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(root);
        unsafe { msg_send![super(this), init] }
    }
}

// ---------- Readback and encode ----------

struct SendImg(CFRetained<CGImage>);
unsafe impl Send for SendImg {}

struct Job {
    frame: usize,
    img: SendImg,
}

fn cf_str(s: &objc2_core_foundation::CFString) -> String {
    s.to_string()
}

fn describe(img: &CGImage) -> String {
    let cs = CGImage::color_space(Some(img));
    let name = cs.as_deref().and_then(|c| CGColorSpace::name(Some(c))).map(|n| cf_str(&n));
    format!(
        "{}x{} bpc={} bpp={} bytesPerRow={} bitmapInfo={:#x} colorspace={}",
        CGImage::width(Some(img)),
        CGImage::height(Some(img)),
        CGImage::bits_per_component(Some(img)),
        CGImage::bits_per_pixel(Some(img)),
        CGImage::bytes_per_row(Some(img)),
        CGImage::bitmap_info(Some(img)).0,
        name.unwrap_or_else(|| "(unnamed)".into())
    )
}

/// Draws the image into an sRGB bitmap: RGBA 8-bit, or RGBA 16-bit little
/// endian. ColorSync converts if the source is another colour space; an sRGB
/// source of the same layout is copied.
fn readback(img: &CGImage, depth: usize) -> Vec<u8> {
    let w = CGImage::width(Some(img));
    let h = CGImage::height(Some(img));
    let bpp = depth / 8 * 4;
    let mut buf = vec![0u8; w * h * bpp];
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).unwrap();
    // 16-bit: kCGBitmapByteOrder16Little (0x1000) so ffmpeg reads rgba64le.
    let info = CGImageAlphaInfo::PremultipliedLast.0 | if depth == 16 { 0x1000 } else { 0 };
    let ctx = unsafe {
        CGBitmapContextCreate(buf.as_mut_ptr() as *mut c_void, w, h, depth, w * bpp, Some(&srgb), info)
    }
    .expect("bitmap context");
    CGContext::set_blend_mode(Some(&ctx), CGBlendMode::Copy);
    CGContext::set_interpolation_quality(Some(&ctx), CGInterpolationQuality::None);
    let r = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64));
    CGContext::draw_image(Some(&ctx), r, Some(img));
    let _ = CGBitmapContextGetData(Some(&ctx));
    drop(ctx);
    buf
}

/// The image's own bytes, without drawing (row padding removed).
fn raw_bytes(img: &CGImage) -> Vec<u8> {
    let dp = CGImage::data_provider(Some(img)).unwrap();
    let data = CGDataProvider::data(Some(&dp)).unwrap();
    let bytes = unsafe { data.as_bytes_unchecked() };
    let w = CGImage::width(Some(img));
    let h = CGImage::height(Some(img));
    let row = w * CGImage::bits_per_pixel(Some(img)) / 8;
    let bpr = CGImage::bytes_per_row(Some(img));
    let mut out = Vec::with_capacity(row * h);
    for y in 0..h {
        out.extend_from_slice(&bytes[y * bpr..y * bpr + row]);
    }
    out
}

fn ffmpeg_segment(out: &Path, w: usize, h: usize, fps: f64, depth: usize) -> Child {
    let vf = "format=rgb48le,scale=1920:-2:flags=lanczos+accurate_rnd,\
              scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int:sws_dither=ed,format=yuv420p";
    let size = format!("{w}x{h}");
    let fps = fps.to_string();
    let pix = if depth == 16 { "rgba64le" } else { "rgba" };
    Command::new("ffmpeg")
        .args(["-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", pix, "-s", &size, "-framerate", &fps, "-i", "-"])
        .args(["-vf", vf, "-c:v", "libx264", "-preset", "slow", "-crf", "14", "-tune", "grain"])
        .args(["-x264-params", "aq-mode=3", "-pix_fmt", "yuv420p"])
        .args(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"])
        .arg(out)
        .stdin(Stdio::piped())
        .spawn()
        .expect("ffmpeg")
}

#[derive(Default)]
struct SinkStats {
    readback_ms: f64,
    write_ms: f64,
    n: usize,
}

/// One thread per worker: reads back each frame and encodes, hashes, or saves it.
fn spawn_sink(
    k: usize,
    o: &Opts,
    fps: f64,
    seg: Option<PathBuf>,
) -> (mpsc::SyncSender<Job>, JoinHandle<(SinkStats, Vec<(usize, u64)>)>) {
    let (tx, rx) = mpsc::sync_channel::<Job>(2);
    let o = o.clone();
    let h = std::thread::spawn(move || {
        let mut st = SinkStats::default();
        let mut hashes = vec![];
        let mut ff: Option<Child> = None;
        let mut first = true;
        for job in rx {
            let img = &*job.img.0;
            if first && k == 0 {
                eprintln!("snapshot: {}", describe(img));
                first = false;
            }
            let t0 = Instant::now();
            let buf = readback(img, o.depth);
            st.readback_ms += t0.elapsed().as_secs_f64() * 1e3;
            let t1 = Instant::now();
            match o.mode.as_str() {
                "video" => {
                    let w = CGImage::width(Some(img));
                    let hh = CGImage::height(Some(img));
                    let child = ff.get_or_insert_with(|| ffmpeg_segment(seg.as_ref().unwrap(), w, hh, fps, o.depth));
                    child.stdin.as_mut().unwrap().write_all(&buf).expect("ffmpeg write");
                }
                "hashes" => {
                    let mut hs = DefaultHasher::new();
                    hs.write(&buf);
                    hashes.push((job.frame, hs.finish()));
                }
                "stills" => {
                    let t = o.times[job.frame];
                    let dir = o.out.clone().unwrap();
                    let w = CGImage::width(Some(img)) as u32;
                    let hh = CGImage::height(Some(img)) as u32;
                    let mut raw = raw_bytes(img);
                    // BGRA (premultiplied first, 32-bit little endian) to RGBA.
                    if CGImage::bitmap_info(Some(img)).0 == 0x2002 {
                        raw.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
                    }
                    let same = o.depth == 8 && raw == buf;
                    eprintln!("t={t}: raw image bytes {} the sRGB readback", if same { "equal" } else { "differ from" });
                    let f = std::fs::File::create(dir.join(format!("webkit-{t}.png"))).unwrap();
                    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, hh);
                    enc.set_color(png::ColorType::Rgba);
                    enc.set_depth(if o.depth == 16 { png::BitDepth::Sixteen } else { png::BitDepth::Eight });
                    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
                    let mut wr = enc.write_header().unwrap();
                    if o.depth == 16 {
                        // PNG is big endian.
                        let mut be = buf.clone();
                        be.chunks_exact_mut(2).for_each(|c| c.swap(0, 1));
                        wr.write_image_data(&be).unwrap();
                    } else {
                        wr.write_image_data(&buf).unwrap();
                    }
                }
                _ => {}
            }
            st.write_ms += t1.elapsed().as_secs_f64() * 1e3;
            st.n += 1;
        }
        if let Some(mut c) = ff {
            drop(c.stdin.take());
            let s = c.wait().unwrap();
            assert!(s.success(), "ffmpeg segment {k} failed");
        }
        (st, hashes)
    });
    (tx, h)
}

// ---------- WebKit ----------

struct Worker {
    view: Retained<WKWebView>,
    _window: Option<Retained<NSWindow>>,
    frames: Vec<usize>,
    pos: usize,
    tx: Option<mpsc::SyncSender<Job>>,
    seek_ms: f64,
    snap_ms: f64,
    hand_ms: f64,
    ready: bool,
}

struct State {
    o: Opts,
    fps: f64,
    workers: Vec<Worker>,
    finished: usize,
    meta: Option<(f64, f64, String)>,
    error: Option<String>,
}

type St = Rc<RefCell<State>>;

fn responds(obj: &AnyObject, s: Sel) -> bool {
    unsafe { msg_send![obj, respondsToSelector: s] }
}

fn make_view(mtm: MainThreadMarker, o: &Opts, root: &Path, url: &str) -> (Retained<WKWebView>, Option<Retained<NSWindow>>) {
    unsafe {
        let cfg = WKWebViewConfiguration::new(mtm);
        if o.serve == "scheme" {
            let h = SchemeHandler::new(mtm, root.to_path_buf());
            cfg.setURLSchemeHandler_forURLScheme(Some(ProtocolObject::from_ref(&*h)), &NSString::from_str("scenemux"));
        }
        let prefs = cfg.preferences();
        // Private WKPreferences: keep hidden pages from being throttled.
        macro_rules! pref {
            ($sel:ident, $v:expr) => {
                if responds(&prefs, sel!($sel:)) {
                    let _: () = msg_send![&prefs, $sel: $v];
                } else {
                    eprintln!("WKPreferences lacks {}", stringify!($sel));
                }
            };
        }
        pref!(_setHiddenPageDOMTimerThrottlingEnabled, false);
        pref!(_setHiddenPageDOMTimerThrottlingAutoIncreases, false);
        pref!(_setPageVisibilityBasedProcessSuppressionEnabled, false);
        pref!(_setAllowFileAccessFromFileURLs, true);
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, H));
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &cfg);
        if !o.occlusion {
            let s = sel!(_setWindowOcclusionDetectionEnabled:);
            if responds(&view, s) {
                let _: () = msg_send![&view, _setWindowOcclusionDetectionEnabled: false];
            } else {
                eprintln!("WKWebView lacks _setWindowOcclusionDetectionEnabled:");
            }
        }
        if let Some(scale) = o.scale {
            let _: () = msg_send![&view, _setOverrideDeviceScaleFactor: scale];
        }
        let window = if o.host == "unparented" {
            None
        } else {
            // Borderless; "offscreen" puts it far outside every display.
            let origin = if o.host == "offscreen" { NSPoint::new(-20000.0, -20000.0) } else { NSPoint::new(40.0, 40.0) };
            let w = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(origin, NSSize::new(W, H)),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            w.setReleasedWhenClosed(false);
            if o.cs == "srgb" {
                w.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));
            }
            w.setContentView(Some(&view));
            w.setFrameOrigin(origin);
            w.orderFrontRegardless();
            Some(w)
        };
        let u = NSURL::URLWithString(&NSString::from_str(url)).unwrap();
        if o.serve == "file" {
            let dir = NSURL::fileURLWithPath(&NSString::from_str(root.to_str().unwrap()));
            view.loadFileURL_allowingReadAccessToURL(&u, &dir);
        } else {
            view.loadRequest(&objc2_foundation::NSURLRequest::requestWithURL(&u));
        }
        (view, window)
    }
}

fn js(view: &WKWebView, body: &str, done: impl Fn(Option<Retained<AnyObject>>, Option<String>) + 'static) {
    let mtm = MainThreadMarker::new().unwrap();
    let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
        let res = unsafe { Retained::retain(res) };
        let err = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string() + &format!(" {:?}", e.userInfo()));
        done(res, err)
    });
    unsafe {
        view.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &NSString::from_str(body),
            None,
            None,
            &WKContentWorld::pageWorld(mtm),
            Some(&block),
        );
    }
}

fn poll_ready(st: St, k: usize) {
    let view = st.borrow().workers[k].view.clone();
    let body = "if (document.readyState !== 'complete' || typeof window.seek !== 'function') return null;\
                await window.ready;\
                return [window.DURATION, window.FPS || 60, devicePixelRatio, innerWidth, innerHeight,\
                  document.fonts.status, [...document.fonts].map(f => f.family + ':' + f.status).join(' '), location.href].join('|');";
    let st2 = st.clone();
    js(&view, body, move |res, err| {
        if let Some(e) = err {
            eprintln!("ready poll error: {e}");
        }
        let s = res.and_then(|r| r.downcast::<NSString>().ok()).map(|s| s.to_string());
        match s {
            Some(s) => {
                let p: Vec<&str> = s.split('|').collect();
                let mut b = st2.borrow_mut();
                if b.meta.is_none() {
                    eprintln!("ready: duration={} fps={} dpr={} viewport={}x{} fonts={} [{}] url={}", p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]);
                    b.meta = Some((p[0].parse().unwrap(), p[1].parse().unwrap(), p[2].to_string()));
                }
                b.workers[k].ready = true;
            }
            None => {
                let st3 = st2.clone();
                after(0.05, move || poll_ready(st3.clone(), k));
            }
        }
    });
}

fn after(secs: f64, f: impl Fn() + 'static) {
    let block = RcBlock::new(move |_t: std::ptr::NonNull<objc2_foundation::NSTimer>| f());
    unsafe {
        objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(secs, false, &block);
    }
}

fn step(st: St, k: usize) {
    let (view, t, frame, after_updates) = {
        let mut b = st.borrow_mut();
        let fps = b.fps;
        let start = b.o.start;
        let mode = b.o.mode.clone();
        let times = b.o.times.clone();
        let after_updates = b.o.after;
        let w = &mut b.workers[k];
        if w.pos == w.frames.len() {
            w.tx = None;
            b.finished += 1;
            return;
        }
        let frame = w.frames[w.pos];
        w.pos += 1;
        let t = if mode == "stills" { times[frame] } else { start + frame as f64 / fps };
        (w.view.clone(), t, frame, after_updates)
    };
    let t0 = Instant::now();
    let st2 = st.clone();
    let v2 = view.clone();
    js(&view, &format!("window.seek({t:?})"), move |_, err| {
        if let Some(e) = err {
            st2.borrow_mut().error = Some(format!("seek({t}) failed: {e}"));
            return;
        }
        let t1 = Instant::now();
        let st3 = st2.clone();
        let mtm = MainThreadMarker::new().unwrap();
        let cfg = unsafe { WKSnapshotConfiguration::new(mtm) };
        unsafe {
            cfg.setRect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, H)));
            cfg.setSnapshotWidth(Some(&NSNumber::new_f64(W)));
            cfg.setAfterScreenUpdates(after_updates);
        }
        let block = RcBlock::new(move |img: *mut NSImage, err: *mut NSError| {
            let t2 = Instant::now();
            let Some(img) = (unsafe { img.as_ref() }) else {
                let e = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string());
                st3.borrow_mut().error = Some(format!("snapshot at {t} failed: {e:?}"));
                return;
            };
            let cg = unsafe { img.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }.unwrap();
            let tx = {
                let mut b = st3.borrow_mut();
                let w = &mut b.workers[k];
                w.seek_ms += (t1 - t0).as_secs_f64() * 1e3;
                w.snap_ms += (t2 - t1).as_secs_f64() * 1e3;
                w.tx.clone().unwrap()
            };
            tx.send(Job { frame, img: SendImg(unsafe { CFRetained::retain(std::ptr::NonNull::from(&*cg)) }) }).unwrap();
            st3.borrow_mut().workers[k].hand_ms += t2.elapsed().as_secs_f64() * 1e3;
            step(st3.clone(), k);
        });
        unsafe { v2.takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block) };
    });
}

/// Runs the AppKit event loop until `done` returns true.
fn run_until(app: &NSApplication, st: &St, done: impl Fn(&State) -> bool) {
    loop {
        {
            let b = st.borrow();
            if let Some(e) = &b.error {
                die(e);
            }
            if done(&b) {
                return;
            }
        }
        unsafe {
            let date = NSDate::dateWithTimeIntervalSinceNow(0.25);
            if let Some(ev) =
                app.nextEventMatchingMask_untilDate_inMode_dequeue(NSEventMask::Any, Some(&date), NSDefaultRunLoopMode, true)
            {
                app.sendEvent(&ev);
            }
        }
    }
}

fn shuffle(v: &mut [usize], seed: u64) {
    let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    for i in (1..v.len()).rev() {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let j = ((s >> 33) as usize) % (i + 1);
        v.swap(i, j);
    }
}

fn webcontent_procs() -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg("ps -A -o pid,pcpu,rss,comm | grep -E 'WebKit\\.(WebContent|GPU|Networking)' | grep -v grep")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn main() {
    let o = parse_opts();
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    // Keep App Nap away from this process.
    let _activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical,
        &NSString::from_str("rendering frames"),
    );

    let root = o.scene.parent().unwrap().to_path_buf();
    let name = o.scene.file_name().unwrap().to_str().unwrap().to_string();
    let url = match o.serve.as_str() {
        "file" => NSURL::fileURLWithPath(&NSString::from_str(o.scene.to_str().unwrap())).absoluteString().unwrap().to_string(),
        "http" => format!("http://127.0.0.1:{}/{name}", http_server(root.clone())),
        "scheme" => format!("scenemux://scene/{name}"),
        s => die(&format!("unknown --serve {s}")),
    };

    let t_open = Instant::now();
    let n = if o.mode == "stills" { 1 } else { o.workers };
    let workers = (0..n)
        .map(|_| {
            let (view, window) = make_view(mtm, &o, &root, &url);
            Worker { view, _window: window, frames: vec![], pos: 0, tx: None, seek_ms: 0.0, snap_ms: 0.0, hand_ms: 0.0, ready: false }
        })
        .collect();
    let st: St = Rc::new(RefCell::new(State { o: o.clone(), fps: 60.0, workers, finished: 0, meta: None, error: None }));
    for k in 0..n {
        poll_ready(st.clone(), k);
    }
    run_until(&app, &st, |b| b.workers.iter().all(|w| w.ready));
    let open_ms = t_open.elapsed().as_secs_f64() * 1e3;
    let (duration, fps, _) = st.borrow().meta.clone().unwrap();
    st.borrow_mut().fps = fps;

    let scene_stem = name.trim_end_matches(".html").to_string();
    let out_dir = o.out.clone().unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("out").join(o.scene.parent().unwrap().file_name().unwrap())
    });
    std::fs::create_dir_all(if o.mode == "video" { out_dir.parent().unwrap().to_path_buf() } else { out_dir.clone() }).unwrap();
    let mut o2 = o.clone();
    o2.out = Some(out_dir.clone());

    // Frame lists: contiguous chunks per worker like render.mjs; hashes shuffles each chunk.
    let total = if o.mode == "stills" { o.times.len() } else { o.frames.unwrap_or(((duration - o.start) * fps).round() as usize) };
    let per = total.div_ceil(n);
    let video_out = if o.mode == "video" { Some(o.out.clone().unwrap_or_else(|| out_dir.with_extension("mp4"))) } else { None };
    let segs: Vec<PathBuf> = (0..n)
        .map(|k| {
            let v = video_out.as_ref().map(|p| p.with_file_name(format!(".{scene_stem}-wk-seg{k}.mp4")));
            v.unwrap_or_default()
        })
        .collect();
    let mut sinks = vec![];
    for k in 0..n {
        let mut frames: Vec<usize> = (k * per..((k + 1) * per).min(total)).collect();
        if o.mode == "hashes" {
            shuffle(&mut frames, o.seed.wrapping_add(k as u64 * 7919));
        }
        let (tx, h) = spawn_sink(k, &o2, fps, video_out.as_ref().map(|_| segs[k].clone()));
        let mut b = st.borrow_mut();
        b.workers[k].frames = frames;
        b.workers[k].tx = Some(tx);
        sinks.push(h);
    }

    let t_start = Instant::now();
    for k in 0..n {
        step(st.clone(), k);
    }
    let procs = std::cell::Cell::new(String::new());
    let sampled = std::cell::Cell::new(false);
    run_until(&app, &st, |b| {
        if !sampled.get() && t_start.elapsed().as_secs_f64() > 2.0 {
            procs.set(webcontent_procs());
            sampled.set(true);
        }
        b.finished == n
    });
    let capture_ms = t_start.elapsed().as_secs_f64() * 1e3;
    let mut all_hashes = vec![];
    let mut sink = SinkStats::default();
    for h in sinks {
        let (s, hs) = h.join().unwrap();
        sink.readback_ms += s.readback_ms;
        sink.write_ms += s.write_ms;
        sink.n += s.n;
        all_hashes.extend(hs);
    }
    let encoded_ms = t_start.elapsed().as_secs_f64() * 1e3;

    if let Some(out) = &video_out {
        let list = out.with_file_name(format!(".{scene_stem}-wk-segs.txt"));
        std::fs::write(&list, segs.iter().map(|s| format!("file '{}'", s.file_name().unwrap().to_str().unwrap())).collect::<Vec<_>>().join("\n")).unwrap();
        let ok = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
            .arg(&list)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(out)
            .status()
            .unwrap()
            .success();
        assert!(ok, "concat failed");
        for f in segs.iter().chain([&list]) {
            let _ = std::fs::remove_file(f);
        }
        println!("{}", out.display());
    }
    if o.mode == "hashes" {
        all_hashes.sort();
        let text: String = all_hashes.iter().map(|(f, h)| format!("{f} {h:016x}\n")).collect();
        let f = out_dir.join(format!("hashes-seed{}-w{}.txt", o.seed, n));
        std::fs::write(&f, text).unwrap();
        println!("{}", f.display());
    }

    let total_ms = t_open.elapsed().as_secs_f64() * 1e3;
    let b = st.borrow();
    let nf = total as f64;
    let sum = |f: fn(&Worker) -> f64| b.workers.iter().map(f).sum::<f64>() / nf;
    eprintln!(
        "frames={total} workers={n} host={} serve={} after={} open={open_ms:.0}ms capture={capture_ms:.0}ms ({:.1} ms/frame wall) \
         done={encoded_ms:.0}ms total={total_ms:.0}ms | per frame per worker: seek={:.1} snapshot={:.1} handoff={:.1} readback={:.1} sink={:.1}",
        o.host,
        o.serve,
        o.after,
        capture_ms / nf,
        sum(|w| w.seek_ms),
        sum(|w| w.snap_ms),
        sum(|w| w.hand_ms),
        sink.readback_ms / nf,
        sink.write_ms / nf
    );
    eprintln!("WebKit processes (sampled 2s into capture):\n{}", procs.take());
}
