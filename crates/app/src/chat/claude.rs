//! Claude Code behind the chat's agent contract ([`draftmux_agent`]), over
//! claude-rpc's [`Agent`].
//!
//! - **Session.** The chat's own session ([`Session::Draft`]): started with
//!   the chat's id, forked from a snapshot of the session `scenemux open`
//!   ran in, or resumed from its transcript, which is kept in the chat's
//!   directory once no process has it.
//! - **Context.** The app's instructions go as a `<scenemux-context>`
//!   block ahead of the first prompt the agent sends and again after a
//!   compaction: Claude Code ignores an appended system prompt when it
//!   resumes a session. History leaves the block out.
//! - **Tools.** Every built-in tool the agent gets, and the `frame` tool
//!   from an in-process MCP server, are allowed without asking.
//! - **Scene errors.** A `PostToolUse` hook adds the errors a tool's edit
//!   caused to its result; a `Stop` hook keeps the run going while errors
//!   the agent hasn't seen remain ([`Feed`](super::feed::Feed)). Each hook
//!   is answered on a thread of its own, since it waits for the reload.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use draftmux_agent as contract;
use draftmux_claude_rpc::{
    Agent, AgentEvent, Config, DraftSession, Error, Hook, HookEvent, HookInput, HookRequest,
    LaunchSpec, McpCall, ModelInfo, OnFailure, SdkMcpServer, Session, SettingSource, Tool,
    ToolHost, ToolOutput, ToolSpec,
};
use futures::channel::{mpsc, oneshot};
use futures::{FutureExt, StreamExt, future};
use serde_json::Value;

use super::agent::{Change, Spec};
use super::feed::{self, Stop};
use super::host::Host;
use super::{attach, context, frame};

const TOOLS: &[Tool] = &[
    Tool::Read,
    Tool::Edit,
    Tool::Write,
    Tool::Glob,
    Tool::Grep,
    Tool::Bash,
];
/// The in-process MCP server with the `frame` tool.
pub const SERVER: &str = "scenemux";
/// Seconds claude waits for a hook; the hooks wait at most
/// [`feed::STOP_WAIT`] for the scene.
const HOOK_TIMEOUT: u32 = 5;
/// A frame's image makes records of several MB.
const MAX_RECORD: usize = 64 << 20;

/// Whether the context block went to the session since the agent started
/// or the session last compacted.
type Instructed = Arc<AtomicBool>;
/// The waiter of the compaction the user asked for, until it ends.
type Compaction = Arc<Mutex<Option<oneshot::Sender<()>>>>;
/// The model and effort processes start with, as claude accepted them;
/// `None` for the session's own model and the model's default effort.
type Chosen = Arc<Mutex<(Option<String>, Option<String>)>>;

pub struct ClaudeChat {
    agent: Arc<Agent>,
    block: String,
    instructed: Instructed,
    models: Arc<Mutex<Option<Vec<ModelInfo>>>>,
    changes: mpsc::UnboundedSender<Change>,
    compaction: Compaction,
    chosen: Chosen,
}

pub fn start(
    spec: Spec,
) -> Result<
    (
        ClaudeChat,
        contract::Events,
        mpsc::UnboundedReceiver<Change>,
    ),
    String,
> {
    let r = &spec.record;
    let launch = LaunchSpec {
        program: spec.program.clone(),
        cwd: spec.root.clone(),
        env: spec.env.clone(),
        extra_env: vec![],
        model: r.model.clone(),
        effort: r.effort.clone(),
        tools: TOOLS.to_vec(),
        // The user's and the repository's settings and CLAUDE.md, as the
        // user's own Claude Code in this repository has them.
        setting_sources: vec![SettingSource::User, SettingSource::Project, SettingSource::Local],
        session: Some(Session::Draft(DraftSession {
            id: r.id.clone(),
            dir: spec.dir.clone(),
            config_dir: r.config_dir.clone(),
            fork_boundary: r.fork_boundary.clone(),
            transcript: r.transcript.clone(),
        })),
        hooks: [HookEvent::PostToolUse, HookEvent::Stop]
            .map(|event| Hook {
                event,
                matcher: None,
                timeout: Some(HOOK_TIMEOUT),
                on_failure: Some(OnFailure::Continue),
            })
            .to_vec(),
        mcp_servers: vec![SdkMcpServer {
            name: SERVER.into(),
            host: Arc::new(FrameServer(spec.host.clone())),
        }],
        permission_prompt: true,
        system_prompt: None,
    };
    let config = Config {
        idle_timeout: Duration::from_secs(30 * 60),
        request_timeout: Duration::from_secs(30),
        max_record: MAX_RECORD,
    };
    let chosen: Chosen = Arc::new(Mutex::new((r.model.clone(), r.effort.clone())));
    let (agent, mut raw) = Agent::new(launch, config);
    let agent = Arc::new(agent);
    let instructed = Instructed::default();
    let models = Arc::new(Mutex::new(None));
    let compaction = Compaction::default();
    let (tx, events) = mpsc::unbounded();
    let (changes_tx, changes) = mpsc::unbounded();
    let mut observer = Observer {
        chosen: chosen.clone(),
        host: spec.host.clone(),
        instructed: instructed.clone(),
        models: models.clone(),
        running: None,
        events: tx,
        changes: changes_tx.clone(),
        message: None,
        error_reported: false,
        compaction: compaction.clone(),
        compacting: false,
        input_tokens: 0,
    };
    thread::Builder::new()
        .name("claude-chat".into())
        .spawn(move || {
            while let Some(event) = futures::executor::block_on(raw.next()) {
                observer.on_event(event);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok((
        ClaudeChat {
            agent,
            block: context::block(&spec.scene, &spec.root),
            instructed,
            models,
            changes: changes_tx,
            compaction,
            chosen,
        },
        events.boxed(),
        changes,
    ))
}

impl contract::Agent for ClaudeChat {
    fn capabilities(&self) -> contract::Capabilities {
        contract::Capabilities {
            model_switching: true,
            default_thinking: true,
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
        mut content: Vec<contract::Content>,
    ) -> future::BoxFuture<'static, Result<contract::Prompted, contract::Error>> {
        // Claude Code reads slash commands only from plain text.
        let command = matches!(content.first(), Some(contract::Content::Text(t))
            if t.trim_start().starts_with('/'));
        let sent_block = !command && !self.instructed.swap(true, Ordering::SeqCst);
        if sent_block {
            content.insert(0, contract::Content::Text(self.block.clone()));
        }
        let instructed = self.instructed.clone();
        let reply = self.agent.prompt_content(content);
        async move {
            reply.await.map_err(|e| {
                if sent_block {
                    instructed.store(false, Ordering::SeqCst);
                }
                error(e)
            })?;
            Ok(contract::Prompted::Running)
        }
        .boxed()
    }

    fn abort(&self) -> future::BoxFuture<'static, Result<(), contract::Error>> {
        self.agent.interrupt().map(|r| r.map_err(error)).boxed()
    }

    /// Read on a thread of its own: the transcript can be large.
    fn history(&self) -> future::BoxFuture<'static, Result<contract::History, contract::Error>> {
        let (tx, rx) = oneshot::channel();
        let agent = self.agent.clone();
        let read = thread::Builder::new()
            .name("claude-history".into())
            .spawn(move || {
                let _ = tx.send(agent.history().map(without_context));
            });
        async move {
            let history = match read {
                Ok(_) => rx
                    .await
                    .unwrap_or_else(|_| Err("reading the history failed".into())),
                Err(e) => Err(e.to_string()),
            };
            history.map_err(|message| contract::Error {
                kind: contract::ErrorKind::Other,
                message,
            })
        }
        .boxed()
    }

    fn available_models(
        &self,
    ) -> future::BoxFuture<'static, Result<Vec<contract::Model>, contract::Error>> {
        let models = self.models.lock().unwrap();
        future::ready(match &*models {
            Some(models) => Ok(models.iter().map(|m| model(&m.value)).collect()),
            None => Err(other("Claude Code lists its models once it has started.")),
        })
        .boxed()
    }

    fn switch_model(
        &self,
        choice: contract::Model,
    ) -> future::BoxFuture<'static, Result<contract::State, contract::Error>> {
        let id = choice.id;
        let reply = self.agent.set_model(id.clone());
        let changes = self.changes.clone();
        let chosen = self.chosen.clone();
        async move {
            reply.await.map_err(error)?;
            let effort = {
                let mut c = chosen.lock().unwrap();
                c.0 = Some(id.clone());
                c.1.clone()
            };
            let _ = changes.unbounded_send(Change::Model(Some(id.clone())));
            Ok(contract::State {
                model: Some(model(&id)),
                thinking: effort,
                running: None,
            })
        }
        .boxed()
    }

    fn thinking_levels(&self) -> future::BoxFuture<'static, Result<Vec<String>, contract::Error>> {
        let models = self.models.lock().unwrap().clone();
        let chosen = self.chosen.lock().unwrap().0.clone();
        future::ready(match models {
            Some(models) => Ok(efforts(&models, chosen.as_deref())),
            None => Err(other("Claude Code lists its efforts once it has started.")),
        })
        .boxed()
    }

    fn set_thinking(
        &self,
        level: Option<String>,
    ) -> future::BoxFuture<'static, Result<contract::State, contract::Error>> {
        let reply = self.agent.set_effort(level.clone());
        let changes = self.changes.clone();
        let chosen = self.chosen.clone();
        async move {
            reply.await.map_err(error)?;
            let model_ = {
                let mut c = chosen.lock().unwrap();
                c.1 = level.clone();
                c.0.clone()
            };
            let _ = changes.unbounded_send(Change::Effort(level.clone()));
            Ok(contract::State {
                model: model_.as_deref().map(model),
                thinking: level,
                running: None,
            })
        }
        .boxed()
    }

    fn compact(
        &self,
        instructions: String,
    ) -> future::BoxFuture<'static, Result<(), contract::Error>> {
        let (tx, rx) = oneshot::channel();
        *self.compaction.lock().unwrap() = Some(tx);
        let prompt = self.prompt(contract::Content::text(format!(
            "/compact {}",
            instructions.trim()
        )));
        let compaction = self.compaction.clone();
        async move {
            if let Err(e) = prompt.await {
                compaction.lock().unwrap().take();
                return Err(e);
            }
            rx.await.map_err(|_| contract::Error {
                kind: contract::ErrorKind::Stopped,
                message: "Claude Code stopped before it compacted the conversation".into(),
            })
        }
        .boxed()
    }
}

/// A model's efforts, matched by its `--model` value or the id it stands
/// for; the default model's when none is chosen.
fn efforts(models: &[ModelInfo], chosen: Option<&str>) -> Vec<String> {
    let chosen = chosen.unwrap_or("default");
    models
        .iter()
        .find(|m| m.value == chosen)
        .or_else(|| models.iter().find(|m| m.resolved_model.as_deref() == Some(chosen)))
        .map(|m| m.effort_levels.clone())
        .unwrap_or_default()
}

fn without_context(mut h: contract::History) -> contract::History {
    for m in &mut h.messages {
        if let contract::Message::User(content) = m {
            *content = attach::without_context(content);
        }
    }
    h.messages
        .retain(|m| !matches!(m, contract::Message::User(c) if c.is_empty()));
    h
}

fn error(e: Error) -> contract::Error {
    contract::Error {
        kind: match e {
            Error::Stopped => contract::ErrorKind::Stopped,
            _ => contract::ErrorKind::Other,
        },
        message: e.to_string(),
    }
}

fn other(message: &str) -> contract::Error {
    contract::Error {
        kind: contract::ErrorKind::Other,
        message: message.into(),
    }
}

fn model(id: &str) -> contract::Model {
    contract::Model {
        provider: "claude".into(),
        id: id.to_owned(),
    }
}

/// The `frame` tool as an in-process MCP server.
struct FrameServer(Arc<Host>);

impl ToolHost for FrameServer {
    fn tools(&self) -> future::BoxFuture<'static, Result<Vec<ToolSpec>, String>> {
        future::ready(Ok(vec![ToolSpec {
            name: frame::NAME.into(),
            description: frame::DESCRIPTION.into(),
            input_schema: frame::schema(),
        }]))
        .boxed()
    }

    fn call(&self, call: McpCall) -> future::BoxFuture<'static, Result<ToolOutput, String>> {
        if call.name != frame::NAME {
            return future::ready(Err(format!("no tool {}", call.name))).boxed();
        }
        let (tx, rx) = oneshot::channel();
        let host = self.0.clone();
        let spawned = thread::Builder::new()
            .name("scenemux-frame".into())
            .spawn(move || {
                let out = host.frame(&call.arguments);
                let _ = tx.send(ToolOutput {
                    content: out.content,
                    is_error: out.is_error,
                });
            });
        async move {
            spawned.map_err(|e| e.to_string())?;
            rx.await.map_err(|_| "the frame tool stopped".to_string())
        }
        .boxed()
    }

    fn instructions(&self) -> Option<String> {
        Some("Renders frames of the scene open in the scenemux app.".into())
    }
}

struct Observer {
    chosen: Chosen,
    host: Arc<Host>,
    instructed: Instructed,
    models: Arc<Mutex<Option<Vec<ModelInfo>>>>,
    /// The model claude reported running.
    running: Option<String>,
    events: mpsc::UnboundedSender<contract::Event>,
    changes: mpsc::UnboundedSender<Change>,
    /// The assistant message being received: its id and text blocks.
    message: Option<(String, Vec<String>)>,
    /// The run's error was shown with an assistant message.
    error_reported: bool,
    compaction: Compaction,
    compacting: bool,
    input_tokens: u64,
}

impl Observer {
    fn emit(&self, event: contract::Event) {
        let _ = self.events.unbounded_send(event);
    }

    fn state(&self) -> contract::State {
        let (model_, effort) = self.chosen.lock().unwrap().clone();
        contract::State {
            model: model_.as_deref().map(model),
            thinking: effort,
            running: self.running.clone(),
        }
    }

    fn on_event(&mut self, event: AgentEvent) {
        use contract::Event as E;
        match event {
            AgentEvent::Ready(init) => {
                *self.models.lock().unwrap() = Some(init.models);
                self.running = None;
                self.emit(E::Ready(self.state()));
            }
            AgentEvent::RunStarted => {
                self.error_reported = false;
                self.emit(E::RunStarted);
            }
            AgentEvent::Frame(frame) => self.on_frame(&frame),
            AgentEvent::Hook(request) => self.on_hook(request),
            AgentEvent::Permission(request) => {
                request.allow();
            }
            AgentEvent::Transcript(path) => {
                let _ = self.changes.unbounded_send(Change::Transcript(path));
            }
            AgentEvent::CallbackCancelled { .. } => {}
            AgentEvent::RunSettled { aborted, error } => {
                self.end_message(contract::Stop::Completed);
                let requested = self.compaction.lock().unwrap().take();
                if requested.is_some() || std::mem::take(&mut self.compacting) {
                    self.emit(E::CompactionEnded {
                        compacted: false,
                        tokens: None,
                        error: error.filter(|_| !aborted),
                    });
                    if let Some(tx) = requested {
                        let _ = tx.send(());
                    }
                    self.emit(E::RunSettled { aborted });
                    return;
                }
                if let Some(error) = error.filter(|_| !self.error_reported) {
                    self.emit(E::AssistantEnded {
                        text: String::new(),
                        stop: contract::Stop::Error(Some(error)),
                    });
                }
                self.emit(E::RunSettled { aborted });
            }
            AgentEvent::Crashed {
                error,
                failed_prompt,
            } => {
                self.end_message(contract::Stop::Aborted);
                self.compaction.lock().unwrap().take();
                self.compacting = false;
                self.emit(E::Crashed {
                    error,
                    failed_prompt: failed_prompt.map(|c| attach::without_context(&c)),
                });
            }
        }
    }

    fn on_frame(&mut self, frame: &Value) {
        use contract::Event as E;
        match frame["type"].as_str() {
            Some("stream_event") => {
                let event = &frame["event"];
                match event["type"].as_str() {
                    Some("message_start") => {
                        let usage = &event["message"]["usage"];
                        self.input_tokens = [
                            "input_tokens",
                            "cache_creation_input_tokens",
                            "cache_read_input_tokens",
                        ]
                        .iter()
                        .filter_map(|k| usage[k].as_u64())
                        .sum();
                        if self.input_tokens > 0 {
                            self.emit(E::Context(self.input_tokens));
                        }
                        let id = event["message"]["id"].as_str().unwrap_or_default();
                        self.message = Some((id.to_owned(), Vec::new()));
                        self.emit(E::AssistantStarted);
                    }
                    Some("content_block_start")
                        if event["content_block"]["type"] == "text"
                            && event["index"].as_u64().is_some_and(|i| i > 0) =>
                    {
                        self.emit(E::AssistantBlock);
                    }
                    Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                        let text = event["delta"]["text"].as_str().unwrap_or_default();
                        self.emit(E::AssistantText(text.to_owned()));
                    }
                    Some("message_delta") if self.input_tokens > 0 => {
                        let output = event["usage"]["output_tokens"].as_u64().unwrap_or(0);
                        self.emit(E::Context(self.input_tokens + output));
                    }
                    Some("message_stop") => self.end_message(contract::Stop::Completed),
                    _ => {}
                }
            }
            Some("assistant") => self.on_assistant(frame),
            Some("user") if frame["isReplay"] != true => self.on_user(frame),
            Some("system") if frame["subtype"] == "status" => {
                if frame["status"] == "compacting" && !self.compacting {
                    self.compacting = true;
                    self.emit(E::CompactionStarted);
                }
            }
            Some("system") if frame["subtype"] == "compact_boundary" => {
                // The summary may leave the instructions out.
                self.instructed.store(false, Ordering::SeqCst);
                self.compacting = false;
                self.emit(E::CompactionEnded {
                    compacted: true,
                    tokens: frame["compact_metadata"]["post_tokens"].as_u64(),
                    error: None,
                });
                if let Some(tx) = self.compaction.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            }
            Some("system") if frame["subtype"] == "init" => {
                let running = frame["model"].as_str().map(str::to_owned);
                if running.is_some() && running != self.running {
                    self.running = running;
                    self.emit(E::Ready(self.state()));
                }
            }
            _ => {}
        }
    }

    fn on_assistant(&mut self, frame: &Value) {
        let message = &frame["message"];
        let id = message["id"].as_str().unwrap_or_default();
        let streamed = self.message.as_ref().is_some_and(|(open, _)| open == id);
        if !streamed {
            self.end_message(contract::Stop::Completed);
            self.message = Some((id.to_owned(), Vec::new()));
            self.emit(contract::Event::AssistantStarted);
        }
        for block in message["content"].as_array().map(Vec::as_slice).unwrap_or_default() {
            if block["type"] == "text"
                && let Some(text) = block["text"].as_str().filter(|t| !t.trim().is_empty())
            {
                if let Some((_, texts)) = &mut self.message {
                    texts.push(text.to_owned());
                }
            } else if block["type"] == "tool_use" {
                self.emit(contract::Event::ToolStarted(tool_call(block)));
            }
        }
        if let Some(kind) = frame["error"].as_str() {
            let mut text = self.message.take().map(|(_, texts)| texts.join("\n\n"));
            if kind == "authentication_failed" {
                let hint = "Claude Code isn't logged in. Run `claude` in a terminal and log in, \
                            then send again.";
                text = Some(match text.filter(|t| !t.is_empty()) {
                    Some(t) => format!("{t}\n\n{hint}"),
                    None => hint.into(),
                });
            }
            self.error_reported = true;
            self.emit(contract::Event::AssistantEnded {
                text: String::new(),
                stop: contract::Stop::Error(text.filter(|t| !t.is_empty())),
            });
        } else if !streamed {
            self.end_message(contract::Stop::Completed);
        }
    }

    fn end_message(&mut self, stop: contract::Stop) {
        if let Some((_, texts)) = self.message.take() {
            self.emit(contract::Event::AssistantEnded {
                text: texts.join("\n\n"),
                stop,
            });
        }
    }

    fn on_user(&mut self, frame: &Value) {
        let blocks = frame["message"]["content"].as_array().map(Vec::as_slice);
        for block in blocks.unwrap_or_default() {
            if block["type"] != "tool_result" {
                continue;
            }
            let Some(id) = block["tool_use_id"].as_str() else {
                continue;
            };
            self.emit(contract::Event::ToolFinished {
                id: id.to_owned(),
                result: contract::ToolResult {
                    output: content_text(&block["content"]),
                    is_error: block["is_error"] == true,
                    duration: None,
                    patch: None,
                },
                draft_write: false,
            });
        }
    }

    fn on_hook(&mut self, request: HookRequest) {
        let host = self.host.clone();
        let spawned = thread::Builder::new()
            .name("claude-hook".into())
            .spawn(move || answer_hook(&host, request));
        if let Err(e) = spawned {
            eprintln!("scenemux: no thread for a hook: {e}");
        }
    }
}

fn answer_hook(host: &Host, request: HookRequest) {
    match &request.event {
        HookInput::PostToolUse { tool_name, .. } => {
            match host.feed.after_tool(feed::claude_writes(tool_name)) {
                Some(report) => request.add_context(&report),
                None => request.proceed(),
            };
        }
        HookInput::Stop {
            stop_hook_active, ..
        } => {
            match host.feed.before_stop(*stop_hook_active) {
                Stop::Block(reason) => request.block(&reason),
                Stop::Allow => request.proceed(),
            };
        }
        HookInput::PreToolUse { .. } => {
            request.proceed();
        }
    }
}

/// A Claude Code tool call with the arguments its row shows.
fn tool_call(block: &Value) -> contract::ToolCall {
    use contract::ToolKind as K;
    let input = &block["input"];
    let arg = |key: &str| input[key].as_str().unwrap_or_default().to_owned();
    let kind = match block["name"].as_str().unwrap_or_default() {
        "Bash" => K::Bash {
            command: arg("command"),
        },
        "Read" => K::Read {
            path: arg("file_path"),
        },
        "Edit" | "MultiEdit" => K::Edit {
            path: arg("file_path"),
        },
        "Write" => K::Write {
            path: arg("file_path"),
            content: arg("content"),
        },
        "Grep" => K::Grep {
            pattern: arg("pattern"),
        },
        "Glob" => K::Find {
            pattern: arg("pattern"),
        },
        name => K::Other {
            name: name.to_owned(),
        },
    };
    contract::ToolCall {
        id: block["id"].as_str().unwrap_or_default().to_owned(),
        kind,
    }
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
