//! scenemux's engine: serves scenes, renders them with WebKit, encodes
//! video, builds single-file players and starts new scenes. No UI.

pub mod exec;
pub mod render;
pub mod scene;
pub mod server;
#[cfg(target_os = "macos")]
pub mod webkit;
