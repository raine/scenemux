//! Opt-in smoke tests against the real pi: a prompt round trip, and a
//! host's run with its own extension, with images in a prompt and in its
//! tool's result. They call the profile's default model.
//!
//! ```sh
//! cargo test -p pi-rpc --test smoke -- --ignored
//! ```
//!
//! Uses `pi` from `PATH` (or `PI_BIN`) and the profile in
//! `PI_CODING_AGENT_DIR` (default `~/.pi/agent`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chat_agent::Content;
use futures::executor::block_on;
use pi_rpc::{Agent, AgentEvent, Disposition, Event, LaunchSpec};

#[test]
#[ignore = "runs the real pi and calls a model"]
fn prompt_round_trip() {
    let pi = std::env::var_os("PI_BIN").map_or_else(|| PathBuf::from("pi"), PathBuf::from);
    let agent_dir = std::env::var_os("PI_CODING_AGENT_DIR").map_or_else(
        || std::env::home_dir().unwrap().join(".pi/agent"),
        PathBuf::from,
    );
    let settings = std::fs::read(agent_dir.join("settings.json")).ok();
    let dir = tempfile::tempdir().unwrap();
    let session_file = dir.path().join("session/session.jsonl");

    let spec = LaunchSpec {
        command: Arc::new(move || {
            let mut command = Command::new(&pi);
            command.args(["--no-extensions", "--no-skills"]);
            command
        }),
        session_file: session_file.clone(),
        cwd: dir.path().to_path_buf(),
        agent_dir: agent_dir.clone(),
        context_files: true,
    };
    let (agent, mut events) = Agent::new(spec, Duration::from_secs(60), Duration::from_secs(120));

    let state = block_on(agent.get_state()).expect("get_state");
    assert!(state.model.is_some(), "the profile has no default model");
    let disposition =
        block_on(agent.prompt("Reply with exactly the word pong. Don't use tools.".into()));
    assert_eq!(disposition, Ok(Disposition::Started));

    let deadline = Instant::now() + Duration::from_secs(180);
    let (mut ready, mut reply) = (false, None);
    loop {
        assert!(Instant::now() < deadline, "no agent_settled in time");
        let Ok(event) = events.try_recv() else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        match event {
            AgentEvent::Crashed { error, .. } => panic!("pi crashed: {error}"),
            AgentEvent::Ready(_) => ready = true,
            AgentEvent::Pi(Event::MessageEnd { message }) if message["role"] == "assistant" => {
                reply = Some(message)
            }
            AgentEvent::Pi(Event::AgentSettled { aborted }) => {
                assert!(!aborted);
                break;
            }
            _ => {}
        }
    }
    let reply = reply.expect("an assistant message");
    assert_eq!(reply["stopReason"], "stop", "{reply}");
    let text = reply["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<String>();
    assert!(!text.trim().is_empty(), "{reply}");
    assert!(ready);
    assert!(session_file.is_file(), "pi saved the session");

    agent.stop();
    assert_eq!(
        std::fs::read(agent_dir.join("settings.json")).ok(),
        settings,
        "pi's settings changed"
    );
}

/// 32×32 solid PNGs.
const RED_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAIAAAD8GO2jAAAAKklEQVR42mO4IyJCU8QwasGoBaMWjFowasGoBaMWjFowasGoBaMWDBULAJ3LED19/LmKAAAAAElFTkSuQmCC";
const BLUE_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAIAAAD8GO2jAAAAKklEQVR42mMQ0XhGU8QwasGoBaMWjFowasGoBaMWjFowasGoBaMWDBULAOAKiD0pqx7NAAAAAElFTkSuQmCC";

/// A host runs pi with its own extension and tools: an image prompt reaches the model, and so does an image its tool
/// returns.
#[test]
#[ignore = "runs the real pi and calls a model"]
fn host_images_in_prompts_and_tool_results() {
    let pi = std::env::var_os("PI_BIN").map_or_else(|| PathBuf::from("pi"), PathBuf::from);
    let agent_dir = std::env::var_os("PI_CODING_AGENT_DIR").map_or_else(
        || std::env::home_dir().unwrap().join(".pi/agent"),
        PathBuf::from,
    );
    let dir = tempfile::tempdir().unwrap();
    let extension = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/frame-ext.ts");
    let spec = LaunchSpec {
        command: Arc::new(move || {
            let mut command = Command::new(&pi);
            command
                .args(["--no-extensions", "--no-skills", "-e"])
                .arg(&extension)
                .args(["--tools", "frame"])
                .env("FRAME_PNG", BLUE_PNG);
            command
        }),
        session_file: dir.path().join("session/session.jsonl"),
        cwd: dir.path().to_path_buf(),
        agent_dir,
        context_files: false,
    };
    let (agent, mut events) = Agent::new(spec, Duration::from_secs(60), Duration::from_secs(120));
    let mut reply = |content: Vec<Content>| {
        let disposition = block_on(agent.prompt_content(content));
        assert_eq!(disposition, Ok(Disposition::Started));
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut text = String::new();
        loop {
            assert!(Instant::now() < deadline, "no agent_settled in time");
            let Ok(event) = events.try_recv() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            match event {
                AgentEvent::Crashed { error, .. } => panic!("pi crashed: {error}"),
                AgentEvent::Pi(Event::MessageEnd { message }) if message["role"] == "assistant" => {
                    for block in message["content"].as_array().unwrap() {
                        text.push_str(block["text"].as_str().unwrap_or_default());
                    }
                }
                AgentEvent::Pi(Event::AgentSettled { aborted }) => {
                    assert!(!aborted);
                    return text.to_lowercase();
                }
                _ => {}
            }
        }
    };
    let colour = reply(vec![
        Content::Text("Reply with one word: the colour of this image.".into()),
        Content::Image(chat_agent::Image {
            media_type: "image/png".into(),
            data: RED_PNG.into(),
        }),
    ]);
    // Models name the (220, 20, 20) square either.
    assert!(
        colour.contains("red") || colour.contains("pink"),
        "{colour}"
    );
    let frame = reply(Content::text(
        "Call the frame tool with t=0. Then reply with exactly two words: the token from its \
         text, and the dominant colour of its image.",
    ));
    assert!(
        frame.contains("quokka") && frame.contains("blue"),
        "{frame}"
    );
    agent.stop();
}
