//! scenemux's desktop app: one window per scene, the scene in an embedded
//! WebKit view, the timeline and notes drawn by GPUI.

mod app;
mod assets;
pub mod capture;
pub mod chat;
pub mod errors;
pub mod geometry;
mod help;
pub mod host;
pub mod ipc;
pub mod notes;
pub mod reload;
mod scene_window;
pub mod state;
mod start;
mod store;
mod text_input;
mod theme;
mod ui;
pub mod watch;
mod webview;

pub use app::{launched_as_app, open, run_app};
