//! scenemux's desktop app: one window with a sidebar of scenes, each scene
//! in an embedded WebKit view, the timeline and chat drawn by GPUI.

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
mod scene_view;
mod selectable;
mod shell;
pub mod state;
mod store;
mod text_input;
mod theme;
mod ui;
pub mod watch;
mod webview;

pub use app::{launched_as_app, open, run_app};
