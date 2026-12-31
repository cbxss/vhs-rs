//! `--redact`, `--redact-env` and `VHS_RS_REDACT` through the real binary: the
//! secret must not reach any file, report or response.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

mod common;
use common::{TempTape, run_with_stdin, scratch, vhs_rs, with_stdin};

const SECRET: &str = "hunter2-Zq9";

/// vhs-rs with the secret in $TOKEN, masked.
fn redacted(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = vhs_rs();
    cmd.args(args)
        .args(["--redact-env", "TOKEN"])
        .env("TOKEN", SECRET)
        .env("VHS_RS_NO_SYSTEM_FONTS", "1")
        .current_dir(dir);
    cmd
}

/// Fails if two or more leading characters of the secret appear anywhere in
/// what the run printed or in the files in `dir`.
fn assert_clean(dir: &Path, output: &Output) {
    let clean = |name: &str, bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("hunt"), "{name} leaks:\n{text}");
        assert!(!text.contains("er2-Zq9"), "{name} leaks:\n{text}");
    };
    clean("stdout", &output.stdout);
    clean("stderr", &output.stderr);
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        clean(&path.display().to_string(), &std::fs::read(&path).unwrap());
    }
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn every_output_of_a_run_is_masked() {
    let dir = scratch("redact-run");
    // Typed key by key, printed in pieces, wrapped, and split by colors.
    let tape = format!(
        r#"Output out.gif
Output out.cast
Output out.jsonl
Output out.txt
Output out.png
Set Columns 40
Set Rows 16
Set TypingSpeed 5ms
Env COPY "{SECRET}"
Type "echo {SECRET}"
Enter
Wait
Type "printf ${{TOKEN:0:4}}; sleep 0.1; echo ${{TOKEN:4}}"
Enter
Wait
Type "printf '%035d%s\n' 0 $TOKEN; clear; env | grep -c REDACT"
Enter
Wait
Assert /(?m)^0$/
Type "printf '%035d%s\n' 0 $TOKEN; printf '%s\033[31m%s\033[0m\n' ${{TOKEN:0:4}} ${{TOKEN:4}}"
Enter
Wait
Assert /(?m)^{SECRET}$/
Screenshot shot.png
Capture capture.txt
Screen
"#
    );
    let out = run_with_stdin(&mut redacted(&dir, &["run", "--json", "-"]), &tape);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_clean(&dir, &out);

    let capture = read(&dir, "capture.txt");
    assert!(capture.contains("\n***********\n"), "{capture}");
    // 35 zeros, five characters, and the other six on the next row.
    assert!(capture.contains("0*****\n******\n"), "{capture}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["status"], "success");
    let command = |line: usize| &report["commands"][line - 1]["command"];
    assert_eq!(command(9), "Env COPY ***********");
    assert_eq!(command(10), "Type echo ***********");

    // The replay files still play back to the final screen.
    for replay in ["out.jsonl", "out.cast"] {
        let args = ["render", replay, "-o", "replay.txt", "--quiet"];
        assert!(with_stdin(&dir, &args, "").status.success());
        let screen = read(&dir, "replay.txt");
        assert_eq!(screen.trim_end(), capture.trim_end(), "{replay}");
    }
}

/// `+Output` checks match the real output of the last command, also what has
/// scrolled away, but report it masked.
#[test]
fn output_scoped_checks_are_masked() {
    let dir = scratch("redact-output");
    let run = |check: &str| {
        let tape = format!(
            "Set TypingSpeed 0ms\nSet Rows 5\nSet Columns 40\nOutput x.jsonl\n\
             Type \"echo é {SECRET}\"\nEnter\nWait\n\
             Type \"printf '%035d%s\\n' 0 $TOKEN; seq 9; sleep 0.1; echo end-$TOKEN\"\nEnter\nWait\n{check}\n"
        );
        let out = run_with_stdin(&mut redacted(&dir, &["run", "--json", "-"]), &tape);
        assert_clean(&dir, &out);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code(), report)
    };
    let (code, report) = run(&format!(
        "Assert+Output /^0+h.nte\\nr2-Zq9\\n1(?s:.*)\\nend-{SECRET}$/"
    ));
    assert_eq!(code, Some(0), "{report:#}");
    for (check, want) in [("Assert+Output /no/", 1), ("Wait+Output@50ms /no/", 3)] {
        let (code, report) = run(check);
        assert_eq!(code, Some(want), "{report:#}");
        let failed = report["commands"].as_array().unwrap().last().unwrap();
        let text = failed["detail"]["output_text"].as_str().unwrap();
        let zeros = "0".repeat(35);
        let numbers = "1\n2\n3\n4\n5\n6\n7\n8\n9";
        assert_eq!(
            text,
            format!("{zeros}*****\n******\n{numbers}\nend-***********")
        );
    }
}

#[test]
fn exec_masks_its_arguments() {
    let dir = scratch("redact-exec");
    // The flags must come before `--`.
    let exec = |args: &[&str], code: i32| {
        let mut cmd = vhs_rs();
        cmd.args(["exec", "--json", "--redact-env", "TOKEN"]);
        cmd.args([
            "--redact",
            "two words",
            "-o",
            "x.cast",
            "--record",
            "x.jsonl",
        ]);
        cmd.args(args).env("TOKEN", SECRET).current_dir(&dir);
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert_clean(&dir, &out);
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let script = "echo $1 $2 $3; exit 3";
    let report = exec(&["--", "sh", "-c", script, "x", SECRET, "two", "words"], 5);
    let argv = json!(["sh", "-c", script, "x", "***********", "***", "*****"]);
    assert_eq!(report["process"]["argv"], argv);
    assert_eq!(report["process"]["exit_code"], 3);
    assert!(read(&dir, "x.failure.txt").starts_with("*********** *********\n"));
    // A program that can't start is named in the message.
    exec(&["--", SECRET], 4);
    exec(&["-o", &format!("{SECRET}.nope"), "--", "true"], 2);
}

/// Pictures can't be searched for text, so they are compared with those of a
/// program that prints asterisks itself. The cursor doesn't blink, or a slow
/// run's last frame could be a blink that holds only the cursor.
#[test]
fn pictures_are_masked() {
    let dir = scratch("redact-pictures");
    std::fs::write(dir.join("show.sh"), "cat text; sleep 9").unwrap();
    let shoot = |text: &str, out: &str| {
        std::fs::write(dir.join("text"), format!("a {text} b")).unwrap();
        let tape = format!(
            "Output {out}.gif\nSet CursorBlink false\nSet Shell \"sh show.sh\"\n\
             Set WaitPattern /b$/\nWait\nScreenshot {out}.png\n"
        );
        let run = run_with_stdin(&mut redacted(&dir, &["run", "--quiet", "-"]), &tape);
        assert_eq!(run.status.code(), Some(0), "{run:?}");
        std::fs::read(dir.join(format!("{out}.png"))).unwrap()
    };
    let masked = shoot(SECRET, "masked");
    assert_eq!(masked, shoot(&"*".repeat(SECRET.len()), "stars"));
    assert_ne!(masked, shoot("something  ", "other"));
    let gif = |name: &str| std::fs::read(dir.join(name)).unwrap();
    assert_eq!(
        last_frame(&gif("masked.gif")),
        last_frame(&gif("stars.gif"))
    );
}

/// The last frame's pixels, whatever the timing was.
fn last_frame(gif: &[u8]) -> Vec<u8> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(gif).unwrap();
    let mut last = Vec::new();
    while let Some(frame) = decoder.read_next_frame().unwrap() {
        last = frame.buffer.to_vec();
    }
    last
}

#[test]
fn failures_are_masked() {
    let dir = scratch("redact-failure");
    let tape = |check: &str| {
        format!(
            "Set TypingSpeed 0ms\nOutput x.jsonl\nType \"echo {SECRET}\"\nEnter\nWait\nType \"{SECRET}\"\n{check}\n"
        )
    };
    for (check, code) in [
        ("Assert /hunter2-Zq9 no/", 1),
        ("Wait@100ms /hunter2-Zq9 no/", 3),
        ("Wait+Line@100ms /hunter2\\-Zq9 no/", 3),
        ("Screenshot \"/dev/null/hunter2-Zq9.png\"", 4),
        ("Enter\nhunter2-Zq9", 2),
    ] {
        for json in [true, false] {
            let mut args = vec!["run", "-"];
            args.extend(json.then_some("--json"));
            let out = run_with_stdin(&mut redacted(&dir, &args), &tape(check));
            assert_eq!(out.status.code(), Some(code), "{check}: {out:?}");
            assert_clean(&dir, &out);
        }
    }
    assert!(read(&dir, "x.failure.txt").contains("echo ***********"));
}

#[test]
fn an_existing_recording_can_be_masked() {
    let dir = scratch("redact-render");
    let tape =
        format!("Set TypingSpeed 5ms\nOutput raw.jsonl\nType \"echo {SECRET}\"\nEnter\nWait\n");
    assert!(with_stdin(&dir, &["run", "-"], &tape).status.success());
    let outputs = ["-o", "a.cast", "-o", "a.txt", "-o", "a.gif", "-o", "a.png"];
    let args = [&["render", "raw.jsonl"], &outputs[..]].concat();
    let out = redacted(&dir, &args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    std::fs::remove_file(dir.join("raw.jsonl")).unwrap();
    assert_clean(&dir, &out);
    assert!(read(&dir, "a.txt").contains("> echo ***********\n***********\n"));
}

#[test]
fn live_sessions_are_masked() {
    let dir = scratch("redact-live");
    let lines = format!(
        "Set TypingSpeed 0ms\nType \"echo {SECRET}\"\nEnter\nWait\nScreen\n{SECRET}\nAssert /{SECRET} no/\n"
    );
    let args = ["repl", "--record", "s.jsonl"];
    let out = run_with_stdin(&mut redacted(&dir, &args), &lines);
    assert_clean(&dir, &out);
    assert!(String::from_utf8_lossy(&out.stdout).contains("***********"));

    let requests: String = [
        json!({"op": "type", "text": format!("echo {SECRET}")}),
        json!({"op": "press", "key": "Enter"}),
        json!({"op": "wait"}),
        json!({"op": "screen"}),
        json!({"op": "press", "key": SECRET.to_string() + "!"}),
        json!({"op": SECRET}),
        json!({"op": "assert", "pattern": format!("{SECRET} no")}),
        json!({"op": "close"}),
    ]
    .iter()
    .enumerate()
    .map(|(i, command)| format!("{}\n", json!({"id": i + 1, "command": command})))
    .collect();
    let args = ["repl", "--json-input", "--record", "p.jsonl"];
    let out = run_with_stdin(&mut redacted(&dir, &args), &requests);
    assert_clean(&dir, &out);
}

#[test]
fn mcp_is_masked() {
    let dir = scratch("redact-mcp");
    let tape = format!("Type \"echo {SECRET}\"\nCapture tape.txt\nAssert /{SECRET} no/\n");
    let calls: String = [
        (
            "terminal_type",
            json!({"text": format!("echo {SECRET}"), "submit": true}),
        ),
        ("terminal_record", json!({"path": "m.cast"})),
        (
            "terminal_wait",
            json!({"pattern": format!("{SECRET} no"), "timeout_ms": 50}),
        ),
        ("terminal_close", json!({})),
        ("tape_run", json!({"tape": tape})),
    ]
    .iter()
    .enumerate()
    .map(|(i, (name, arguments))| {
        let params = json!({"name": name, "arguments": arguments});
        let call = json!({"jsonrpc": "2.0", "id": i, "method": "tools/call", "params": params});
        format!("{call}\n")
    })
    .collect();
    let out = run_with_stdin(&mut redacted(&dir, &["mcp"]), &calls);
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 5);
    assert_clean(&dir, &out);
    assert!(read(&dir, "m.cast").contains("***********"));
    assert!(read(&dir, "tape.txt").contains("***********"));
}

/// A secret that can't be masked stops the run before anything is written.
#[test]
fn bad_requests_fail_closed() {
    let dir = scratch("redact-closed");
    let tape = TempTape::new("closed", "Output x.txt\nType hi\n");
    let run = |args: &[&str], list: Option<&str>| {
        let mut cmd = vhs_rs();
        cmd.args(["run", tape.path()]).args(args).current_dir(&dir);
        cmd.env("EMPTY", "").env_remove("NOPE");
        list.map(|list| cmd.env("VHS_RS_REDACT", list));
        cmd.output().unwrap().status.code()
    };
    assert_eq!(run(&["--redact-env", "NOPE"], None), Some(2));
    assert_eq!(run(&["--redact-env", "EMPTY"], None), Some(2));
    assert_eq!(run(&["--redact", " "], None), Some(2));
    assert_eq!(run(&[], Some("hunter2")), Some(2));
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none());

    assert_eq!(run(&["--redact", "h"], Some(r#"["i"]"#)), Some(0));
    assert!(read(&dir, "x.txt").contains("> **\n"));
}
