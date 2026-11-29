//! pi behind the chat's agent contract ([`draftmux_agent`]), over pi-rpc's
//! [`Agent`], with scenemux's extension (`pi-extension/scenemux.ts`).
//!
//! - **Session.** The chat's own session file in its directory: pi starts
//!   a session there when the file doesn't exist yet. A fork is a copy of
//!   the source session written there first ([`super::agent::fork`]).
//! - **Context.** The app's instructions are appended to pi's system
//!   prompt, which pi builds afresh for every process.
//! - **Tools.** pi's own tools, which pi runs without asking, and the
//!   extension's `frame`.
//! - **Scene errors.** The extension asks the window over a Unix socket
//!   ([`Bridge`]) after each tool call and before pi settles, as Claude
//!   Code's hooks do.
//!
//! The extension is compiled into the app and written to the data
//! directory, so the installed app needs no file beside it.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use draftmux_agent as contract;
use draftmux_pi_rpc::{
    Agent, AgentEvent, AssistantDelta, CommandFactory, Disposition, Error, Event, LaunchSpec,
    State, ThinkingLevel, long_cache_retention,
};
use futures::channel::mpsc;
use futures::{FutureExt, StreamExt, future};
use serde_json::{Value, json};

use super::agent::{Change, Spec};
use super::context;
use super::feed::{self, Stop};
use super::host::Host;

pub const EXTENSION: &str = include_str!("../../../../pi-extension/scenemux.ts");

/// The variable that names the bridge's socket for the extension.
const BRIDGE_VAR: &str = "SCENEMUX_BRIDGE";

/// The chat's pi session file in its directory.
pub fn session_file(dir: &Path) -> PathBuf {
    dir.join("session.jsonl")
}

/// Writes the extension to `<data_dir>/pi-extension/scenemux.ts` unless
/// it is there already, and returns its path.
pub fn install_extension(data_dir: &Path) -> Result<PathBuf, String> {
    let dir = data_dir.join("pi-extension");
    let path = dir.join("scenemux.ts");
    if std::fs::read_to_string(&path).is_ok_and(|s| s == EXTENSION) {
        return Ok(path);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".scenemux-{}.ts", std::process::id()));
    std::fs::write(&tmp, EXTENSION)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(path)
}

/// pi's profile directory: the chat's, the environment's, or `~/.pi/agent`.
fn agent_dir(spec: &Spec) -> PathBuf {
    let var = |k: &str| {
        spec.env
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| PathBuf::from(v))
            .filter(|p| !p.as_os_str().is_empty())
    };
    spec.record
        .config_dir
        .clone()
        .or_else(|| var("PI_CODING_AGENT_DIR"))
        .unwrap_or_else(|| var("HOME").unwrap_or_default().join(".pi/agent"))
}

pub struct PiChat {
    agent: Agent,
    changes: mpsc::UnboundedSender<Change>,
    _bridge: Bridge,
}

pub fn start(
    spec: Spec,
) -> Result<(PiChat, contract::Events, mpsc::UnboundedReceiver<Change>), String> {
    let extension = install_extension(&spec.data_dir)?;
    let bridge = Bridge::start(spec.host.clone())?;
    let socket = bridge.path.clone();
    let program = spec.program.clone();
    let env: Vec<(OsString, OsString)> = spec
        .env
        .iter()
        // The session pi runs in when the app was opened from pi.
        .filter(|(k, _)| k != "PI_SESSION_ID" && k != "PI_SESSION_FILE" && k != BRIDGE_VAR)
        .cloned()
        .collect();
    let instructions = context::instructions(&spec.scene, &spec.root);
    let command: CommandFactory = Arc::new(move || {
        let mut c = Command::new(&program);
        c.env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .env(BRIDGE_VAR, &socket)
            .arg("-e")
            .arg(&extension)
            .arg("--append-system-prompt")
            .arg(&instructions);
        long_cache_retention(&mut c);
        c
    });
    let (changes_tx, changes) = mpsc::unbounded();
    let launch = LaunchSpec {
        command,
        session_file: spec
            .record
            .session_file
            .clone()
            .unwrap_or_else(|| session_file(&spec.dir)),
        cwd: spec.root.clone(),
        agent_dir: agent_dir(&spec),
        context_files: true,
        draft: None,
    };
    let (agent, events) = Agent::new(launch, Duration::from_secs(30 * 60), Duration::from_secs(30));
    let events = events
        .flat_map(|event| futures::stream::iter(events_from(event)))
        .boxed();
    Ok((
        PiChat {
            agent,
            changes: changes_tx,
            _bridge: bridge,
        },
        events,
        changes,
    ))
}

/// The window's end of the extension's socket.
struct Bridge {
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

impl Bridge {
    fn start(host: Arc<Host>) -> Result<Self, String> {
        // macOS limits socket paths to 104 bytes, so the temporary
        // directory, not the data directory.
        let id = super::record::new_uuid();
        let path = std::env::temp_dir().join(format!("scenemux-{}.sock", &id[..8]));
        let _ = std::fs::remove_file(&path);
        let listener =
            UnixListener::bind(&path).map_err(|e| format!("listening on {}: {e}", path.display()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::Builder::new()
            .name("pi-bridge".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stopped.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    let host = host.clone();
                    let _ = thread::Builder::new()
                        .name("pi-bridge-call".into())
                        .spawn(move || serve(&host, conn));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Bridge { path, stop })
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept loop.
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve(host: &Host, conn: UnixStream) {
    let mut line = String::new();
    if BufReader::new(&conn).read_line(&mut line).is_err() {
        return;
    }
    let reply = match serde_json::from_str::<Value>(&line) {
        Ok(request) => answer(host, &request),
        Err(e) => json!({"error": e.to_string()}),
    };
    let mut conn = conn;
    let _ = conn.write_all(reply.to_string().as_bytes());
    let _ = conn.shutdown(std::net::Shutdown::Both);
}

/// The answer to one of the extension's requests.
fn answer(host: &Host, request: &Value) -> Value {
    match request["op"].as_str() {
        Some("frame") => {
            let out = host.frame(&request["args"]);
            let content: Vec<Value> = out
                .content
                .iter()
                .map(|c| match c {
                    contract::Content::Text(text) => json!({"type": "text", "text": text}),
                    contract::Content::Image(i) => {
                        json!({"type": "image", "data": i.data, "mimeType": i.media_type})
                    }
                })
                .collect();
            json!({"content": content, "isError": out.is_error})
        }
        Some("tool_result") => {
            let tool = request["tool"].as_str().unwrap_or_default();
            json!({"context": host.feed.after_tool(feed::pi_writes(tool))})
        }
        Some("before_settle") => match host.feed.before_stop(request["active"] == true) {
            Stop::Block(reason) => json!({"block": reason}),
            Stop::Allow => json!({"block": null}),
        },
        op => json!({"error": format!("no operation {op:?}")}),
    }
}

impl contract::Agent for PiChat {
    fn capabilities(&self) -> contract::Capabilities {
        contract::Capabilities {
            model_switching: true,
            default_thinking: false,
        }
    }

    fn focus(&self) -> Result<(), contract::Error> {
        self.agent.focus().map_err(error)
    }

    fn blur(&self) {
        self.agent.blur();
    }

    fn prompt(
        &self,
        content: Vec<contract::Content>,
    ) -> future::BoxFuture<'static, Result<contract::Prompted, contract::Error>> {
        self.agent
            .prompt_content(content)
            .map(|reply| {
                reply.map_err(error).map(|d| match d {
                    Disposition::Started | Disposition::Queued => contract::Prompted::Running,
                    Disposition::Handled => contract::Prompted::Handled,
                })
            })
            .boxed()
    }

    fn abort(&self) -> future::BoxFuture<'static, Result<(), contract::Error>> {
        self.agent.abort().map(|r| r.map_err(error)).boxed()
    }

    fn history(&self) -> future::BoxFuture<'static, Result<contract::History, contract::Error>> {
        self.agent
            .get_messages()
            .map(|m| m.map(|m| history(&m)).map_err(error))
            .boxed()
    }

    fn available_models(
        &self,
    ) -> future::BoxFuture<'static, Result<Vec<contract::Model>, contract::Error>> {
        self.agent
            .get_available_models()
            .map(|m| m.map_err(error).map(|m| m.into_iter().map(model_from).collect()))
            .boxed()
    }

    fn switch_model(
        &self,
        model: contract::Model,
    ) -> future::BoxFuture<'static, Result<contract::State, contract::Error>> {
        let changes = self.changes.clone();
        let name = format!("{}/{}", model.provider, model.id);
        self.agent
            .switch_model(model.provider, model.id)
            .map(move |s| {
                let s = s.map(state_from).map_err(error)?;
                let _ = changes.unbounded_send(Change::Model(Some(name)));
                Ok(s)
            })
            .boxed()
    }

    fn thinking_levels(&self) -> future::BoxFuture<'static, Result<Vec<String>, contract::Error>> {
        self.agent
            .get_available_thinking_levels()
            .map(|l| {
                l.map(|l| l.iter().map(|l| l.as_str().to_owned()).collect())
                    .map_err(error)
            })
            .boxed()
    }

    fn set_thinking(
        &self,
        level: Option<String>,
    ) -> future::BoxFuture<'static, Result<contract::State, contract::Error>> {
        let Some(parsed) = level.as_deref().and_then(ThinkingLevel::parse) else {
            return future::ready(Err(contract::Error {
                kind: contract::ErrorKind::Other,
                message: format!("pi has no thinking level {level:?}"),
            }))
            .boxed();
        };
        let changes = self.changes.clone();
        self.agent
            .change_thinking_level(parsed)
            .map(move |s| {
                let s = s.map(state_from).map_err(error)?;
                let _ = changes.unbounded_send(Change::Effort(level));
                Ok(s)
            })
            .boxed()
    }

    fn compact(
        &self,
        instructions: String,
    ) -> future::BoxFuture<'static, Result<(), contract::Error>> {
        self.agent
            .compact(instructions)
            .map(|r| r.map_err(error))
            .boxed()
    }
}

fn error(error: Error) -> contract::Error {
    contract::Error {
        kind: match error {
            Error::Stopped => contract::ErrorKind::Stopped,
            _ => contract::ErrorKind::Other,
        },
        message: error.to_string(),
    }
}

fn state_from(state: State) -> contract::State {
    contract::State {
        model: state.model.map(model_from),
        thinking: Some(state.thinking_level.as_str().to_owned()),
        running: None,
    }
}

fn model_from(model: draftmux_pi_rpc::Model) -> contract::Model {
    contract::Model {
        provider: model.provider,
        id: model.id,
    }
}
/// The contract's events for one of the agent's: none when the chat
/// doesn't show it.
fn events_from(event: AgentEvent) -> Vec<contract::Event> {
    use contract::Event as E;
    if let AgentEvent::Pi(Event::MessageEnd { message }) = &event
        && role(message) == "assistant"
    {
        let ended = E::AssistantEnded {
            text: content_text(&message["content"], "\n\n"),
            stop: stop(message),
        };
        return match context_tokens(message) {
            Some(tokens) => vec![E::Context(tokens), ended],
            None => vec![ended],
        };
    }
    let event = match event {
        AgentEvent::Ready(state) => E::Ready(state_from(state)),
        AgentEvent::Crashed { error, failed_turn } => E::Crashed {
            error,
            failed_prompt: failed_turn,
        },
        AgentEvent::Pi(event) => {
            match event {
                Event::AgentStart => E::RunStarted,
                Event::AgentSettled { aborted } => E::RunSettled { aborted },
                Event::AutoRetryStart {
                    attempt,
                    max_attempts,
                    error_message,
                    ..
                } => E::Retrying {
                    attempt,
                    max_attempts,
                    error: error_message,
                },
                Event::MessageStart { message } => match role(&message) {
                    "user" => E::UserMessage(user_content(&message["content"])),
                    "assistant" => E::AssistantStarted,
                    _ => return Vec::new(),
                },
                Event::MessageUpdate(AssistantDelta::TextStart { .. }) => E::AssistantBlock,
                Event::MessageUpdate(AssistantDelta::TextDelta { delta, .. }) => {
                    E::AssistantText(delta)
                }
                Event::CompactionStart { .. } => E::CompactionStarted,
                // pi compacts again once a retried request settles.
                Event::CompactionEnd {
                    will_retry: true,
                    result: None,
                    ..
                } => return Vec::new(),
                Event::CompactionEnd {
                    result,
                    aborted,
                    error_message,
                    ..
                } => E::CompactionEnded {
                    compacted: result.is_some(),
                    // pi's `estimatedTokensAfter` counts characters, not
                    // what the model reports; like pi, the size is unknown
                    // until the next reply.
                    tokens: None,
                    error: error_message.filter(|_| !aborted).map(|error| {
                        error
                            .strip_prefix("Compaction failed: ")
                            .map_or(error.clone(), str::to_owned)
                    }),
                },
                Event::ToolExecutionStart {
                    tool_call_id,
                    tool_name,
                    args,
                } => E::ToolStarted(tool_call(tool_call_id, &tool_name, &args)),
                Event::ToolExecutionUpdate {
                    tool_call_id,
                    partial_result,
                    ..
                } => E::ToolOutput {
                    id: tool_call_id,
                    output: content_text(&partial_result["content"], "\n"),
                },
                Event::ToolExecutionEnd {
                    tool_call_id,
                    result,
                    is_error,
                    duration_ms,
                    ..
                } => E::ToolFinished {
                    id: tool_call_id,
                    result: tool_result(&result, is_error, duration_ms),
                    draft_write: false,
                },
                _ => return Vec::new(),
            }
        }
    };
    vec![event]
}

/// The conversation's size an assistant message's request reported, as pi
/// counts it; none for a failed or stopped request, which reports none.
fn context_tokens(message: &Value) -> Option<u64> {
    let usage = &message["usage"];
    let total = usage["totalTokens"].as_u64().filter(|&total| total > 0);
    let tokens = total.unwrap_or_else(|| {
        ["input", "output", "cacheRead", "cacheWrite"]
            .iter()
            .filter_map(|key| usage[key].as_u64())
            .sum()
    });
    (tokens > 0).then_some(tokens)
}

/// A session's messages (pi's `AgentMessage` JSON, as `get_messages`
/// returns them), all of them shown.
fn history(messages: &[Value]) -> contract::History {
    let context = history_context(messages);
    let earlier = 0;
    let messages = messages
        .iter()
        .filter_map(|message| {
            Some(match role(message) {
                "user" => contract::Message::User(user_content(&message["content"])),
                "assistant" => contract::Message::Assistant {
                    text: content_text(&message["content"], "\n\n"),
                    tool_calls: message["content"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                        .iter()
                        .filter(|block| block["type"] == "toolCall")
                        .map(|call| {
                            tool_call(
                                call["id"].as_str().unwrap_or_default().to_owned(),
                                call["name"].as_str().unwrap_or_default(),
                                &call["arguments"],
                            )
                        })
                        .collect(),
                    stop: stop(message),
                },
                "toolResult" => contract::Message::ToolResult {
                    id: message["toolCallId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    result: tool_result(
                        message,
                        message["isError"] == true,
                        message["durationMs"].as_u64(),
                    ),
                },
                "compactionSummary" => contract::Message::Compacted,
                _ => return None,
            })
        })
        .collect();
    contract::History {
        earlier,
        messages,
        context,
    }
}

/// The size the latest assistant message's request reported, unless a
/// compaction summary follows it: what the model sees changed since.
fn history_context(messages: &[Value]) -> Option<u64> {
    messages
        .iter()
        .rev()
        .find_map(|message| match role(message) {
            "compactionSummary" => Some(None),
            "assistant" => context_tokens(message).map(Some),
            _ => None,
        })?
}

fn role(message: &Value) -> &str {
    message["role"].as_str().unwrap_or_default()
}

/// The text blocks of a message's `content` (a string or an array of
/// blocks), joined by `separator`.
fn content_text(content: &Value, separator: &str) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

/// The text and image blocks of a user message's `content`, in order.
fn user_content(content: &Value) -> Vec<contract::Content> {
    match content {
        Value::String(text) => contract::Content::text(text.as_str()),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => Some(contract::Content::Text(block["text"].as_str()?.to_owned())),
                "image" => Some(contract::Content::Image(contract::Image {
                    media_type: block["mimeType"].as_str()?.to_owned(),
                    data: block["data"].as_str()?.to_owned(),
                })),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Why an assistant message ended, from its `stopReason`.
fn stop(message: &Value) -> contract::Stop {
    match message["stopReason"].as_str() {
        Some("error") => contract::Stop::Error(message["errorMessage"].as_str().map(str::to_owned)),
        Some("aborted") => contract::Stop::Aborted,
        _ => contract::Stop::Completed,
    }
}

/// A call of one of pi's built-in tools, with the arguments its row shows.
fn tool_call(id: String, name: &str, args: &Value) -> contract::ToolCall {
    use contract::ToolKind as K;
    let arg = |key: &str| args[key].as_str().unwrap_or_default().to_owned();
    let kind = match name {
        "bash" => K::Bash {
            command: arg("command"),
        },
        "read" => K::Read { path: arg("path") },
        "edit" => K::Edit { path: arg("path") },
        "write" => K::Write {
            path: arg("path"),
            content: arg("content"),
        },
        "grep" => K::Grep {
            pattern: arg("pattern"),
        },
        "find" => K::Find {
            pattern: arg("pattern"),
        },
        "ls" => K::Ls { path: arg("path") },
        name => K::Other {
            name: name.to_owned(),
        },
    };
    contract::ToolCall { id, kind }
}

/// A tool result: its `content` text and the patch an `edit` reports in
/// `details`.
fn tool_result(result: &Value, is_error: bool, duration_ms: Option<u64>) -> contract::ToolResult {
    contract::ToolResult {
        output: content_text(&result["content"], "\n"),
        is_error,
        duration: duration_ms.map(Duration::from_millis),
        patch: result["details"]["patch"].as_str().map(str::to_owned),
    }
}

