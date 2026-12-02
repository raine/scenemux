//! The chat panel in the scene's column: the conversation with the
//! scene's agent, the composer with its annotation chips, and the agent's
//! model and effort.
//!
//! Everything it draws stays inside the column, so nothing covers the
//! scene. The agent's events are applied in batches, at most one per
//! frame, with consecutive text deltas joined: the transcript re-reads a
//! streamed reply's Markdown on every delta it is given.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chat_agent::transcript::{self, DiffLine, Item, Retry, Target, Transcript};
use chat_agent::{self as contract, Content, Event, ToolKind};
use futures::{FutureExt, StreamExt};
use gpui::prelude::*;
use gpui::{
    AnyElement, AnyView, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontStyle,
    FontWeight, HighlightStyle, ImageFormat, ListAlignment, ListState, ObjectFit, SharedString,
    StrikethroughStyle, StyledText, Task, UnderlineStyle, Window, actions, div, img, list, px,
    relative,
};
use markup::{Block, Span};

use super::agent::{self, Chat, Spec};
use super::attach::{self, Chip};
use super::exe;
use super::host::Host;
use super::record::{Backend, ChatRecord, SentNote};
use crate::geometry::Region;
use crate::notes::{self, Annotation, ShotStatus};
use crate::selectable::Selection;
use crate::theme::current as theme_now;
use crate::text_input::TextInput;
use crate::theme::text;
use crate::ui;

use super::frame;

actions!(scenemux_chat, [Send, Stop]);

/// The shortest time between two batches of events.
const FRAME: Duration = Duration::from_millis(16);

/// What the panel asks of the scene it's in.
pub enum PanelEvent {
    /// Move the player to an annotation's time and show its region.
    Seek { t: f64, region: Option<Region> },
    /// The chat's record changed; save it.
    Changed,
}

pub struct ChatPanel {
    scene: PathBuf,
    root: PathBuf,
    data_dir: PathBuf,
    env: Vec<(OsString, OsString)>,
    host: Arc<Host>,
    pub record: ChatRecord,
    agent: Option<Chat>,
    /// Counts agents started, so events of a retired one are dropped.
    instance: u64,
    transcript: Transcript,
    list: ListState,
    /// Whether the list ends with the row that says the agent is at work.
    activity_shown: bool,
    /// When the activity row appeared, which its wave starts from.
    activity_since: Option<Instant>,
    /// Redraws the chat while its loops show.
    ticker: ui::LoopTicker,
    composer: Entity<TextInput>,
    focus: FocusHandle,
    /// Annotations attached to the next message.
    pub chips: Vec<Annotation>,
    state: Option<contract::State>,
    /// Why the agent couldn't start.
    problem: Option<String>,
    /// The model and effort lists, while the picker is open.
    picker: Option<Picker>,
    images: HashMap<u64, Arc<gpui::Image>>,
    pacing: Option<Pacing>,
    _tasks: Vec<Task<()>>,
    /// Drawn between the transcript and the composer: the scene's
    /// kept notes and error details.
    slot: Option<AnyView>,
    /// Messages waiting to be sent, oldest first: each goes once the agent
    /// is idle and its notes' screenshots are done.
    outbox: VecDeque<Outgoing>,
    /// Numbers the outbox's messages, for their rows' ids.
    next_outgoing: u64,
    /// New chat asks first while the chat has started.
    confirm_new: bool,
    mono: SharedString,
    /// What's selected in each item's text, by item.
    selections: HashMap<usize, Selection>,
}

/// A message in the outbox: the composer's text and the notes after it.
struct Outgoing {
    id: u64,
    text: String,
    notes: Vec<Annotation>,
}

impl Outgoing {
    fn ready(&self) -> bool {
        self.notes.iter().all(|n| n.shot.status != ShotStatus::Rendering)
    }
}

struct Picker {
    models: Result<Vec<contract::Model>, String>,
    efforts: Vec<String>,
}

impl EventEmitter<PanelEvent> for ChatPanel {}

impl Focusable for ChatPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ChatPanel {
    pub fn new(
        scene: PathBuf,
        root: PathBuf,
        data_dir: PathBuf,
        host: Arc<Host>,
        record: ChatRecord,
        cx: &mut Context<Self>,
    ) -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(400.));
        list.set_follow_mode(gpui::FollowMode::Tail);
        let mut this = ChatPanel {
            scene,
            root,
            data_dir,
            env: std::env::vars_os().collect(),
            host,
            record,
            agent: None,
            instance: 0,
            transcript: Transcript::default(),
            list,
            activity_shown: false,
            activity_since: None,
            ticker: ui::LoopTicker::default(),
            composer: cx.new(|cx| TextInput::multiline("Ask the agent…", 8, cx)),
            focus: cx.focus_handle(),
            chips: vec![],
            state: None,
            problem: None,
            picker: None,
            images: HashMap::new(),
            pacing: std::env::var_os("SCENEMUX_PACING").map(|_| Pacing::default()),
            _tasks: vec![],
            slot: None,
            outbox: VecDeque::new(),
            next_outgoing: 0,
            confirm_new: false,
            mono: crate::theme::mono(cx),
            selections: HashMap::new(),
        };
        // The Latest pill shows while the list doesn't follow the end.
        let id = cx.entity_id();
        this.list.set_scroll_handler(move |_, _, cx| cx.notify(id));
        if this.record.started() {
            this.start(cx);
            this.load_history(cx);
        }
        this
    }

    pub fn busy(&self) -> bool {
        self.transcript.busy
    }

    /// The agent's name, for lines that talk about it.
    pub fn agent_name(&self) -> &'static str {
        self.record.backend.name()
    }

    /// Starts the agent for the record, unless it runs.
    fn start(&mut self, cx: &mut Context<Self>) -> Option<Chat> {
        if let Some(agent) = &self.agent {
            return Some(agent.clone());
        }
        let backend = self.record.backend;
        let program = match exe::find(backend, |k| {
            self.env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone())
        }) {
            Ok(p) => p,
            Err(e) => {
                self.problem = Some(e);
                cx.notify();
                return None;
            }
        };
        let spec = Spec {
            program,
            scene: self.scene.clone(),
            root: self.root.clone(),
            dir: self.record.dir(&self.data_dir),
            data_dir: self.data_dir.clone(),
            env: self.env.clone(),
            record: self.record.clone(),
            host: self.host.clone(),
        };
        let (agent, mut events, mut changes) = match agent::start(spec) {
            Ok(started) => started,
            Err(e) => {
                self.problem = Some(format!("{} didn't start: {e}", backend.name()));
                cx.notify();
                return None;
            }
        };
        self.problem = None;
        self.instance += 1;
        let instance = self.instance;
        if self.record.backend == Backend::Pi && self.record.session_file.is_none() {
            self.record.session_file = Some(super::pi::session_file(&self.record.dir(&self.data_dir)));
            cx.emit(PanelEvent::Changed);
        }
        let pump = cx.spawn(async move |this, cx| {
            while let Some(first) = events.next().await {
                let mut batch = vec![first];
                while let Some(Some(e)) = events.next().now_or_never() {
                    batch.push(e);
                }
                let alive = this
                    .update(cx, |this, cx| {
                        if this.instance == instance {
                            this.apply(coalesce(batch), cx);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(FRAME).await;
            }
        });
        let records = cx.spawn(async move |this, cx| {
            while let Some(change) = changes.next().await {
                let alive = this
                    .update(cx, |this, cx| {
                        if this.instance == instance && agent::apply(&mut this.record, change) {
                            cx.emit(PanelEvent::Changed);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        self._tasks = vec![pump, records];
        self.agent = Some(agent.clone());
        Some(agent)
    }

    fn load_history(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = self.agent.clone() else {
            return;
        };
        let instance = self.instance;
        cx.spawn(async move |this, cx| {
            let history = agent.history().await;
            this.update(cx, |this, cx| {
                if this.instance != instance {
                    return;
                }
                match history {
                    Ok(h) => {
                        let mut items = transcript::history(&h.messages);
                        if h.earlier > 0 {
                            let from = this.record.forked_from.as_deref().unwrap_or("its source");
                            items.insert(
                                0,
                                Item::Notice(format!(
                                    "Forked from {from}, after {} earlier messages",
                                    h.earlier
                                )),
                            );
                        } else if let Some(from) = &this.record.forked_from {
                            items.insert(0, Item::Notice(format!("Forked from {from}")));
                        }
                        if this.transcript.context.is_none() {
                            this.transcript.context = h.context;
                        }
                        this.transcript.prepend(items);
                    }
                    Err(e) => this.transcript.history_failed(&e.message),
                }
                this.sync_list();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn apply(&mut self, events: Vec<Event>, cx: &mut Context<Self>) {
        let now = Instant::now();
        for e in &events {
            match e {
                Event::Ready(state) => self.state = Some(state.clone()),
                Event::Crashed { .. } => self.state = None,
                _ => {}
            }
            self.transcript.apply(e, now);
        }
        self.flush_outbox(cx);
        self.sync_list();
        cx.notify();
    }

    /// Tells the list which rows changed, including the activity row after
    /// the transcript.
    fn sync_list(&mut self) {
        let rows = self.list.item_count();
        let old = rows - usize::from(self.activity_shown);
        let want = self.needs_activity_row();
        let items = self.transcript.items.len();
        if let Some(from) = self.transcript.take_change(old) {
            self.list.splice(from..rows, items - from + usize::from(want));
        } else if want != self.activity_shown {
            self.list.splice(items..rows, usize::from(want));
        }
        if want && !self.activity_shown {
            self.activity_since = Some(Instant::now());
        }
        self.activity_shown = want;
    }

    /// A streamed reply and a running tool show their own progress; the row
    /// covers the waits between them.
    fn needs_activity_row(&self) -> bool {
        let t = &self.transcript;
        t.compacting
            || (t.busy
                && match t.items.last() {
                    Some(Item::Assistant { .. }) => false,
                    Some(Item::Tool(tool)) => !tool.running(),
                    _ => true,
                })
    }

    /// The row at the end of the chat while the agent works, its label
    /// lit by a wave that crosses it.
    fn render_activity_row(&self) -> AnyElement {
        let t = theme_now();
        let label: SharedString = if self.transcript.compacting {
            "Compacting the conversation…".into()
        } else if self.state.is_none() {
            format!("Starting {}…", self.record.backend.short_name()).into()
        } else {
            "Thinking…".into()
        };
        // Resolve the muted colour onto the panel so the wave can reach
        // full contrast.
        let base = t.panel.blend(t.tx3);
        let lit = t.tx;
        let elapsed = self.activity_since.map_or(0., |s| s.elapsed().as_secs_f32());
        let highlights = label.char_indices().enumerate().map(|(i, (at, c))| {
            let w = wave(elapsed - i as f32 * WAVE_STAGGER);
            let style = HighlightStyle { color: Some(lit.opacity(w)), ..Default::default() };
            (at..at + c.len_utf8(), style)
        });
        div()
            .px(px(14.))
            .pt(px(8.))
            .pb(px(12.))
            .text_size(text::body())
            .text_color(base)
            .child(gpui::StyledText::new(label.clone()).with_highlights(highlights))
            .into_any_element()
    }

    /// Attaches an annotation to the next message, with its text in the
    /// composer.
    pub fn attach(&mut self, note: Annotation, window: &mut Window, cx: &mut Context<Self>) {
        let text = note.text.trim().to_string();
        if !text.is_empty() {
            self.composer.update(cx, |c, cx| {
                let now = c.text().trim_end().to_string();
                let joined = if now.is_empty() {
                    text
                } else {
                    format!("{now}\n\n{text}")
                };
                c.set_text(&joined, window, cx);
            });
        }
        self.chips.retain(|c| c.id != note.id);
        self.chips.push(note);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// An attached annotation's screenshot finished or failed.
    pub fn set_chip_status(&mut self, id: &str, status: ShotStatus, cx: &mut Context<Self>) {
        let waiting = self.outbox.iter_mut().flat_map(|m| m.notes.iter_mut());
        if let Some(c) = self.chips.iter_mut().chain(waiting).find(|c| c.id == id) {
            c.shot.status = status;
            cx.notify();
        }
        self.flush_outbox(cx);
    }

    pub fn set_slot(&mut self, view: AnyView) {
        self.slot = Some(view);
    }

    /// Whether the composer has text.
    pub fn has_draft(&self, cx: &App) -> bool {
        !self.composer.read(cx).text().trim().is_empty()
    }

    /// Sends `notes` as one message, after the composer's text when
    /// `with_draft`, as soon as their screenshots are done and the agent is
    /// idle.
    pub fn send_notes(
        &mut self,
        with_draft: bool,
        notes: Vec<Annotation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = if with_draft {
            let text = self.composer.read(cx).text().trim().to_string();
            self.composer.update(cx, |c, cx| c.reset(window, cx));
            text
        } else {
            String::new()
        };
        self.enqueue(text, notes, cx);
    }

    fn enqueue(&mut self, text: String, notes: Vec<Annotation>, cx: &mut Context<Self>) {
        self.next_outgoing += 1;
        self.outbox.push_back(Outgoing {
            id: self.next_outgoing,
            text,
            notes,
        });
        self.flush_outbox(cx);
        cx.notify();
    }

    /// Sends the outbox's first message if it and the agent are ready.
    fn flush_outbox(&mut self, cx: &mut Context<Self>) {
        if self.transcript.busy || !self.outbox.front().is_some_and(Outgoing::ready) {
            return;
        }
        let Some(m) = self.outbox.pop_front() else { return };
        let content = attach::message(&m.text, &m.notes, &self.scene);
        self.record.sent.extend(m.notes.into_iter().map(SentNote::of));
        cx.emit(PanelEvent::Changed);
        self.prompt(content, cx);
    }

    /// Puts the outbox's messages back in the composer, after its text, and
    /// their notes back among its chips.
    fn unqueue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.outbox.is_empty() {
            return;
        }
        let draft = self.composer.read(cx).text().trim().to_string();
        let mut texts: Vec<String> = Vec::new();
        for m in self.outbox.drain(..) {
            if !m.text.is_empty() {
                texts.push(m.text);
            }
            self.chips.extend(m.notes);
        }
        if !draft.is_empty() {
            texts.push(draft);
        }
        let text = texts.join("\n\n");
        self.composer.update(cx, |c, cx| c.set_text(&text, window, cx));
        cx.notify();
    }

    pub fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        let f = self.composer.read(cx).focus_handle(cx);
        window.focus(&f, cx);
    }

    /// Sends the composer's message, or queues it while the agent works or
    /// its screenshots render.
    fn send(&mut self, _: &Send, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).text().trim().to_string();
        if text.is_empty() && self.chips.is_empty() {
            return;
        }
        let notes = std::mem::take(&mut self.chips);
        self.composer.update(cx, |c, cx| c.reset(window, cx));
        self.enqueue(text, notes, cx);
    }

    /// Sends a message the app wrote, such as the scene's errors.
    pub fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.transcript.busy {
            self.prompt(Content::text(text), cx);
        }
    }

    fn prompt(&mut self, content: Vec<Content>, cx: &mut Context<Self>) {
        self.transcript.sent(content.clone());
        self.sync_list();
        self.list.scroll_to_end();
        cx.notify();
        let Some(agent) = self.start(cx) else {
            let why = self.problem.clone().unwrap_or_default();
            self.transcript.send_failed(why);
            self.sync_list();
            return;
        };
        let instance = self.instance;
        cx.spawn(async move |this, cx| {
            let reply = agent.prompt(content).await;
            this.update(cx, |this, cx| {
                if this.instance != instance {
                    return;
                }
                match reply {
                    Ok(contract::Prompted::Running) => {}
                    Ok(contract::Prompted::Handled) => {
                        this.transcript.handled();
                        this.flush_outbox(cx);
                    }
                    Err(e) => this.transcript.send_failed(e.message),
                }
                this.sync_list();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn stop(&mut self, _: &Stop, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_agent(window, cx);
    }

    /// Interrupts the agent's turn and returns the queued messages to the
    /// composer, so none starts once the run ends.
    pub fn stop_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unqueue(window, cx);
        if let Some(agent) = &self.agent {
            let abort = agent.abort();
            cx.background_spawn(async move {
                let _ = abort.await;
            })
            .detach();
        }
    }

    /// Replaces the chat with a new one on `backend`, retiring the agent
    /// first so its process ends.
    pub fn new_chat(&mut self, backend: Backend, cx: &mut Context<Self>) {
        self.replace(ChatRecord::fresh(backend), cx);
    }

    /// Replaces the chat with `record`, such as a fork.
    pub fn replace(&mut self, record: ChatRecord, cx: &mut Context<Self>) {
        if let Some(agent) = self.agent.take() {
            let abort = agent.abort();
            cx.background_spawn(async move {
                let _ = abort.await;
                drop(agent);
            })
            .detach();
        }
        self.instance += 1;
        self._tasks.clear();
        self.record = record;
        self.transcript = Transcript::default();
        self.outbox.clear();
        self.selections.clear();
        self.list.reset(0);
        self.state = None;
        self.problem = None;
        self.picker = None;
        cx.emit(PanelEvent::Changed);
        if self.record.started() {
            self.start(cx);
            self.load_history(cx);
        }
        cx.notify();
    }

    fn toggle_picker(&mut self, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            cx.notify();
            return;
        }
        let Some(agent) = self.start(cx) else {
            return;
        };
        let instance = self.instance;
        cx.spawn(async move |this, cx| {
            // Claude Code lists its models once a process is up.
            let _ = agent.focus();
            let mut models = agent.available_models().await;
            for _ in 0..40 {
                if models.is_ok() {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
                models = agent.available_models().await;
            }
            let efforts = agent.thinking_levels().await.unwrap_or_default();
            this.update(cx, |this, cx| {
                if this.instance == instance {
                    this.picker = Some(Picker {
                        models: models.map_err(|e| e.message),
                        efforts,
                    });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn pick_model(&mut self, model: contract::Model, cx: &mut Context<Self>) {
        let Some(agent) = self.agent.clone() else { return };
        self.picker = None;
        let instance = self.instance;
        cx.spawn(async move |this, cx| {
            let r = agent.switch_model(model).await;
            this.update(cx, |this, cx| {
                if this.instance != instance {
                    return;
                }
                match r {
                    // The model the last run reported is the old one; the
                    // header shows the choice until a run reports again.
                    Ok(state) => {
                        let mut state = merge(this.state.take(), state);
                        state.running = None;
                        this.state = Some(state);
                    }
                    Err(e) => this.problem = Some(format!("Couldn't switch the model: {}", e.message)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn pick_effort(&mut self, effort: Option<String>, cx: &mut Context<Self>) {
        let Some(agent) = self.agent.clone() else { return };
        self.picker = None;
        let instance = self.instance;
        cx.spawn(async move |this, cx| {
            let r = agent.set_thinking(effort).await;
            this.update(cx, |this, cx| {
                if this.instance != instance {
                    return;
                }
                match r {
                    Ok(state) => this.state = Some(merge(this.state.take(), state)),
                    Err(e) => this.problem = Some(format!("Couldn't set the effort: {}", e.message)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn retry(&mut self, ix: usize, cx: &mut Context<Self>) {
        match self.transcript.retry_at(ix).cloned() {
            Some(Retry::Prompt(content)) => self.prompt(content, cx),
            Some(Retry::History) => {
                self.transcript.retrying_history();
                self.sync_list();
                self.load_history(cx);
            }
            None => {}
        }
    }

    fn image(&mut self, image: &contract::Image) -> Option<Arc<gpui::Image>> {
        use base64::Engine as _;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        image.data.hash(&mut h);
        let key = h.finish();
        if let Some(i) = self.images.get(&key) {
            return Some(i.clone());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&image.data)
            .ok()?;
        let format = match image.media_type.as_str() {
            "image/jpeg" => ImageFormat::Jpeg,
            "image/webp" => ImageFormat::Webp,
            "image/gif" => ImageFormat::Gif,
            _ => ImageFormat::Png,
        };
        let i = Arc::new(gpui::Image::from_bytes(format, bytes));
        self.images.insert(key, i.clone());
        Some(i)
    }
}

/// `state` over what was known: a switch's answer leaves out what it
/// didn't change.
fn merge(old: Option<contract::State>, new: contract::State) -> contract::State {
    let old = old.unwrap_or(contract::State {
        model: None,
        thinking: None,
        running: None,
    });
    contract::State {
        model: new.model.or(old.model),
        thinking: new.thinking.or(old.thinking),
        running: new.running.or(old.running),
    }
}

/// `events` with each run of text deltas joined into one.
pub fn coalesce(events: Vec<Event>) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    for e in events {
        if let (Event::AssistantText(more), Some(Event::AssistantText(text))) = (&e, out.last_mut())
        {
            text.push_str(more);
            continue;
        }
        out.push(e);
    }
    out
}

/// Render intervals while a reply streams, logged with SCENEMUX_PACING.
#[derive(Default)]
struct Pacing {
    last: Option<Instant>,
    gaps: Vec<Duration>,
    since: Option<Instant>,
}

impl Pacing {
    fn frame(&mut self, busy: bool) {
        let now = Instant::now();
        if !busy {
            self.last = None;
            return;
        }
        if let Some(last) = self.last {
            self.gaps.push(now - last);
        }
        self.last = Some(now);
        let since = *self.since.get_or_insert(now);
        if now - since >= Duration::from_secs(2) && !self.gaps.is_empty() {
            let mut g = std::mem::take(&mut self.gaps);
            g.sort();
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            eprintln!(
                "scenemux: pacing: {} frames, median {:.1} ms, p95 {:.1} ms, max {:.1} ms",
                g.len() + 1,
                ms(g[g.len() / 2]),
                ms(g[g.len() * 95 / 100]),
                ms(g[g.len() - 1])
            );
            self.since = Some(now);
        }
    }
}

// ---------- Rendering ----------

/// A PNG's width and height, from its header.
fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..8)? != b"\x89PNG\r\n\x1a\n" || bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    let be = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    Some((be(16)?, be(20)?))
}

fn muted(s: impl Into<SharedString>) -> gpui::Div {
    div().text_color(theme_now().tx3).child(s.into())
}

/// A borderless 22 px button for the composer's footer and the header.
fn chip_btn(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let t = theme_now();
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(22.))
        .px(px(7.))
        .rounded(px(5.))
        .text_size(px(11.5))
        .text_color(t.tx2)
        .whitespace_nowrap()
        .hover(move |s| s.bg(t.raise2).text_color(t.tx))
}

/// How long the wave takes to cross the activity label.
const WAVE_PERIOD: f32 = 1.8;
/// How far behind its predecessor each letter of the label brightens.
const WAVE_STAGGER: f32 = 0.045;

/// The wave's brightness at `time` seconds: rises over the first 15% of
/// each period, settles by 40%, then rests.
fn wave(time: f32) -> f32 {
    let p = time.rem_euclid(WAVE_PERIOD) / WAVE_PERIOD;
    let rise = if p < 0.15 {
        p / 0.15
    } else if p < 0.4 {
        1. - (p - 0.15) / 0.25
    } else {
        0.
    };
    rise * rise * (3. - 2. * rise)
}

/// A dot that fades in and out while something runs. The view showing it
/// keeps a [`ui::LoopTicker`] running.
pub(crate) fn pulse(size: f32, color: gpui::Hsla) -> AnyElement {
    let p = ui::loop_clock().fract();
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(color)
        .opacity(1.0 - 0.65 * (1.0 - (2.0 * p - 1.0).abs()))
        .into_any_element()
}

/// A path as the row shows it: relative to the scene's repository.
fn display_path(path: &str, root: &Path) -> String {
    Path::new(path)
        .strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.to_string())
}

fn tool_icon(kind: &ToolKind) -> &'static str {
    match kind {
        ToolKind::Bash { .. } => "terminal",
        ToolKind::Read { .. } | ToolKind::Write { .. } | ToolKind::Ls { .. } => "file",
        ToolKind::Edit { .. } => "pencil",
        ToolKind::Grep { .. } | ToolKind::Find { .. } => "target",
        ToolKind::Other { .. } => "sparkle",
    }
}

/// Whether a tool is scenemux's own `frame`, however the agent prefixes
/// its tools.
fn is_frame_tool(kind: &ToolKind) -> bool {
    matches!(kind, ToolKind::Other { name } if name == frame::NAME || name.ends_with(&format!("__{}", frame::NAME)))
}

/// The time, frame and whether a region, from the frame tool's result.
fn frame_seen(output: &str) -> Option<(f64, u64, bool)> {
    let rest = output.strip_prefix("Frame ")?;
    let (f, rest) = rest.split_once(" at t=")?;
    let (t, _) = rest.split_once(" s")?;
    Some((t.parse().ok()?, f.parse().ok()?, output.contains("The region ")))
}

impl ChatPanel {
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme_now();
        let busy = self.transcript.busy;
        let name = self.record.backend.name();
        // The Claude starburst's thin rays need more room than pi's solid
        // blocks to look the same size.
        let (mark, mark_size) = match self.record.backend {
            Backend::Claude => ("claude-code", 14.),
            Backend::Pi => ("pi", 12.),
        };
        let mark = ui::icon(mark, mark_size, if self.problem.is_some() { t.err } else { t.tx2 });
        let context = self.transcript.context.map(|n| {
            if n >= 1000 {
                format!("{}k", n / 1000)
            } else {
                n.to_string()
            }
        });
        // Switching backends starts a new chat; only offered before the
        // chat has started.
        let switchable = !self.record.started() && !busy;
        let title = if switchable {
            chip_btn("backend")
                .ml(px(-7.))
                .text_size(text::body())
                .text_color(t.tx)
                .font_weight(FontWeight::SEMIBOLD)
                .child(name)
                .child(ui::icon("chevD", 10., t.tx3))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let other = match this.record.backend {
                        Backend::Claude => Backend::Pi,
                        Backend::Pi => Backend::Claude,
                    };
                    this.new_chat(other, cx);
                }))
                .into_any_element()
        } else {
            div().font_weight(FontWeight::SEMIBOLD).child(name).into_any_element()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(38.))
            .pl(px(14.))
            .pr(px(8.))
            .border_b_1()
            .border_color(t.line)
            .child(mark)
            .child(title)
            .child(div().flex_1())
            .children(context.map(|c| muted(c).text_size(px(11.5)).flex_none()))
            .child(
                ui::ib("newchat", "newchat", &t)
                    .tooltip(ui::tip("New chat  ⇧⌘N"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.ask_new_chat(cx))),
            )
    }

    /// Starts a new chat, asking first once this one has started.
    pub fn ask_new_chat(&mut self, cx: &mut Context<Self>) {
        if self.record.started() {
            self.confirm_new = !self.confirm_new;
            cx.notify();
        } else {
            let b = self.record.backend;
            self.new_chat(b, cx);
        }
    }

    fn render_confirm_new(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.confirm_new {
            return None;
        }
        let t = theme_now();
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(12.))
                .mx(px(8.))
                .mt(px(6.))
                .p(px(12.))
                .rounded(px(10.))
                .bg(t.raise)
                .border_1()
                .border_color(t.line2)
                .text_size(text::meta())
                .child(div().text_color(t.tx2).child(format!(
                    "Start a new chat? {} won't remember this conversation.",
                    self.record.backend.name()
                )))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(6.))
                        .child(ui::btn_sm("ncno", &t).child("Cancel").on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.confirm_new = false;
                                cx.notify();
                            },
                        )))
                        .child(ui::primary("ncyes", &t).h(px(22.)).px(px(8.)).child("New chat").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.confirm_new = false;
                                let b = this.record.backend;
                                this.new_chat(b, cx);
                            }),
                        )),
                )
                .into_any_element(),
        )
    }

    fn render_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.picker.as_ref()?;
        let t = theme_now();
        let current = self.state.as_ref().and_then(|s| s.model.clone());
        let current_effort = self.state.as_ref().and_then(|s| s.thinking.clone());
        let option = |id: SharedString, label: String, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(28.))
                .px(px(8.))
                .rounded(px(6.))
                .text_size(px(12.5))
                .hover(move |s| s.bg(t.raise2))
                .child(ui::icon("check", 12., if on { t.accent } else { gpui::transparent_black() }))
                .child(label)
        };
        let heading = |s: &'static str| {
            div()
                .mt(px(6.))
                .mb(px(2.))
                .px(px(8.))
                .text_size(px(11.))
                .text_color(t.tx3)
                .child(s.to_uppercase())
        };
        let mut col = div()
            .id("picker")
            .flex_none()
            .flex()
            .flex_col()
            .max_h(px(320.))
            .overflow_y_scroll()
            .mx(px(10.))
            .mb(px(6.))
            .p(px(6.))
            .rounded(px(10.))
            .bg(t.raise)
            .border_1()
            .border_color(t.line2)
            .child(heading("Model"));
        match &picker.models {
            Ok(models) => {
                for (i, m) in models.iter().enumerate() {
                    let m2 = m.clone();
                    let name = if m.provider == "claude" {
                        m.id.clone()
                    } else {
                        format!("{}/{}", m.provider, m.id)
                    };
                    col = col.child(
                        option(SharedString::from(format!("m{i}")), name, current.as_ref() == Some(m))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick_model(m2.clone(), cx))),
                    );
                }
            }
            Err(e) => col = col.child(div().px(px(8.)).text_color(t.err).child(e.clone())),
        }
        if !picker.efforts.is_empty() {
            col = col.child(heading("Effort"));
            let caps = self.agent.as_ref().map(|a| a.capabilities());
            if caps.is_some_and(|c| c.default_thinking) {
                col = col.child(
                    option("e-default".into(), "default".into(), current_effort.is_none())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_effort(None, cx))),
                );
            }
            for (i, e) in picker.efforts.iter().enumerate() {
                let e2 = e.clone();
                col = col.child(
                    option(SharedString::from(format!("e{i}")), e.clone(), current_effort.as_ref() == Some(e))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.pick_effort(Some(e2.clone()), cx)
                        })),
                );
            }
        }
        Some(col.into_any_element())
    }

    /// The model and effort, as the composer's chip names them.
    fn model_label(&self) -> String {
        let model = self
            .state
            .as_ref()
            .and_then(|s| s.running.clone().or(s.model.as_ref().map(|m| m.id.clone())))
            .or_else(|| self.record.model.clone());
        let effort = self
            .state
            .as_ref()
            .and_then(|s| s.thinking.clone())
            .or_else(|| self.record.effort.clone());
        [Some(self.record.backend.name().to_string()), model, effort]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn render_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = theme_now();
        let sel = self.selection(ix, cx);
        let Some(item) = self.transcript.items.get(ix) else {
            return if ix == self.transcript.items.len() && self.activity_shown {
                self.render_activity_row()
            } else {
                div().into_any_element()
            };
        };
        let body = match item {
            Item::User { text, images, .. } => {
                let (text, chips) = attach::parse(text);
                let images: Vec<contract::Image> = images.clone();
                let thumbs: Vec<_> = images.iter().filter_map(|i| self.image(i)).collect();
                // Each note's screenshot is attached in order; when every
                // note has one, it goes in the note's card.
                let paired = !chips.is_empty() && thumbs.len() == chips.len();
                let shown_text = text.clone();
                let mut bubble = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .max_w(relative(0.88))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(t.bubble)
                    .text_color(t.tx);
                for (i, chip) in chips.into_iter().enumerate() {
                    let shot = paired.then(|| thumbs[i].clone());
                    bubble = bubble.child(self.render_note_card(ix, i, chip, shot, &shown_text, cx));
                }
                if !paired && !thumbs.is_empty() {
                    bubble = bubble.child(div().flex().flex_wrap().gap_1().children(thumbs.into_iter().map(|i| {
                        img(i).max_w(px(140.)).max_h(px(90.)).object_fit(ObjectFit::Contain).rounded_sm()
                    })));
                }
                if !text.is_empty() {
                    bubble = bubble.child(sel.region().child(sel.plain(text)));
                }
                div().flex().justify_end().mt(px(16.)).mb(px(2.)).child(bubble).into_any_element()
            }
            Item::Assistant { doc } => {
                sel.region()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .px(px(2.))
                    .text_color(t.tx)
                    .children(doc.blocks.iter().map(|b| render_block(b, window, &sel, &self.mono)))
                    .into_any_element()
            }
            Item::Tool(tool) if is_frame_tool(&tool.kind) => {
                let seen = frame_seen(&tool.output);
                let verb = if tool.running() { "Looking at" } else { "Looked at" };
                let what = match seen {
                    Some((at, f, region)) => format!(
                        "{} · f{f} · {}",
                        notes::tc(at),
                        if region { "region" } else { "full frame" }
                    ),
                    None if tool.is_error() => "failed".into(),
                    None => "a frame".into(),
                };
                let mut row = div()
                    .id(SharedString::from(format!("tool-{ix}")))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(t.agent_line)
                    .bg(t.agent_bg)
                    .text_size(px(12.))
                    .text_color(t.agent)
                    .child(ui::icon("eye", 13., t.agent))
                    .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(verb))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(self.mono.clone())
                            .text_size(px(11.5))
                            .child(what),
                    )
                    .children(tool.running().then(|| pulse(8., t.agent)));
                if let Some((at, _, _)) = seen {
                    row = row.cursor_pointer().on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(PanelEvent::Seek { t: at, region: None });
                    }));
                }
                row.into_any_element()
            }
            Item::Tool(tool) => {
                let verb = tool.verb();
                let target = match tool.target() {
                    Target::Path(p) => display_path(p, &self.root),
                    Target::Text(t) => t.lines().next().unwrap_or_default().to_string(),
                };
                let meta = if tool.running() {
                    String::new()
                } else if tool.is_error() {
                    "failed".to_string()
                } else if let Some((add, del)) = tool.stats {
                    match del {
                        Some(d) => format!("+{add} −{d}"),
                        None => format!("+{add}"),
                    }
                } else {
                    tool.duration()
                        .filter(|d| d.as_millis() >= 1000)
                        .map(|d| format!("{:.1}s", d.as_secs_f64()))
                        .unwrap_or_default()
                };
                let expanded = tool.expanded;
                let head = div()
                    .id(SharedString::from(format!("toolh-{ix}")))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(28.))
                    .px(px(9.))
                    .text_color(t.tx2)
                    .when(!tool.running(), |d| {
                        d.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.transcript.toggle(ix);
                            this.sync_list();
                            cx.notify();
                        }))
                    })
                    .child(ui::icon(tool_icon(&tool.kind), 13., t.tx2))
                    .child(div().flex_none().text_color(t.tx).font_weight(FontWeight::MEDIUM).child(verb))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(self.mono.clone())
                            .text_size(px(11.5))
                            .child(target),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(self.mono.clone())
                            .text_size(px(11.))
                            .text_color(if tool.is_error() { t.err } else { t.tx3 })
                            .child(meta),
                    )
                    .children(tool.running().then(|| pulse(7., t.tx2)))
                    .when(!tool.running(), |d| {
                        d.child(ui::icon(if expanded { "chevD" } else { "chevR" }, 9., t.tx3))
                    });
                let mut row = div()
                    .flex()
                    .flex_col()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(t.line)
                    .bg(t.win)
                    .overflow_hidden()
                    .text_size(px(12.))
                    .child(head);
                if expanded {
                    let output = sel.region();
                    let lines: Vec<AnyElement> = match tool.diff() {
                        Some(diff) => diff
                            .into_iter()
                            .take(200)
                            .map(|l| {
                                let (c, bg, s) = match l {
                                    DiffLine::Added(s) => (t.add, Some(t.add.opacity(0.1)), format!("+{s}")),
                                    DiffLine::Removed(s) => (t.del, Some(t.del.opacity(0.1)), format!("-{s}")),
                                    DiffLine::Context(s) => (t.tx3, None, format!(" {s}")),
                                };
                                div()
                                    .px(px(10.))
                                    .text_color(c)
                                    .when_some(bg, |d, bg| d.bg(bg))
                                    .child(sel.plain(s))
                                    .into_any_element()
                            })
                            .collect(),
                        None => tool
                            .body()
                            .into_iter()
                            .take(200)
                            .map(|l| div().px(px(10.)).child(sel.plain(l)).into_any_element())
                            .collect(),
                    };
                    row = row.child(
                        output
                            .flex()
                            .flex_col()
                            .py(px(8.))
                            .border_t_1()
                            .border_color(t.line)
                            .font_family(self.mono.clone())
                            .text_size(px(11.))
                            .line_height(px(17.6))
                            .text_color(t.tx2)
                            .max_h(px(320.))
                            .overflow_hidden()
                            .children(lines),
                    );
                }
                row.into_any_element()
            }
            Item::Failure { error, retry } => {
                let mut row = div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pl(px(8.))
                            .border_l_2()
                            .border_color(if error.is_some() { t.err } else { t.line2 })
                            .font_family(self.mono.clone())
                            .text_size(px(11.5))
                            .text_color(if error.is_some() { t.err } else { t.tx3 })
                            .child(match error {
                                Some(e) => {
                                    sel.region().child(sel.plain(e.clone())).into_any_element()
                                }
                                None => "Stopped".into_any_element(),
                            }),
                    );
                if retry.is_some() {
                    row = row.child(ui::btn_sm(SharedString::from(format!("retry-{ix}")), &t).child("Retry").on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.retry(ix, cx)),
                    ));
                }
                row.into_any_element()
            }
            Item::Notice(text) => muted(text.clone()).text_size(px(11.5)).into_any_element(),
            Item::Summary { text, .. } => {
                sel.region()
                    .text_color(t.tx3)
                    .text_size(px(11.5))
                    .child(sel.plain(text.clone()))
                    .into_any_element()
            }
        };
        div().px(px(14.)).py(px(4.)).child(body).into_any_element()
    }

    /// The selection in item `ix`'s text, kept across redraws.
    fn selection(&mut self, ix: usize, cx: &mut Context<Self>) -> Selection {
        self.selections.entry(ix).or_insert_with(|| Selection::new(cx)).clone()
    }

    /// A note in a sent message: its screenshot, time, what it marks and its
    /// text, unless the message's text already holds it. A click shows it in
    /// the player.
    fn render_note_card(
        &self,
        ix: usize,
        i: usize,
        chip: Chip,
        shot: Option<Arc<gpui::Image>>,
        message: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme_now();
        let sent = self.record.sent.iter().find(|n| n.id == chip.id);
        let text = sent
            .map(|n| n.text.trim().to_string())
            .filter(|s| !s.is_empty() && !message.contains(s.as_str()));
        let kind_icon = match chip.region {
            Some(Region::Rect { .. }) => "annot",
            Some(Region::Point { .. }) => "target",
            None => "clock",
        };
        let kind = notes::region_label(chip.region.as_ref());
        let row = |icon: &str, s: String, mono: bool| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(text::meta())
                .text_color(t.tx3)
                .child(ui::icon(icon, 12., t.tx3).flex_none())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(mono, |d| d.font_family(self.mono.clone()))
                        .child(s),
                )
        };
        let (at, region) = (chip.t, chip.region);
        div()
            .id(SharedString::from(format!("note-{ix}-{i}")))
            .flex()
            .flex_col()
            .gap(px(6.))
            .min_w(px(220.))
            .cursor_pointer()
            .when(i > 0, |d| d.mt(px(4.)).pt(px(10.)).border_t_1().border_color(t.line))
            .children(shot.map(|s| {
                // As tall as the screenshot at the card's width, up to 160:
                // a thin region gets a thin box. The box holds the shape,
                // since an image with a relative width takes its pixel
                // height as its own.
                let frame = div().rounded(px(5.)).border_1().border_color(t.line).overflow_hidden();
                match png_size(s.bytes()) {
                    Some((w, h)) if w > 0 && h > 0 => frame
                        .w_full()
                        .max_h(px(160.))
                        .aspect_ratio(w as f32 / h as f32)
                        .relative()
                        .child(img(s).absolute().size_full().object_fit(ObjectFit::Contain)),
                    _ => frame.child(img(s).max_w_full().max_h(px(160.)).object_fit(ObjectFit::Contain)),
                }
            }))
            .children(text.map(|s| div().line_height(relative(1.5)).child(s)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(text::meta())
                    .child(
                        div()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(t.note_bg)
                            .text_color(t.note_tx)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(notes::tc(at)),
                    )
                    .children(sent.and_then(|n| n.segment.clone()).map(|s| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(text::control())
                            .font_weight(FontWeight::MEDIUM)
                            .child(s)
                    }))
                    .child(div().flex_1())
                    .children(sent.and_then(|n| n.frame).map(|f| div().text_color(t.tx3).child(format!("f{f}")))),
            )
            .child(row(kind_icon, kind, false))
            .children(sent.and_then(|n| n.element.clone()).map(|e| row("target", e, true)))
            .children(sent.into_iter().flat_map(|n| n.inspect.clone()).map(|l| row("eye", l, true)))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(PanelEvent::Seek { t: at, region });
            }))
    }

    fn render_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.chips.is_empty() {
            return None;
        }
        let t = theme_now();
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .px(px(8.))
                .pt(px(8.))
                .children(self.chips.iter().map(|n| {
                    let id = n.id.clone();
                    let chip = Chip {
                        id: n.id.clone(),
                        t: n.t,
                        region: n.region,
                    };
                    let thumb = match &n.shot.status {
                        ShotStatus::Done => img(n.shot.path.clone())
                            .h(px(28.))
                            .max_w(px(50.))
                            .object_fit(ObjectFit::Contain)
                            .rounded_sm()
                            .into_any_element(),
                        ShotStatus::Rendering => muted("…").into_any_element(),
                        ShotStatus::Failed { .. } => ui::icon("warn", 12., t.err).into_any_element(),
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .pl_1()
                        .rounded(px(6.))
                        .bg(t.panel)
                        .border_1()
                        .border_color(t.note)
                        .text_size(px(11.5))
                        .child(thumb)
                        .child(div().text_color(t.tx).child(chip.label()))
                        .child(ui::ib_sm(SharedString::from(format!("unchip-{id}")), "x", &t).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.chips.retain(|c| c.id != id);
                                cx.notify();
                            }),
                        ))
                }))
                .into_any_element(),
        )
    }

    /// The queued messages above the composer, each removable.
    fn render_outbox(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.outbox.is_empty() {
            return None;
        }
        let t = theme_now();
        let busy = self.transcript.busy;
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(px(14.))
                .pb(px(6.))
                .children(self.outbox.iter().enumerate().map(|(i, m)| {
                    let id = m.id;
                    let status = if i > 0 || busy {
                        "Queued"
                    } else {
                        "Waiting for screenshots"
                    };
                    let notes = m.notes.iter().map(|n| {
                        let chip = Chip {
                            id: n.id.clone(),
                            t: n.t,
                            region: n.region,
                        };
                        let thumb = match &n.shot.status {
                            ShotStatus::Done => img(n.shot.path.clone())
                                .h(px(20.))
                                .max_w(px(36.))
                                .object_fit(ObjectFit::Contain)
                                .rounded_sm()
                                .into_any_element(),
                            ShotStatus::Rendering => muted("…").into_any_element(),
                            ShotStatus::Failed { .. } => ui::icon("warn", 12., t.err).into_any_element(),
                        };
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(div().flex_none().child(thumb))
                            .child(div().flex_none().text_color(t.note).child(chip.label()))
                            .child(div().min_w_0().truncate().text_color(t.tx).child(n.text.trim().to_string()))
                    });
                    div()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .min_w_0()
                        .pl(px(10.))
                        .pr(px(2.))
                        .py(px(2.))
                        .rounded(px(8.))
                        .bg(t.raise)
                        .border_1()
                        .border_color(t.line2)
                        .text_size(px(12.))
                        .child(div().flex_none().py(px(3.)).text_color(t.tx3).child(status))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .py(px(3.))
                                .when(!m.text.is_empty(), |d| {
                                    d.child(div().line_clamp(3).text_color(t.tx).child(m.text.clone()))
                                })
                                .children(notes),
                        )
                        .child(
                            ui::ib_sm(SharedString::from(format!("unqueue-{id}")), "x", &t)
                                .tooltip(ui::tip("Remove"))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.outbox.retain(|m| m.id != id);
                                    cx.notify();
                                })),
                        )
                }))
                .into_any_element(),
        )
    }

    /// Above the composer while the agent couldn't start.
    fn render_down(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let why = self.problem.clone()?;
        let t = theme_now();
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(9.))
                .pl(px(12.))
                .pr(px(10.))
                .py(px(8.))
                .border_t_1()
                .border_color(t.err_line)
                .bg(t.err_bg)
                .text_size(text::meta())
                .child(ui::icon("warn", 14., t.err))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.tx)
                                .child(format!("{} isn't running", self.record.backend.name())),
                        )
                        .child(div().text_color(t.tx2).child(why)),
                )
                .child(ui::btn_sm("agentretry", &t).child("Retry").on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.start(cx);
                        cx.notify();
                    },
                )))
                .into_any_element(),
        )
    }
}

impl Render for ChatPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_activity_row() != self.activity_shown {
            self.sync_list();
        }
        if let Some(p) = &mut self.pacing {
            p.frame(self.transcript.busy);
            if self.transcript.busy {
                window.request_animation_frame();
            }
        }
        // The activity row and running tools show loops.
        if self.transcript.busy || self.transcript.compacting {
            self.ticker.request(cx);
        }
        let t = theme_now();
        let busy = self.transcript.busy;
        let rendering = self.chips.iter().any(|c| c.shot.status == ShotStatus::Rendering);
        let empty = self.transcript.items.is_empty();
        let placeholder = format!("Message {}…", self.record.backend.short_name());
        self.composer.update(cx, |c, _| c.set_placeholder(&placeholder));
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        let has_text = self.has_draft(cx);
        let hint = (empty && self.problem.is_none()).then(|| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(14.))
                .child(
                    div()
                        .max_w(px(260.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .text_color(t.tx3)
                        .child("New chat for this scene.")
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .items_center()
                                .gap(px(4.))
                                .child("Ask for a change, or press")
                                .child(ui::keycap("A", &t))
                                .child("and point at what's wrong."),
                        ),
                )
        });
        let latest = (!empty && !self.list.is_following_tail()).then(|| {
            div()
                .absolute()
                .bottom(px(8.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("latest")
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .h(px(24.))
                        .pl(px(8.))
                        .pr(px(10.))
                        .rounded(px(12.))
                        .bg(t.raise2)
                        .border_1()
                        .border_color(t.line2)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.tx)
                        .cursor_pointer()
                        .child(ui::icon("arrowDown", 12., t.tx2))
                        .child("Latest")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.list.set_follow_mode(gpui::FollowMode::Tail);
                            cx.notify();
                        })),
                )
        });
        let ready = has_text || !self.chips.is_empty();
        let queue = (busy && ready).then(|| {
            div()
                .id("queue")
                .tooltip(ui::tip("Queue  ↵"))
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(6.))
                .bg(t.accent_fill)
                .child(ui::icon("arrowUp", 13., gpui::white()))
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.send(&Send, w, cx)))
        });
        let send = if busy {
            div()
                .id("stop")
                .tooltip(ui::tip("Stop  Esc"))
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(6.))
                .bg(t.tx)
                .child(ui::icon("stop", 13., t.panel))
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.stop(&Stop, w, cx)))
        } else {
            div()
                .id("send")
                .tooltip(ui::tip("Send  ↵"))
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(6.))
                .bg(if ready { t.accent_fill } else { t.raise2 })
                .child(ui::icon("arrowUp", 13., if ready { gpui::white() } else { t.tx3 }))
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.send(&Send, w, cx)))
        };
        let composer = div()
            .key_context("Composer")
            .on_action(cx.listener(Self::send))
            .on_action(cx.listener(Self::stop))
            .flex_none()
            .flex()
            .flex_col()
            // The transport and timeline's height, so the composer's bottom
            // lines up with the timeline's.
            .min_h(px(crate::scene_view::TRANSPORT_H + crate::scene_view::TIMELINE_H))
            .px(px(14.))
            .pb(px(12.))
            .bg(t.panel)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(if focused { t.accent } else { t.line2 })
                    .bg(t.raise)
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(36.))
                            .pt(px(9.))
                            .px(px(11.))
                            .pb(px(4.))
                            .child(self.composer.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .p(px(6.))
                            .pt(px(5.))
                            .child(
                                chip_btn("model")
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(div().min_w_0().truncate().child(self.model_label()))
                                    .child(ui::icon("chevD", 10., t.tx3))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_picker(cx))),
                            )
                            .child(div().flex_1())
                            .children(rendering.then(|| muted("Waiting for screenshots…").text_size(px(11.5))))
                            .children(queue)
                            .child(send),
                    ),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .text_size(text::body())
            .child(self.render_header(cx))
            .children(self.render_confirm_new(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(self.list.clone(), cx.processor(|this, ix, window, cx| this.render_item(ix, window, cx)))
                            .size_full()
                            .py(px(10.)),
                    )
                    .children(hint)
                    .children(latest),
            )
            .children(self.render_outbox(cx))
            .children(self.slot.clone())
            .children(self.render_down(cx))
            .children(self.render_picker(cx))
            .children(self.render_chips(cx))
            .child(composer)
    }
}

// ---------- Markdown ----------

fn spans_text(spans: &[Span], window: &Window, sel: &Selection, mono: &SharedString) -> crate::selectable::Piece {
    let mut text = String::new();
    let mut highlights = vec![];
    let mut code = vec![];
    for s in spans {
        let start = text.len();
        text.push_str(&s.text);
        let mut h = HighlightStyle::default();
        if s.style.strong {
            h.font_weight = Some(FontWeight::BOLD);
        }
        if s.style.emph {
            h.font_style = Some(FontStyle::Italic);
        }
        if s.style.strike {
            h.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.),
                color: None,
            });
        }
        if s.style.code && !s.text.is_empty() {
            code.push(start..text.len());
        }
        if s.link.is_some() {
            h.color = Some(theme_now().accent);
            h.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            });
        }
        if h != HighlightStyle::default() {
            highlights.push((start..text.len(), h));
        }
    }

    let fonts: Vec<_> = code.iter().map(|r| (r.clone(), mono.clone())).collect();
    sel.text(
        StyledText::new(text)
            .with_default_highlights(&window.text_style(), highlights)
            .with_font_family_overrides(fonts),
    )
    .chips(code)
}

fn render_block(block: &Block, window: &Window, sel: &Selection, mono: &SharedString) -> AnyElement {
    match block {
        Block::Paragraph(spans) => div().child(spans_text(spans, window, sel, mono)).into_any_element(),
        Block::Heading { level, spans } => div()
            .font_weight(FontWeight::BOLD)
            .when(*level <= 2, |d| d.text_base())
            .child(spans_text(spans, window, sel, mono))
            .into_any_element(),
        Block::List(l) => div()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(l.items.iter().enumerate().map(|(i, item)| {
                let mark = match (item.task, l.start) {
                    (Some(true), _) => "☑".to_string(),
                    (Some(false), _) => "☐".to_string(),
                    (None, Some(n)) => format!("{}.", n + i as u64),
                    (None, None) => "•".to_string(),
                };
                div()
                    .flex()
                    .gap_1p5()
                    .child(div().flex_none().text_color(theme_now().tx3).child(mark))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(item.blocks.iter().map(|b| render_block(b, window, sel, mono))),
                    )
            }))
            .into_any_element(),
        Block::Quote(blocks) | Block::Alert { blocks, .. } => div()
            .pl_2()
            .border_l_2()
            .border_color(theme_now().line)
            .text_color(theme_now().tx3)
            .flex()
            .flex_col()
            .gap_1()
            .children(blocks.iter().map(|b| render_block(b, window, sel, mono)))
            .into_any_element(),
        Block::Code { text, .. } => div()
            .p_2()
            .rounded_md()
            .bg(theme_now().win)
            .font_family("Menlo")
            .text_xs()
            .overflow_hidden()
            .children(text.trim_end().lines().map(|l| div().child(sel.plain(l.to_string()))))
            .into_any_element(),
        Block::Table(t) => {
            let row = |cells: &Vec<Vec<Span>>, head: bool| {
                div().flex().gap_2().children(cells.iter().map(move |c| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(head, |d| d.font_weight(FontWeight::BOLD))
                        .child(spans_text(c, window, sel, mono))
                }))
            };
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .text_xs()
                .child(row(&t.header, true))
                .children(t.rows.iter().map(|r| row(r, false)))
                .into_any_element()
        }
        Block::Rule => div().h(px(1.)).bg(theme_now().line).into_any_element(),
        Block::Html(html) => div()
            .text_color(theme_now().tx3)
            .text_xs()
            .child(sel.plain(html.clone()))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_size_reads_the_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(2218u32.to_be_bytes());
        png.extend(134u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((2218, 134)));
        assert_eq!(png_size(b"GIF89a"), None);
    }

    #[test]
    fn text_deltas_are_joined() {
        let events = vec![
            Event::AssistantStarted,
            Event::AssistantText("a".into()),
            Event::AssistantText("b".into()),
            Event::AssistantBlock,
            Event::AssistantText("c".into()),
        ];
        let out = coalesce(events);
        assert_eq!(out.len(), 4);
        assert!(matches!(&out[1], Event::AssistantText(t) if t == "ab"));
        assert!(matches!(&out[3], Event::AssistantText(t) if t == "c"));
    }

    #[test]
    fn paths_show_relative_to_the_repository() {
        assert_eq!(display_path("/r/v/scene.html", Path::new("/r")), "v/scene.html");
        assert_eq!(display_path("scene.html", Path::new("/r")), "scene.html");
    }
}
