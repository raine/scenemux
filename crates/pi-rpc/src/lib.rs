//! Client and process manager for `pi --mode rpc`.
//!
//! An [`Agent`] owns one pi process at a time, driven by JSONL commands on
//! stdin, with replies and events on stdout. The process starts when the
//! agent is focused or first used, stops when idle or blurred, and a crash
//! is reported as [`AgentEvent::Crashed`] with the interrupted prompt so the
//! chat can offer a retry. Session files hold all state, so a new process
//! continues where the old one stopped.
//!
//! The host adds its own `-e` extensions, `--tools` and environment through
//! the [`CommandFactory`]. Prompts can carry images
//! ([`Agent::prompt_content`]).
//!
//! The crate doesn't depend on gpui: requests return futures and events
//! arrive on a `futures` channel, both usable from gpui's executors.

mod agent;
mod connection;
mod protocol;

pub use agent::{Agent, AgentEvent, CommandFactory, Error, LaunchSpec, long_cache_retention};
pub use protocol::{AssistantDelta, Disposition, Event, Model, State, ThinkingLevel};
