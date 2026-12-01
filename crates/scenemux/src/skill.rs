//! `scenemux skill`: prints the agent skill's instructions, and installs the
//! stub skill that loads them, so the instructions always match the installed
//! binary.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The instructions the agent follows, printed by `scenemux skill`.
const BODY: &str = app::chat::context::SKILL;
/// The SKILL.md that agents load: frontmatter plus a body that runs
/// `scenemux skill`.
const STUB: &str = include_str!("../../../skills/scenemux/SKILL.md");
const NAME: &str = "scenemux";
/// The line of every stub that loads the instructions.
const LOADER: &str = "!`scenemux skill`";

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Install the skill for Claude Code and pi. Never replaces a skill it
    /// didn't install.
    Install,
}

pub fn main(command: Option<Command>) -> Result<bool> {
    match command {
        None => {
            io::stdout().lock().write_all(BODY.as_bytes())?;
            Ok(true)
        }
        Some(Command::Install) => install_main(),
    }
}

/// A pi configuration folder, run with `PI_CODING_AGENT_DIR`.
struct Profile {
    dir: PathBuf,
    /// `pi` for `~/.pi/agent`, `work` for `~/.pi-work/agent`.
    name: String,
}

/// Every `<home>/.pi*/agent` folder, `~/.pi/agent` first and the rest by
/// name. A folder reached through two paths (a symlink) is listed once.
fn pi_profiles(home: &Path) -> Vec<Profile> {
    let mut found: Vec<(String, PathBuf)> = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let dir = entry.path().join("agent");
            (name.starts_with(".pi") && dir.is_dir()).then_some((name, dir))
        })
        .collect();
    found.sort_by(|(a, _), (b, _)| (a != ".pi", a).cmp(&(b != ".pi", b)));
    let mut seen = Vec::new();
    let mut profiles = Vec::new();
    for (folder, dir) in found {
        let key = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        if !seen.contains(&key) {
            seen.push(key);
            let rest = folder[".pi".len()..].trim_start_matches(['-', '_', '.']);
            let name = if rest.is_empty() { "pi" } else { rest }.to_owned();
            profiles.push(Profile { dir, name });
        }
    }
    profiles
}

fn install_main() -> Result<bool> {
    let home = std::env::home_dir().context("can't find the home directory")?;
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    let claude = claude.is_dir().then_some(claude);
    let profiles = pi_profiles(&home);
    if claude.is_none() && profiles.is_empty() {
        anyhow::bail!("found no Claude Code (~/.claude) or pi (~/.pi/agent) config to install into");
    }
    let tilde = |p: &Path| match p.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    };
    let mut ok = true;
    for Entry { agent, path, outcome } in install(claude.as_deref(), &profiles, &home.join(".agents/skills")) {
        let path = tilde(&path);
        match outcome {
            Outcome::Installed => println!("installed the scenemux skill for {agent} at {path}"),
            Outcome::Updated => println!("updated the scenemux skill for {agent} at {path}"),
            Outcome::Present => println!("the scenemux skill for {agent} is already at {path}"),
            Outcome::Taken => println!(
                "skipped {agent}: {path} already exists and scenemux didn't install it; \
                 remove it and run this again to replace it"
            ),
            Outcome::AgentsSkill => println!("skipped {agent}: every pi profile already loads {path}"),
            Outcome::Failed(err) => {
                ok = false;
                eprintln!("scenemux: installing for {agent} at {path}: {err:#}");
            }
        }
    }
    Ok(ok)
}

struct Entry {
    agent: String,
    path: PathBuf,
    outcome: Outcome,
}

#[derive(Debug)]
enum Outcome {
    Installed,
    /// Replaced a stub from an earlier install.
    Updated,
    /// The path already holds exactly what install would create.
    Present,
    /// The path holds something else, which install leaves alone.
    Taken,
    /// pi skipped because `~/.agents/skills/scenemux` exists.
    AgentsSkill,
    Failed(anyhow::Error),
}

/// What to put at a skill path: the stub in a new directory, or a link to
/// another skill directory.
enum Want<'a> {
    Stub,
    Link(&'a Path),
}

/// Installs the stub into `claude` (Claude Code's config dir, if it exists)
/// and each pi profile.
///
/// pi skips a skill whose real path it has already loaded, but warns about
/// two different files with the same name. So every path install creates
/// leads to one `SKILL.md`: pi profiles link to Claude Code's skill when
/// there is one. pi reads `agents_skills` (`~/.agents/skills`) in every
/// profile, so a `scenemux` skill there already covers pi, and Claude Code
/// links to it instead of getting its own copy.
fn install(claude: Option<&Path>, profiles: &[Profile], agents_skills: &Path) -> Vec<Entry> {
    let mut entries = Vec::new();
    let agents_skill = agents_skills.join(NAME);
    let agents_link =
        (!profiles.is_empty() && fs::symlink_metadata(&agents_skill).is_ok()).then_some(agents_skill.as_path());
    let claude_skill = claude.map(|dir| dir.join("skills").join(NAME));
    if let Some(path) = &claude_skill {
        let want = match agents_link {
            Some(target) if is_skill(target) => Want::Link(target),
            _ => Want::Stub,
        };
        entries.push(Entry {
            agent: "Claude Code".into(),
            outcome: place(path, want),
            path: path.clone(),
        });
    }
    if let Some(path) = agents_link {
        entries.push(Entry {
            agent: "pi".into(),
            path: path.to_owned(),
            outcome: Outcome::AgentsSkill,
        });
        return entries;
    }
    let link = claude_skill.as_deref().filter(|path| is_skill(path));
    for profile in profiles {
        let path = profile.dir.join("skills").join(NAME);
        entries.push(Entry {
            agent: format!("pi ({})", profile.name),
            outcome: place(&path, link.map_or(Want::Stub, Want::Link)),
            path,
        });
    }
    entries
}

/// Whether `dir` is a skill directory, following links.
fn is_skill(dir: &Path) -> bool {
    dir.join("SKILL.md").is_file()
}

/// Creates `want` at `path` unless something is already there. A stub that
/// install wrote earlier, in any version, is updated to `want`; anything
/// else is left alone.
fn place(path: &Path, want: Want) -> Outcome {
    let ours = stub_text(path).filter(|text| is_stub(text));
    let result = match (&want, fs::symlink_metadata(path)) {
        (Want::Link(target), Ok(_)) if fs::read_link(path).is_ok_and(|l| l == *target) => {
            return Outcome::Present;
        }
        (Want::Stub, Ok(_)) if ours.as_deref() == Some(STUB) => return Outcome::Present,
        (Want::Stub, Ok(_)) if ours.is_some() => {
            fs::write(path.join("SKILL.md"), STUB).with_context(|| format!("writing {}", path.display()))
        }
        // `remove_dir` fails if anything else appeared in the directory.
        (Want::Link(_), Ok(_)) if ours.is_some() => fs::remove_file(path.join("SKILL.md"))
            .and_then(|()| fs::remove_dir(path))
            .map_err(anyhow::Error::from)
            .and_then(|()| create(path, &want)),
        (_, Ok(_)) => return Outcome::Taken,
        (_, Err(e)) if e.kind() == io::ErrorKind::NotFound => {
            return match create(path, &want) {
                Ok(()) => Outcome::Installed,
                Err(err) => Outcome::Failed(err),
            };
        }
        (_, Err(e)) => Err(e.into()),
    };
    match result {
        Ok(()) => Outcome::Updated,
        Err(err) => Outcome::Failed(err),
    }
}

/// The text of `path/SKILL.md` when `path` is a directory, not a link,
/// holding only that regular file, as `create` makes it.
fn stub_text(path: &Path) -> Option<String> {
    let file = path.join("SKILL.md");
    (fs::symlink_metadata(path).ok()?.is_dir()
        && fs::read_dir(path).ok()?.count() == 1
        && fs::symlink_metadata(&file).ok()?.is_file())
    .then(|| fs::read_to_string(&file).ok())
    .flatten()
}

/// Whether `text` is a stub install wrote, in this or any other version:
/// every version names the skill `scenemux` and loads `scenemux skill`.
fn is_stub(text: &str) -> bool {
    let mut lines = text.lines();
    lines.any(|line| line == "name: scenemux") && lines.any(|line| line == LOADER)
}

/// Creates `want` at `path`, failing rather than replacing anything that
/// appeared there since `place` checked.
fn create(path: &Path, want: &Want) -> Result<()> {
    let parent = path.parent().expect("skill paths have a parent");
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    match want {
        Want::Link(target) => symlink(target, path)?,
        Want::Stub => {
            fs::create_dir(path)?;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path.join("SKILL.md"))?
                .write_all(STUB.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(home: &Path, name: &str) -> Profile {
        let dir = home.join(format!(".{name}")).join("agent");
        fs::create_dir_all(&dir).unwrap();
        Profile { dir, name: name.into() }
    }

    fn outcomes(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| format!("{}: {:?}", e.agent, e.outcome)).collect()
    }

    #[test]
    fn stub_loads_the_body() {
        assert!(STUB.starts_with("---\nname: scenemux\n"));
        assert!(STUB.contains(&format!("\n{LOADER}\n")));
        // Install must keep recognizing the stubs it wrote before.
        assert!(is_stub(STUB));
        // Claude Code substitutes these in command output too.
        assert!(!BODY.contains("!`") && !BODY.contains("$ARGUMENTS"));
        assert!(BODY.starts_with("# scenemux\n"));
    }

    #[test]
    fn finds_pi_profiles() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        profile(home, "pi-work");
        profile(home, "pi");
        fs::create_dir(home.join(".pickle")).unwrap();
        let names: Vec<_> = pi_profiles(home).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["pi", "work"]);
    }

    #[test]
    fn installs_claude_stub_and_links_pi_to_it() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let claude = home.join(".claude");
        fs::create_dir(&claude).unwrap();
        let profiles = [profile(home, "pi"), profile(home, "pi-work")];
        let agents = home.join(".agents/skills");

        let entries = install(Some(&claude), &profiles, &agents);
        assert_eq!(
            outcomes(&entries),
            ["Claude Code: Installed", "pi (pi): Installed", "pi (pi-work): Installed"]
        );
        let claude_skill = claude.join("skills/scenemux");
        assert_eq!(fs::read_to_string(claude_skill.join("SKILL.md")).unwrap(), STUB);
        for profile in &profiles {
            assert_eq!(fs::read_link(profile.dir.join("skills/scenemux")).unwrap(), claude_skill);
        }

        let again = install(Some(&claude), &profiles, &agents);
        assert_eq!(
            outcomes(&again),
            ["Claude Code: Present", "pi (pi): Present", "pi (pi-work): Present"]
        );
    }

    #[test]
    fn pi_alone_gets_its_own_stub() {
        let home = tempfile::tempdir().unwrap();
        let profiles = [profile(home.path(), "pi")];
        let entries = install(None, &profiles, &home.path().join(".agents/skills"));
        assert_eq!(outcomes(&entries), ["pi (pi): Installed"]);
        let file = profiles[0].dir.join("skills/scenemux/SKILL.md");
        assert_eq!(fs::read_to_string(file).unwrap(), STUB);
    }

    #[test]
    fn updates_old_stubs_and_leaves_other_skills_alone() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let claude = home.join(".claude");
        let skills = claude.join("skills");
        fs::create_dir_all(&skills).unwrap();
        // A link to a checkout the user made by hand.
        let checkout = home.join("checkout/skills/scenemux");
        fs::create_dir_all(&checkout).unwrap();
        fs::write(checkout.join("SKILL.md"), "mine").unwrap();
        symlink(&checkout, skills.join("scenemux")).unwrap();
        // An older stub in a pi profile.
        let pi = profile(home, "pi");
        let old = pi.dir.join("skills/scenemux");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("SKILL.md"), format!("---\nname: scenemux\n---\n\n{LOADER}\n")).unwrap();

        let entries = install(Some(&claude), &[pi], &home.join(".agents/skills"));
        assert_eq!(outcomes(&entries), ["Claude Code: Taken", "pi (pi): Updated"]);
        assert_eq!(fs::read_to_string(checkout.join("SKILL.md")).unwrap(), "mine");
        assert_eq!(fs::read_link(&old).unwrap(), skills.join("scenemux"));
    }
}
