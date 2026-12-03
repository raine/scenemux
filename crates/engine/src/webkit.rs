//! The WebKit renderer: one unparented `WKWebView` per worker.
//!
//! Needs the process's main thread and a GUI login session: it runs an
//! `NSApplication` with the accessory policy (no Dock icon) and pumps its
//! event loop while waiting, since WebKit delivers completions there. The
//! screen may be locked.
//!
//! Each frame is `callAsyncJavaScript("await seek(t)")` then
//! `takeSnapshotWithConfiguration`, which repaints the page in software at
//! the forced device scale of 2. The snapshot is an sRGB `CGImage`; it's
//! drawn into an sRGB bitmap on a sink thread ([`Snapshot::read`]), which
//! copies the bytes unchanged and would convert any other colour space.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventMask, NSEventModifierFlags,
    NSEventType, NSImage,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBlendMode, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGInterpolationQuality, kCGColorSpaceSRGB,
};
use objc2_foundation::{
    NSActivityOptions, NSDate, NSDefaultRunLoopMode, NSError, NSNumber, NSPoint, NSProcessInfo,
    NSRect, NSSize, NSString, NSURL, NSURLRequest,
};
use objc2_web_kit::{
    WKContentWorld, WKScriptMessage, WKScriptMessageHandler, WKSnapshotConfiguration,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};

use crate::exec::{self, CancelToken};
use crate::render::{Backend, Captured, Frame, HEIGHT, Renderer, SCALE, SceneMeta, WIDTH};

/// Receives the page's console errors and uncaught exceptions.
pub type Logger = Rc<dyn Fn(&str)>;

/// The WebKit backend. Create it once, on the main thread.
pub struct WebKit {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    _activity: Retained<ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
    logger: Logger,
}

impl WebKit {
    /// Starts the accessory `NSApplication`. Page errors go to stderr, each
    /// distinct message once.
    pub fn new() -> Result<Self> {
        let seen = RefCell::new(HashSet::new());
        Self::with_logger(Rc::new(move |msg: &str| {
            if seen.borrow_mut().insert(msg.to_string()) {
                eprintln!("{msg}");
            }
        }))
    }

    pub fn with_logger(logger: Logger) -> Result<Self> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| anyhow!("WebKit rendering must run on the main thread"))?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
        // Keep App Nap and timer coalescing away while rendering.
        let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical,
            &NSString::from_str("rendering frames"),
        );
        Ok(Self {
            mtm,
            app,
            _activity: activity,
            logger,
        })
    }

    /// Processes events until `until`, or until a completion arrives.
    fn wait(&self, until: Instant) {
        let secs = until
            .saturating_duration_since(Instant::now())
            .as_secs_f64();
        let date = NSDate::dateWithTimeIntervalSinceNow(secs);
        let ev = unsafe {
            self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&date),
                NSDefaultRunLoopMode,
                true,
            )
        };
        WAKE_POSTED.with(|w| w.set(false));
        if let Some(ev) = ev
            && !(ev.r#type() == NSEventType::ApplicationDefined && ev.subtype().0 == WAKE_SUBTYPE)
        {
            self.app.sendEvent(&ev);
        }
    }
}

impl Backend for WebKit {
    type Renderer = WebKitRenderer;

    fn renderer(&self) -> Result<WebKitRenderer> {
        WebKitRenderer::new(self.mtm, self.logger.clone())
    }

    fn block_on<T>(&self, cancel: &CancelToken, fut: impl Future<Output = Result<T>>) -> Result<T> {
        exec::block_on(cancel, |until| self.wait(until), fut)
    }
}

const WAKE_SUBTYPE: i16 = 0x5c5c;

thread_local! {
    static WAKE_POSTED: Cell<bool> = const { Cell::new(false) };
}

/// Makes the event wait return so the executor polls: posted after every
/// completion, at most one in the queue.
fn wake(mtm: MainThreadMarker) {
    if WAKE_POSTED.with(|w| w.replace(true)) {
        return;
    }
    let ev = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        WAKE_SUBTYPE,
        0,
        0,
    );
    if let Some(ev) = ev {
        NSApplication::sharedApplication(mtm).postEvent_atStart(&ev, false);
    }
}

/// A value set by a completion handler and awaited by a future.
struct Slot<T>(Rc<RefCell<Option<T>>>);

impl<T> Clone for Slot<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Slot<T> {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(None)))
    }
    fn set(&self, mtm: MainThreadMarker, v: T) {
        *self.0.borrow_mut() = Some(v);
        wake(mtm);
    }
    async fn get(&self) -> T {
        std::future::poll_fn(|_| match self.0.borrow_mut().take() {
            Some(v) => std::task::Poll::Ready(v),
            None => std::task::Poll::Pending,
        })
        .await
    }
}

// Forwards the page's errors to Rust. Injected at document start in every
// frame.
const ERROR_SCRIPT: &str = r#"(() => {
  const post = (msg) => { try { window.webkit.messageHandlers.scenemux.postMessage(String(msg)); } catch {} };
  addEventListener('error', (e) => post(`pageerror: ${e.message}${e.filename ? ` (${e.filename}:${e.lineno})` : ''}`));
  addEventListener('unhandledrejection', (e) => post(`pageerror: ${e.reason?.message ?? e.reason}`));
  const error = console.error;
  console.error = function (...args) { post(`page: ${args.map(String).join(' ')}`); return error.apply(this, args); };
})();"#;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ScenemuxPageErrorHandler"]
    #[ivars = Logger]
    struct ErrorHandler;

    unsafe impl NSObjectProtocol for ErrorHandler {}

    unsafe impl WKScriptMessageHandler for ErrorHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            let body = unsafe { message.body() };
            if let Ok(s) = body.downcast::<NSString>() {
                (self.ivars())(&s.to_string());
            }
        }
    }
);

impl ErrorHandler {
    fn new(mtm: MainThreadMarker, logger: Logger) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(logger);
        unsafe { msg_send![super(this), init] }
    }
}

fn responds(obj: &AnyObject, s: Sel) -> bool {
    unsafe { msg_send![obj, respondsToSelector: s] }
}

/// One page: an unparented `WKWebView` at 1920×1080 CSS pixels.
pub struct WebKitRenderer {
    mtm: MainThreadMarker,
    view: Retained<WKWebView>,
}

impl WebKitRenderer {
    fn new(mtm: MainThreadMarker, logger: Logger) -> Result<Self> {
        unsafe {
            let cfg = WKWebViewConfiguration::new(mtm);
            // Nothing persists between renders: no cache, storage or cookies.
            cfg.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
            let ucc = cfg.userContentController();
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(ERROR_SCRIPT),
                WKUserScriptInjectionTime::AtDocumentStart,
                false,
            );
            ucc.addUserScript(&script);
            let handler = ErrorHandler::new(mtm, logger);
            ucc.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*handler),
                &NSString::from_str("scenemux"),
            );

            // Private preferences that keep a page nobody sees from being
            // throttled. All exist on current macOS; a missing one is skipped.
            let prefs = cfg.preferences();
            macro_rules! off {
                ($sel:ident, $name:literal) => {
                    if responds(&prefs, sel!($sel:)) {
                        let _: () = msg_send![&prefs, $sel: false];
                    } else {
                        eprintln!("scenemux: WebKit has no switch for {}", $name);
                    }
                };
            }
            off!(
                _setHiddenPageDOMTimerThrottlingEnabled,
                "hidden page timer throttling"
            );
            off!(
                _setHiddenPageDOMTimerThrottlingAutoIncreases,
                "hidden page timer throttling increases"
            );
            off!(
                _setPageVisibilityBasedProcessSuppressionEnabled,
                "process suppression"
            );
            let frame = NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(WIDTH as f64, HEIGHT as f64),
            );
            let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &cfg);
            if responds(&view, sel!(_setWindowOcclusionDetectionEnabled:)) {
                let _: () = msg_send![&view, _setWindowOcclusionDetectionEnabled: false];
            }
            // An unparented view takes the main screen's scale; a 1x display
            // would halve the output.
            if !responds(&view, sel!(_setOverrideDeviceScaleFactor:)) {
                bail!("this WebKit can't force the device scale factor");
            }
            let _: () = msg_send![&view, _setOverrideDeviceScaleFactor: SCALE as f64];
            Ok(Self { mtm, view })
        }
    }

    /// Runs `body` as an async function in the page and returns its result
    /// if it's a string.
    pub async fn call(&self, body: &str) -> Result<Option<String>> {
        let slot: Slot<std::result::Result<Option<String>, String>> = Slot::new();
        let s2 = slot.clone();
        let mtm = self.mtm;
        let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
            let r = match unsafe { err.as_ref() } {
                Some(e) => Err(js_error(e)),
                None => Ok(unsafe { Retained::retain(res) }
                    .and_then(|r| r.downcast::<NSString>().ok())
                    .map(|s| s.to_string())),
            };
            s2.set(mtm, r);
        });
        unsafe {
            self.view
                .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(body),
                    None,
                    None,
                    &WKContentWorld::pageWorld(self.mtm),
                    Some(&block),
                );
        }
        slot.get().await.map_err(|e| anyhow!(e))
    }

    fn load(&self, url: &str) -> Result<()> {
        let u = NSURL::URLWithString(&NSString::from_str(url))
            .ok_or_else(|| anyhow!("bad URL {url}"))?;
        unsafe { self.view.loadRequest(&NSURLRequest::requestWithURL(&u)) };
        Ok(())
    }

    /// Loads a file URL, allowing reads under `dir`.
    pub fn load_file(&self, file: &std::path::Path, dir: &std::path::Path) {
        let f = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
        let d = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
        unsafe { self.view.loadFileURL_allowingReadAccessToURL(&f, &d) };
    }

    /// Waits until the current document finished loading and `check` (an
    /// async function body) returns a string.
    pub async fn wait_for(&self, check: &str) -> Result<String> {
        let body = format!(
            "if (location.href === 'about:blank' || document.readyState !== 'complete') return null;\n{check}"
        );
        loop {
            if let Some(s) = self.call(&body).await? {
                return Ok(s);
            }
            exec::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}

/// The message of a JavaScript exception as WebKit reports it.
fn js_error(e: &NSError) -> String {
    let info = e.userInfo();
    let msg = info.objectForKey(&NSString::from_str("WKJavaScriptExceptionMessage"));
    let msg = msg
        .and_then(|m| m.downcast::<NSString>().ok())
        .map(|s| s.to_string());
    msg.unwrap_or_else(|| e.localizedDescription().to_string())
}

const READY: &str = r#"
if (typeof window.seek !== 'function') return JSON.stringify({ error: "the scene doesn't define window.seek(t)" });
try { await window.ready; } catch (e) { return JSON.stringify({ error: `the scene's ready promise rejected: ${e?.message ?? e}` }); }
const num = (x) => typeof x === 'number' && isFinite(x) ? x : null;
return JSON.stringify({
  duration: num(window.DURATION), fps: num(window.FPS),
  segments: Array.isArray(window.SEGMENTS) ? window.SEGMENTS : [],
  name: typeof window.NAME === 'string' ? window.NAME : null,
  dpr: devicePixelRatio, width: innerWidth, height: innerHeight,
});"#;

/// Decodes every image the page uses, in `<img>` elements and in CSS
/// (backgrounds, masks, border images, list markers, pseudo-elements), so
/// no frame is painted before its images are.
const DECODE_IMAGES: &str = r#"
const urls = new Set();
const props = ['background-image', 'mask-image', '-webkit-mask-image', 'border-image-source', 'list-style-image', 'content'];
for (const el of document.querySelectorAll('*')) {
  for (const pseudo of [null, '::before', '::after']) {
    const cs = getComputedStyle(el, pseudo);
    for (const p of props) {
      for (const m of cs.getPropertyValue(p).matchAll(/url\(\s*(['"]?)(.*?)\1\s*\)/g)) urls.add(m[2]);
    }
  }
}
const decode = (im) => im.decode().catch(() => {});
await Promise.all([
  ...[...document.images].map(decode),
  ...[...urls].map((u) => { const im = new Image(); im.src = u; return decode(im); }),
]);
return null;"#;

impl Renderer for WebKitRenderer {
    type Capture = Snapshot;

    async fn open(&mut self, url: &str) -> Result<SceneMeta> {
        self.load(url)?;
        let s = self.wait_for(READY).await?;
        let v: serde_json::Value = serde_json::from_str(&s)?;
        if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
            bail!("{e}");
        }
        let dpr = v.get("dpr").and_then(|d| d.as_f64()).unwrap_or(0.0);
        if dpr != SCALE as f64 {
            bail!("the page's devicePixelRatio is {dpr}, not {SCALE}");
        }
        self.call(DECODE_IMAGES).await.context("decoding the scene's images")?;
        // The page has never been painted: the first paint can leave an
        // image blank while WebKit decodes it, so it isn't a frame's.
        self.capture().await.context("painting the scene")?;
        Ok(SceneMeta::from_json(&v))
    }

    async fn seek(&mut self, t: f64) -> Result<()> {
        if !t.is_finite() {
            bail!("time {t} isn't a finite number");
        }
        self.call(&format!("await window.seek({t:?}); return null;"))
            .await
            .map(|_| ())
    }

    async fn capture(&mut self) -> Result<Snapshot> {
        let slot: Slot<std::result::Result<Snapshot, String>> = Slot::new();
        let s2 = slot.clone();
        let mtm = self.mtm;
        let block = RcBlock::new(move |img: *mut NSImage, err: *mut NSError| {
            let r = match unsafe { img.as_ref() } {
                Some(img) => unsafe {
                    img.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None)
                }
                // Retained as a CF object, independent of the NSImage.
                .map(|cg| Snapshot(unsafe { CFRetained::retain(std::ptr::NonNull::from(&*cg)) }))
                .ok_or_else(|| "the snapshot has no bitmap".to_string()),
                None => Err(unsafe { err.as_ref() }
                    .map(|e| e.localizedDescription().to_string())
                    .unwrap_or_else(|| "snapshot failed".into())),
            };
            s2.set(mtm, r);
        });
        unsafe {
            let cfg = WKSnapshotConfiguration::new(self.mtm);
            cfg.setRect(NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(WIDTH as f64, HEIGHT as f64),
            ));
            // In points; the image comes back at the device scale.
            cfg.setSnapshotWidth(Some(&NSNumber::new_f64(WIDTH as f64)));
            cfg.setAfterScreenUpdates(true);
            self.view
                .takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block);
        }
        slot.get().await.map_err(|e| anyhow!(e))
    }
}

impl Drop for WebKitRenderer {
    fn drop(&mut self) {
        unsafe { self.view.stopLoading() };
    }
}

/// A snapshot awaiting readback.
pub struct Snapshot(CFRetained<CGImage>);

// CGImage is immutable and thread-safe.
unsafe impl Send for Snapshot {}

impl Captured for Snapshot {
    fn read(self) -> Result<Frame> {
        let img = &*self.0;
        let w = CGImage::width(Some(img));
        let h = CGImage::height(Some(img));
        let mut buf = vec![0u8; w * h * 4];
        let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
            .context("no sRGB colour space")?;
        let ctx = unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr() as *mut c_void,
                w,
                h,
                8,
                w * 4,
                Some(&srgb),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .context("can't create a bitmap context")?;
        CGContext::set_blend_mode(Some(&ctx), CGBlendMode::Copy);
        CGContext::set_interpolation_quality(Some(&ctx), CGInterpolationQuality::None);
        CGContext::draw_image(
            Some(&ctx),
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)),
            Some(img),
        );
        drop(ctx);
        Ok(Frame {
            width: w as u32,
            height: h as u32,
            rgba: buf,
        })
    }
}
