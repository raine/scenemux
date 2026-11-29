//! What the agent is told about working inside the app: the scenemux
//! skill and where it is running. Claude Code gets it as a context block
//! ahead of a process's first prompt, since it ignores an appended system
//! prompt when it resumes a session; pi gets it appended to its system
//! prompt, which it builds afresh for every process.

use std::path::Path;

use super::attach::{CONTEXT_CLOSE, CONTEXT_OPEN};

/// The skill, compiled in so the installed app needs no file beside it.
pub const SKILL: &str = include_str!("../../../../skills/scenemux/SKILL.md");

/// The instructions for an agent working on `scene` in `root`.
pub fn instructions(scene: &Path, root: &Path) -> String {
    let skill = SKILL
        .strip_prefix("---")
        .and_then(|s| s.split_once("\n---\n"))
        .map_or(SKILL, |(_, body)| body)
        .trim();
    format!(
        "You are the agent in the scenemux desktop app's chat, working on the scene {scene} \
         with the user. The working directory is {root}, the scene's repository.\n\
         \n\
         - The app shows the scene beside this chat and reloads it whenever a file it uses \
         changes, keeping the user's place. Don't run `scenemux serve` or `scenemux open`, \
         and don't open a browser: the user is already watching.\n\
         - To see a frame, call the `frame` tool with `t` in seconds, and a `region` \
         {{x, y, w, h}} of the 1920×1080 frame to look closely. It renders the files as they \
         are now, exactly as the video will, and moves the user's player to that time. Prefer \
         it to `scenemux stills` and `scenemux shot`.\n\
         - Errors the scene raises after your edits come to you on their own, with your tool \
         results and when you finish. Fix them; you don't need to look for them.\n\
         - The user's annotations arrive in their messages as <scenemux-note> blocks with the \
         time, the region, what the scene says is there, and the screenshot attached as an \
         image.\n\
         \n\
         The scenemux skill:\n\
         \n\
         {skill}",
        scene = scene.display(),
        root = root.display(),
    )
}

/// [`instructions`] as the block a prompt starts with.
pub fn block(scene: &Path, root: &Path) -> String {
    format!("{CONTEXT_OPEN}\n{}\n{CONTEXT_CLOSE}", instructions(scene, root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_carry_the_skill_without_its_frontmatter() {
        let s = instructions(Path::new("/r/v/scene.html"), Path::new("/r"));
        assert!(s.contains("/r/v/scene.html"));
        assert!(s.contains("`frame` tool"));
        assert!(s.contains("## The scene contract"));
        assert!(!s.contains("name: scenemux"));
        let b = block(Path::new("/s.html"), Path::new("/"));
        assert!(b.starts_with(CONTEXT_OPEN) && b.ends_with(CONTEXT_CLOSE));
        assert_eq!(super::super::attach::strip_context(&b), "");
    }
}
