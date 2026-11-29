//! scenemux's engine: serves scenes, renders them with WebKit, encodes
//! video, builds single-file players and starts new scenes. No UI.

pub mod encode;
pub mod exec;
pub mod imaging;
pub mod render;
pub mod scene;
pub mod server;
pub mod stills;
pub mod video;
#[cfg(target_os = "macos")]
pub mod webkit;
