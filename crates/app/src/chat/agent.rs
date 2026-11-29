//! Starting a scene's chat agent on either backend, and what the chat's
//! record keeps of it.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use draftmux_agent as contract;
use futures::channel::mpsc;

use super::host::Host;
use super::record::{self, Backend, ChatRecord, Decision, ForkSource};
use super::{claude, pi};

/// A running chat agent.
pub type Chat = Arc<dyn contract::Agent>;

/// Everything an agent starts from.
pub struct Spec {
    /// The backend's executable.
    pub program: PathBuf,
    pub scene: PathBuf,
    /// The scene's repository: the agent's working directory.
    pub root: PathBuf,
    /// The chat's directory ([`ChatRecord::dir`]).
    pub dir: PathBuf,
    /// The app's data directory.
    pub data_dir: PathBuf,
    /// The environment the agent's process starts from.
    pub env: Vec<(OsString, OsString)>,
    pub record: ChatRecord,
    pub host: Arc<Host>,
}

/// Something the chat's record keeps, as the agent reports it.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Claude's transcript is now at this path.
    Transcript(PathBuf),
    /// The model chosen; `None` for the session's own.
    Model(Option<String>),
    Effort(Option<String>),
}

pub fn start(
    spec: Spec,
) -> Result<(Chat, contract::Events, mpsc::UnboundedReceiver<Change>), String> {
    std::fs::create_dir_all(&spec.dir)
        .map_err(|e| format!("creating {}: {e}", spec.dir.display()))?;
    match spec.record.backend {
        Backend::Claude => {
            let (chat, events, changes) = claude::start(spec)?;
            Ok((Arc::new(chat), events, changes))
        }
        Backend::Pi => {
            let (chat, events, changes) = pi::start(spec)?;
            Ok((Arc::new(chat), events, changes))
        }
    }
}

/// Records `change`; returns whether the record changed.
pub fn apply(record: &mut ChatRecord, change: Change) -> bool {
    let before = record.clone();
    match change {
        Change::Transcript(p) => record.transcript = Some(p),
        Change::Model(m) => record.model = m,
        Change::Effort(e) => record.effort = e,
    }
    *record != before
}

/// What opening a scene does to its chat `existing`, and what the CLI
/// tells the user about it. A fork that fails keeps the chat.
pub fn on_open(
    existing: Option<&ChatRecord>,
    source: Option<ForkSource>,
    replace: bool,
    new_chat: bool,
    root: &Path,
    data_dir: &Path,
    default_backend: Backend,
) -> (Option<ChatRecord>, Option<String>) {
    match record::decide(existing, source, replace, new_chat, default_backend) {
        Decision::Keep { ignored: None } => (None, None),
        Decision::Keep {
            ignored: Some(source),
        } => (
            None,
            Some(format!(
                "kept the scene's chat; `scenemux open --fork` replaces it with a fork of this {}",
                source.describe()
            )),
        ),
        Decision::New(backend) => (Some(ChatRecord::fresh(backend)), None),
        Decision::Fork(source) => match fork(&source, root, data_dir) {
            Ok(r) => (
                Some(r),
                Some(format!("the scene's chat continues this {}", source.describe())),
            ),
            Err(e) => (None, Some(e)),
        },
    }
}

/// A chat forked from `source`, with its copy of the source conversation
/// in its directory under `data_dir`.
pub fn fork(source: &ForkSource, root: &Path, data_dir: &Path) -> Result<ChatRecord, String> {
    let mut record = ChatRecord::fresh(source.backend());
    let dir = record.dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let forked = match source {
        ForkSource::Claude {
            transcript,
            config_dir,
            ..
        } => draftmux_claude_rpc::Snapshot::take(transcript, &dir).map(|snap| {
            record.fork_boundary = Some(snap.boundary);
            record.config_dir = config_dir.clone();
        }),
        ForkSource::Pi {
            session_file,
            agent_dir,
        } => {
            let file = pi::session_file(&dir);
            fork_pi(session_file, &file, &record.id, root, &iso_now()).map(|()| {
                record.session_file = Some(file);
                record.config_dir = agent_dir.clone();
            })
        }
    };
    if let Err(e) = forked {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("couldn't fork {}: {e}", source.describe()));
    }
    record.forked_from = Some(source.describe());
    Ok(record)
}

/// Writes a fork of the pi session `source` to `target` as pi's own
/// `--fork` does: a header with the new session's id and working
/// directory, naming its parent, then every entry of the source. The
/// header keeps the source's version, which its entries are in.
pub fn fork_pi(source: &Path, target: &Path, id: &str, cwd: &Path, now: &str) -> Result<(), String> {
    let text =
        std::fs::read_to_string(source).map_err(|e| format!("reading {}: {e}", source.display()))?;
    let mut header = None;
    let mut entries = vec![];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            // A line being written as it was read.
            continue;
        };
        if v["type"] == "session" {
            header.get_or_insert(v);
        } else {
            entries.push(line);
        }
    }
    let header = header.ok_or_else(|| format!("{} has no session header", source.display()))?;
    if entries.is_empty() {
        return Err(format!("{} has no messages", source.display()));
    }
    let new = serde_json::json!({
        "type": "session",
        "version": header["version"],
        "id": id,
        "timestamp": now,
        "cwd": cwd,
        "parentSession": source,
    });
    let mut out = std::fs::File::create_new(target)
        .map_err(|e| format!("writing {}: {e}", target.display()))?;
    let mut body = format!("{new}\n");
    for e in entries {
        body.push_str(e);
        body.push('\n');
    }
    out.write_all(body.as_bytes())
        .and_then(|()| out.sync_all())
        .map_err(|e| format!("writing {}: {e}", target.display()))
}

/// The current UTC time as `2026-01-02T03:04:05.678Z`.
pub fn iso_now() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    iso(d.as_millis() as i64)
}

fn iso(ms: i64) -> String {
    let (secs, ms) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_times() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_772_420_645_678), "2026-03-02T03:04:05.678Z");
        assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn pi_forks_keep_the_entries_under_a_new_header() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src.jsonl");
        std::fs::write(
            &src,
            "{\"type\":\"session\",\"version\":3,\"id\":\"old\",\"cwd\":\"/elsewhere\"}\n\
             {\"type\":\"message\",\"id\":\"a\"}\n{\"type\":\"message\",\"id\":\"b\"}\n{\"type\":\"mess",
        )
        .unwrap();
        let out = d.path().join("out.jsonl");
        fork_pi(&src, &out, "new", Path::new("/repo"), "2026-01-01T00:00:00.000Z").unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        let lines: Vec<serde_json::Value> =
            text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["id"], "new");
        assert_eq!(lines[0]["version"], 3);
        assert_eq!(lines[0]["cwd"], "/repo");
        assert_eq!(lines[0]["parentSession"], src.display().to_string());
        assert_eq!(lines[2]["id"], "b");
        // Never replaces a file.
        assert!(fork_pi(&src, &out, "x", Path::new("/"), "t").is_err());
    }

    #[test]
    fn opening_reports_a_kept_chat() {
        let d = tempfile::tempdir().unwrap();
        let mut started = ChatRecord::fresh(Backend::Claude);
        started.transcript = Some("/t.jsonl".into());
        let src = d.path().join("src.jsonl");
        std::fs::write(
            &src,
            "{\"type\":\"session\",\"version\":3,\"id\":\"old\"}\n{\"type\":\"message\"}\n",
        )
        .unwrap();
        let fork = ForkSource::Pi {
            session_file: src,
            agent_dir: None,
        };
        let open = |existing: Option<&ChatRecord>, replace| {
            on_open(existing, Some(fork.clone()), replace, false, d.path(), d.path(), Backend::Claude)
        };
        let (kept, note) = open(Some(&started), false);
        assert!(kept.is_none() && note.unwrap().contains("--fork"));
        let (forked, _) = open(Some(&started), true);
        let forked = forked.unwrap();
        assert_eq!(forked.backend, Backend::Pi);
        assert!(forked.session_file.as_deref().is_some_and(Path::exists));
        assert!(forked.started());
        let (seeded, _) = open(None, false);
        assert!(seeded.is_some());
        // A failed fork keeps the chat and says why.
        let missing = ForkSource::Pi {
            session_file: d.path().join("nope.jsonl"),
            agent_dir: None,
        };
        let (kept, note) =
            on_open(None, Some(missing), false, false, d.path(), d.path(), Backend::Claude);
        assert!(kept.is_none() && note.unwrap().starts_with("couldn't fork"));
    }

    #[test]
    fn records_take_changes() {
        let mut r = ChatRecord::fresh(Backend::Claude);
        assert!(apply(&mut r, Change::Model(Some("opus".into()))));
        assert!(!apply(&mut r, Change::Model(Some("opus".into()))));
        assert!(apply(&mut r, Change::Transcript("/t.jsonl".into())));
        assert_eq!(r.transcript.as_deref(), Some(Path::new("/t.jsonl")));
    }
}
