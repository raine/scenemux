//! A WKWebView inside a GPUI window.
//!
//! The webview sits in a full-size, flipped container added to GPUI's
//! NSView, so its frame is set in the same top-left coordinates GPUI lays
//! out in. The container answers `hitTest:` with nil and never becomes first
//! responder, so clicks, drags, scrolls and keys over the scene all reach
//! GPUI, except inside the "hot" rectangles the page reports (its note
//! card), which hit the webview. A subview composites above GPUI's Metal
//! layer: GPUI can't draw over the webview's rectangle.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use async_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, NSObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSEvent, NSEventModifierFlags, NSView};
use objc2_foundation::{
    NSNumber, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest,
};
use objc2_web_kit::{
    WKNavigationDelegate, WKScriptMessage, WKScriptMessageHandler, WKUserContentController,
    WKUserScript, WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// The message the webview's handler sends when its WebContent process
/// dies, in the same channel as the page's own messages.
pub const CRASHED: &str = r#"{"type":"crashed"}"#;

pub struct PassthroughIvars {
    /// Where the webview takes the pointer, in the container's points.
    hot: RefCell<Vec<NSRect>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "ScenemuxPassthroughView"]
    #[ivars = PassthroughIvars]
    struct Passthrough;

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
            let hot = self.ivars().hot.borrow();
            if hot.is_empty() {
                return std::ptr::null_mut();
            }
            // `point` is in the superview's coordinates.
            // SAFETY: the view hierarchy is only touched on the main thread.
            let sup = unsafe { self.superview() };
            let p = self.convertPoint_fromView(point, sup.as_deref());
            let inside = |r: &NSRect| {
                p.x >= r.origin.x
                    && p.y >= r.origin.y
                    && p.x < r.origin.x + r.size.width
                    && p.y < r.origin.y + r.size.height
            };
            if hot.iter().any(inside) {
                unsafe { msg_send![super(self), hitTest: point] }
            } else {
                std::ptr::null_mut()
            }
        }
    }
);

pub struct HandlerIvars {
    tx: Sender<String>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ScenemuxHostHandler"]
    #[ivars = HandlerIvars]
    struct Handler;

    unsafe impl NSObjectProtocol for Handler {}

    unsafe impl WKScriptMessageHandler for Handler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            let body = unsafe { message.body() };
            if let Ok(s) = body.downcast::<NSString>() {
                let _ = self.ivars().tx.try_send(s.to_string());
            }
        }
    }

    unsafe impl WKNavigationDelegate for Handler {
        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn did_terminate(&self, _web_view: &WKWebView) {
            let _ = self.ivars().tx.try_send(CRASHED.to_string());
        }
    }
);

impl Handler {
    fn new(mtm: MainThreadMarker, tx: Sender<String>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars { tx });
        unsafe { msg_send![super(this), init] }
    }
}

pub struct WebView {
    parent: Retained<NSView>,
    container: Retained<Passthrough>,
    view: Retained<WKWebView>,
    _handler: Retained<Handler>,
    frame: Cell<Option<(f64, f64, f64, f64)>>,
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

/// GPUI's own `performKeyEquivalent:`, which [`key_equivalent`] wraps.
static GPUI_KEY_EQUIVALENT: OnceLock<Imp> = OnceLock::new();

type KeyEquivalent = unsafe extern "C-unwind" fn(&NSView, Sel, &NSEvent) -> Bool;

/// GPUI's view is offered every key equivalent before the page is, even
/// while the page has the keyboard, and it runs keys without ⌘ or ⌃, such
/// as ⌥← or ⌥⌫, through its own text input. WebKit then gets no editing
/// command for them and types the key's raw character into the page's
/// field. While a page has the keyboard, those keys skip GPUI; ⌘ and ⌃
/// shortcuts still reach it.
unsafe extern "C-unwind" fn key_equivalent(this: &NSView, sel: Sel, event: &NSEvent) -> Bool {
    let page_has_keyboard = this.window().and_then(|w| w.firstResponder()).is_some_and(|r| {
        r.downcast_ref::<NSView>()
            .is_some_and(|v| !std::ptr::eq(v, this) && v.isDescendantOf(this))
    });
    let shortcut = event
        .modifierFlags()
        .intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
    if page_has_keyboard && !shortcut {
        return Bool::NO;
    }
    let Some(&gpui) = GPUI_KEY_EQUIVALENT.get() else {
        return Bool::NO;
    };
    // SAFETY: it is the method's original implementation, of this type.
    unsafe { std::mem::transmute::<Imp, KeyEquivalent>(gpui)(this, sel, event) }
}

/// Puts [`key_equivalent`] in front of GPUI's view's own, once.
fn wrap_key_equivalent(gpui_view: &NSView) {
    GPUI_KEY_EQUIVALENT.get_or_init(|| {
        let method = gpui_view
            .class()
            .instance_method(sel!(performKeyEquivalent:))
            .expect("NSView has performKeyEquivalent:");
        // SAFETY: the replacement has the method's signature, and the
        // original it returns is kept for the replacement to call.
        unsafe {
            method.set_implementation(std::mem::transmute::<KeyEquivalent, Imp>(key_equivalent))
        }
    });
}

/// Gives the keyboard to GPUI's view if anything else in the window has it.
/// AppKit only moves first responder to a view that accepts it on a click,
/// and GPUI's view doesn't, so once a page has the keyboard a click on GPUI
/// content wouldn't take it back.
pub fn reclaim_keyboard(window: &gpui::Window) {
    let Some(view) = gpui_view(window) else { return };
    let Some(w) = view.window() else { return };
    let ours = w
        .firstResponder()
        .is_some_and(|r| std::ptr::eq(Retained::as_ptr(&r).cast::<NSView>(), Retained::as_ptr(&view)));
    if !ours {
        w.makeFirstResponder(Some(&view));
    }
}

impl WebView {
    /// Adds a webview loading `url` to the window; the page's messages (and
    /// [`CRASHED`]) go to `tx`. `user_script` runs at document start in
    /// every frame.
    pub fn new(
        window: &gpui::Window,
        url: &str,
        user_script: &str,
        tx: Sender<String>,
    ) -> anyhow::Result<Self> {
        let mtm =
            MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("not on the main thread"))?;
        let parent =
            gpui_view(window).ok_or_else(|| anyhow::anyhow!("the window has no AppKit view"))?;
        wrap_key_equivalent(&parent);
        unsafe {
            let container = Passthrough::alloc(mtm).set_ivars(PassthroughIvars {
                hot: RefCell::new(vec![]),
            });
            let container: Retained<Passthrough> =
                msg_send![super(container), initWithFrame: parent.bounds()];
            container.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            parent.addSubview(&container);

            let config = WKWebViewConfiguration::new(mtm);
            let ucc = config.userContentController();
            let handler = Handler::new(mtm, tx);
            ucc.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*handler),
                &NSString::from_str("scenemux"),
            );
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(user_script),
                WKUserScriptInjectionTime::AtDocumentStart,
                false,
            );
            ucc.addUserScript(&script);

            let rect = NSRect::new(NSPoint::new(0., 0.), NSSize::new(16., 9.));
            let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &config);
            // Safari's Web Inspector can attach to the scene.
            view.setInspectable(true);
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*handler)));
            // No white flash before the host page's first paint.
            let no = NSNumber::new_bool(false);
            let _: () =
                msg_send![&*view, setValue: &*no, forKey: &*NSString::from_str("drawsBackground")];
            container.addSubview(&view);

            let url = NSURL::URLWithString(&NSString::from_str(url))
                .ok_or_else(|| anyhow::anyhow!("bad URL {url}"))?;
            view.loadRequest(&NSURLRequest::requestWithURL(&url));
            Ok(WebView {
                parent,
                container,
                view,
                _handler: handler,
                frame: Cell::new(None),
            })
        }
    }

    /// Moves the webview to `(x, y, w, h)` in window points.
    pub fn set_frame(&self, f: (f64, f64, f64, f64)) {
        if self.frame.get() == Some(f) {
            return;
        }
        self.frame.set(Some(f));
        let rect = NSRect::new(NSPoint::new(f.0, f.1), NSSize::new(f.2, f.3));
        self.view.setFrame(rect);
    }

    /// Lets the pointer reach the page inside `rects`, given in the page's
    /// points.
    pub fn set_hot(&self, rects: &[(f64, f64, f64, f64)]) {
        let (x0, y0) = self.frame.get().map_or((0.0, 0.0), |f| (f.0, f.1));
        *self.container.ivars().hot.borrow_mut() = rects
            .iter()
            .map(|r| NSRect::new(NSPoint::new(x0 + r.0, y0 + r.1), NSSize::new(r.2, r.3)))
            .collect();
    }

    /// Hides or shows the page, keeping it loaded.
    pub fn set_hidden(&self, hidden: bool) {
        self.container.setHidden(hidden);
    }

    /// Gives the page the keyboard.
    pub fn focus(&self) {
        if let Some(w) = self.view.window() {
            w.makeFirstResponder(Some(&self.view));
        }
    }

    /// Gives the keyboard back to GPUI, if the page has it.
    pub fn blur(&self) {
        let Some(w) = self.view.window() else { return };
        let has = w.firstResponder().is_some_and(|r| {
            r.downcast_ref::<NSView>()
                .is_some_and(|v| v.isDescendantOf(&self.view))
        });
        if has {
            w.makeFirstResponder(Some(&self.parent));
        }
    }

    /// Runs `js` in the host page, without waiting for a result.
    pub fn eval(&self, js: &str) {
        unsafe {
            self.view
                .evaluateJavaScript_completionHandler(&NSString::from_str(js), None)
        };
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        // A view leaving the window with the keyboard would leave it with
        // the window itself, out of GPUI's reach.
        self.blur();
        unsafe {
            self.view.stopLoading();
        }
        self.view.removeFromSuperview();
        self.container.removeFromSuperview();
    }
}

/// With `SCENEMUX_FLOAT=1`, keeps a debug build's window above other apps'
/// windows and on every Space, so it keeps drawing (GPUI stops drawing
/// occluded windows) while automated checks drive it on a busy desktop. A
/// floated window can't enter full screen.
#[cfg(debug_assertions)]
pub fn float_window(window: &gpui::Window) {
    if std::env::var_os("SCENEMUX_FLOAT").is_none() {
        return;
    }
    if let Some(view) = gpui_view(window)
        && let Some(win) = view.window()
    {
        // NSFloatingWindowLevel.
        win.setLevel(3);
        // canJoinAllSpaces | fullScreenAuxiliary.
        win.setCollectionBehavior(objc2_app_kit::NSWindowCollectionBehavior(1 << 0 | 1 << 8));
    }
}
