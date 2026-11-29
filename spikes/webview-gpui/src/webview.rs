//! A WKWebView inside a GPUI window.
//!
//! Each webview sits in a full-size, flipped container added to GPUI's
//! NSView, so its frame is set in the same top-left coordinates GPUI lays
//! out in. The container answers `hitTest:` with nil (unless events are
//! let through for comparison), so clicks, drags and scrolls over the
//! scene reach GPUI's view and the webview never becomes first responder.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use async_channel::Sender;
use block2::RcBlock;
use gpui::{Bounds, Pixels};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView};
use objc2_foundation::{NSError, NSNumber, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{
    WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKUserScript,
    WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// When true (the default), the webview takes no mouse events.
pub static PASS_THROUGH: AtomicBool = AtomicBool::new(true);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "SpikePassthroughView"]
    pub struct Passthrough;

    impl Passthrough {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            false
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> *mut AnyObject {
            if PASS_THROUGH.load(Ordering::Relaxed) {
                std::ptr::null_mut()
            } else {
                unsafe { msg_send![super(self), hitTest: point] }
            }
        }
    }
);

pub struct HandlerIvars {
    id: usize,
    tx: Sender<(usize, String)>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SpikeScriptHandler"]
    #[ivars = HandlerIvars]
    struct Handler;

    unsafe impl NSObjectProtocol for Handler {}

    unsafe impl WKScriptMessageHandler for Handler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            let body = unsafe { message.body() };
            if let Ok(s) = body.downcast::<NSString>() {
                let _ = self.ivars().tx.try_send((self.ivars().id, s.to_string()));
            }
        }
    }
);

impl Handler {
    fn new(mtm: MainThreadMarker, id: usize, tx: Sender<(usize, String)>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars { id, tx });
        unsafe { msg_send![super(this), init] }
    }
}

pub struct WebView {
    pub id: usize,
    container: Retained<Passthrough>,
    view: Retained<WKWebView>,
    _handler: Retained<Handler>,
    frame: Cell<Option<Bounds<Pixels>>>,
}

fn gpui_view(window: &gpui::Window) -> Option<Retained<NSView>> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: gpui's AppKit handle is its live content NSView, used on the
    // main thread.
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }
}

impl WebView {
    pub fn new(window: &gpui::Window, id: usize, url: &str, tx: Sender<(usize, String)>) -> Self {
        let mtm = MainThreadMarker::new().expect("main thread");
        let parent = gpui_view(window).expect("gpui NSView");
        unsafe {
            let bounds = parent.bounds();
            let container: Retained<Passthrough> =
                msg_send![Passthrough::alloc(mtm), initWithFrame: bounds];
            container.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            parent.addSubview(&container);

            let config = WKWebViewConfiguration::new(mtm);
            let ucc = config.userContentController();
            let handler = Handler::new(mtm, id, tx);
            ucc.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*handler),
                &NSString::from_str("scenemux"),
            );
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(include_str!("capture.js")),
                WKUserScriptInjectionTime::AtDocumentStart,
                false,
            );
            ucc.addUserScript(&script);

            let rect = NSRect::new(NSPoint::new(0., 0.), NSSize::new(16., 9.));
            let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &config);
            view.setInspectable(true);
            // No white flash before the host page's first paint.
            let no = NSNumber::new_bool(false);
            let _: () = msg_send![&*view, setValue: &*no, forKey: &*NSString::from_str("drawsBackground")];
            container.addSubview(&view);

            let url = NSURL::URLWithString(&NSString::from_str(url)).expect("url");
            view.loadRequest(&NSURLRequest::requestWithURL(&url));
            WebView { id, container, view, _handler: handler, frame: Cell::new(None) }
        }
    }

    /// Moves the webview to `bounds`, in GPUI window coordinates.
    pub fn set_frame(&self, bounds: Bounds<Pixels>) -> bool {
        if self.frame.get() == Some(bounds) {
            return false;
        }
        self.frame.set(Some(bounds));
        let rect = NSRect::new(
            NSPoint::new(f64::from(bounds.origin.x), f64::from(bounds.origin.y)),
            NSSize::new(f64::from(bounds.size.width), f64::from(bounds.size.height)),
        );
        unsafe { self.view.setFrame(rect) };
        true
    }

    /// The webview's frame in window coordinates, as AppKit reports it.
    pub fn frame_in_window(&self) -> (f64, f64, f64, f64) {
        let f = self.view.frame();
        (f.origin.x, f.origin.y, f.size.width, f.size.height)
    }

    pub fn backing_scale(&self) -> f64 {
        self.view.window().map(|w| w.backingScaleFactor()).unwrap_or(0.)
    }

    pub fn eval(&self, js: &str) {
        unsafe { self.view.evaluateJavaScript_completionHandler(&NSString::from_str(js), None) };
    }

    pub fn eval_with(&self, js: &str, done: impl Fn(Result<String, String>) + 'static) {
        let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
            if let Some(err) = unsafe { err.as_ref() } {
                done(Err(err.localizedDescription().to_string()));
            } else if let Some(res) = unsafe { res.as_ref() } {
                let desc: Retained<NSString> = unsafe { msg_send![res, description] };
                done(Ok(desc.to_string()));
            } else {
                done(Ok(String::new()));
            }
        });
        unsafe { self.view.evaluateJavaScript_completionHandler(&NSString::from_str(js), Some(&block)) };
    }

    pub fn set_alpha(&self, alpha: f64) {
        unsafe { self.view.setAlphaValue(alpha) };
    }

    pub fn set_hidden(&self, hidden: bool) {
        unsafe { self.view.setHidden(hidden) };
    }

    /// Puts this webview's container above every other subview.
    pub fn bring_to_front(&self) {
        unsafe {
            if let Some(parent) = self.container.superview() {
                self.container.removeFromSuperview();
                parent.addSubview(&self.container);
            }
        }
    }

    pub fn is_first_responder(&self) -> bool {
        unsafe {
            let Some(win) = self.view.window() else { return false };
            let Some(fr) = win.firstResponder() else { return false };
            let fr: *const AnyObject = Retained::as_ptr(&fr).cast();
            // WKWebView's first responder can be itself or an inner view.
            let mut v: Option<Retained<NSView>> = Retained::retain(fr as *mut NSView);
            let me: *const NSView = Retained::as_ptr(&self.view).cast();
            let is_view: bool = msg_send![fr, isKindOfClass: objc2::class!(NSView)];
            if !is_view {
                return false;
            }
            while let Some(cur) = v {
                if Retained::as_ptr(&cur) == me {
                    return true;
                }
                v = cur.superview();
            }
            false
        }
    }

    pub fn first_responder_class(&self) -> String {
        unsafe {
            let Some(win) = self.view.window() else { return "none".into() };
            let Some(fr) = win.firstResponder() else { return "none".into() };
            let name: Retained<NSString> = msg_send![&*fr, className];
            name.to_string()
        }
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        unsafe {
            self.view.removeFromSuperview();
            self.container.removeFromSuperview();
        }
    }
}

/// Puts the window at the floating level so it stays visible (and so keeps
/// painting) above other apps' windows without taking key focus.
pub fn float_window(window: &gpui::Window) {
    if let Some(view) = gpui_view(window)
        && let Some(win) = view.window()
    {
        // NSFloatingWindowLevel.
        win.setLevel(3);
        // canJoinAllSpaces | fullScreenAuxiliary: visible on whichever Space
        // is current, so automated runs keep painting.
        let behavior = objc2_app_kit::NSWindowCollectionBehavior(1 << 0 | 1 << 8);
        win.setCollectionBehavior(behavior);
    }
}

/// The smallest whole-point rect covering `b`.
pub fn snap_out(b: Bounds<Pixels>) -> Bounds<Pixels> {
    use gpui::px;
    let x0 = f32::from(b.origin.x).floor();
    let y0 = f32::from(b.origin.y).floor();
    let x1 = f32::from(b.origin.x + b.size.width).ceil();
    let y1 = f32::from(b.origin.y + b.size.height).ceil();
    Bounds::new(gpui::point(px(x0), px(y0)), gpui::size(px(x1 - x0), px(y1 - y0)))
}
