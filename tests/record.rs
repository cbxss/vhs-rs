//! `vhs-rs record` driven through a real PTY, as a person would use it.

use std::path::Path;
use std::time::{Duration, Instant};

use vhs_rs::session::Session;

mod common;
use common::{scratch, vhs_rs};

/// A user's terminal, 100x30, running `vhs-rs record ARGS` in `dir`.
fn start(dir: &Path, args: &str) -> Session {
    let script = format!(
        "cd '{}' && '{}' record {args}; echo \"code=$?\"; stty -a | grep -oE -- '-?icanon'",
        dir.display(),
        env!("CARGO_BIN_EXE_vhs-rs"),
    );
    Session::spawn(
        &["sh".into(), "-c".into(), script],
        &[("SHELL".into(), "/bin/bash".into())],
        100,
        30,
    )
    .unwrap()
}

async fn wait_for(s: &mut Session, what: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = s.term().text();
        if text.contains(what) {
            return text;
        }
        assert!(
            Instant::now() < deadline && !s.exited(),
            "no {what:?} in:\n{text}"
        );
        s.wait_change(Duration::from_millis(200)).await.unwrap();
        s.drain().unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn redacts_what_it_saves_but_not_what_you_see() {
    let dir = scratch("redact");
    let mut s = start(&dir, "out.cast --save s.jsonl --redact hunter2 -- cat text");
    std::fs::write(dir.join("text"), "a hunter2 b").unwrap();
    let end = wait_for(&mut s, "code=0").await;
    assert!(end.contains("wrote out.cast"), "{end}");
    s.shutdown().await.unwrap();
    for file in ["out.cast", "s.jsonl"] {
        let saved = std::fs::read_to_string(dir.join(file)).unwrap();
        assert!(saved.contains("a ******* b"), "{file}: {saved}");
        assert!(!saved.contains("hunter2"), "{file}: {saved}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn records_a_shell_session() {
    let dir = scratch("shell");
    let mut s = start(&dir, "out.gif --save s.jsonl --columns 60 --rows 12");
    let screen = wait_for(&mut s, "Recording out.gif").await;
    assert!(
        screen.lines().nth(12).unwrap().contains("type exit"),
        "{screen}"
    );
    wait_for(&mut s, ">").await;
    s.write(b"stty size; echo $((6*7))\r").await.unwrap();
    wait_for(&mut s, "\n12 60\n42\n").await;
    // Arrow keys reach programs in the encoding they asked for.
    s.write(b"printf '\\033[?1h'\r").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !s.application_cursor() {
        assert!(Instant::now() < deadline);
        s.wait_change(Duration::from_millis(100)).await.unwrap();
    }
    s.write(b"exit\r").await.unwrap();
    // Back on the normal screen, with the terminal's modes restored.
    let end = wait_for(&mut s, "icanon").await;
    assert!(
        end.contains("wrote out.gif") && end.contains("code=0"),
        "{end}"
    );
    assert!(
        !end.contains("-icanon") && !end.contains("Recording"),
        "{end}"
    );
    assert!(!s.application_cursor());
    s.shutdown().await.unwrap();

    let gif = std::fs::read(dir.join("out.gif")).unwrap();
    assert!(gif.starts_with(b"GIF89a"));
    let saved = dir.join("s.jsonl");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(
        saved.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );

    // The recording re-renders, and the closing `exit` isn't in it.
    let out = vhs_rs()
        .args(["render", "s.jsonl", "-o", "s.txt"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = std::fs::read_to_string(dir.join("s.txt")).unwrap();
    assert!(text.contains("\n42\n") && !text.contains("exit"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn records_one_program_and_survives_floods() {
    let dir = scratch("program");
    let mut s = start(&dir, "p.gif -- sh -c 'echo ready; read x; yes flood'");
    wait_for(&mut s, "ready").await;
    s.write(b"\r").await.unwrap();
    wait_for(&mut s, "flood\nflood").await;
    // Ctrl+C gets through while output never stops.
    s.write(b"\x03").await.unwrap();
    let end = wait_for(&mut s, "code=").await;
    assert!(
        end.contains("wrote p.gif") && end.contains("code=0"),
        "{end}"
    );
    s.shutdown().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn refuses_before_recording() {
    let dir = scratch("refuse");
    for (args, code, want) in [
        (&["record", "x.gif"][..], 2, "interactive terminal"),
        (&["record", "x.avi"], 2, "unsupported output"),
        (&["record", "--theme", "nope"], 2, "unknown theme"),
        (&["record", "--save", "x.txt"], 2, ".jsonl"),
    ] {
        let out = vhs_rs()
            .args(args)
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{stderr}");
        assert!(stderr.contains(want), "{stderr}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
