//! scenemux's desktop app: one window per scene, the scene in an embedded
//! WebKit view, the timeline and notes drawn by GPUI.

pub mod errors;
pub mod geometry;
pub mod host;
pub mod ipc;
pub mod notes;
pub mod reload;
pub mod state;
pub mod webview;
