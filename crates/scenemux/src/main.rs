//! The `scenemux` command line. Commands parse their arguments here and
//! call into the engine.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use engine::exec::{CancelToken, Cancelled};
use engine::imaging::Rect;
use engine::stills::RenderOptions;
use engine::video::VideoOptions;

#[derive(Parser, Debug)]
#[command(
    name = "scenemux",
    version,
    about = "scenemux: HTML scenes rendered as video",
    after_help = "Without a command, opens scene.html in the current directory in the app.\n\
                  The scene path defaults to scene.html. Output goes to out/ beside the scene.\n\
                  Rendering uses WebKit and needs a macOS login session (the screen may be locked)."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Open a scene in the app, or bring its window forward
    Open {
        /// The scene (scene.html in the current directory)
        scene: Option<PathBuf>,
        /// Replace the scene's chat with a fork of the Claude Code or pi
        /// session this runs in. Without it, such a session seeds only a
        /// scene that has no chat yet.
        #[arg(long)]
        fork: bool,
        /// Replace the scene's chat with a new one
        #[arg(long, conflicts_with = "fork")]
        new_chat: bool,
    },
    /// Run the app in this process (what `open` launches)
    #[command(hide = true)]
    App,
    /// Start a scene from the template
    Init {
        /// Directory to put scene.html, storyboard.md and .gitignore in
        dir: Option<PathBuf>,
    },
    /// Frames as out/still-<t>.png
    Stills {
        scene: PathBuf,
        /// Times in seconds
        #[arg(required = true, allow_negative_numbers = true)]
        times: Vec<f64>,
        #[command(flatten)]
        serve: ServeArgs,
    },
    /// One frame with a region outlined (or a point circled when w and h are left out)
    Shot {
        scene: PathBuf,
        #[arg(allow_negative_numbers = true)]
        t: f64,
        out: PathBuf,
        /// x y, or x y w h, in frame pixels
        #[arg(num_args = 0.., allow_negative_numbers = true, value_names = ["X", "Y", "W", "H"])]
        region: Vec<f64>,
        /// Save only the region, at the render's 2x scale, instead of the
        /// frame with it outlined
        #[arg(long)]
        crop: bool,
        /// Scale the image down so its longer edge is at most this many
        /// pixels
        #[arg(long, value_name = "PX")]
        max_edge: Option<u32>,
        #[command(flatten)]
        serve: ServeArgs,
    },
    /// Render out/<name>.mp4
    Video {
        scene: Option<PathBuf>,
        /// Output name (the scene's file name)
        #[arg(long)]
        name: Option<String>,
        /// Frames per second (the scene's FPS, else 60)
        #[arg(long)]
        fps: Option<f64>,
        /// x264 quality (14)
        #[arg(long)]
        crf: Option<f64>,
        /// Output width in pixels (1920)
        #[arg(long)]
        width: Option<u32>,
        /// Pages rendering at once (4)
        #[arg(long)]
        workers: Option<usize>,
        /// First frame's time in seconds (0)
        #[arg(long)]
        start: Option<f64>,
        /// Number of frames (up to the scene's end)
        #[arg(long)]
        frames: Option<usize>,
        /// ffmpeg filter chain instead of the default downscale and dither
        #[arg(long)]
        vf: Option<String>,
        #[command(flatten)]
        serve: ServeArgs,
    },
    /// One HTML file with a watch-only player and the scene inlined (out/<scene>.html)
    Build(BuildArgs),
    /// Player at http://localhost:4173/ with live reload and annotations
    /// (runs the Bun CLI in the scenemux checkout)
    #[command(after_help = "Options, passed to the Bun CLI:\n  \
      --port <n>    4173, or the next free port when it's taken\n  \
      --root <dir>  Directory served (the git repository holding the scene, or the scene's directory)")]
    Serve {
        /// [scene.html] [--port <n>] [--root <dir>]
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        rest: Vec<String>,
    },
}

#[derive(Args, Debug)]
struct ServeArgs {
    /// Directory served to the renderer (the git repository holding the
    /// scene, or else the scene's directory)
    #[arg(long)]
    root: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct BuildArgs {
    scene: Option<PathBuf>,
    /// Output file
    #[arg(short = 'o')]
    out: Option<PathBuf>,
    /// Subset fonts to the characters used (needs uvx)
    #[arg(long)]
    subset: bool,
    /// Accepted for compatibility: the build always has the watch-only player
    #[arg(long)]
    viewer: bool,
}

/// The Bun CLI in the checkout this binary was built from, which still
/// provides `serve`.
const BUN_CLI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../bin/scenemux.mjs");

/// Replaces this process with `bun <BUN_CLI> serve <args>`, so the player gets
/// the terminal and signals directly.
fn serve(args: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    if args.iter().any(|a| a == "-h" || a == "--help") {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let _ = cmd.find_subcommand_mut("serve").unwrap().print_help();
        return ExitCode::SUCCESS;
    }
    let cli = std::path::Path::new(BUN_CLI);
    if !cli.is_file() {
        eprintln!(
            "scenemux: serve runs {BUN_CLI}, which is gone; rebuild from a scenemux checkout"
        );
        return ExitCode::FAILURE;
    }
    let err = std::process::Command::new("bun")
        .arg(cli)
        .arg("serve")
        .args(args)
        .exec();
    if err.kind() == std::io::ErrorKind::NotFound {
        eprintln!("scenemux: serve needs Bun (https://bun.sh) for now");
    } else {
        eprintln!("scenemux: running bun: {err}");
    }
    ExitCode::FAILURE
}

/// Hands a scene to the app (launching it if needed). Without a scene, the
/// current directory's scene.html when there is one; otherwise the app comes
/// forward and asks for a scene if no window is open.
fn open(scene: Option<PathBuf>, fork: bool, new_chat: bool) -> Result<()> {
    let scene = match scene {
        Some(s) => Some(engine::scene::scene_arg(Some(&s))?),
        None => engine::scene::scene_arg(None).ok(),
    };
    if (fork || new_chat) && scene.is_none() {
        anyhow::bail!("--fork and --new-chat need a scene");
    }
    let source = app::chat::record::ForkSource::from_env(
        |k| std::env::var(k).ok(),
        std::env::home_dir().as_deref(),
    );
    if fork && source.is_none() {
        anyhow::bail!(
            "--fork continues the Claude Code or pi session this runs in, and this isn't run \
             from one (or its transcript wasn't found)"
        );
    }
    let chat = app::ipc::ChatOpen {
        fork: source.filter(|_| !new_chat),
        replace: fork,
        new_chat,
    };
    app::open(scene, chat)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let command = match cli.command {
        Some(Cmd::Serve { rest }) => return serve(&rest),
        Some(Cmd::App) => return app::run_app(),
        None => Cmd::Open {
            scene: None,
            fork: false,
            new_chat: false,
        },
        Some(c) => c,
    };
    let cancel = CancelToken::new();
    {
        let cancel = cancel.clone();
        // The first Ctrl-C cancels and cleans up; a second one exits at once.
        let _ = ctrlc::set_handler(move || {
            if cancel.is_cancelled() {
                std::process::exit(130);
            }
            cancel.cancel();
        });
    }
    match run(command, &cancel) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.downcast_ref::<Cancelled>().is_some() => {
            eprintln!("scenemux: cancelled");
            ExitCode::from(130)
        }
        Err(e) => {
            eprintln!("scenemux: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn render_options(serve: ServeArgs) -> RenderOptions {
    RenderOptions {
        root: serve.root,
        ..Default::default()
    }
}

fn region(v: &[f64]) -> Result<Option<Rect>> {
    Ok(match *v {
        [] => None,
        [x, y] => Some(Rect {
            x,
            y,
            w: 0.0,
            h: 0.0,
        }),
        [x, y, w, h] => Some(Rect { x, y, w, h }),
        _ => bail!("a region is x y (a point) or x y w h"),
    })
}

fn backend() -> Result<engine::webkit::WebKit> {
    engine::webkit::WebKit::new()
}

fn run(cmd: Cmd, cancel: &CancelToken) -> Result<()> {
    use engine::scene::scene_arg;
    match cmd {
        Cmd::Open {
            scene,
            fork,
            new_chat,
        } => open(scene, fork, new_chat)?,
        Cmd::Init { dir } => {
            let dir = engine::scene::absolute(&dir.unwrap_or_else(|| PathBuf::from(".")))?;
            for f in engine::init::init(&dir)? {
                println!("{}", f.display());
            }
        }
        Cmd::Stills {
            scene,
            times,
            serve,
        } => {
            let scene = scene_arg(Some(&scene))?;
            let files = engine::stills::stills(
                &backend()?,
                &scene,
                &times,
                &render_options(serve),
                cancel,
            )?;
            for f in files {
                println!("{}", f.display());
            }
        }
        Cmd::Shot {
            scene,
            t,
            out,
            region: r,
            crop,
            max_edge,
            serve,
        } => {
            let rect = region(&r)?;
            let scene = scene_arg(Some(&scene))?;
            let out = engine::scene::absolute(&out)?;
            let opts = render_options(serve);
            let shot = engine::stills::Shot {
                t,
                out,
                rect,
                crop,
                max_edge,
            };
            let f = engine::stills::shot(&backend()?, &scene, &shot, &opts, cancel)?;
            println!("{}", f.display());
        }
        Cmd::Video {
            scene,
            name,
            fps,
            crf,
            width,
            workers,
            start,
            frames,
            vf,
            serve,
        } => {
            let scene = scene_arg(scene.as_deref())?;
            let opts = VideoOptions {
                name,
                fps,
                crf,
                width,
                workers,
                start,
                frames,
                vf,
                render: render_options(serve),
            };
            let out = engine::video::video(&backend()?, &scene, &opts, cancel, &|done, total| {
                if done % 120 == 0 {
                    println!("{done}/{total}");
                }
            })?;
            println!("{}", out.display());
        }
        Cmd::Build(b) => {
            let scene = scene_arg(b.scene.as_deref())?;
            let out = b.out.map(|o| engine::scene::absolute(&o)).transpose()?;
            let _ = b.viewer;
            let built = engine::build::build(
                &scene,
                &engine::build::BuildOptions {
                    out,
                    subset: b.subset,
                },
            )?;
            println!(
                "{}: {:.1} MB",
                built.out.display(),
                built.bytes as f64 / 1e6
            );
        }
        Cmd::Serve { .. } | Cmd::App => unreachable!("main runs these"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Cmd {
        Cli::try_parse_from(std::iter::once("scenemux").chain(args.iter().copied()))
            .unwrap()
            .command
            .unwrap()
    }

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn video_flags_match_bun() {
        let Cmd::Video {
            scene,
            name,
            fps,
            crf,
            width,
            workers,
            start,
            frames,
            vf,
            serve,
        } = parse(&[
            "video",
            "s.html",
            "--name",
            "n",
            "--fps",
            "30",
            "--crf",
            "18",
            "--width",
            "1280",
            "--workers",
            "2",
            "--start",
            "4",
            "--frames",
            "90",
            "--vf",
            "format=yuv420p",
            "--root",
            "/r",
        ])
        else {
            panic!()
        };
        assert_eq!(scene, Some(PathBuf::from("s.html")));
        assert_eq!(
            (name.as_deref(), fps, crf, width, workers),
            (Some("n"), Some(30.0), Some(18.0), Some(1280), Some(2))
        );
        assert_eq!(
            (start, frames, vf.as_deref()),
            (Some(4.0), Some(90), Some("format=yuv420p"))
        );
        assert_eq!(serve.root, Some(PathBuf::from("/r")));
        let Cmd::Video { scene, workers, .. } = parse(&["video"]) else {
            panic!()
        };
        assert_eq!((scene, workers), (None, None));
    }

    #[test]
    fn stills_and_shot() {
        let Cmd::Stills { scene, times, .. } = parse(&["stills", "s.html", "1", "4.5", "-0.5"])
        else {
            panic!()
        };
        assert_eq!(
            (scene, times),
            (PathBuf::from("s.html"), vec![1.0, 4.5, -0.5])
        );
        assert!(Cli::try_parse_from(["scenemux", "stills", "s.html"]).is_err());
        let Cmd::Shot {
            t, out, region: r, ..
        } = parse(&["shot", "s.html", "4.5", "x.png", "10", "20", "300", "200"])
        else {
            panic!()
        };
        assert_eq!((t, out), (4.5, PathBuf::from("x.png")));
        assert_eq!(
            region(&r).unwrap(),
            Some(Rect {
                x: 10.0,
                y: 20.0,
                w: 300.0,
                h: 200.0
            })
        );
        let Cmd::Shot { region: r, .. } = parse(&["shot", "s.html", "1", "x.png", "5", "6"]) else {
            panic!()
        };
        assert_eq!(
            region(&r).unwrap(),
            Some(Rect {
                x: 5.0,
                y: 6.0,
                w: 0.0,
                h: 0.0
            })
        );
        let Cmd::Shot { region: r, .. } = parse(&["shot", "s.html", "1", "x.png"]) else {
            panic!()
        };
        assert_eq!(region(&r).unwrap(), None);
        let Cmd::Shot { crop, .. } =
            parse(&["shot", "s.html", "1", "x.png", "5", "6", "7", "8", "--crop"])
        else {
            panic!()
        };
        assert!(crop);
        assert!(region(&[1.0, 2.0, 3.0]).is_err());
    }

    #[test]
    fn build_flags() {
        let Cmd::Build(b) = parse(&["build", "s.html", "-o", "x.html", "--subset", "--viewer"])
        else {
            panic!()
        };
        assert_eq!(
            (b.scene, b.out, b.subset, b.viewer),
            (
                Some(PathBuf::from("s.html")),
                Some(PathBuf::from("x.html")),
                true,
                true
            )
        );
        let Cmd::Build(b) = parse(&["build"]) else {
            panic!()
        };
        assert!(!b.viewer && !b.subset && b.scene.is_none());
    }

    #[test]
    fn open_and_no_command() {
        let Cmd::Open { scene, fork, .. } = parse(&["open", "a/s.html"]) else {
            panic!()
        };
        assert_eq!(scene, Some(PathBuf::from("a/s.html")));
        assert!(!fork);
        assert!(matches!(parse(&["open"]), Cmd::Open { scene: None, .. }));
        assert!(matches!(
            parse(&["open", "--fork"]),
            Cmd::Open { fork: true, new_chat: false, .. }
        ));
        assert!(matches!(parse(&["open", "--new-chat"]), Cmd::Open { new_chat: true, .. }));
        assert!(Cli::try_parse_from(["scenemux", "open", "--fork", "--new-chat"]).is_err());
        assert!(matches!(parse(&["app"]), Cmd::App));
        assert!(
            Cli::try_parse_from(["scenemux"])
                .unwrap()
                .command
                .is_none()
        );
    }

    #[test]
    fn init_and_serve() {
        let Cmd::Init { dir } = parse(&["init", "my-video"]) else {
            panic!()
        };
        assert_eq!(dir, Some(PathBuf::from("my-video")));
        // serve's arguments are the Bun CLI's.
        let Cmd::Serve { rest } = parse(&["serve", "scene.html", "--port", "1", "--root", ".."])
        else {
            panic!()
        };
        assert_eq!(rest, ["scene.html", "--port", "1", "--root", ".."]);
        assert!(std::path::Path::new(BUN_CLI).is_file());
    }
}
