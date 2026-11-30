//! The chat panel in the scene window's column: the conversation with the
//! scene's agent, the composer with its annotation chips, and the agent's
//! model and effort.
//!
//! Everything it draws stays inside the column, so nothing covers the
//! scene. The agent's events are applied in batches, at most one per
//! frame, with consecutive text deltas joined: the transcript re-reads a
//! streamed reply's Markdown on every delta it is given.

use std::collections::HashMap;
use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use draftmux_agent::transcript::{self, DiffLine, Item, Retry, Target, Transcript};
use draftmux_agent::{self as contract, Content, Event};
use futures::{FutureExt, StreamExt};
use gpui::prelude::*;
use gpui::{
    AnyElement, AnyView, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontStyle,
    FontWeight, HighlightStyle, ImageFormat, ListAlignment, ListState, ObjectFit, SharedString,
    StrikethroughStyle, StyledText, Task, UnderlineStyle, Window, actions, div, img, list, px,
};
use markup::{Block, Span};

use super::agent::{self, Chat, Spec};
use super::attach::{self, Chip};
use super::exe;
use super::host::Host;
use super::record::{Backend, ChatRecord, SentNote};
use crate::geometry::Region;
use crate::notes::{Annotation, ShotStatus};
use crate::theme::current as theme_now;
use crate::text_input::TextInput;

actions!(scenemux_chat, [Send, Stop]);

/// The shortest time between two batches of events.
const FRAME: Duration = Duration::from_millis(16);

/// What the panel asks of its window.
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
    /// Drawn between the transcript and the composer: the scene window's
    /// kept notes and error details.
    slot: Option<AnyView>,
    /// Notes to send as one message, with the text before them, once their
    /// screenshots are done.
    outbox: Option<(String, Vec<Annotation>)>,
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
            outbox: None,
        };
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
            self.transcript.apply(e, None, now);
        }
        self.sync_list();
        cx.notify();
    }

    /// Tells the list which rows changed.
    fn sync_list(&mut self) {
        let old = self.list.item_count();
        if let Some(from) = self.transcript.take_change(old) {
            self.list.splice(from..old, self.transcript.items.len() - from);
        }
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
        let waiting = self.outbox.iter_mut().flat_map(|(_, notes)| notes.iter_mut());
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
    /// `with_draft`, as soon as their screenshots are done. While the agent
    /// works they're attached to the next message instead.
    pub fn send_notes(
        &mut self,
        with_draft: bool,
        notes: Vec<Annotation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.transcript.busy || self.outbox.is_some() {
            for n in notes {
                self.attach(n, window, cx);
            }
            return;
        }
        let text = if with_draft {
            let text = self.composer.read(cx).text().trim().to_string();
            self.composer.update(cx, |c, cx| c.reset(window, cx));
            text
        } else {
            String::new()
        };
        self.outbox = Some((text, notes));
        self.flush_outbox(cx);
        cx.notify();
    }

    fn flush_outbox(&mut self, cx: &mut Context<Self>) {
        let ready = self.outbox.as_ref().is_some_and(|(_, notes)| {
            notes.iter().all(|n| n.shot.status != ShotStatus::Rendering)
        });
        if !ready || self.transcript.busy {
            return;
        }
        let Some((text, notes)) = self.outbox.take() else { return };
        let content = attach::message(&text, &notes, &self.scene);
        self.record.sent.extend(notes.into_iter().map(|n| SentNote {
            id: n.id,
            t: n.t,
            region: n.region,
            text: n.text,
        }));
        cx.emit(PanelEvent::Changed);
        self.prompt(content, cx);
    }

    pub fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        let f = self.composer.read(cx).focus_handle(cx);
        window.focus(&f, cx);
    }

    fn send(&mut self, _: &Send, window: &mut Window, cx: &mut Context<Self>) {
        if self.transcript.busy {
            return;
        }
        let text = self.composer.read(cx).text().trim().to_string();
        if text.is_empty() && self.chips.is_empty() {
            return;
        }
        if self.chips.iter().any(|c| c.shot.status == ShotStatus::Rendering) {
            return;
        }
        let content = attach::message(&text, &self.chips, &self.scene);
        self.record.sent.extend(self.chips.drain(..).map(|n| SentNote {
            id: n.id,
            t: n.t,
            region: n.region,
            text: n.text,
        }));
        self.composer.update(cx, |c, cx| c.reset(window, cx));
        cx.emit(PanelEvent::Changed);
        self.prompt(content, cx);
    }

    /// Sends a message the app wrote, such as the scene's errors.
    pub fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.transcript.busy {
            self.prompt(Content::text(text), cx);
        }
    }

    fn prompt(&mut self, content: Vec<Content>, cx: &mut Context<Self>) {
        self.transcript.sent(content.clone(), String::new());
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
                    Ok(contract::Prompted::Handled) => this.transcript.handled(),
                    Err(e) => this.transcript.send_failed(e.message),
                }
                this.sync_list();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn stop(&mut self, _: &Stop, _: &mut Window, cx: &mut Context<Self>) {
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

fn button(id: impl Into<SharedString>, label: impl Into<SharedString>, primary: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .flex_none()
        .h(px(24.))
        .px_2()
        .rounded_md()
        .bg(if primary { theme_now().accent_fill } else { theme_now().raise2 })
        .hover(move |s| s.bg(if primary { theme_now().accent_fill } else { theme_now().line2 }))
        .cursor_pointer()
        .text_color(theme_now().tx)
        .text_xs()
        .child(label.into())
}

fn muted(s: impl Into<SharedString>) -> gpui::Div {
    div().text_color(theme_now().tx3).child(s.into())
}

/// A path as the row shows it: relative to the scene's repository.
fn display_path(path: &str, root: &Path) -> String {
    Path::new(path)
        .strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.to_string())
}

impl ChatPanel {
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let backend = self.record.backend;
        let model = self
            .state
            .as_ref()
            .and_then(|s| s.running.clone().or(s.model.as_ref().map(|m| m.id.clone())))
            .or_else(|| self.record.model.clone())
            .unwrap_or_else(|| "default model".into());
        let effort = self
            .state
            .as_ref()
            .and_then(|s| s.thinking.clone())
            .or_else(|| self.record.effort.clone());
        let label = match effort {
            Some(e) => format!("{model} · {e}"),
            None => model,
        };
        let context = self.transcript.context.map(|t| {
            if t >= 1000 {
                format!("{}k", t / 1000)
            } else {
                t.to_string()
            }
        });
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .px_3()
            .h(px(40.))
            .flex_none()
            .border_t_1()
            .border_b_1()
            .border_color(theme_now().line)
            .child(div().flex_none().child("Agent"))
            .child(
                button("backend", backend.name(), false).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        // Switching backends starts a new chat; only offered
                        // before the chat has started.
                        if !this.record.started() && !this.transcript.busy {
                            let other = match this.record.backend {
                                Backend::Claude => Backend::Pi,
                                Backend::Pi => Backend::Claude,
                            };
                            this.new_chat(other, cx);
                        }
                    },
                )),
            )
            .child(
                button("model", label, false)
                    .min_w_0()
                    .overflow_hidden()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_picker(cx))),
            )
            .child(div().flex_1())
            .children(context.map(|c| muted(c).text_xs().flex_none()))
            .child(
                button("newchat", "New chat", false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        let b = this.record.backend;
                        this.new_chat(b, cx);
                    },
                )),
            )
    }

    fn render_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.picker.as_ref()?;
        let current = self.state.as_ref().and_then(|s| s.model.clone());
        let current_effort = self.state.as_ref().and_then(|s| s.thinking.clone());
        let mut col = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .mx_2()
            .mt_2()
            .rounded_md()
            .bg(theme_now().raise)
            .border_1()
            .border_color(theme_now().line)
            .text_xs()
            .child(muted("Model"));
        match &picker.models {
            Ok(models) => {
                let mut row = div().flex().flex_wrap().gap_1();
                for (i, m) in models.iter().enumerate() {
                    let chosen = current.as_ref() == Some(m);
                    let m2 = m.clone();
                    let name = if m.provider == "claude" {
                        m.id.clone()
                    } else {
                        format!("{}/{}", m.provider, m.id)
                    };
                    row = row.child(button(SharedString::from(format!("m{i}")), name, chosen).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.pick_model(m2.clone(), cx)),
                    ));
                }
                col = col.child(row);
            }
            Err(e) => col = col.child(div().text_color(theme_now().err).child(e.clone())),
        }
        if !picker.efforts.is_empty() {
            col = col.child(muted("Effort"));
            let mut row = div().flex().flex_wrap().gap_1();
            let caps = self.agent.as_ref().map(|a| a.capabilities());
            if caps.is_some_and(|c| c.default_thinking) {
                row = row.child(button("e-default", "default", current_effort.is_none()).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.pick_effort(None, cx)),
                ));
            }
            for (i, e) in picker.efforts.iter().enumerate() {
                let e2 = e.clone();
                row = row.child(
                    button(SharedString::from(format!("e{i}")), e.clone(), current_effort.as_ref() == Some(e))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.pick_effort(Some(e2.clone()), cx)
                        })),
                );
            }
            col = col.child(row);
        }
        Some(col.into_any_element())
    }

    fn render_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.transcript.items.get(ix) else {
            return div().into_any_element();
        };
        let body = match item {
            Item::User { text, images, .. } => {
                let (text, chips) = attach::parse(text);
                let images: Vec<contract::Image> = images.clone();
                let thumbs: Vec<_> = images.iter().filter_map(|i| self.image(i)).collect();
                let mut bubble = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(theme_now().bubble)
                    .text_color(theme_now().tx);
                if !text.is_empty() {
                    bubble = bubble.child(div().child(text));
                }
                if !chips.is_empty() {
                    bubble = bubble.child(self.render_sent_chips(ix, chips, cx));
                }
                if !thumbs.is_empty() {
                    bubble = bubble.child(div().flex().flex_wrap().gap_1().children(thumbs.into_iter().map(|i| {
                        img(i).max_w(px(140.)).max_h(px(90.)).object_fit(ObjectFit::Contain).rounded_sm()
                    })));
                }
                bubble.into_any_element()
            }
            Item::Assistant { doc } => div()
                .flex()
                .flex_col()
                .gap_1p5()
                .text_color(theme_now().tx)
                .children(doc.blocks.iter().map(|b| render_block(b, window)))
                .into_any_element(),
            Item::Tool(tool) => {
                let verb = tool.verb();
                let target = match tool.target() {
                    Target::Path(p) => display_path(p, &self.root),
                    Target::Text(t) => t.lines().next().unwrap_or_default().to_string(),
                };
                let status = if tool.running() {
                    "…".to_string()
                } else if tool.is_error() {
                    "failed".to_string()
                } else {
                    tool.duration()
                        .filter(|d| d.as_millis() >= 1000)
                        .map(|d| format!("{:.1}s", d.as_secs_f64()))
                        .unwrap_or_default()
                };
                let mut row = div()
                    .id(SharedString::from(format!("tool-{ix}")))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme_now().raise)
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.transcript.toggle(ix);
                        this.sync_list();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .gap_1p5()
                            .min_w_0()
                            .child(div().flex_none().text_color(theme_now().accent).child(verb))
                            .child(div().flex_1().min_w_0().overflow_hidden().text_color(theme_now().tx).child(target))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(if tool.is_error() { theme_now().err } else { theme_now().tx3 })
                                    .child(status),
                            ),
                    );
                if tool.expanded {
                    let lines: Vec<AnyElement> = match tool.diff() {
                        Some(diff) => diff
                            .into_iter()
                            .take(200)
                            .map(|l| {
                                let (c, s) = match l {
                                    DiffLine::Added(s) => (theme_now().add, format!("+{s}")),
                                    DiffLine::Removed(s) => (theme_now().del, format!("-{s}")),
                                    DiffLine::Context(s) => (theme_now().tx3, format!(" {s}")),
                                };
                                div().text_color(c).child(s).into_any_element()
                            })
                            .collect(),
                        None => tool
                            .body()
                            .into_iter()
                            .take(200)
                            .map(|l| div().text_color(theme_now().tx3).child(l).into_any_element())
                            .collect(),
                    };
                    row = row.child(
                        div()
                            .flex()
                            .flex_col()
                            .font_family("Menlo")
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
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .text_color(if error.is_some() { theme_now().err } else { theme_now().tx3 })
                            .child(error.clone().unwrap_or_else(|| "Stopped".into())),
                    );
                if retry.is_some() {
                    row = row.child(button(SharedString::from(format!("retry-{ix}")), "Retry", false).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.retry(ix, cx)),
                    ));
                }
                row.into_any_element()
            }
            Item::Notice(text) => muted(text.clone()).text_xs().into_any_element(),
            Item::Summary { text, .. } => muted(text.clone()).text_xs().into_any_element(),
        };
        div().px_3().py_1().child(body).into_any_element()
    }

    fn render_sent_chips(&self, ix: usize, chips: Vec<Chip>, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex().flex_wrap().gap_1().children(chips.into_iter().enumerate().map(|(i, chip)| {
            let text = self
                .record
                .sent
                .iter()
                .find(|n| n.id == chip.id)
                .map(|n| n.text.clone())
                .unwrap_or_default();
            let (t, region) = (chip.t, chip.region);
            div()
                .id(SharedString::from(format!("sent-{ix}-{i}")))
                .flex()
                .gap_1()
                .px_1p5()
                .rounded_sm()
                .bg(theme_now().raise2)
                .hover(|s| s.bg(theme_now().line2))
                .cursor_pointer()
                .text_xs()
                .child(div().text_color(theme_now().note_tx).child(chip.label()))
                .children((!text.is_empty()).then(|| {
                    let short: String = text.chars().take(28).collect();
                    muted(if short.len() < text.len() { format!("{short}…") } else { short })
                }))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(PanelEvent::Seek { t, region });
                }))
        }))
    }

    fn render_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.chips.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .px_3()
                .pt_2()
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
                        ShotStatus::Failed { .. } => div().text_color(theme_now().err).child("!").into_any_element(),
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .pl_1()
                        .rounded_md()
                        .bg(theme_now().raise)
                        .border_1()
                        .border_color(theme_now().note_tx)
                        .text_xs()
                        .child(thumb)
                        .child(div().text_color(theme_now().tx).child(chip.label()))
                        .child(
                            div()
                                .id(SharedString::from(format!("unchip-{id}")))
                                .px_1()
                                .cursor_pointer()
                                .text_color(theme_now().tx3)
                                .hover(|s| s.text_color(theme_now().tx))
                                .child("✕")
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.chips.retain(|c| c.id != id);
                                    cx.notify();
                                })),
                        )
                }))
                .into_any_element(),
        )
    }
}

impl Render for ChatPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(p) = &mut self.pacing {
            p.frame(self.transcript.busy);
            if self.transcript.busy {
                window.request_animation_frame();
            }
        }
        let busy = self.transcript.busy;
        let rendering = self.chips.iter().any(|c| c.shot.status == ShotStatus::Rendering);
        let empty = self.transcript.items.is_empty();
        let hint = (empty && self.problem.is_none()).then(|| {
            muted(format!(
                "Ask {} to change the scene. It sees what you see: annotations you send with ↵ in a \
                 note come with their screenshots, and it can render any frame itself.",
                self.record.backend.name()
            ))
            .text_xs()
            .p_3()
        });
        let composer = div()
            .key_context("Composer")
            .on_action(cx.listener(Self::send))
            .on_action(cx.listener(Self::stop))
            .m_2()
            .px_2()
            .py_1p5()
            .rounded_md()
            .bg(theme_now().win)
            .border_1()
            .border_color(theme_now().line)
            .child(self.composer.clone());
        let actions = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_2()
            .child(muted(if rendering { "Waiting for screenshots…" } else { "↵ send · ⇧↵ new line" }).text_xs())
            .child(div().flex_1())
            .child(if busy {
                button("stop", "Stop", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.stop(&Stop, w, cx)))
            } else {
                button("send", "Send", true)
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.send(&Send, w, cx)))
            });
        let mut col = div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .text_sm()
            .child(self.render_header(cx))
            .children(self.render_picker(cx))
            .children(self.problem.clone().map(|p| {
                div().px_3().py_2().text_xs().text_color(theme_now().err).child(p)
            }));
        col = col
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .children(hint)
                    .child(
                        list(self.list.clone(), cx.processor(|this, ix, window, cx| this.render_item(ix, window, cx)))
                            .size_full(),
                    ),
            )
            .children(busy.then(|| muted(if self.transcript.compacting { "Compacting…" } else { "Working…" }).text_xs().px_3()))
            .children(self.outbox.is_some().then(|| {
                muted("Sending once the screenshots are ready…").text_xs().px_3()
            }))
            .children(self.slot.clone())
            .children(self.render_chips(cx))
            .child(composer)
            .child(actions);
        col
    }
}

// ---------- Markdown ----------

fn spans_text(spans: &[Span], window: &Window) -> StyledText {
    let mut text = String::new();
    let mut highlights = vec![];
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
        if s.style.code {
            h.background_color = Some(theme_now().raise2);
            h.color = Some(theme_now().note_tx);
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
    StyledText::new(text).with_default_highlights(&window.text_style(), highlights)
}

fn render_block(block: &Block, window: &Window) -> AnyElement {
    match block {
        Block::Paragraph(spans) => div().child(spans_text(spans, window)).into_any_element(),
        Block::Heading { level, spans } => div()
            .font_weight(FontWeight::BOLD)
            .when(*level <= 2, |d| d.text_base())
            .child(spans_text(spans, window))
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
                            .children(item.blocks.iter().map(|b| render_block(b, window))),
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
            .children(blocks.iter().map(|b| render_block(b, window)))
            .into_any_element(),
        Block::Code { text, .. } => div()
            .p_2()
            .rounded_md()
            .bg(theme_now().win)
            .font_family("Menlo")
            .text_xs()
            .overflow_hidden()
            .children(text.trim_end().lines().map(|l| div().child(l.to_string())))
            .into_any_element(),
        Block::Table(t) => {
            let row = |cells: &Vec<Vec<Span>>, head: bool| {
                div().flex().gap_2().children(cells.iter().map(move |c| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(head, |d| d.font_weight(FontWeight::BOLD))
                        .child(spans_text(c, window))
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
        Block::Html(html) => muted(html.clone()).text_xs().into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
