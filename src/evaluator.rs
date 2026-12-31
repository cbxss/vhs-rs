//! The evaluator: executes parsed tape commands against a live PTY session,
//! renders artifacts, and assembles the run report.
//!
//! This is the integration point of the whole crate: session (PTY + avt),
//! renderer (fontdue rasterizer), and encoders (png/gif/video/txt/cast) meet here.
//! Waits and asserts are event-driven — check the rendered buffer, then await
//! the next PTY chunk with a deadline; no polling.

use crate::artifacts::ArtifactRegistry;
use crate::cli::RunOptions;
use crate::command::Command;
use crate::encode::{cast, png, txt, video};
use crate::error::ExitKind;
use crate::keys;
use crate::output::shell_marks;
use crate::parser::{is_runtime_setting, starts_commands};
use crate::pty::ExitStatus;
use crate::redact::Redactor;
use crate::render::{MarginFill, RenderOptions, Renderer};
use crate::replay::{self, ReplaySpec};
use crate::report::{ArtifactKind, CommandStatus, ProcessOutcome, ReportBuilder};
use crate::resolve::{Resolved, Scope, resolve_commands};
use crate::respond::MOUSE_MODES;
use crate::session::Session;
use crate::snapshot::GridSnapshot;
use crate::theme::{self, Rgb, Theme};
use crate::timeline::{CommandMarker, TIMELINE_VERSION, TimelineHeader, TimelineWriter};
use crate::token::TokenType;
use crate::util::parse_duration;
use regex::Regex;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::signal::unix::{SignalKind, signal};

/// Everything `Set` can configure, with VHS defaults.
pub(crate) struct Settings {
    pub(crate) shell: String,
    typing_speed: Duration,
    pub(crate) wait_timeout: Duration,
    pub(crate) wait_pattern: Regex,
    playback_speed: f64,
    max_fps: f64,
    cursor_blink: bool,
    loop_offset: Option<f64>,
    render: RenderOptions,
    theme: Theme,
    /// Not a `Set` option: it comes from the command line or environment.
    pub(crate) redactor: Redactor,
}

impl Settings {
    pub(crate) fn new(redactor: Redactor) -> Self {
        Self {
            redactor,
            ..Self::default()
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shell: "bash".into(),
            typing_speed: Duration::from_millis(50),
            wait_timeout: Duration::from_secs(15),
            wait_pattern: Regex::new(">$").expect("default pattern"),
            playback_speed: 1.0,
            max_fps: 50.0,
            cursor_blink: true, // VHS default
            loop_offset: None,
            render: RenderOptions::default(),
            theme: theme::default_theme(),
            redactor: Redactor::default(),
        }
    }
}

/// Outcome of a single failed step, mapped to the exit taxonomy. The report
/// `reason` derives from `exit` ([`ExitKind::reason`]) unless `reason`
/// overrides it with a more specific taxonomy entry (e.g. `child_exited`).
pub(crate) struct StepFailure {
    pub(crate) exit: ExitKind,
    pub(crate) reason: Option<&'static str>,
    pub(crate) message: String,
    pub(crate) detail: Option<serde_json::Value>,
}

impl StepFailure {
    pub(crate) fn new(
        exit: ExitKind,
        reason: Option<&'static str>,
        message: impl Into<String>,
        detail: Option<serde_json::Value>,
    ) -> Self {
        Self {
            exit,
            reason,
            message: message.into(),
            detail,
        }
    }

    pub(crate) fn runtime(message: impl Into<String>) -> Self {
        Self::new(ExitKind::Runtime, None, message, None)
    }

    pub(crate) fn runtime_reason(reason: &'static str, message: impl Into<String>) -> Self {
        Self::new(ExitKind::Runtime, Some(reason), message, None)
    }
}

/// What ended a [`wait_for`]: the pattern matched, the deadline passed, or
/// the child exited (and the pattern can never match).
#[derive(Debug, PartialEq)]
pub(crate) enum WaitOutcome {
    Matched,
    TimedOut,
    ChildExited,
}

/// How the run future ended: normally, or preempted by a signal.
enum RunOutcome {
    Finished(ExitKind),
    Interrupted(&'static str),
}

/// Entry point called by the CLI after parse+validate succeeded.
/// With `program`, that argv runs in the terminal instead of a shell, and the
/// run lasts until it exits.
/// On SIGINT/SIGTERM the report is still finalized and printed before
/// exiting.
pub fn run(
    tape_name: &str,
    commands: &[Command],
    options: &RunOptions,
    program: Option<&[String]>,
    redactor: &Redactor,
) -> i32 {
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(code) => return code,
    };

    let mut report = ReportBuilder::new(tape_name);
    report.set_redactor(redactor.clone());
    let settings = Settings::new(redactor.clone());
    let &RunOptions { json, quiet, .. } = options;
    let outcome = rt.block_on(async {
        let deadline = options.timeout.map(|t| tokio::time::Instant::now() + t);
        let fut = run_inner(
            tape_name,
            commands,
            settings,
            &mut report,
            options,
            deadline,
            program,
        );
        let (Ok(mut sigterm), Ok(mut sigint)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            return RunOutcome::Finished(fut.await);
        };
        tokio::pin!(fut);
        tokio::select! {
            exit = &mut fut => RunOutcome::Finished(exit),
            _ = sigterm.recv() => RunOutcome::Interrupted("SIGTERM"),
            _ = sigint.recv() => RunOutcome::Interrupted("SIGINT"),
        }
    });
    let exit = match outcome {
        RunOutcome::Finished(exit) => exit,
        RunOutcome::Interrupted(sig) => {
            report.set_failure(
                None,
                "interrupted",
                format!("run interrupted by {sig}; partial report follows"),
            );
            ExitKind::Runtime
        }
    };
    let report = report.finish(exit);

    if json {
        println!("{}", report.to_json());
    } else if !quiet {
        if let Some(f) = &report.failure {
            eprintln!("vhs-rs: {} — {}", f.reason, f.message);
        }
        for a in &report.artifacts {
            eprintln!("  wrote {}", a.path);
        }
    }

    exit as i32
}

/// The single-threaded runtime every command runs on; `Err` is the exit code.
pub(crate) fn runtime() -> Result<tokio::runtime::Runtime, i32> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            eprintln!("vhs-rs: failed to start runtime: {e}");
            ExitKind::Runtime as i32
        })
}

async fn run_inner(
    tape_name: &str,
    commands: &[Command],
    mut settings: Settings,
    report: &mut ReportBuilder,
    options: &RunOptions,
    deadline: Option<tokio::time::Instant>,
    program: Option<&[String]>,
) -> ExitKind {
    // ---- Typed resolution side table: everything the parser already
    // validated (durations, counts, Wait/Assert scopes and regexes) lifted
    // out of the command strings once, aligned by index.
    let resolved = match resolve_commands(commands) {
        Ok(r) => r,
        Err(msg) => {
            report.set_failure(None, ExitKind::Runtime.reason(), msg);
            return ExitKind::Runtime;
        }
    };

    // ---- Settings pre-pass: everything before the first action command.
    let mut spawn_env: Vec<(String, String)> = Vec::new();
    let mut outputs: Vec<(String, String)> = Vec::new(); // (ext, path)
    let mut started = false;

    for (cmd, res) in commands.iter().zip(resolved.iter()) {
        match cmd.command_type {
            // Silent here: the command loop re-applies every preamble Set
            // (idempotently) and owns the one user-facing warning per line.
            // The shell and its environment count wherever they appear, as in
            // VHS.
            TokenType::Set if cmd.options == "Shell" && program.is_some() => {
                report.set_failure(
                    None,
                    ExitKind::Runtime.reason(),
                    "Set Shell cannot be used with exec, which runs a program without a shell",
                );
                return ExitKind::Runtime;
            }
            TokenType::Set if !started || cmd.options == "Shell" => {
                apply_setting(&mut settings, cmd, true);
            }
            TokenType::Env => {
                spawn_env.push((cmd.options.clone(), cmd.args.clone()));
            }
            TokenType::Output => {
                if let Resolved::OutputTarget { ext, path } = res {
                    outputs.push((ext.clone(), path.clone()));
                }
            }
            TokenType::Require => {
                if let Err(msg) = check_require(&cmd.args, &spawn_env) {
                    report.set_failure(None, ExitKind::Runtime.reason(), msg);
                    return ExitKind::Runtime;
                }
            }
            TokenType::Set => {}
            _ => started = true,
        }
    }

    let spec = EngineSpec {
        tape_name,
        settings,
        spawn_env,
        program,
        outputs: &outputs,
        record: options.record.as_deref(),
        quiet: options.quiet,
    };
    let mut engine = match Engine::spawn(spec, report) {
        Ok(engine) => engine,
        Err(msg) => {
            report.set_failure(None, ExitKind::Runtime.reason(), msg);
            return ExitKind::Runtime;
        }
    };

    let initial_wait = if program.is_some() {
        Ok(()) // Not a shell: there is no prompt to wait for.
    } else {
        with_deadline(deadline, engine.initial_prompt_wait())
            .await
            .unwrap_or_else(|| {
                Err(StepFailure::runtime_reason(
                    "run_timeout",
                    "--timeout exceeded while waiting for the initial prompt",
                ))
            })
    };
    if let Err(fail) = initial_wait {
        let reason = fail.reason.unwrap_or_else(|| fail.exit.reason());
        report.set_failure(None, reason, fail.message);
        return fail.exit;
    }

    // ---- Command loop.
    let mut exit = ExitKind::Success;
    let mut commands_started = false;

    for (index, (cmd, res)) in commands.iter().zip(resolved.iter()).enumerate() {
        let step_start = Instant::now();
        let result = with_deadline(deadline, engine.exec(index, cmd, res, commands_started))
            .await
            .unwrap_or_else(|| {
                Err(StepFailure::runtime_reason(
                    "run_timeout",
                    "--timeout exceeded; aborting the run",
                ))
            });

        let elapsed = step_start.elapsed();
        engine.record_marker(index, cmd, result.is_ok(), elapsed);
        match result {
            Ok(detail) => {
                report.record(index, cmd, CommandStatus::Ok, elapsed, detail);
            }
            Err(fail) => {
                report.record(index, cmd, CommandStatus::Failed, elapsed, fail.detail);
                let reason = fail.reason.unwrap_or_else(|| fail.exit.reason());
                report.set_failure(Some(index), reason, fail.message);
                exit = fail.exit;
                // Everything after the failed command never ran.
                for (rest_index, rest_cmd) in commands.iter().enumerate().skip(index + 1) {
                    report.record(
                        rest_index,
                        rest_cmd,
                        CommandStatus::Skipped,
                        Duration::ZERO,
                        None,
                    );
                }
                break;
            }
        }

        engine.record_golden_frame().await;
        commands_started |= starts_commands(cmd);
    }

    if exit == ExitKind::Success
        && program.is_some()
        && let Err(fail) = with_deadline(deadline, engine.wait_program())
            .await
            .unwrap_or_else(|| {
                Err(StepFailure::runtime_reason(
                    "run_timeout",
                    "--timeout exceeded while waiting for the command to exit",
                ))
            })
    {
        let reason = fail.reason.unwrap_or_else(|| fail.exit.reason());
        report.set_failure(None, reason, fail.message);
        exit = fail.exit;
    }

    if exit != ExitKind::Success {
        engine.write_forensics();
    }

    engine.finish(&outputs, report, &mut exit).await;
    exit
}

/// The live execution state for one spawned session: everything a tape
/// command can touch, shared between the batch evaluator and the repl. The
/// batch pre-pass (settings/Env/Require before spawn) stays with the
/// callers; the Engine takes over once the terminal exists.
pub(crate) struct Engine {
    session: Session,
    settings: Settings,
    renderer: Renderer,
    /// Theme at spawn time (GIF replays start here).
    initial_theme: Theme,
    argv: Vec<String>,
    /// Whether `argv` is a program given to `exec` rather than a shell.
    is_program: bool,
    cols: usize,
    rows: usize,
    clipboard: String,
    theme_timeline: Vec<(Duration, Theme)>,
    registry: ArtifactRegistry,
    golden: txt::GoldenWriter,
    recorder: Recorder,
    quiet: bool,
}

pub(crate) struct EngineSpec<'a> {
    pub(crate) tape_name: &'a str,
    pub(crate) settings: Settings,
    pub(crate) spawn_env: Vec<(String, String)>,
    /// Argv to run instead of a shell.
    pub(crate) program: Option<&'a [String]>,
    pub(crate) outputs: &'a [(String, String)],
    pub(crate) record: Option<&'a str>,
    pub(crate) quiet: bool,
}

impl Engine {
    /// Builds the renderer, spawns the shell on a pinned deterministic
    /// environment, and opens the artifact/recording machinery. Sets the
    /// report's term info as soon as the terminal exists. `Err` carries the
    /// user-facing failure message (the caller maps it to `runtime_error`).
    pub(crate) fn spawn(spec: EngineSpec<'_>, report: &mut ReportBuilder) -> Result<Self, String> {
        let EngineSpec {
            tape_name,
            mut settings,
            spawn_env,
            program,
            outputs,
            record,
            quiet,
        } = spec;
        let initial_theme = settings.theme.clone();

        // ---- Renderer + geometry (cols/rows derive from font metrics).
        let renderer = Renderer::new(settings.render.clone(), settings.theme.clone());
        warn_missing_font(&renderer, quiet);
        for (ext, _) in outputs {
            require_ffmpeg(ext)?;
        }
        let (cols, rows) = renderer.term_size();
        if cols < 10 || rows < 2 {
            return Err(format!(
                "terminal too small: {cols}x{rows} cells (check Width/Height/Columns/Rows/Padding/FontSize)"
            ));
        }
        let (width, height) = (renderer.options().width, renderer.options().height);
        if width.max(height) > usize::from(u16::MAX) {
            return Err(format!(
                "canvas too large: {width}x{height} pixels (at most {} per side)",
                u16::MAX
            ));
        }

        // ---- Spawn the session with a pinned, deterministic environment.
        let mut argv = match program {
            Some(program) => {
                // What the report and recordings call the shell.
                settings.shell = program.join(" ");
                program.to_vec()
            }
            None => shell_argv(&settings.shell),
        };
        let mut env = terminal_env(&argv);
        if program.is_none() {
            let (mark_args, mark_env) = shell_marks(&argv, &env);
            argv.extend(mark_args);
            env.extend(mark_env);
        }
        env.extend(spawn_env);

        let mut session = Session::spawn(&argv, &env, cols, rows)
            .map_err(|e| format!("failed to spawn {argv:?}: {e}"))?;
        if program.is_some() {
            if let Some(e) = session.exec_error() {
                return Err(format!("failed to run {:?}: {e}", argv[0]));
            }
            report.set_process(argv.clone(), ProcessOutcome::Unfinished);
        }
        session.set_theme(initial_theme.clone());
        session.set_redactor(settings.redactor.clone());
        if program.is_some() {
            session.track_all_output();
        }
        report.set_term(cols, rows, settings.shell.clone());

        // One owner for artifact bookkeeping: planned golden targets,
        // written artifacts (drained into the report at the end), collision
        // warnings, and forensics naming.
        let mut registry = ArtifactRegistry::new(outputs, tape_name, quiet);
        registry.redactor = settings.redactor.clone();

        // Streaming timeline recorders: every `Output x.jsonl` target plus
        // `--record`. Created (header written) before anything runs, so even
        // a killed run leaves a renderable file. Note the header carries the
        // preamble settings; a mid-tape `Set PlaybackSpeed` affects this
        // run's own GIF but not a later `render` of the recording.
        let jsonl_targets: Vec<String> = outputs
            .iter()
            .filter(|(ext, _)| ext == ".jsonl")
            .map(|(_, path)| path.clone())
            .chain(record.map(String::from))
            .collect();
        let header = timeline_header(tape_name, &settings, &initial_theme, cols, rows);
        let recorder = Recorder::create(&jsonl_targets, &header)
            .map_err(|(path, e)| format!("failed to create timeline {path}: {e}"))?;

        Ok(Self {
            session,
            settings,
            renderer,
            initial_theme,
            argv,
            is_program: program.is_some(),
            cols,
            rows,
            clipboard: String::new(),
            theme_timeline: Vec::new(),
            golden: txt::GoldenWriter::new(),
            registry,
            recorder,
            quiet,
        })
    }

    /// Waits for the shell prompt before the first keystroke — removes the
    /// classic race where typing starts before the shell is up. A missing
    /// prompt is a warning (custom shells may prompt differently), but a
    /// child that already exited can never run anything: without this check a
    /// typo'd `Set Shell` would sail through to a false success, because
    /// writes into a dead PTY still land in the kernel buffer.
    pub(crate) async fn initial_prompt_wait(&mut self) -> Result<(), StepFailure> {
        let (pattern, timeout) = (&self.settings.wait_pattern, self.settings.wait_timeout);
        let outcome = wait_for(&mut self.session, Scope::Line, pattern, timeout, false).await;
        let warning = match outcome {
            Ok(WaitOutcome::Matched) => return Ok(()),
            Ok(WaitOutcome::ChildExited) => {
                return Err(StepFailure::runtime_reason(
                    "child_exited",
                    format!(
                        "shell {:?} exited before the session started (bad Set Shell?)",
                        self.argv
                    ),
                ));
            }
            Ok(WaitOutcome::TimedOut) => {
                format!("prompt did not match /{pattern}/ within {timeout:?}")
            }
            Err(e) => format!("initial prompt wait failed: {e}"),
        };
        if !self.quiet {
            let warning = self.settings.redactor.text(&warning);
            eprintln!("vhs-rs: warning: {warning}; continuing");
        }
        Ok(())
    }

    /// Executes one command from its typed resolution (`res` carries
    /// everything that was parsed out of the command strings; `cmd` remains
    /// for line numbers and verbatim data).
    pub(crate) async fn exec(
        &mut self,
        index: usize,
        cmd: &Command,
        res: &Resolved,
        commands_started: bool,
    ) -> Result<Option<serde_json::Value>, StepFailure> {
        use TokenType::*;

        let Self {
            session,
            settings,
            renderer,
            clipboard,
            theme_timeline,
            registry,
            ..
        } = self;
        let quiet = self.quiet;

        if let Resolved::WaitLike {
            scope: Scope::Output,
            ..
        } = res
        {
            let _ = session.drain();
            if !session.marks_commands() {
                return Err(StepFailure::runtime(format!(
                    "{}+Output needs a shell that reports where commands start: \
                     bash, zsh or fish with vhs-rs's own prompt settings",
                    cmd.command_type
                )));
            }
        }

        // The kernel accepts keystrokes for a program that is gone.
        if self.is_program
            && (matches!(res, Resolved::TypeText { .. } | Resolved::Keypress { .. })
                || matches!(cmd.command_type, Ctrl | Alt | Shift | Paste))
        {
            session.drain().map_err(io_fail)?;
            if session.exited() {
                return Err(StepFailure::runtime_reason(
                    "child_exited",
                    format!("the command exited before {cmd} on line {}", cmd.token.line),
                ));
            }
        }

        match (cmd.command_type, res) {
            // Handled in the pre-pass.
            (Output | Require | Env, _) => Ok(None),

            (Type, Resolved::TypeText { speed, text }) => {
                let speed = speed.unwrap_or(settings.typing_speed);
                let mut buf = [0u8; 4];
                for ch in text.chars() {
                    session
                        .write(ch.encode_utf8(&mut buf).as_bytes())
                        .await
                        .map_err(io_fail)?;
                    settle(session, speed).await;
                }
                Ok(None)
            }

            (ScrollUp | ScrollDown, Resolved::Keypress { speed, count }) => {
                let speed = speed.unwrap_or(settings.typing_speed);
                let _ = session.drain();
                if session
                    .input_modes()
                    .iter()
                    .any(|m| MOUSE_MODES.contains(m))
                {
                    let cursor = session.term().cursor();
                    let bytes =
                        &keys::wheel_bytes(cmd.command_type == ScrollUp, cursor.col, cursor.row);
                    for _ in 0..*count {
                        session.write(bytes).await.map_err(io_fail)?;
                        settle(session, speed).await;
                    }
                } else if !quiet {
                    eprintln!(
                        "vhs-rs: warning: {}: child has not enabled mouse reporting; ignored",
                        cmd.command_type
                    );
                }
                Ok(None)
            }

            (_, Resolved::Keypress { speed, count }) => {
                let speed = speed.unwrap_or(settings.typing_speed);
                let bytes = keys::keypress_bytes(cmd.command_type, session.application_cursor())
                    .ok_or_else(|| {
                        StepFailure::runtime(format!("no key mapping for {}", cmd.command_type))
                    })?;
                for _ in 0..*count {
                    session.write(bytes).await.map_err(io_fail)?;
                    settle(session, speed).await;
                }
                Ok(None)
            }

            (Ctrl | Alt | Shift, _) => {
                let bytes = match cmd.command_type {
                    Ctrl => keys::ctrl_bytes(&cmd.args),
                    Alt => keys::alt_bytes(&cmd.args),
                    _ => keys::shift_bytes(&cmd.args),
                };
                session.write(&bytes).await.map_err(io_fail)?;
                settle(session, settings.typing_speed).await;
                Ok(None)
            }

            (Sleep, Resolved::Sleep { duration }) => {
                settle(session, *duration).await;
                Ok(None)
            }

            (
                Wait,
                Resolved::WaitLike {
                    scope,
                    regex,
                    timeout,
                },
            ) => {
                let scope = *scope;
                let require_fresh = regex.is_none();
                let regex = regex.as_ref().unwrap_or(&settings.wait_pattern);
                let timeout = timeout.unwrap_or(settings.wait_timeout);
                let started = Instant::now();
                match wait_for(session, scope, regex, timeout, require_fresh)
                    .await
                    .map_err(io_fail)?
                {
                    WaitOutcome::Matched => {
                        Ok(Some(match_detail(scope, regex, Some(started.elapsed()))))
                    }
                    WaitOutcome::TimedOut => {
                        let message = format!(
                            "timeout waiting for /{}/ to match {}; last value was: {}",
                            regex.as_str(),
                            scope.name(),
                            session
                                .shown_text(scope)
                                .unwrap_or_default()
                                .lines()
                                .last()
                                .unwrap_or("")
                        );
                        Err(match_failure(
                            ExitKind::WaitTimeout,
                            None,
                            scope,
                            regex,
                            session,
                            message,
                        ))
                    }
                    WaitOutcome::ChildExited => {
                        let message = format!(
                            "child exited while waiting for /{}/ to match {}",
                            regex.as_str(),
                            scope.name(),
                        );
                        Err(match_failure(
                            ExitKind::Runtime,
                            Some("child_exited"),
                            scope,
                            regex,
                            session,
                            message,
                        ))
                    }
                }
            }

            (
                Assert,
                Resolved::WaitLike {
                    scope,
                    regex,
                    timeout,
                },
            ) => {
                let scope = *scope;
                let regex = regex.as_ref().unwrap_or(&settings.wait_pattern);
                let outcome = match timeout {
                    // No timeout: a single immediate check.
                    None => {
                        let _ = session.drain();
                        if session
                            .scope_text(scope)
                            .is_some_and(|text| regex.is_match(&text))
                        {
                            WaitOutcome::Matched
                        } else {
                            WaitOutcome::TimedOut
                        }
                    }
                    Some(timeout) => wait_for(session, scope, regex, *timeout, false)
                        .await
                        .map_err(io_fail)?,
                };
                if outcome == WaitOutcome::Matched {
                    Ok(Some(match_detail(scope, regex, None)))
                } else {
                    // A dead child still fails the *assertion* (exit 1): the
                    // pattern genuinely isn't on the final screen. The message
                    // carries the child-exited hint.
                    let message = format!(
                        "Assert /{}/ did not match {}{}",
                        regex.as_str(),
                        scope.name(),
                        if outcome == WaitOutcome::ChildExited {
                            " (child exited before the deadline)"
                        } else {
                            ""
                        }
                    );
                    Err(match_failure(
                        ExitKind::AssertFailed,
                        None,
                        scope,
                        regex,
                        session,
                        message,
                    ))
                }
            }

            (Screenshot, Resolved::PathCommand { path }) => {
                let _ = session.drain();
                let snap = session.screen();
                let canvas = renderer.render(&snap);
                png::write_png(Path::new(path), canvas)
                    .map_err(|e| StepFailure::runtime(format!("screenshot {path}: {e}")))?;
                registry.record(path.clone(), ArtifactKind::Png, Some(index));
                // Text sibling: the same screen as the agent's cheap input. Skip
                // it if that path is a registered `Output` golden target — the
                // end-of-run golden write must not be clobbered.
                let txt_path = PathBuf::from(path).with_extension("txt");
                let txt_str = txt_path.to_string_lossy();
                if registry.is_golden_target(&txt_str) {
                    if !quiet {
                        eprintln!(
                            "vhs-rs: warning: screenshot text sibling {} collides with an Output golden target; skipped",
                            settings.redactor.text(&txt_str)
                        );
                    }
                } else {
                    txt::write_capture(&txt_path, &snap.text()).map_err(|e| {
                        StepFailure::runtime(format!("screenshot text sibling: {e}"))
                    })?;
                    registry.record(txt_str, ArtifactKind::Text, Some(index));
                }
                Ok(Some(serde_json::json!({"path": path})))
            }

            (Capture, Resolved::PathCommand { path }) => {
                let _ = session.drain();
                txt::write_capture(Path::new(path), &session.screen().text())
                    .map_err(|e| StepFailure::runtime(format!("capture {path}: {e}")))?;
                registry.record(path.clone(), ArtifactKind::Text, Some(index));
                Ok(Some(serde_json::json!({"path": path})))
            }

            (Screen, _) => {
                let _ = session.drain();
                Ok(Some(screen_detail(&session.screen())))
            }

            (Hide, _) => {
                session.note_visibility(false);
                Ok(None)
            }
            (Show, _) => {
                session.note_visibility(true);
                Ok(None)
            }

            (Copy, Resolved::CopyText { text }) => {
                clipboard.clone_from(text);
                Ok(None)
            }
            (Paste, _) => {
                session.write(clipboard.as_bytes()).await.map_err(io_fail)?;
                settle(session, settings.typing_speed).await;
                Ok(None)
            }

            (Set, _) => {
                // The canvas is fixed once the terminal exists. VHS ignores these
                // too, so its tapes rely on it.
                if commands_started && !is_runtime_setting(&cmd.options) {
                    if !quiet && cmd.options != "Shell" {
                        eprintln!(
                            "vhs-rs: warning: Set {} on line {} ignored: it comes after commands; \
                         move it to the top of the tape",
                            cmd.options, cmd.token.line
                        );
                    }
                    return Ok(None);
                }
                // The pre-pass already applied the preamble settings; reapplying
                // is idempotent.
                apply_setting(settings, cmd, quiet);
                if cmd.options == "Theme" {
                    renderer.set_theme(settings.theme.clone());
                    session.set_theme(settings.theme.clone());
                    theme_timeline.push((session.elapsed(), settings.theme.clone()));
                }
                Ok(None)
            }

            (Source | Illegal, _) => Ok(None),
            // Impossible unless `resolve_commands` and this match drift apart.
            (other, _) => Err(StepFailure::runtime(format!(
                "internal error: cannot execute {other} (line {})",
                cmd.token.line
            ))),
        }
    }

    /// Waits for the program given to `exec` to exit, with no limit of its
    /// own. Fails if it returned non-zero or was killed.
    async fn wait_program(&mut self) -> Result<(), StepFailure> {
        let status = loop {
            if let Some(status) = self.session.try_wait().map_err(io_fail)? {
                break status;
            }
            if self.session.exited() {
                // The terminal closes slightly before the status is available.
                tokio::time::sleep(Duration::from_millis(5)).await;
            } else {
                // Bounded, because a background process can keep the terminal
                // open and silent after the program itself has exited.
                self.session
                    .wait_change(Duration::from_millis(50))
                    .await
                    .map_err(io_fail)?;
                self.recorder.sync_events(&self.session);
            }
        };
        // Its last output may still be on the way.
        self.settle_output().await;
        self.record_golden_frame().await;
        if status == ExitStatus::Exited(0) {
            return Ok(());
        }
        Err(StepFailure::new(
            ExitKind::CommandFailed,
            None,
            format!("{} {status}", self.argv[0]),
            None,
        ))
    }

    /// Streams the just-finished command (events, theme changes, boundary
    /// marker) to the timeline recorders, when any are active.
    pub(crate) fn record_marker(
        &mut self,
        index: usize,
        cmd: &Command,
        ok: bool,
        elapsed: Duration,
    ) {
        if !self.recorder.active() {
            return;
        }
        let marker = CommandMarker {
            index,
            line: cmd.token.line,
            command: self.settings.redactor.text(&cmd.to_string()),
            status: if ok { "ok" } else { "failed" }.into(),
            elapsed_ms: elapsed.as_millis() as u64,
        };
        self.recorder
            .observe(&self.session, &self.theme_timeline, &marker);
    }

    /// Appends the post-command golden frame, when golden targets exist.
    pub(crate) async fn record_golden_frame(&mut self) {
        if !self.registry.has_golden_targets() {
            return;
        }
        // Byte-identical goldens must not depend on whether a keystroke's
        // echo landed inside the typing-speed settle window — on a loaded
        // machine (CI) it regularly misses. Wait for the PTY to go briefly
        // quiet before recording the frame.
        quiesce(
            &mut self.session,
            Duration::from_millis(25),
            Duration::from_millis(250),
        )
        .await;
        self.golden.record(&self.session.screen().text());
    }

    /// Waits briefly for output to stop changing.
    pub(crate) async fn settle_output(&mut self) {
        quiesce(
            &mut self.session,
            Duration::from_millis(50),
            Duration::from_millis(500),
        )
        .await;
        self.recorder.sync_events(&self.session);
    }

    /// The current screen text and cursor, as in `Screen` command detail.
    pub(crate) fn screen(&mut self) -> serde_json::Value {
        let _ = self.session.drain();
        screen_detail(&self.session.screen())
    }

    /// The current screen as PNG bytes.
    pub(crate) fn screenshot_png(&mut self) -> Vec<u8> {
        let _ = self.session.drain();
        png::png_bytes(self.renderer.render(&self.session.screen()))
    }

    /// Failure forensics: dump exactly what the terminal showed.
    pub(crate) fn write_forensics(&mut self) {
        let _ = self.session.drain();
        let (text_path, png_path) = self.registry.forensics_paths();
        if txt::write_capture(&text_path, &self.session.screen().text()).is_ok() {
            self.registry
                .record(text_path.to_string_lossy(), ArtifactKind::FailureText, None);
        }
        let canvas = self.renderer.render(&self.session.screen());
        if png::write_png(&png_path, canvas).is_ok() {
            self.registry
                .record(png_path.to_string_lossy(), ArtifactKind::FailurePng, None);
        }
    }

    /// Teardown and end-of-run outputs: kills the child, flushes the
    /// recorders, encodes every `Output` target, and drains the artifact
    /// list into the report. Encode errors are real failures (unlike VHS):
    /// they set the report failure and flip `exit` to runtime.
    pub(crate) async fn finish(
        mut self,
        outputs: &[(String, String)],
        report: &mut ReportBuilder,
        exit: &mut ExitKind,
    ) {
        // ---- Teardown before encoding (frees the child; events are all
        // captured).
        if self.is_program {
            // Ask before the teardown signals it. After EOF the status can
            // take a moment to arrive.
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut status = self.session.try_wait();
            while self.session.exited() && matches!(status, Ok(None)) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
                status = self.session.try_wait();
            }
            if let Ok(Some(status)) = status {
                report.set_process(self.argv.clone(), status.into());
            }
        }
        let _ = self.session.shutdown().await;
        // The shutdown drain + Exit event are the timeline's final lines.
        self.recorder.sync_events(&self.session);

        for (ext, path) in outputs {
            let result = match ext.as_str() {
                // Already streamed while the run happened; the recorder
                // records the artifact (and any write failure) below.
                ".jsonl" => continue,
                ".txt" | ".ascii" | ".test" => self
                    .golden
                    .save(Path::new(path))
                    .map(|_| ArtifactKind::Golden),
                ".png" => {
                    let canvas = self.renderer.render(&self.session.screen());
                    png::write_png(Path::new(path), canvas).map(|_| ArtifactKind::Png)
                }
                ".gif" | ".mp4" | ".webm" | "/" => {
                    let spec = ReplaySpec {
                        max_fps: self.settings.max_fps,
                        playback_speed: self.settings.playback_speed,
                        loop_offset: self.settings.loop_offset,
                        cursor_blink: self.settings.cursor_blink,
                        initial_theme: self.initial_theme.clone(),
                        theme_timeline: self.theme_timeline.clone(),
                    };
                    // Hide→Show wall time is cut, not frozen: without this
                    // the pre-Hide frame inherits the whole hidden span as
                    // its delay (VHS cuts hidden sections; so do we).
                    let events = crate::timeline::collapse_hidden(self.session.events());
                    let size = (self.cols, self.rows);
                    let renderer = &mut self.renderer;
                    let result = if ext == ".gif" {
                        replay::encode_gif(Path::new(path), &spec, renderer, &events, size)
                    } else {
                        replay::encode_video(path, &spec, renderer, &events, size)
                    };
                    // The replay leaves the renderer on the timeline's last
                    // theme; later renders (Output .png, forensics) must use
                    // the run's final theme.
                    self.renderer.set_theme(self.settings.theme.clone());
                    result.map(|()| match ext.as_str() {
                        ".gif" => ArtifactKind::Gif,
                        "/" => ArtifactKind::Frames,
                        _ => ArtifactKind::Video,
                    })
                }
                ".cast" => cast::write_cast(
                    Path::new(path),
                    &cast::CastMeta {
                        cols: self.cols,
                        rows: self.rows,
                        command: Some(self.settings.redactor.text(&self.settings.shell)),
                        title: None,
                        env: vec![("TERM".into(), "xterm-256color".into())],
                    },
                    self.session.events(),
                )
                .map(|_| ArtifactKind::Cast),
                // validate() should have caught this; belt and braces.
                other => Err(std::io::Error::other(format!("unsupported output {other}"))),
            };

            match result {
                Ok(kind) => {
                    self.registry.record(path.clone(), kind, None);
                }
                Err(e) => {
                    report.set_failure(
                        None,
                        ExitKind::Runtime.reason(),
                        format!("failed to write {path}: {e}"),
                    );
                    if *exit == ExitKind::Success {
                        *exit = ExitKind::Runtime;
                    }
                }
            }
        }

        self.recorder.finish(&mut self.registry, report, exit);
        self.registry.drain_into(report);
    }

    pub(crate) fn term_info(&self) -> (usize, usize, String) {
        (self.cols, self.rows, self.settings.shell.clone())
    }

    pub(crate) fn exited(&self) -> bool {
        self.session.exited()
    }

    pub(crate) fn drain(&mut self) -> std::io::Result<bool> {
        let changed = self.session.drain()?;
        if changed {
            self.recorder.sync_events(&self.session);
        }
        Ok(changed)
    }

    pub(crate) async fn wait_change(&mut self, deadline: Duration) -> std::io::Result<bool> {
        let changed = self.session.wait_change(deadline).await?;
        if changed {
            let _ = self.session.drain()?;
            self.recorder.sync_events(&self.session);
        }
        Ok(changed)
    }

    pub(crate) fn add_timeline_output(
        &mut self,
        tape_name: &str,
        path: &str,
    ) -> Result<(), String> {
        let header = timeline_header(
            tape_name,
            &self.settings,
            &self.initial_theme,
            self.cols,
            self.rows,
        );
        self.recorder
            .add(
                path.to_string(),
                &header,
                &self.session,
                &self.theme_timeline,
            )
            .map_err(|e| format!("failed to create timeline {path}: {e}"))
    }
}

fn timeline_header(
    tape_name: &str,
    settings: &Settings,
    initial_theme: &Theme,
    cols: usize,
    rows: usize,
) -> TimelineHeader {
    TimelineHeader {
        version: TIMELINE_VERSION,
        cols,
        rows,
        shell: settings.redactor.text(&settings.shell),
        tape: Some(settings.redactor.text(tape_name)),
        theme: initial_theme.clone(),
        render: settings.render.clone(),
        cursor_blink: settings.cursor_blink,
        max_fps: settings.max_fps,
        playback_speed: settings.playback_speed,
        loop_offset: settings.loop_offset,
    }
}

/// The set of live timeline writers for one run (`Output x.jsonl` targets +
/// `--record`), with per-writer failure isolation: a writer that errors
/// mid-run stops receiving events and surfaces as a failed artifact at the
/// end, without aborting the run or the other writers.
struct Recorder {
    writers: Vec<(String, TimelineWriter)>,
    failed: Vec<(String, std::io::Error)>,
    themes_written: usize,
}

impl Recorder {
    /// Opens a writer (and writes the header) for every path. Creation
    /// failure is fatal — a run that can't produce a requested artifact
    /// should not start.
    fn create(paths: &[String], header: &TimelineHeader) -> Result<Self, (String, std::io::Error)> {
        let mut writers = Vec::with_capacity(paths.len());
        for path in paths {
            match TimelineWriter::create(Path::new(path), header) {
                Ok(w) => writers.push((path.clone(), w)),
                Err(e) => return Err((path.clone(), e)),
            }
        }
        Ok(Self {
            writers,
            failed: Vec::new(),
            themes_written: 0,
        })
    }

    fn active(&self) -> bool {
        !self.writers.is_empty()
    }

    fn add(
        &mut self,
        path: String,
        header: &TimelineHeader,
        session: &Session,
        theme_timeline: &[(Duration, Theme)],
    ) -> std::io::Result<()> {
        let mut writer = TimelineWriter::create(Path::new(&path), header)?;
        writer.sync(session.events())?;
        for (time, theme) in theme_timeline {
            writer.write_theme(*time, theme)?;
        }
        self.writers.push((path, writer));
        Ok(())
    }

    /// Streams everything new since the last call: session events, theme
    /// changes, and the just-finished command's marker.
    fn observe(
        &mut self,
        session: &Session,
        theme_timeline: &[(Duration, Theme)],
        marker: &CommandMarker,
    ) {
        self.each(|w| w.sync(session.events()));
        for (time, theme) in &theme_timeline[self.themes_written..] {
            self.each(|w| w.write_theme(*time, theme));
        }
        self.themes_written = theme_timeline.len();
        let time = session.elapsed();
        self.each(|w| w.write_command(time, marker));
    }

    /// Streams any not-yet-written session events (the teardown tail).
    fn sync_events(&mut self, session: &Session) {
        self.each(|w| w.sync(session.events()));
    }

    /// Records surviving writers as artifacts and failed ones as run
    /// failures (runtime exit, first failure message wins in the report).
    fn finish(
        self,
        registry: &mut ArtifactRegistry,
        report: &mut ReportBuilder,
        exit: &mut ExitKind,
    ) {
        for (path, _) in self.writers {
            registry.record(path, ArtifactKind::Timeline, None);
        }
        for (path, e) in self.failed {
            report.set_failure(
                None,
                ExitKind::Runtime.reason(),
                format!("failed to write {path}: {e}"),
            );
            if *exit == ExitKind::Success {
                *exit = ExitKind::Runtime;
            }
        }
    }

    /// Applies `f` to every live writer, retiring writers that fail.
    fn each(&mut self, mut f: impl FnMut(&mut TimelineWriter) -> std::io::Result<()>) {
        let mut i = 0;
        while i < self.writers.len() {
            match f(&mut self.writers[i].1) {
                Ok(()) => i += 1,
                Err(e) => {
                    let (path, _) = self.writers.remove(i);
                    self.failed.push((path, e));
                }
            }
        }
    }
}

// ---- Wait/Assert machinery --------------------------------------------------

fn screen_detail(screen: &GridSnapshot) -> serde_json::Value {
    let cursor = screen.cursor;
    serde_json::json!({
        "screen_text": screen.text(),
        "cursor": {
            "col": cursor.col,
            "row": cursor.row,
            "visible": cursor.visible,
        },
    })
}

/// Report detail for a successful Wait/Assert match (`elapsed` only for Wait).
fn match_detail(scope: Scope, regex: &Regex, elapsed: Option<Duration>) -> serde_json::Value {
    let mut detail = serde_json::json!({
        "scope": scope.name(), "regex": regex.as_str(), "matched": true,
    });
    if let Some(elapsed) = elapsed {
        detail["elapsed_ms"] = (elapsed.as_millis() as u64).into();
    }
    detail
}

/// `StepFailure` for a Wait timeout / Assert mismatch. `screen_text` always
/// carries the full screen at check time (the agent's primary evidence);
/// Line-scoped checks additionally get `line_text`, the line the regex was
/// actually matched against, and Output-scoped checks `output_text`, the
/// command's output (null when no command had started).
fn match_failure(
    exit: ExitKind,
    reason: Option<&'static str>,
    scope: Scope,
    regex: &Regex,
    session: &mut Session,
    message: String,
) -> StepFailure {
    let mut detail = serde_json::json!({
        "scope": scope.name(), "regex": regex.as_str(),
        "matched": false, "screen_text": session.screen().text(),
    });
    match scope {
        Scope::Line => detail["line_text"] = session.shown_text(scope).into(),
        Scope::Output => {
            let text = session.shown_text(scope);
            detail["output_text"] = text.as_deref().map(last_lines).into();
        }
        Scope::Screen => {}
    }
    StepFailure::new(exit, reason, message, Some(detail))
}

/// The end of a long output, so that a report stays readable.
fn last_lines(text: &str) -> &str {
    const MAX: usize = 200;
    text.rmatch_indices('\n')
        .nth(MAX - 1)
        .map_or(text, |(i, _)| &text[i + 1..])
}

/// Event-driven wait: check, then await the next output chunk, re-check.
/// Distinguishes a passed deadline from a child that exited without ever
/// matching — the two need different remediation (longer timeout vs. a
/// dead session), so they must not collapse into one "timeout".
async fn wait_for(
    session: &mut Session,
    scope: Scope,
    regex: &Regex,
    timeout: Duration,
    require_fresh: bool,
) -> std::io::Result<WaitOutcome> {
    let deadline = Instant::now() + timeout;
    loop {
        session.drain()?;
        if (!require_fresh || !session.input_pending())
            && session
                .scope_text(scope)
                .is_some_and(|text| regex.is_match(&text))
        {
            return Ok(WaitOutcome::Matched);
        }
        if session.exited() {
            return Ok(WaitOutcome::ChildExited);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(WaitOutcome::TimedOut);
        }
        session.wait_change(remaining).await?;
    }
}

/// Runs `fut` under the optional whole-run deadline (`--timeout`); `None`
/// means the deadline elapsed before `fut` completed.
pub(crate) async fn with_deadline<T>(
    deadline: Option<tokio::time::Instant>,
    fut: impl Future<Output = T>,
) -> Option<T> {
    match deadline {
        None => Some(fut.await),
        Some(d) => tokio::time::timeout_at(d, fut).await.ok(),
    }
}

/// Drains until the PTY has been silent for `idle` (or `cap` total, so a
/// child that streams continuously can't stall the run). Used before golden
/// frames: a frame's content must not race the echo of the keystrokes that
/// produced it.
async fn quiesce(session: &mut Session, idle: Duration, cap: Duration) {
    let deadline = Instant::now() + cap;
    loop {
        let _ = session.drain();
        if session.exited() {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        match session.wait_change(idle.min(remaining)).await {
            Ok(true) => {} // output arrived; restart the idle window
            _ => return,   // silent for the whole window (or unreadable)
        }
    }
}

/// Sleeps for `d` wall time while continuing to drain PTY output, so the
/// event log keeps accurate timestamps during pauses.
async fn settle(session: &mut Session, d: Duration) {
    let deadline = Instant::now() + d;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        if session.exited() {
            tokio::time::sleep(remaining).await;
            return;
        }
        let _ = session.wait_change(remaining).await;
        let _ = session.drain();
    }
}

// ---- Settings -------------------------------------------------------------------

pub(crate) fn apply_setting(settings: &mut Settings, cmd: &Command, quiet: bool) {
    let v = cmd.args.as_str();
    let redactor = settings.redactor.clone();
    let warn = |msg: String| {
        if !quiet {
            eprintln!("vhs-rs: warning: {}", redactor.text(&msg));
        }
    };
    match cmd.options.as_str() {
        "Shell" => settings.shell = v.into(),
        "FontSize" => set_f32(&mut settings.render.font_size, "FontSize", v, &warn),
        // Resolved when the renderer is built (Engine::spawn warns when the
        // family isn't installed).
        "FontFamily" => settings.render.font_family = Some(v.into()),
        // Range-checked by validate().
        "Columns" => settings.render.columns = v.parse().ok(),
        "Rows" => settings.render.rows = v.parse().ok(),
        "Width" => set_usize(&mut settings.render.width, "Width", v, &warn),
        "Height" => set_usize(&mut settings.render.height, "Height", v, &warn),
        "Padding" => set_usize(&mut settings.render.padding, "Padding", v, &warn),
        "Margin" => set_usize(&mut settings.render.margin, "Margin", v, &warn),
        "MarginFill" => {
            if let Some(c) = Rgb::from_hex(v) {
                settings.render.margin_fill = MarginFill::Color(c);
            } else {
                warn(format!(
                    "MarginFill {v}: not a color; using theme background"
                ));
            }
        }
        // Checked by the parser; empty means no bar.
        "WindowBar" => settings.render.window_bar = v.parse().ok(),
        "WindowBarSize" => set_usize(
            &mut settings.render.window_bar_size,
            "WindowBarSize",
            v,
            &warn,
        ),
        "BorderRadius" => set_usize(&mut settings.render.border_radius, "BorderRadius", v, &warn),
        "LetterSpacing" => set_f32(
            &mut settings.render.letter_spacing,
            "LetterSpacing",
            v,
            &warn,
        ),
        "LineHeight" => set_f32(&mut settings.render.line_height, "LineHeight", v, &warn),
        "TypingSpeed" => match parse_duration(v) {
            Some(d) => settings.typing_speed = d,
            None => warn(format!("TypingSpeed {v}: not a duration; ignored")),
        },
        "PlaybackSpeed" => {
            if let Ok(f) = v.parse::<f64>()
                && f > 0.0
            {
                settings.playback_speed = f;
            } else {
                warn(format!("PlaybackSpeed {v}: not a positive number; ignored"));
            }
        }
        "Framerate" => {
            if let Ok(f) = v.parse::<f64>()
                && f > 0.0
            {
                settings.max_fps = f.min(50.0);
            } else {
                warn(format!("Framerate {v}: not a positive number; ignored"));
            }
        }
        "WaitTimeout" => match parse_duration(v) {
            Some(d) => settings.wait_timeout = d,
            None => warn(format!("WaitTimeout {v}: not a duration; ignored")),
        },
        "WaitPattern" => match Regex::new(v) {
            Ok(re) => settings.wait_pattern = re,
            Err(_) => warn(format!("WaitPattern {v}: not a valid regex; ignored")),
        },
        "Theme" => match theme::parse(v) {
            Some(t) => settings.theme = t,
            None => warn(format!("unknown theme {v:?}; keeping current")),
        },
        "CursorBlink" => settings.cursor_blink = v == "true",
        "LoopOffset" => match v.trim_end_matches('%').parse::<f64>() {
            Ok(p) if (0.0..=100.0).contains(&p) => settings.loop_offset = Some(p),
            _ => warn(format!(
                "LoopOffset {v}: expected a percentage 0-100; ignored"
            )),
        },
        other => warn(format!("unknown setting {other}")),
    }
}

fn set_usize(target: &mut usize, name: &str, v: &str, warn: &dyn Fn(String)) {
    if let Ok(n) = v.parse::<f64>()
        && n >= 0.0
    {
        *target = n as usize;
    } else {
        warn(format!("{name} {v}: not a non-negative number; ignored"));
    }
}

fn set_f32(target: &mut f32, name: &str, v: &str, warn: &dyn Fn(String)) {
    if let Ok(n) = v.parse::<f32>()
        && n > 0.0
    {
        *target = n;
    } else {
        warn(format!("{name} {v}: not a positive number; ignored"));
    }
}

/// The deterministic environment recorded shells run in: a plain prompt, no
/// history file, UTF-8.
pub(crate) fn terminal_env(argv: &[String]) -> Vec<(String, String)> {
    // VHS's purple prompt, for the shells whose prompt syntax can hide it.
    let prompt = match argv.first().map(String::as_str) {
        Some("bash") => r"\[\e[38;2;90;86;224m\]> \[\e[0m\]",
        Some("zsh") => "%F{#5B56E0}> %f",
        _ => "> ",
    };
    // C.UTF-8 is a glibc/musl locale; macOS doesn't ship it, and a locale
    // that fails to resolve falls back to plain C — readline then mangles
    // multibyte input, which surfaced as golden-tape timeouts on macOS CI.
    let locale = if cfg!(target_os = "macos") {
        "en_US.UTF-8"
    } else {
        "C.UTF-8"
    };
    vec![
        ("TERM".to_string(), "xterm-256color".to_string()),
        // The renderer draws 24-bit color; programs only use it when told.
        ("COLORTERM".to_string(), "truecolor".to_string()),
        ("PS1".to_string(), prompt.to_string()),
        // Deliberately does NOT match the default WaitPattern (`>$`):
        // bash's stock PS2 is "> ", so an unclosed quote would otherwise
        // show a continuation prompt that `Wait` mistakes for "the
        // prompt is back".
        ("PS2".to_string(), "... ".to_string()),
        ("PROMPT_COMMAND".to_string(), String::new()),
        ("HISTFILE".to_string(), String::new()),
        ("LANG".to_string(), locale.to_string()),
        ("LC_ALL".to_string(), locale.to_string()),
        // macOS bash 3.2 otherwise opens every interactive session with
        // the "default shell is now zsh" banner, polluting the screen.
        (
            "BASH_SILENCE_DEPRECATION_WARNING".to_string(),
            "1".to_string(),
        ),
        ("VHS_RS".to_string(), "1".to_string()),
    ]
}

pub(crate) fn shell_argv(shell: &str) -> Vec<String> {
    match shell {
        "bash" => vec![
            "bash".into(),
            "--noprofile".into(),
            "--norc".into(),
            "-i".into(),
        ],
        "sh" => vec!["sh".into(), "-i".into()],
        "zsh" => vec!["zsh".into(), "-f".into(), "-i".into()],
        "fish" => vec!["fish".into(), "--no-config".into(), "-i".into()],
        custom => custom.split_whitespace().map(String::from).collect(),
    }
}

/// Fails early, before a tape runs, when an output needs a missing ffmpeg.
pub(crate) fn require_ffmpeg(ext: &str) -> Result<(), String> {
    if video::needs_ffmpeg(ext) && which("ffmpeg", None).is_none() {
        return Err(format!(
            "{ext} output needs ffmpeg, which is not on PATH; install it or use .gif"
        ));
    }
    Ok(())
}

pub(crate) fn warn_missing_font(renderer: &Renderer, quiet: bool) {
    if let Some(name) = renderer.missing_font_family()
        && !quiet
    {
        eprintln!(
            "vhs-rs: warning: font {name:?} is not installed; using the built-in JetBrains Mono"
        );
    }
}

/// `Require`: searches the PATH the child will actually see, where an earlier
/// `Env PATH` overrides the inherited one.
pub(crate) fn check_require(bin: &str, spawn_env: &[(String, String)]) -> Result<(), String> {
    let path = spawn_env.iter().rev().find(|(k, _)| k == "PATH");
    match which(bin, path.map(|(_, v)| v.as_str())) {
        Some(_) => Ok(()),
        None => Err(format!("Require: {bin} not found in PATH")),
    }
}

/// Finds `bin` on `env_path` (the child's `Env PATH` override) or the
/// inherited PATH. Only executable regular files count — a data file that
/// happens to share the binary's name must not satisfy `Require`.
fn which(bin: &str, env_path: Option<&str>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = env_path
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(bin))
        .find(|p| {
            p.is_file()
                && p.metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        })
}

fn io_fail(e: std::io::Error) -> StepFailure {
    StepFailure::runtime(format!("PTY I/O error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn prompt_wait_does_not_match_screen_from_before_input() {
        let mut session = Session::spawn(
            &[
                "sh".into(),
                "-c".into(),
                "stty -echo; printf '> '; read line; sleep 0.1; printf 'processed\\n> '; read line"
                    .into(),
            ],
            &[],
            40,
            5,
        )
        .unwrap();
        let prompt = Regex::new(">$").unwrap();
        assert_eq!(
            wait_for(
                &mut session,
                Scope::Line,
                &prompt,
                Duration::from_secs(2),
                false
            )
            .await
            .unwrap(),
            WaitOutcome::Matched
        );
        session.write(b"\n").await.unwrap();
        assert!(session.input_pending());
        assert_eq!(
            wait_for(
                &mut session,
                Scope::Line,
                &prompt,
                Duration::from_secs(2),
                true
            )
            .await
            .unwrap(),
            WaitOutcome::Matched
        );
        assert!(session.term().text().contains("processed"));
        session.shutdown().await.unwrap();
    }
}
