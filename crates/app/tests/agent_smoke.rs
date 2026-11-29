//! A real agent on each backend, end to end without the window: the `frame`
//! tool through the backend's tool path, and a scene error handed over when
//! the agent stops.
//!
//! These start Claude Code or pi, which costs a model request or three:
//!
//! ```sh
//! cargo build -p scenemux -j 4
//! cargo test -p app -j 4 --test agent_smoke -- --ignored --nocapture
//! ```
//!
//! `SCENEMUX_CLAUDE` / `SCENEMUX_PI` pick the executables.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use app::chat::agent::{self, Spec};
use app::chat::exe;
use app::chat::feed::{Feed, Scene};
use app::chat::frame::SceneInfo;
use app::chat::host::{self, FrameQuery, Host};
use app::chat::record::{Backend, ChatRecord};
use app::errors::SceneError;
use draftmux_agent::{Content, Event, ToolKind};
use futures::StreamExt;

const MARKER: &str = "smokeMarker42 is not defined";

/// The scenemux binary beside this test's target directory, which renders
/// the frames.
fn scenemux_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().parent().unwrap();
    let bin = dir.join("scenemux");
    assert!(
        bin.is_file(),
        "build the CLI first: cargo build -p scenemux ({})",
        bin.display()
    );
    bin
}

fn run(backend: Backend) {
    let program = exe::find(backend, |k| std::env::var_os(k)).expect("the backend's executable");
    let work = tempfile::tempdir().unwrap();
    let root = work.path().canonicalize().unwrap();
    engine::init::init(&root).unwrap();
    let scene = root.join("scene.html");
    let data = tempfile::tempdir().unwrap();

    let feed = Feed::default();
    feed.with(|s| {
        s.set_scene(Scene {
            generation: Some(1),
            failed: false,
            errors: vec![SceneError {
                kind: "error".into(),
                message: format!("ReferenceError: {MARKER}"),
                source: Some("scene.html".into()),
                line: Some(12),
                col: Some(3),
                t: Some(0.5),
                generation: 1,
                count: 1,
            }],
            busy: false,
        })
    });
    // The window's side of a frame request.
    let (queries, answers) = async_channel::unbounded::<FrameQuery>();
    std::thread::spawn(move || {
        while let Ok(q) = answers.recv_blocking() {
            let info = SceneInfo {
                duration: 10.0,
                fps: 60.0,
                generation: 1,
            };
            let _ = q.reply.send(host::answer(q.t, info, |_| Some("intro".into())));
        }
    });
    let host = Arc::new(Host {
        feed: feed.clone(),
        scene: scene.clone(),
        root: root.clone(),
        exe: scenemux_exe(),
        shots: data.path().join("shots"),
        queries,
    });
    let record = ChatRecord::fresh(backend);
    let spec = Spec {
        program,
        scene,
        root,
        dir: record.dir(data.path()),
        data_dir: data.path().to_path_buf(),
        env: std::env::vars_os().collect(),
        record,
        host,
    };
    let (chat, mut events, _changes) = agent::start(spec).expect("the agent starts");

    futures::executor::block_on(async {
        chat.prompt(Content::text(
            "This is a test of your tools. Call the frame tool once with t=0.5, then reply \
             with the frame number it reported and nothing else.",
        ))
        .await
        .expect("the prompt is taken");
        let deadline = Instant::now() + Duration::from_secs(240);
        let mut frame_output = None;
        let mut replies = String::new();
        let mut frame_id = None;
        while Instant::now() < deadline {
            let Some(e) = events.next().await else { break };
            match e {
                Event::ToolStarted(call) => {
                    if matches!(&call.kind, ToolKind::Other { name } if name.contains("frame")) {
                        frame_id = Some(call.id);
                    }
                }
                Event::ToolFinished { id, result, .. } if Some(&id) == frame_id.as_ref() => {
                    eprintln!("frame: error={} {}", result.is_error, result.output);
                    frame_output = Some(result);
                }
                Event::AssistantEnded { text, .. } => {
                    eprintln!("assistant: {text}");
                    replies.push_str(&text);
                }
                Event::RunSettled { .. } => break,
                Event::Crashed { error, .. } => panic!("the agent crashed: {error}"),
                _ => {}
            }
        }
        let frame = frame_output.expect("the agent called frame");
        assert!(!frame.is_error, "{}", frame.output);
        assert!(frame.output.contains("Frame 30 "), "{}", frame.output);
        assert!(replies.contains("30"), "{replies}");
        // The Stop hook (pi: settle) handed over the scene's error.
        assert!(feed.with(|s| s.undelivered().is_empty()), "the error wasn't delivered");
    });
}

#[test]
#[ignore = "starts Claude Code"]
fn claude_frame_and_errors() {
    run(Backend::Claude);
}

#[test]
#[ignore = "starts pi"]
fn pi_frame_and_errors() {
    run(Backend::Pi);
}
