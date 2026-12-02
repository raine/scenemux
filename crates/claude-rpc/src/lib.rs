//! Client and process manager for Claude Code's stream-json mode.
//!
//! An [`Agent`] owns one `claude` process at a time: JSONL user messages
//! and control requests on stdin; conversation frames, control responses
//! and incoming callbacks on stdout. The process starts when the agent is
//! focused or first used and stops when idle or blurred. A crash is
//! reported as [`AgentEvent::Crashed`] and the next request starts a new
//! process, which continues the session named in the [`LaunchSpec`].
//!
//! The protocol follows Claude Code 2.1.293 as observed, with the official
//! Python Agent SDK's `query.py` as reference:
//!
//! - A run ends when the CLI reports `session_state_changed` `idle`, not at
//!   its `result`, and not when an interrupt is acknowledged.
//! - Permission and hook callbacks are answered off the stdout reader, so
//!   controls such as an interrupt are handled while one is pending. The
//!   CLI withdraws a pending callback with `control_cancel_request`.
//! - Closing stdin doesn't cancel a run; the CLI finishes it first.
//! - A Stop hook that blocks continues the same run: `idle` comes only
//!   after the last Stop.
//! - In-process MCP servers ([`SdkMcpServer`]) are declared with
//!   `--mcp-config` alone and served through `mcp_message` control
//!   requests, which start before `initialize` is answered.
//!
//! The host's [`LaunchSpec`] picks the working directory, tools, settings,
//! system prompt, session, hooks and MCP servers, and the host answers the
//! callbacks. An [`OwnedSession`] keeps the conversation's transcript in a
//! directory of the host's, and a [`Snapshot`] of another session's
//! transcript lets it start as a fork of that conversation.
//!
//! The crate doesn't depend on gpui: requests return futures and events
//! arrive on a `futures` channel, both usable from gpui's executors.

mod agent;
mod connection;
mod history;
mod images;
mod instructions;
mod launch;
mod mcp;
mod protocol;
mod session;
pub mod transcript;

pub use agent::{Agent, AgentEvent, Config, Error, HookInput, HookRequest, PermissionRequest};
pub use history::history;
pub use launch::{
    Hook, HookEvent, LaunchSpec, OnFailure, Session, SettingSource, Tool, check_version,
    version_command,
};
pub use mcp::{McpCall, SdkMcpServer, ToolHost, ToolOutput, ToolSpec, tool_name};
pub use protocol::{Init, ModelInfo};
pub use session::{Missing, OwnedSession, Snapshot};
