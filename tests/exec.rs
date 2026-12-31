//! `vhs-rs exec`: a program run directly in the terminal, whose own exit code
//! or signal ends up in the report.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

mod common;
use common::{scratch, vhs_rs, with_stdin};
use serde_json::{Value, json};

/// Runs `vhs-rs exec --json <args>` in `dir` with `tape` on stdin.
fn exec(dir: &Path, args: &[&str], tape: &str) -> Value {
    let out = with_stdin(dir, &[&["exec", "--json"], args].concat(), tape);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "no report ({e}); stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(
        out.status.code().map(i64::from),
        report["exit_code"].as_i64()
    );
    report
}

fn sh(dir: &Path, script: &str) -> Value {
    exec(dir, &["--", "sh", "-c", script], "")
}

#[test]
fn reports_exit_codes_and_signals() {
    let dir = scratch("exec-status");

    let r = sh(&dir, "exit 0");
    assert_eq!(r["status"], "success");
    assert_eq!(
        r["process"],
        json!({"argv": ["sh", "-c", "exit 0"], "status": "exited", "exit_code": 0})
    );

    let r = sh(&dir, "exit 42");
    assert_eq!(r["status"], "command_failed");
    assert_eq!(r["exit_code"], 5);
    assert_eq!(r["failure"]["reason"], "command_failed");
    assert_eq!(r["failure"]["message"], "sh exited with code 42");
    assert_eq!(r["process"]["exit_code"], 42);

    let r = sh(&dir, "kill -9 $$");
    assert_eq!(r["status"], "command_failed");
    assert_eq!(r["process"]["status"], "signaled");
    assert_eq!(r["process"]["signal"], 9);
    assert_eq!(r["process"]["signal_name"], "SIGKILL");
    assert!(r["process"].get("exit_code").is_none());
}

#[test]
#[cfg(target_os = "linux")]
fn reports_signals_without_a_name() {
    let r = sh(&scratch("exec-rt-signal"), "kill -40 $$");
    assert_eq!(r["process"]["status"], "signaled");
    assert_eq!(r["process"]["signal"], 40);
}

#[test]
fn arguments_are_passed_through_without_a_shell() {
    let dir = scratch("exec-argv");
    let r = exec(
        &dir,
        &["-o", "out.txt", "--", "printf", "%s|", "a b", "$HOME", "-x"],
        "",
    );
    assert_eq!(r["process"]["exit_code"], 0);
    let screen = std::fs::read_to_string(dir.join("out.txt")).unwrap();
    assert!(screen.contains("a b|$HOME|-x|"), "{screen}");
}

#[test]
fn a_program_that_cannot_start_has_no_exit_status() {
    let dir = scratch("exec-missing");
    let r = exec(&dir, &["--", "no-such-program-vhs-rs"], "");
    assert_eq!(r["status"], "runtime_error");
    assert!(r.get("process").is_none(), "{r}");

    // The same number from a program that did run.
    assert_eq!(sh(&dir, "exit 127")["process"]["exit_code"], 127);
}

#[test]
fn a_background_process_does_not_delay_or_hide_the_status() {
    let start = Instant::now();
    let r = sh(
        &scratch("exec-background"),
        "trap '' HUP; sleep 30 & exit 7",
    );
    assert_eq!(r["process"]["exit_code"], 7);
    assert!(start.elapsed() < Duration::from_secs(15));
}

#[test]
fn a_tape_drives_the_program_and_recordings_include_all_output() {
    let dir = scratch("exec-tape");
    let r = exec(
        &dir,
        &[
            "--tape",
            "-",
            "-o",
            "demo.gif",
            "--record",
            "demo.jsonl",
            "--",
            "sh",
            "-c",
            "printf 'name? '; read n; sleep 0.3; echo \"bye $n\"; exit 3",
        ],
        "Set TypingSpeed 0ms\nWait+Screen /name\\?/\nType \"bob\"\nEnter\n",
    );
    assert_eq!(r["status"], "command_failed");
    assert_eq!(r["process"]["exit_code"], 3);
    assert!(
        r["commands"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["status"] == "ok")
    );
    assert!(dir.join("demo.gif").exists());
    let recording = std::fs::read_to_string(dir.join("demo.jsonl")).unwrap();
    assert!(recording.contains("bye bob"), "{recording}");
}

#[test]
fn a_failed_check_outranks_the_exit_status_but_keeps_it() {
    let dir = scratch("exec-assert");
    let tape = "Wait+Screen /ready/\nAssert /absent/\n";
    let args = |script| ["--tape", "-", "--", "sh", "-c", script];

    let r = exec(&dir, &args("echo ready; sleep 30"), tape);
    assert_eq!(r["status"], "assert_failed");
    // Killed by vhs-rs, which must not pass for the program's own status.
    assert_eq!(r["process"]["status"], "unfinished");

    let tape = "Wait+Screen /absent/\n";
    let r = exec(&dir, &args("echo ready; exit 4"), tape);
    assert_eq!(r["failure"]["reason"], "child_exited");
    assert_eq!(r["process"]["exit_code"], 4);
}

#[test]
fn typing_after_the_program_exited_fails() {
    let r = exec(
        &scratch("exec-late-keys"),
        &["--tape", "-", "--", "true"],
        "Sleep 500ms\nType \"x\"\n",
    );
    assert_eq!(r["failure"]["reason"], "child_exited");
    assert_eq!(r["failure"]["command_index"], 1);
    assert_eq!(r["process"]["exit_code"], 0);
}

#[test]
fn timeout_and_interruption_leave_the_program_unfinished() {
    let dir = scratch("exec-timeout");
    let r = exec(&dir, &["--timeout", "500ms", "--", "sleep", "30"], "");
    assert_eq!(r["failure"]["reason"], "run_timeout");
    assert_eq!(r["process"]["status"], "unfinished");

    let child = vhs_rs()
        .args(["exec", "--json", "--record", "s.jsonl", "--"])
        .args(["sh", "-c", "echo up; sleep 30"])
        .current_dir(&dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Output reaches the recording while the program runs.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(dir.join("s.jsonl")).is_ok_and(|s| s.contains("up\\r")) {
        assert!(Instant::now() < deadline, "recording was not streamed");
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = nix::unistd::Pid::from_raw(child.id() as i32);
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    let out = child.wait_with_output().unwrap();
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["failure"]["reason"], "interrupted");
    assert_eq!(r["process"]["status"], "unfinished");
}

#[test]
fn rejects_what_it_cannot_do() {
    let dir = scratch("exec-usage");
    let r = exec(&dir, &["-o", "demo.xyz", "--", "true"], "");
    assert_eq!(r["status"], "parse_error");
    let r = exec(&dir, &["--tape", "-", "--", "true"], "Set Shell zsh\n");
    assert_eq!(r["status"], "runtime_error");
    let out = with_stdin(&dir, &["exec"], "");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn output_scope_covers_everything_the_program_printed() {
    let dir = scratch("exec-output");
    // The marks a shell would print don't cut the program's output short.
    let script = r"printf 'first\n\033]133;A\007> \033]133;C\007'; read x; seq 100; echo got $x";
    let r = exec(
        &dir,
        &["--tape", "-", "--", "sh", "-c", script],
        "Wait+Output /^first\\n>$/\nType \"hey\"\nEnter\nWait+Output /(?m)^got hey$/\n\
         Assert+Output /^first\\n/\nAssert+Output /never/\n",
    );
    assert_eq!(r["status"], "assert_failed", "{r:#}");
    assert_eq!(
        r["failure"]["message"],
        "Assert /never/ did not match Output"
    );
}
