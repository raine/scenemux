//! How `scenemux open` reaches the running app: a Unix socket in the data
//! directory.
//!
//! The app process holding `scenemux.lock` owns `scenemux.sock`; the lock
//! is taken before the app starts and held for the process lifetime, so only
//! one app runs and a stale socket left by a crash is safe to replace. Each
//! connection carries one JSON request line and gets one JSON reply line,
//! sent after the app has handled the request, or an error if it hasn't
//! within [`REPLY_TIMEOUT`].

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::chat::record::ForkSource;
use crate::state::{DATA_DIR_VAR, data_dir};

const SOCKET: &str = "scenemux.sock";
const LOCK: &str = "scenemux.lock";
pub const LOG: &str = "scenemux.log";
/// How long the CLI waits for a launched app to start listening, and for a
/// reply.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How long the app takes at most to handle a request before replying with
/// an error. Shorter than [`TIMEOUT`], so a CLI whose request is read
/// promptly gets that error rather than timing out itself.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);
const MAX_REQUEST: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "lowercase")]
pub enum Request {
    /// Show the scene's window, opening one if it has none. Without a scene,
    /// bring the app forward (asking for a scene if no window is open).
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scene: Option<PathBuf>,
        /// What to do with the scene's chat.
        #[serde(flatten)]
        chat: ChatOpen,
    },
}

impl Request {
    pub fn open(scene: Option<PathBuf>) -> Self {
        Request::Open {
            scene,
            chat: ChatOpen::default(),
        }
    }
}

/// The chat part of an open request (see [`crate::chat::record::decide`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatOpen {
    /// The agent session `scenemux open` ran in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkSource>,
    /// Replace an existing chat with the fork (`--fork`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
    /// Replace an existing chat with a new one (`--new-chat`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_chat: bool,
}

/// `{}` on success.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Something the CLI tells the user, on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Reply {
    pub fn failed(error: impl Into<String>) -> Self {
        Reply {
            error: Some(error.into()),
            note: None,
        }
    }
}

pub fn parse_request(line: &str) -> Result<Request> {
    serde_json::from_str(line.trim()).map_err(|e| anyhow::anyhow!("invalid request: {e}"))
}

pub enum Claim {
    /// This process is the app.
    Owner(Server),
    /// Another app process holds the lock.
    Taken,
}

pub struct Server {
    lock: File,
    listener: UnixListener,
}

/// Takes the app lock and binds the socket, before the app opens a window.
pub fn claim() -> Result<Claim> {
    claim_in(&data_dir()?)
}

fn claim_in(dir: &Path) -> Result<Claim> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let lock_path = dir.join(LOCK);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(Claim::Taken),
        Err(TryLockError::Error(err)) => {
            return Err(err).with_context(|| format!("locking {}", lock_path.display()));
        }
    }
    let socket = dir.join(SOCKET);
    match std::fs::remove_file(&socket) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            return Err(err).with_context(|| format!("removing {}", socket.display()));
        }
        _ => {}
    }
    let listener =
        UnixListener::bind(&socket).with_context(|| format!("binding {}", socket.display()))?;
    Ok(Claim::Owner(Server { lock, listener }))
}

/// A request on its way to the main thread, with where to send its reply.
pub type Incoming = (Request, SyncSender<Reply>);

impl Server {
    /// Answers requests for the app's lifetime on background threads, one
    /// per connection, handing each to `requests` (read on the main thread).
    pub fn serve(self, requests: async_channel::Sender<Incoming>) {
        thread::Builder::new()
            .name("ipc".into())
            .spawn(move || {
                let _lock = self.lock;
                accept(&self.listener, &requests, REPLY_TIMEOUT);
            })
            .expect("spawning the IPC thread");
    }
}

fn accept(
    listener: &UnixListener,
    requests: &async_channel::Sender<Incoming>,
    reply_timeout: Duration,
) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let requests = requests.clone();
                thread::spawn(move || {
                    if let Err(err) = answer(stream, &requests, reply_timeout) {
                        eprintln!("scenemux: request failed: {err:#}");
                    }
                });
            }
            Err(err) => eprintln!("scenemux: request failed: {err:#}"),
        }
    }
}

fn answer(
    stream: UnixStream,
    requests: &async_channel::Sender<Incoming>,
    reply_timeout: Duration,
) -> Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut line = String::new();
    BufReader::new((&stream).take(MAX_REQUEST)).read_line(&mut line)?;
    let reply = match parse_request(&line) {
        Ok(request) => {
            let (send, recv) = mpsc::sync_channel(1);
            // If the main thread is gone, the failed send drops `send` and
            // `recv` disconnects.
            requests.send_blocking((request, send)).ok();
            match recv.recv_timeout(reply_timeout) {
                Ok(reply) => reply,
                Err(RecvTimeoutError::Timeout) => Reply::failed(format!(
                    "the app didn't respond within {}s",
                    reply_timeout.as_secs_f32()
                )),
                Err(RecvTimeoutError::Disconnected) => Reply::failed("the app is shutting down"),
            }
        }
        Err(err) => Reply::failed(format!("{err:#}")),
    };
    write_line(&stream, &reply)
}

/// Sends a request to the app, launching it first if none is running.
/// `launch_args` start the app from this executable.
pub fn send(request: &Request, launch_args: &[&str]) -> Result<()> {
    let dir = data_dir()?;
    let socket = dir.join(SOCKET);
    let stream = match UnixStream::connect(&socket) {
        Ok(stream) => stream,
        Err(err) if not_listening(&err) => wait_for_app(&socket, Some(launch(&dir, launch_args)?))?,
        Err(err) => return Err(unreachable(&socket, &err)),
    };
    exchange(stream, request)
}

/// Asks the app that holds the lock to come forward, waiting for it to
/// start listening if it is still starting.
pub fn activate_running(request: &Request) -> Result<()> {
    let socket = data_dir()?.join(SOCKET);
    exchange(wait_for_app(&socket, None)?, request)
}

/// Environment the app reads, forwarded when LaunchServices starts it, since
/// `open` doesn't pass on the caller's environment.
const FORWARDED_ENV: &[&str] = &[
    "HOME",
    DATA_DIR_VAR,
    "SCENEMUX_AGENT",
    "SCENEMUX_CLAUDE",
    "SCENEMUX_PI",
    "SCENEMUX_DEBUG",
    "SCENEMUX_FLOAT",
    "SCENEMUX_PACING",
];

/// The `.app` bundle holding `exe`, if it is a bundle's main executable.
fn bundle_of(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app")
        .then_some(app)
}

/// Starts the app detached from the caller, with no stdin or stdout, so a
/// caller reading the CLI's output doesn't wait for it, and stderr to
/// `scenemux.log` in the data directory.
///
/// From inside `Scenemux.app` the bundle is launched through LaunchServices
/// (`open -n`, leaving the lock to decide which instance runs). Only then is
/// it a regular app to macOS: it gets a Dock icon, may come to the front, and
/// its windows draw. The returned child is `open`, which exits once the launch
/// is submitted. Otherwise this binary is spawned in its own process group,
/// so a terminal's Ctrl-C or an agent's tool timeout doesn't kill it.
fn launch(dir: &Path, args: &[&str]) -> Result<Child> {
    let log_path = dir.join(LOG);
    rotate(&log_path);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("opening {}", log_path.display()))?;
    // Through a symlink such as ~/.local/bin/scenemux, the path wouldn't
    // lead to the bundle the binary is in.
    let exe = std::env::current_exe()
        .and_then(|e| e.canonicalize())
        .context("finding the scenemux executable")?;
    let mut command = match bundle_of(&exe) {
        Some(app) => {
            let mut command = Command::new("/usr/bin/open");
            command
                .arg("-n")
                .arg("-a")
                .arg(app)
                .arg("--stderr")
                .arg(&log_path);
            for name in FORWARDED_ENV {
                if let Some(value) = std::env::var_os(name) {
                    let mut env = std::ffi::OsString::from(format!("{name}="));
                    env.push(value);
                    command.arg("--env").arg(env);
                }
            }
            command.arg("--args").args(args);
            command
        }
        None => {
            let mut command = Command::new(&exe);
            command.args(args);
            if let Some(home) = std::env::home_dir() {
                command.current_dir(home);
            }
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
            command
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .with_context(|| format!("launching {}", exe.display()))
}

/// Keeps one previous log beside a log over 1 MB.
fn rotate(path: &Path) {
    if path.metadata().is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
}

/// Polls until the app accepts connections. A launched app that exits
/// successfully lost the lock to another app process that is still starting,
/// so only a failed exit ends the wait early.
fn wait_for_app(socket: &Path, mut child: Option<Child>) -> Result<UnixStream> {
    let deadline = Instant::now() + TIMEOUT;
    let log = socket.with_file_name(LOG);
    loop {
        match UnixStream::connect(socket) {
            Ok(stream) => return Ok(stream),
            Err(err) if not_listening(&err) => {}
            Err(err) => return Err(unreachable(socket, &err)),
        }
        if let Some(status) = child.as_mut().map(Child::try_wait).transpose()?.flatten() {
            if !status.success() {
                bail!("the app exited with {status}; see {}", log.display());
            }
            child = None;
        }
        if Instant::now() > deadline {
            bail!(
                "the app didn't start listening within {}s; see {}",
                TIMEOUT.as_secs(),
                log.display()
            );
        }
        thread::sleep(POLL);
    }
}

fn exchange(stream: UnixStream, request: &Request) -> Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    write_line(&stream, request)?;
    let mut line = String::new();
    BufReader::new(&stream)
        .read_line(&mut line)
        .context("waiting for the app's reply")?;
    let reply: Reply = serde_json::from_str(&line)
        .with_context(|| format!("unexpected reply from the app: {line:?}"))?;
    if let Some(error) = reply.error {
        bail!("{error}");
    }
    if let Some(note) = reply.note {
        eprintln!("scenemux: {note}");
    }
    Ok(())
}

fn write_line(mut stream: &UnixStream, value: &impl Serialize) -> Result<()> {
    let mut json = serde_json::to_vec(value)?;
    json.push(b'\n');
    stream.write_all(&json)?;
    Ok(())
}

/// Connecting failed for a reason other than no app listening, as when this
/// command runs in a shell sandbox or the app was started in one.
fn unreachable(socket: &Path, err: &io::Error) -> anyhow::Error {
    anyhow::anyhow!(
        "connecting to {}: {err}\n\
         scenemux: if this command or the app ran in a sandboxed shell, quit the \
         app and run the command outside the sandbox (or set {DATA_DIR_VAR})",
        socket.display()
    )
}

/// No app is listening: the socket was never created, or its owner died.
fn not_listening(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    type Received = async_channel::Receiver<Incoming>;

    #[test]
    fn finds_the_bundle_only_for_its_main_executable() {
        let exe = Path::new("/Applications/Scenemux.app/Contents/MacOS/scenemux");
        assert_eq!(bundle_of(exe), Some(Path::new("/Applications/Scenemux.app")));
        assert_eq!(bundle_of(Path::new("/x/target/release/scenemux")), None);
        assert_eq!(bundle_of(Path::new("/x/Contents/MacOS/scenemux")), None);
        assert_eq!(bundle_of(Path::new("/x/A.app/Contents/Resources/scenemux")), None);
    }

    fn serve(reply_timeout: Duration) -> (tempfile::TempDir, PathBuf, Received) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let (requests, received) = async_channel::unbounded();
        thread::spawn(move || accept(&listener, &requests, reply_timeout));
        (dir, socket, received)
    }

    fn request(socket: &Path, r: Request) -> thread::JoinHandle<Result<()>> {
        let stream = UnixStream::connect(socket).unwrap();
        thread::spawn(move || exchange(stream, &r))
    }

    #[test]
    fn request_lines() {
        assert_eq!(
            parse_request(r#"{"request":"open","scene":"/a/scene.html"}"#).unwrap(),
            Request::open(Some("/a/scene.html".into()))
        );
        assert_eq!(
            parse_request("{\"request\":\"open\"}\n").unwrap(),
            Request::open(None)
        );
        assert_eq!(
            serde_json::to_string(&Request::open(None)).unwrap(),
            r#"{"request":"open"}"#
        );
        let err = parse_request(r#"{"request":"quit"}"#)
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("invalid request: "), "{err}");
        assert!(parse_request("not json").is_err());
    }

    #[test]
    fn requests_reach_the_app_and_errors_come_back() {
        let (_dir, socket, received) = serve(Duration::from_secs(5));
        let scene = Request::Open {
            scene: Some("/x.html".into()),
            chat: ChatOpen {
                fork: Some(ForkSource::Pi {
                    session_file: "/s.jsonl".into(),
                    agent_dir: None,
                }),
                replace: true,
                new_chat: false,
            },
        };
        let ok = request(&socket, scene.clone());
        let (got, reply) = received.recv_blocking().unwrap();
        assert_eq!(got, scene);
        reply.try_send(Reply::default()).unwrap();
        ok.join().unwrap().unwrap();

        let failing = request(&socket, Request::open(None));
        let (_, reply) = received.recv_blocking().unwrap();
        reply
            .try_send(Reply {
                note: None,
                error: Some("no scene at /x.html".into()),
            })
            .unwrap();
        assert_eq!(
            failing.join().unwrap().unwrap_err().to_string(),
            "no scene at /x.html"
        );
    }

    #[test]
    fn invalid_lines_get_an_error_reply() {
        let (_dir, socket, _received) = serve(Duration::from_secs(5));
        let mut s = UnixStream::connect(&socket).unwrap();
        s.write_all(b"{\"request\":\"nope\"}\n").unwrap();
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line).unwrap();
        let reply: Reply = serde_json::from_str(&line).unwrap();
        assert!(reply.error.unwrap().starts_with("invalid request"));
    }

    #[test]
    fn unanswered_requests_time_out() {
        let (_dir, socket, received) = serve(Duration::from_millis(100));
        let err = request(&socket, Request::open(None))
            .join()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.to_string(), "the app didn't respond within 0.1s");
        drop(received);
        let err = request(&socket, Request::open(None))
            .join()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.to_string(), "the app is shutting down");
    }

    #[test]
    fn only_one_process_owns_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let Claim::Owner(_server) = claim_in(dir.path()).unwrap() else {
            panic!("the first claim owns it")
        };
        // flock is per open file description, so a second open in this
        // process contends like another process would.
        assert!(matches!(claim_in(dir.path()).unwrap(), Claim::Taken));
    }
}
