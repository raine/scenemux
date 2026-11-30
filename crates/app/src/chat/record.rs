//! A scene's chat as the app remembers it, beside the rest of the scene's
//! [`ProjectState`](crate::state::ProjectState), and the rules for which
//! chat a window opens with.
//!
//! A scene has at most one chat. Opening the scene resumes it, or starts a
//! fresh one on the first message. A `scenemux open` run from inside
//! Claude Code or pi carries that session as a [`ForkSource`]: it seeds the
//! scene's first chat, and replaces an existing chat only when asked
//! (`--fork`); `--new-chat` replaces it with a fresh one. An existing chat
//! is never replaced silently.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::geometry::Region;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Claude,
    Pi,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Claude => "Claude Code",
            Backend::Pi => "pi",
        }
    }

    /// The name to address the agent by, as in "Message Claude…".
    pub fn short_name(self) -> &'static str {
        match self {
            Backend::Claude => "Claude",
            Backend::Pi => "pi",
        }
    }
}

/// One scene's chat.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatRecord {
    pub backend: Backend,
    /// The chat's id, a UUID: its directory under `chats/` in the data
    /// directory, and for Claude the session id.
    pub id: String,
    /// pi's session file.
    pub session_file: Option<PathBuf>,
    /// Where Claude last reported the session's transcript.
    pub transcript: Option<PathBuf>,
    /// For a Claude fork, the uuid of the transcript line its source ended
    /// at.
    pub fork_boundary: Option<String>,
    /// `CLAUDE_CONFIG_DIR` for Claude, `PI_CODING_AGENT_DIR` for pi, when
    /// the chat was forked from a session that set one.
    pub config_dir: Option<PathBuf>,
    /// The model chosen in the chat: Claude's model id, or pi's
    /// `provider/id`.
    pub model: Option<String>,
    /// Claude's effort or pi's thinking level, as the backend names it.
    pub effort: Option<String>,
    /// What the chat was forked from, for the chat's header.
    pub forked_from: Option<String>,
    /// Annotations sent in the chat, so their chips in the history can
    /// seek the player.
    pub sent: Vec<SentNote>,
}

/// An annotation as sent to the agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SentNote {
    pub id: String,
    pub t: f64,
    #[serde(default)]
    pub region: Option<Region>,
    /// The note's text.
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<u64>,
    /// The segment's label at `t`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    /// The element under the region's centre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    /// Lines from the scene's `inspect(rect)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inspect: Vec<String>,
}

impl SentNote {
    pub fn of(n: crate::notes::Annotation) -> Self {
        SentNote {
            id: n.id,
            t: n.t,
            region: n.region,
            text: n.text,
            frame: Some(n.frame),
            segment: n.segment,
            element: n.element,
            inspect: n.inspect,
        }
    }
}

impl ChatRecord {
    /// A chat that hasn't started yet.
    pub fn fresh(backend: Backend) -> Self {
        ChatRecord {
            backend,
            id: new_uuid(),
            ..Default::default()
        }
    }

    /// `chats/<id>` in `data_dir`: the Claude session's transcript and a
    /// fork's snapshot, or pi's session file.
    pub fn dir(&self, data_dir: &Path) -> PathBuf {
        data_dir.join("chats").join(&self.id)
    }

    /// Whether the chat has a conversation to resume or show.
    pub fn started(&self) -> bool {
        match self.backend {
            Backend::Claude => self.transcript.is_some() || self.fork_boundary.is_some(),
            Backend::Pi => self.session_file.as_deref().is_some_and(Path::exists),
        }
    }
}

/// The session `scenemux open` was run from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase")]
pub enum ForkSource {
    Claude {
        session_id: String,
        transcript: PathBuf,
        /// `CLAUDE_CONFIG_DIR`, when set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_dir: Option<PathBuf>,
    },
    Pi {
        session_file: PathBuf,
        /// `PI_CODING_AGENT_DIR`, when set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_dir: Option<PathBuf>,
    },
}

impl ForkSource {
    pub fn backend(&self) -> Backend {
        match self {
            ForkSource::Claude { .. } => Backend::Claude,
            ForkSource::Pi { .. } => Backend::Pi,
        }
    }

    /// The session in the agent's own environment variables, when this
    /// process runs inside Claude Code or pi. pi's take precedence: pi can
    /// run inside a Claude Code terminal but not the other way round
    /// without pi's variables being replaced.
    pub fn from_env(var: impl Fn(&str) -> Option<String>, home: Option<&Path>) -> Option<Self> {
        let set = |k: &str| var(k).filter(|v| !v.is_empty());
        if set("PI_SESSION_ID").is_some()
            && let Some(file) = set("PI_SESSION_FILE")
        {
            return Some(ForkSource::Pi {
                session_file: PathBuf::from(file),
                agent_dir: set("PI_CODING_AGENT_DIR").map(PathBuf::from),
            });
        }
        let id = set("CLAUDE_CODE_SESSION_ID")?;
        let config_dir = set("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        let storage = config_dir.clone().or_else(|| home.map(|h| h.join(".claude")))?;
        let transcript = find_claude_transcript(&storage, &id)?;
        Some(ForkSource::Claude {
            session_id: id,
            transcript,
            config_dir,
        })
    }

    /// What the chat's header says it continues.
    pub fn describe(&self) -> String {
        match self {
            ForkSource::Claude { session_id, .. } => {
                format!("Claude Code session {}", short(session_id))
            }
            ForkSource::Pi { session_file, .. } => {
                let name = session_file
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let id = name.rsplit('_').next().unwrap_or(&name).to_string();
                format!("pi session {}", short(&id))
            }
        }
    }
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// `projects/<dir>/<id>.jsonl` in Claude's storage; the directory name is
/// derived from the session's cwd, so every one is checked.
pub fn find_claude_transcript(storage: &Path, id: &str) -> Option<PathBuf> {
    let name = format!("{id}.jsonl");
    std::fs::read_dir(storage.join("projects"))
        .ok()?
        .flatten()
        .map(|d| d.path().join(&name))
        .find(|p| p.is_file())
}

/// What the window does with its chat when a scene is opened.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// Keep the chat it has, or none yet. `ignored` is the fork that was
    /// left out because the scene already has a chat.
    Keep { ignored: Option<ForkSource> },
    /// Start the chat afresh on `backend`, retiring any existing one.
    New(Backend),
    /// Make the chat a fork of the source, retiring any existing one.
    Fork(ForkSource),
}

/// How a scene opened with `fork` (the caller's session, if any) and the
/// `--fork` (`replace`) or `--new-chat` flag treats its chat `existing`.
pub fn decide(
    existing: Option<&ChatRecord>,
    fork: Option<ForkSource>,
    replace: bool,
    new_chat: bool,
    default_backend: Backend,
) -> Decision {
    let existing = existing.filter(|c| c.started());
    if new_chat {
        return Decision::New(existing.map_or(default_backend, |c| c.backend));
    }
    match (existing, fork) {
        (_, None) => Decision::Keep { ignored: None },
        (None, Some(fork)) => Decision::Fork(fork),
        (Some(_), Some(fork)) if replace => Decision::Fork(fork),
        (Some(_), Some(fork)) => Decision::Keep {
            ignored: Some(fork),
        },
    }
}

/// A random version 4 UUID.
pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b))
        .is_err()
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        b = (now ^ ((std::process::id() as u128) << 64)).to_le_bytes();
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude_fork() -> ForkSource {
        ForkSource::Claude {
            session_id: "s1".into(),
            transcript: "/c/projects/x/s1.jsonl".into(),
            config_dir: None,
        }
    }

    fn started(backend: Backend) -> ChatRecord {
        ChatRecord {
            backend,
            transcript: Some("/t.jsonl".into()),
            session_file: Some("/".into()),
            ..ChatRecord::fresh(backend)
        }
    }

    #[test]
    fn a_fork_seeds_only_the_first_chat() {
        assert_eq!(
            decide(None, Some(claude_fork()), false, false, Backend::Claude),
            Decision::Fork(claude_fork())
        );
        let chat = started(Backend::Pi);
        assert_eq!(
            decide(Some(&chat), Some(claude_fork()), false, false, Backend::Claude),
            Decision::Keep {
                ignored: Some(claude_fork())
            }
        );
    }

    #[test]
    fn a_fork_replaces_the_chat_only_when_asked() {
        let chat = started(Backend::Pi);
        assert_eq!(
            decide(Some(&chat), Some(claude_fork()), true, false, Backend::Claude),
            Decision::Fork(claude_fork())
        );
    }

    #[test]
    fn opening_directly_keeps_or_starts_the_chat() {
        let chat = started(Backend::Claude);
        assert_eq!(
            decide(Some(&chat), None, false, false, Backend::Claude),
            Decision::Keep { ignored: None }
        );
        assert_eq!(
            decide(None, None, true, false, Backend::Claude),
            Decision::Keep { ignored: None }
        );
    }

    #[test]
    fn new_chat_keeps_the_backend_and_drops_the_fork() {
        let chat = started(Backend::Pi);
        assert_eq!(
            decide(Some(&chat), Some(claude_fork()), false, true, Backend::Claude),
            Decision::New(Backend::Pi)
        );
        assert_eq!(
            decide(None, None, false, true, Backend::Claude),
            Decision::New(Backend::Claude)
        );
    }

    #[test]
    fn an_unstarted_chat_counts_as_none() {
        let chat = ChatRecord::fresh(Backend::Claude);
        assert!(!chat.started());
        assert_eq!(
            decide(Some(&chat), Some(claude_fork()), false, false, Backend::Claude),
            Decision::Fork(claude_fork())
        );
    }

    #[test]
    fn the_fork_source_comes_from_the_agents_variables() {
        let d = tempfile::tempdir().unwrap();
        let proj = d.path().join(".claude/projects/-x");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("abc.jsonl"), "{}\n").unwrap();
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            ForkSource::from_env(env(&[("CLAUDE_CODE_SESSION_ID", "abc")]), Some(d.path())),
            Some(ForkSource::Claude {
                session_id: "abc".into(),
                transcript: proj.join("abc.jsonl"),
                config_dir: None
            })
        );
        // A session whose transcript isn't stored yet can't be forked.
        assert_eq!(
            ForkSource::from_env(env(&[("CLAUDE_CODE_SESSION_ID", "nope")]), Some(d.path())),
            None
        );
        assert_eq!(
            ForkSource::from_env(
                env(&[
                    ("CLAUDE_CODE_SESSION_ID", "abc"),
                    ("PI_SESSION_ID", "p"),
                    ("PI_SESSION_FILE", "/s/a_p.jsonl"),
                    ("PI_CODING_AGENT_DIR", "/pi")
                ]),
                Some(d.path())
            ),
            Some(ForkSource::Pi {
                session_file: "/s/a_p.jsonl".into(),
                agent_dir: Some("/pi".into())
            })
        );
        assert_eq!(ForkSource::from_env(env(&[]), Some(d.path())), None);
    }

    #[test]
    fn records_round_trip_and_tolerate_missing_fields() {
        let mut chat = started(Backend::Claude);
        chat.sent.push(SentNote {
            id: "n1".into(),
            t: 1.5,
            region: Some(Region::Rect {
                x: 1.0,
                y: 2.0,
                w: 3.0,
                h: 4.0,
            }),
            text: "bigger".into(),
            frame: Some(90),
            segment: Some("Intro".into()),
            element: None,
            inspect: vec!["Camera: wide".into()],
        });
        let json = serde_json::to_string(&chat).unwrap();
        assert_eq!(serde_json::from_str::<ChatRecord>(&json).unwrap(), chat);
        let old: ChatRecord = serde_json::from_str(r#"{"backend":"pi","id":"x"}"#).unwrap();
        assert_eq!(old.backend, Backend::Pi);
        assert!(old.sent.is_empty());
    }

    #[test]
    fn uuids_are_version_4() {
        let u = new_uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_ne!(u, new_uuid());
    }
}
