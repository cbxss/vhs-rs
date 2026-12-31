//! Command-line interface: `vhs_rs run` / `vhs_rs check`.
//!
//! `vhs_rs <tape>` is shorthand for `vhs_rs run <tape>`. Both subcommands accept
//! `-` to read the tape from stdin, and `--json` for machine-readable output
//! (vhs_rs's primary consumer is an AI agent, so exit codes and JSON shape are
//! part of the stable contract).

use std::io::{Read as _, Write as _};
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use crate::cmd_render::RenderRequest;
use crate::command::Command;
use crate::error::{ExitKind, ParseError, errors_json, render_parse_errors};
use crate::evaluator;
use crate::record::RecordRequest;
use crate::redact::{RedactArgs, Redactor};
use crate::repl::ReplRequest;
use crate::report::ReportBuilder;

const STARTER_TAPE: &str = include_str!("starter.tape");

const EXIT_CODES_HELP: &str = "\
Exit codes:
  0  success
  1  assert failure
  2  parse/validation error
  3  wait timeout
  4  runtime/IO/PTY error
  5  the command run by `exec` failed";

#[derive(Parser)]
#[command(
    name = "vhs-rs",
    version,
    about = "Script, test, and record your terminal — screenshots, GIFs, replay, no browser",
    after_help = EXIT_CODES_HELP,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// Tape file to run (`-` for stdin); shorthand for `vhs_rs run <tape>`
    #[command(flatten)]
    run: RunArgs,
}

#[derive(Subcommand)]
enum Cmd {
    /// Execute a tape against a real PTY
    #[command(after_help = EXIT_CODES_HELP)]
    Run(RunArgs),

    /// Run a program in a terminal and report its exit code or signal
    #[command(after_help = EXIT_CODES_HELP)]
    Exec(ExecArgs),

    /// Parse and validate a tape without executing it
    #[command(after_help = EXIT_CODES_HELP)]
    Check(CheckArgs),

    /// Render artifacts from a recorded timeline (.jsonl or .cast) without
    /// executing anything
    #[command(after_help = EXIT_CODES_HELP)]
    Render(RenderRequest),

    /// Record a GIF by using a terminal by hand
    #[command(after_help = EXIT_CODES_HELP)]
    Record(RecordRequest),

    /// Write a commented starter tape
    New(NewArgs),

    /// Serve a live terminal to AI agents over the Model Context Protocol
    /// (stdio)
    Mcp(RedactArgs),

    /// Drive a persistent PTY with one tape-language line at a time
    #[command(after_help = EXIT_CODES_HELP)]
    Repl(ReplRequest),
}

#[derive(Args)]
struct NewArgs {
    /// Path of the tape to create (`.tape` is appended when missing)
    path: String,
}

#[derive(Args)]
struct RunArgs {
    /// Tape file to run (`-` for stdin)
    tape: Option<String>,

    #[command(flatten)]
    options: RunOptions,
}

#[derive(Args)]
struct ExecArgs {
    /// Tape that sends keys to the program and checks its screen (`-` for
    /// stdin)
    #[arg(long, value_name = "TAPE")]
    tape: Option<String>,

    /// File to write, repeatable; same formats as `Output` in a tape
    #[arg(short, long = "output", value_name = "PATH")]
    outputs: Vec<String>,

    #[command(flatten)]
    options: RunOptions,

    /// Program and arguments, run directly rather than through a shell:
    /// `vhs-rs exec -- cargo test`
    #[arg(last = true, required = true)]
    program: Vec<String>,
}

/// The options `run` and `exec` share.
#[derive(Debug, Args)]
pub struct RunOptions {
    /// Emit a machine-readable JSON run report on stdout
    #[arg(long)]
    pub json: bool,

    /// Suppress progress output (errors are still printed)
    #[arg(long)]
    pub quiet: bool,

    /// Whole-run wall-clock budget (e.g. 30s, 2m). On expiry the run fails
    /// with exit 4, reason `run_timeout`, and still writes report + forensics
    #[arg(long, value_parser = parse_timeout)]
    pub timeout: Option<Duration>,

    /// Stream the session to a .jsonl timeline as it runs (crash-safe;
    /// render it later with `vhs-rs render`)
    #[arg(long, value_name = "PATH")]
    pub record: Option<String>,

    #[command(flatten)]
    pub redact: RedactArgs,
}

pub(crate) fn parse_timeout(s: &str) -> Result<Duration, String> {
    crate::util::parse_duration(s)
        .ok_or_else(|| format!("invalid duration {s:?} (examples: 500ms, 30s, 2m)"))
}

#[derive(Args)]
struct CheckArgs {
    /// Tape file to check (`-` for stdin)
    tape: Option<String>,

    /// Emit a machine-readable JSON result on stdout
    #[arg(long)]
    json: bool,
}

/// CLI entry point; returns the process exit code (see [`ExitKind`]).
pub fn main() -> i32 {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = if err.use_stderr() { 2 } else { 0 };
            let _ = err.print();
            return code;
        }
    };

    match cli.command {
        Some(Cmd::Run(args)) => run(args),
        Some(Cmd::Exec(args)) => exec(args),
        Some(Cmd::Check(args)) => check(args),
        Some(Cmd::Record(req)) => crate::record::record(&req),
        Some(Cmd::New(args)) => new_tape(&args.path),
        Some(Cmd::Mcp(redact)) => crate::repl::mcp::serve(&redact),
        Some(Cmd::Render(req)) => crate::cmd_render::render(&req),
        Some(Cmd::Repl(req)) => crate::repl::repl(&req),
        None => run(cli.run),
    }
}

/// `vhs-rs new`: writes the starter tape, never over an existing file.
fn new_tape(path: &str) -> i32 {
    let path = if path.ends_with(".tape") {
        path.to_string()
    } else {
        format!("{path}.tape")
    };
    let stem = std::path::Path::new(&path)
        .file_stem()
        .map_or("demo".into(), |s| s.to_string_lossy().replace('"', ""));
    let write = || -> std::io::Result<()> {
        crate::util::ensure_parent(std::path::Path::new(&path))?;
        let mut file = std::fs::File::create_new(&path)?;
        file.write_all(STARTER_TAPE.replace("{stem}", &stem).as_bytes())
    };
    match write() {
        Ok(()) => {
            println!("Created {path}. Run it with: vhs-rs {path}");
            ExitKind::Success as i32
        }
        Err(e) => {
            eprintln!("vhs-rs: could not create {path}: {e}");
            ExitKind::Runtime as i32
        }
    }
}

/// Reads a tape from a file path, or from stdin when the path is `-`.
fn read_tape(path: &str) -> Result<String, String> {
    if path == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("vhs-rs: failed to read tape from stdin: {e}"))?;
        Ok(buf)
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| format!("vhs-rs: failed to read tape {path}: {e}"))
    }
}

/// Run-report JSON for a run that never started (unreadable tape, parse
/// errors): same shape as a real report — `status`, `exit_code`, `failure` —
/// plus a top-level `errors` array with the per-error diagnostics.
fn run_error_json(
    tape: &str,
    exit: ExitKind,
    message: &str,
    errors: &[ParseError],
    redactor: &Redactor,
) -> String {
    let mut builder = ReportBuilder::new(tape);
    builder.set_redactor(redactor.clone());
    builder.set_failure(None, exit.reason(), message);
    let report = builder.finish(exit);
    let mut v = serde_json::to_value(&report).expect("reports always serialize");
    if !errors.is_empty() {
        v["errors"] = errors_json(errors);
        redactor.json(&mut v["errors"]);
    }
    format!("{v:#}")
}

/// Shared front half of `run`/`check` (`cmd` names the subcommand): resolve
/// the tape path, read the tape, parse it, and report any errors. With
/// `--json`, `run` always prints a run report (agents switch on its `status`)
/// and `check` prints the lighter parse-result object. On failure returns the
/// process exit code; on success, the tape path and parsed commands.
fn load_and_parse(
    cmd: &str,
    tape: Option<&str>,
    json: bool,
    redactor: &Redactor,
) -> Result<(String, Vec<Command>), i32> {
    let Some(path) = tape else {
        eprintln!("vhs-rs: no tape given; usage: vhs_rs {cmd} <tape|-> (see --help)");
        return Err(ExitKind::Parse as i32);
    };

    let tape_src = match read_tape(path) {
        Ok(t) => t,
        Err(msg) => {
            if json && cmd == "run" {
                println!(
                    "{}",
                    run_error_json(path, ExitKind::Runtime, &msg, &[], redactor)
                );
            } else if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "ok": false, "commands": 0,
                        "errors": [{"line": 0, "col": 0, "message": msg}],
                    })
                );
            }
            eprintln!("{}", redactor.text(&msg));
            return Err(ExitKind::Runtime as i32);
        }
    };

    let (commands, errors) = crate::parse_tape(&tape_src);
    if errors.is_empty() {
        return Ok((path.to_string(), commands));
    }
    if json && cmd == "run" {
        let message = format!("{} parse error(s)", errors.len());
        println!(
            "{}",
            run_error_json(path, ExitKind::Parse, &message, &errors, redactor)
        );
    } else if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": false, "commands": commands.len(), "errors": errors_json(&errors),
            })
        );
    } else {
        let errors = render_parse_errors(&tape_src, &errors);
        eprintln!("{}", redactor.text(&errors));
    }
    Err(ExitKind::Parse as i32)
}

fn run(args: RunArgs) -> i32 {
    let tape = args.tape.as_deref();
    let options = &args.options;
    let redactor = match load_redactor(tape.unwrap_or_default(), options) {
        Ok(redactor) => redactor,
        Err(code) => return code,
    };
    match load_and_parse("run", tape, options.json, &redactor) {
        Ok((path, commands)) => evaluator::run(&path, &commands, options, None, &redactor),
        Err(code) => code,
    }
}

fn load_redactor(tape: &str, options: &RunOptions) -> Result<Redactor, i32> {
    options.redact.load().map_err(|msg| {
        if options.json {
            let report = run_error_json(tape, ExitKind::Parse, &msg, &[], &Redactor::default());
            println!("{report}");
        }
        eprintln!("vhs-rs: {msg}");
        ExitKind::Parse as i32
    })
}

/// `vhs-rs exec`: like `run`, with a program in place of the shell.
fn exec(args: ExecArgs) -> i32 {
    let json = args.options.json;
    let redactor = match load_redactor("exec", &args.options) {
        Ok(redactor) => redactor,
        Err(code) => return code,
    };
    // Each `-o` is an `Output` line ahead of the tape.
    let mut commands = Vec::new();
    for path in &args.outputs {
        let quote = ['"', '\'', '`'].into_iter().find(|q| !path.contains(*q));
        let (parsed, errors) = quote.map_or_else(Default::default, |q| {
            crate::parse_tape(&format!("Output {q}{path}{q}"))
        });
        if parsed.len() != 1 || !errors.is_empty() {
            let reason = errors.first().map_or("invalid path", |e| e.msg.as_str());
            let message = format!("--output {path}: {reason}");
            if json {
                println!(
                    "{}",
                    run_error_json("exec", ExitKind::Parse, &message, &[], &redactor)
                );
            }
            eprintln!("vhs-rs: {}", redactor.text(&message));
            return ExitKind::Parse as i32;
        }
        commands.extend(parsed);
    }
    let mut name = "exec".to_string();
    if args.tape.is_some() {
        match load_and_parse("run", args.tape.as_deref(), json, &redactor) {
            Ok((path, parsed)) => {
                name = path;
                commands.extend(parsed);
            }
            Err(code) => return code,
        }
    }
    evaluator::run(
        &name,
        &commands,
        &args.options,
        Some(&args.program),
        &redactor,
    )
}

fn check(args: CheckArgs) -> i32 {
    let (_, commands) = match load_and_parse(
        "check",
        args.tape.as_deref(),
        args.json,
        &Redactor::default(),
    ) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };

    if args.json {
        println!(
            "{}",
            serde_json::json!({"ok": true, "commands": commands.len(), "errors": []})
        );
    } else {
        println!("OK: {} commands", commands.len());
    }
    ExitKind::Success as i32
}
