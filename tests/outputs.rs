//! End-to-end checks of grid sizing, frame directories, video, and `new`.

use std::path::Path;
use std::process::{Command, Output};

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("vhs_rs-out-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn vhs_rs(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vhs-rs"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn run_tape(dir: &Path, tape: &str) -> Output {
    std::fs::write(dir.join("t.tape"), tape).unwrap();
    vhs_rs(dir, &["run", "--json", "t.tape"])
}

fn has_ffmpeg() -> bool {
    Command::new("ffmpeg").arg("-version").output().is_ok()
}

#[test]
fn rows_and_columns_size_the_terminal_and_frames_are_numbered() {
    let dir = scratch("grid");
    let out = run_tape(
        &dir,
        "Output frames/\nSet Rows 7\nSet Columns 41\nSet WindowBar Colorful\nSet Margin 5\n\
         Set Framerate 5\nSet TypingSpeed 0ms\nType \"stty size\"\nEnter\nWait\nAssert /(?m)^7 41$/\n",
    );
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["term"]["cols"], 41);
    assert_eq!(report["term"]["rows"], 7);
    assert_eq!(report["artifacts"][0]["kind"], "frames");
    // At least the one-second hold at 5 fps, numbered from 1.
    let count = std::fs::read_dir(dir.join("frames")).unwrap().count();
    assert!(count >= 5, "{count} frames");
    assert!(dir.join("frames/frame-00001.png").exists());
    assert!(dir.join(format!("frames/frame-{count:05}.png")).exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn video_needs_ffmpeg_and_fails_before_the_tape_runs() {
    let dir = scratch("noffmpeg");
    std::fs::write(
        dir.join("t.tape"),
        "Output x.mp4\nType \"touch ran\"\nEnter\nWait\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vhs-rs"))
        .args(["run", "t.tape"])
        .current_dir(&dir)
        .env("PATH", &dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs ffmpeg"));
    assert!(!dir.join("ran").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn video_outputs() {
    if !has_ffmpeg() {
        eprintln!("skipped: ffmpeg is not installed");
        return;
    }
    let dir = scratch("video");
    // An odd canvas size, which yuv420p can't store without padding.
    let out = run_tape(
        &dir,
        "Output a.mp4\nSet Width 401\nSet Height 251\nSet Padding 10\nSet Framerate 10\n\
         Set TypingSpeed 0ms\nType \"echo hi\"\nEnter\nWait\n",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(&std::fs::read(dir.join("a.mp4")).unwrap()[4..8], b"ftyp");

    // ffmpeg's own failure reaches the report.
    std::fs::create_dir(dir.join("taken.mp4")).unwrap();
    let out = run_tape(&dir, "Output taken.mp4\nType \"x\"\n");
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stdout).contains("ffmpeg failed"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn new_writes_a_working_tape_once() {
    let dir = scratch("new");
    let out = vhs_rs(&dir, &["new", "hello"]);
    assert!(out.status.success(), "{out:?}");
    let tape = std::fs::read_to_string(dir.join("hello.tape")).unwrap();
    assert!(tape.contains("Output \"hello.gif\""));
    assert!(vhs_rs(&dir, &["run", "hello.tape"]).status.success());
    assert!(dir.join("hello.gif").exists());

    std::fs::write(dir.join("hello.tape"), "mine").unwrap();
    assert_eq!(vhs_rs(&dir, &["new", "hello.tape"]).status.code(), Some(4));
    assert_eq!(
        std::fs::read_to_string(dir.join("hello.tape")).unwrap(),
        "mine"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn late_settings_follow_vhs() {
    let dir = scratch("late");
    std::fs::write(
        dir.join("t.tape"),
        "Set Rows 9\nSet Columns 50\nSet TypingSpeed 0ms\nHide\nType \"stty size; echo $LATE $0\"\nEnter\nWait\n\
         Set Rows 20\nEnv LATE yes\nSet Shell sh\nAssert /(?m)^9 50$/\nAssert /(?m)^yes sh$/\n",
    )
    .unwrap();
    let out = vhs_rs(&dir, &["run", "t.tape"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("Set Rows on line 8 ignored"), "{stderr}");
    assert!(!stderr.contains("Set Shell"), "{stderr}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn programs_can_query_the_terminal() {
    let dir = scratch("query");
    let out = run_tape(
        &dir,
        "Set Theme \"Dracula\"\nSet TypingSpeed 0ms\n\
         Type `clear; stty -echo raw; printf 'abc\\033[6n\\033]11;?\\007'; r=$(dd bs=1 count=30 2>/dev/null | tr '\\033\\007' '^!'); stty sane; echo; echo \"$r\"`\n\
         Enter\nWait+Screen@5s /\\^\\[1;4R\\^\\]11;rgb:1e1e\\/1f1f\\/2929!/\n",
    );
    assert!(out.status.success(), "{out:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}
