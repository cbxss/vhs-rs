//! `Wait+Output` and `Assert+Output`: checks that see only what the most
//! recent command printed.

mod common;

use common::{scratch, with_stdin};
use serde_json::Value;

const PRELUDE: &str = "Set TypingSpeed 0ms\nSet WaitTimeout 10s\n";

fn run(tag: &str, tape: &str) -> Value {
    let dir = scratch(&format!("output-{tag}"));
    let out = with_stdin(&dir, &["run", "--json", "-"], &format!("{PRELUDE}{tape}"));
    let _ = std::fs::remove_dir_all(&dir);
    serde_json::from_slice(&out.stdout).expect("JSON report")
}

/// The failed command's detail, after checking which one failed and how.
#[track_caller]
fn failed(report: &Value, status: &str, command: &str) -> Value {
    assert_eq!(report["status"], status, "{report:#}");
    let index = report["failure"]["command_index"].as_u64().unwrap() as usize;
    let record = &report["commands"][index];
    assert_eq!(record["command"], command, "{report:#}");
    record["detail"].clone()
}

#[track_caller]
fn passed(report: &Value) {
    assert_eq!(report["status"], "success", "{report:#}");
}

/// Behavior every supported shell shares.
fn check_shell(shell: &str) {
    let set = format!("Set Shell {shell}\nSet WaitPattern /[>#] ?$/\n");
    let long = "x".repeat(150);

    // Real output matches, however long the echoed command line is.
    passed(&run(
        &format!("{shell}-pass"),
        &format!(
            "{set}Type \"true {long}; printf '%s: 42\\n' PASS\"\nEnter\n\
             Wait+Output /^PASS: 42$/\nWait\nAssert+Output /^PASS: 42$/\n"
        ),
    ));

    // The echoed command doesn't, though it is on screen.
    let report = run(
        &format!("{shell}-echo"),
        &format!(
            "{set}Type \"true PASS: {long}\"\nEnter\nWait\n\
             Assert /PASS:/\nAssert+Output /PASS:|x/\n"
        ),
    );
    let detail = failed(&report, "assert_failed", "Assert Output PASS:|x");
    assert_eq!(detail["output_text"], "", "{report:#}");

    // Nor does an earlier command's output, even in the moment between Enter
    // and the new command starting.
    let report = run(
        &format!("{shell}-stale"),
        &format!(
            "{set}Type \"echo PASS:\"\nEnter\nWait\nAssert+Output /PASS:/\n\
             Type \"sleep 0.3; echo FAIL:\"\nEnter\nWait+Output@1s /PASS:/\n"
        ),
    );
    let detail = failed(&report, "wait_timeout", "Wait 1s Output PASS:");
    assert_eq!(detail["output_text"], "FAIL:", "{report:#}");
}

fn installed(shell: &str) -> bool {
    let found = std::process::Command::new(shell)
        .arg("--version")
        .output()
        .is_ok();
    if !found {
        eprintln!("{shell} is not installed; skipped");
    }
    found
}

#[test]
fn bash() {
    check_shell("bash");
}

#[test]
fn zsh() {
    if installed("zsh") {
        check_shell("zsh");
    }
}

#[test]
fn fish() {
    if installed("fish") {
        check_shell("fish");
    }
}

#[test]
fn a_line_that_does_not_run_has_no_output() {
    let report = run(
        "syntax-error",
        "Type \"echo PASS:\"\nEnter\nWait\nType \"echo ))\"\nEnter\nWait\n\
         Assert+Output /PASS:/\n",
    );
    let detail = failed(&report, "assert_failed", "Assert Output PASS:");
    assert_eq!(detail["output_text"], Value::Null, "{report:#}");
}

#[test]
fn covers_subshells_lists_and_continued_lines() {
    passed(&run(
        "compound",
        "Type \"(echo sub)\"\nEnter\nWait\nAssert+Output /^sub$/\n\
         Type \"echo one; echo two\"\nEnter\nWait\nAssert+Output /^one\\ntwo$/\n\
         Type \"for i in 1 2; do\"\nEnter\nType \"echo n$i; done\"\nEnter\nWait\n\
         Assert+Output /^n1\\nn2$/\n",
    ));
}

#[test]
fn sees_output_that_scrolled_off_the_screen() {
    passed(&run(
        "scrolled",
        "Set Rows 5\nType \"seq 100 300\"\nEnter\nWait\nAssert+Output /^100\\n101\\n/\n",
    ));
}

#[test]
fn works_with_a_custom_bash_prompt() {
    passed(&run(
        "prompt",
        "Env PS1 \"$ \"\nSet WaitPattern /[$]$/\nType \"echo $((6 * 7))\"\nEnter\nWait\n\
         Assert+Output /^42$/\n",
    ));
}

#[test]
fn a_shell_without_marks_is_an_error() {
    let report = run(
        "sh",
        "Set Shell sh\nType \"echo hi\"\nEnter\nWait\nAssert+Output /hi/\n",
    );
    failed(&report, "runtime_error", "Assert Output hi");
    let message = report["failure"]["message"].as_str().unwrap();
    assert!(message.contains("bash, zsh or fish"), "{message}");
}

#[test]
fn wait_on_output_needs_a_pattern() {
    let report = run("pattern", "Wait+Output\n");
    assert_eq!(report["status"], "parse_error");
    assert_eq!(report["errors"][0]["message"], "Wait expects /regex/");
}
