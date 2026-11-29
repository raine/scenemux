//! The host page the webview shows, served under the scene server's control
//! path, and the error-capture script WebKit injects into scene frames.

use std::sync::Arc;

use engine::server::{ControlHandler, ControlRequest, ControlResponse};

pub const CAPTURE_JS: &str = include_str!("host/capture.js");

/// The host page's path on the scene server.
pub const HOST_PATH: &str = "/__scenemux/control/host.html";

/// Serves `host.html` and the `clock.js` it loads.
pub fn control_handler() -> ControlHandler {
    Arc::new(|r: &ControlRequest| {
        let (content_type, body) = match r.name.as_str() {
            "host.html" => ("text/html; charset=utf-8", include_str!("host/host.html")),
            "clock.js" => ("text/javascript", include_str!("host/clock.js")),
            _ => return None,
        };
        Some(ControlResponse {
            status: 200,
            content_type,
            body: body.as_bytes().to_vec(),
        })
    })
}

#[cfg(test)]
mod clock_tests;
