use std::process::Command;

fn scenemux(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_scenemux"))
        .args(args)
        .output()
        .expect("running scenemux")
}

#[test]
fn no_arguments_prints_the_top_level_help() {
    let bare = scenemux(&[]);
    let help = scenemux(&["--help"]);
    assert!(bare.status.success(), "{bare:?}");
    assert!(help.status.success(), "{help:?}");
    assert!(!bare.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&bare.stdout),
        String::from_utf8_lossy(&help.stdout)
    );
}
