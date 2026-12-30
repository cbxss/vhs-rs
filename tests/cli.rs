//! CLI-level integration tests: run the compiled `vhs_rs` binary and check
//! exit codes, stdout/stderr shape and --json output.

use std::process::Command;

mod common;
use common::TempTape;

const OK_TAPE: &str = "Output demo.gif\nType \"echo hi\"\nEnter\nWait\n";
const BAD_TAPE: &str = "Foo\nSleep Bar\n";

fn vhs_rs(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vhs-rs"));
    cmd.args(args);
    cmd
}

#[test]
fn check_ok_tape_exits_zero() {
    let tape = TempTape::new("check_ok", OK_TAPE);
    let out = vhs_rs(&["check", tape.path()])
        .output()
        .expect("run vhs_rs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(stdout.trim(), "OK: 4 commands");
}

#[test]
fn check_bad_tape_exits_two_with_caret_errors() {
    let tape = TempTape::new("check_bad", BAD_TAPE);
    let out = vhs_rs(&["check", tape.path()])
        .output()
        .expect("run vhs_rs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr.contains('^'),
        "expected caret underline in stderr: {stderr}"
    );
    assert!(
        stderr.contains("Invalid command: Foo"),
        "expected error message in stderr: {stderr}"
    );
}

#[test]
fn check_json_reports_errors_with_positions() {
    let tape = TempTape::new("check_json", BAD_TAPE);
    let out = vhs_rs(&["check", "--json", tape.path()])
        .output()
        .expect("run vhs_rs");
    assert_eq!(out.status.code(), Some(2));

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout must be one JSON object");
    assert_eq!(v["ok"], serde_json::json!(false));
    assert!(v["commands"].is_u64());
    let errors = v["errors"].as_array().expect("errors array");
    assert!(!errors.is_empty());
    assert_eq!(errors[0]["line"], serde_json::json!(1));
    assert_eq!(errors[0]["col"], serde_json::json!(1));
    assert!(
        errors[0]["message"]
            .as_str()
            .expect("message string")
            .contains("Invalid command: Foo")
    );
}

#[test]
fn check_json_ok_tape() {
    let tape = TempTape::new("check_json_ok", OK_TAPE);
    let out = vhs_rs(&["check", "--json", tape.path()])
        .output()
        .expect("run vhs_rs");
    assert_eq!(out.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout must be one JSON object");
    assert_eq!(v["ok"], serde_json::json!(true));
    assert_eq!(v["commands"], serde_json::json!(4));
    assert_eq!(v["errors"], serde_json::json!([]));
}

/// A minimal fast tape writing its golden to an absolute temp path.
fn runtime_tape(tag: &str) -> (String, std::path::PathBuf) {
    let out = std::env::temp_dir().join(format!("vhs_rs_cli_{}_{}.txt", tag, std::process::id()));
    let tape = format!(
        "Output \"{}\"\nSet TypingSpeed 5ms\nType \"echo hi\"\nEnter\nWait\nAssert+Screen /hi/\n",
        out.display()
    );
    (tape, out)
}

#[test]
fn bare_tape_argument_defaults_to_run() {
    let (tape_src, out_path) = runtime_tape("bare");
    let tape = TempTape::new("default_run", &tape_src);
    let out = vhs_rs(&[tape.path()]).output().expect("run vhs_rs");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out_path.exists(), "golden artifact missing");
    let _ = std::fs::remove_file(out_path);
}

#[test]
fn run_wait_timeout_exits_three() {
    let tape_src =
        "Set TypingSpeed 5ms\nType \"echo hi\"\nEnter\nWait+Screen@1s /never matches xyz/\n";
    let tape = TempTape::new("run_timeout", tape_src);
    let out = vhs_rs(&["run", "--quiet", tape.path()])
        .output()
        .expect("run vhs_rs");
    assert_eq!(out.status.code(), Some(3));
    // Forensics stem falls back to the tape path.
    let stem = tape.path().trim_end_matches(".tape").to_string();
    assert!(std::path::Path::new(&format!("{stem}.failure.txt")).exists());
    let _ = std::fs::remove_file(format!("{stem}.failure.txt"));
    let _ = std::fs::remove_file(format!("{stem}.failure.png"));
}

#[test]
fn missing_tape_file_exits_four() {
    let out = vhs_rs(&["check", "/nonexistent/definitely-not-here.tape"])
        .output()
        .expect("run vhs_rs");
    assert_eq!(out.status.code(), Some(4));
}

#[test]
fn help_documents_exit_codes() {
    let out = vhs_rs(&["--help"]).output().expect("run vhs_rs");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    for needle in [
        "Exit codes:",
        "assert failure",
        "parse/validation error",
        "wait timeout",
    ] {
        assert!(
            stdout.contains(needle),
            "--help missing {needle:?}: {stdout}"
        );
    }
}

#[test]
fn version_prints_cargo_version() {
    let out = vhs_rs(&["--version"]).output().expect("run vhs_rs");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.trim().ends_with(env!("CARGO_PKG_VERSION")),
        "unexpected --version output: {stdout}"
    );
}
