//! `vhs-rs render`: turn a recorded timeline (`.jsonl` native, `.cast`
//! asciicast v2/v3) into artifacts without executing anything.
//!
//! The recorded **grid** is authoritative: the emulator is sized from the
//! header's cols × rows and the canvas derives from the grid
//! ([`Renderer::for_grid`]). Recorded pixel dimensions are metadata — a
//! font-metrics change across vhs_rs versions may change output dimensions,
//! never content.
//!
//! Retiming: `Hide`→`Show` spans are always cut to zero (VHS semantics),
//! `--idle-limit` caps silent gaps, `--speed` divides delays. Transforms
//! apply to every requested output, `.cast` conversions included.

use std::path::Path;
use std::time::Duration;

use crate::cli::parse_timeout;
use crate::encode::{cast, png, txt};
use crate::error::ExitKind;
use crate::evaluator::{require_ffmpeg, warn_missing_font};
use crate::redact::RedactArgs;
use crate::render::{RenderOptions, Renderer};
use crate::replay::{self, ReplaySpec};
use crate::snapshot::{SessionEvent, SessionEventKind};
use crate::term::Term;
use crate::theme;
use crate::timeline::{self, Timeline, TimelineHeader, read_timeline};

const OUTPUT_FORMATS: &str = ".gif, .mp4, .webm, .png, .txt, .cast, or a frames/ directory";

/// `vhs-rs render`'s command line.
#[derive(Debug, clap::Args)]
pub struct RenderRequest {
    /// Recorded timeline: a vhs-rs .jsonl or an asciicast .cast (v2/v3)
    pub input: String,

    /// Output path, repeatable; the extension picks the format
    /// (.gif, .mp4, .webm, .png, .txt, .cast; a trailing / writes PNG frames).
    /// Video needs ffmpeg
    #[arg(short, long = "output", value_name = "PATH", required = true)]
    pub outputs: Vec<String>,

    /// Theme override: builtin name or inline JSON (mutes recorded mid-run
    /// theme changes)
    #[arg(long)]
    pub theme: Option<String>,

    /// Cap silent gaps between events (e.g. 2s) — agent thinking pauses
    /// stop being GIF freeze-frames
    #[arg(long, value_parser = parse_timeout, value_name = "DURATION")]
    pub idle_limit: Option<Duration>,

    /// Playback speed multiplier (delays divided by this)
    #[arg(long)]
    pub speed: Option<f64>,

    /// GIF frame-rate cap (max 50)
    #[arg(long)]
    pub framerate: Option<f64>,

    /// Font size override (the canvas re-derives from the recorded grid)
    #[arg(long)]
    pub font_size: Option<f32>,

    #[command(flatten)]
    pub redact: RedactArgs,

    /// Suppress warnings and progress output (errors are still printed)
    #[arg(long)]
    pub quiet: bool,
}

/// Runs the render; returns the process exit code (0 success, 2 bad
/// input/usage, 4 output write failure).
pub fn render(req: &RenderRequest) -> i32 {
    // Validate the request before doing any work.
    let redactor = match req.redact.load() {
        Ok(redactor) => redactor,
        Err(msg) => {
            eprintln!("vhs-rs: {msg}");
            return ExitKind::Parse as i32;
        }
    };
    for out in &req.outputs {
        if let Err((kind, msg)) = check_output(out) {
            eprintln!("vhs-rs: {msg}");
            return kind as i32;
        }
    }
    let theme_override = match &req.theme {
        None => None,
        Some(spec) => match theme::parse(spec) {
            Some(t) => Some(t),
            None => {
                eprintln!("vhs-rs: unknown theme {spec:?} (builtin name or inline JSON)");
                return ExitKind::Parse as i32;
            }
        },
    };

    let mut loaded = match load(&req.input) {
        Ok(l) => l,
        Err(msg) => {
            eprintln!("vhs-rs: {}: {msg}", req.input);
            return ExitKind::Parse as i32;
        }
    };
    if !req.quiet {
        for w in &loaded.warnings {
            eprintln!("vhs-rs: warning: {}: {w}", req.input);
        }
    }

    let (cols, rows) = (loaded.header.cols, loaded.header.rows);
    loaded.events = redactor.events(loaded.events, cols, rows);
    loaded.header.shell = redactor.text(&loaded.header.shell);

    // Apply overrides.
    if let Some(t) = theme_override {
        loaded.header.theme = t;
        loaded.theme_timeline.clear();
    }
    if let Some(fs) = req.font_size
        && fs > 0.0
    {
        loaded.header.render.font_size = fs;
    }
    if let Some(s) = req.speed
        && s > 0.0
    {
        loaded.header.playback_speed = s;
    }
    if let Some(f) = req.framerate
        && f > 0.0
    {
        loaded.header.max_fps = f.min(50.0);
    }

    // Retime: hidden spans always cut; idle gaps capped on request.
    let mut events = timeline::collapse_hidden(&loaded.events);
    if let Some(limit) = req.idle_limit {
        events = timeline::cap_idle(&events, limit);
    }

    write_outputs(&loaded, &events, &req.outputs, req.quiet) as i32
}

/// Rejects unknown formats, and video when ffmpeg is missing.
pub(crate) fn check_output(out: &str) -> Result<(), (ExitKind, String)> {
    if !matches!(
        extension(out),
        ".gif" | ".mp4" | ".webm" | "/" | ".png" | ".txt" | ".cast"
    ) {
        return Err((
            ExitKind::Parse,
            format!("unsupported output {out}: expected one of {OUTPUT_FORMATS}"),
        ));
    }
    require_ffmpeg(extension(out)).map_err(|msg| (ExitKind::Runtime, msg))
}

/// Encodes already retimed `events` to every output.
pub(crate) fn write_outputs(
    timeline: &Timeline,
    events: &[SessionEvent],
    outputs: &[String],
    quiet: bool,
) -> ExitKind {
    let header = &timeline.header;
    let mut renderer = Renderer::for_grid(
        header.render.clone(),
        header.theme.clone(),
        header.cols,
        header.rows,
    );

    warn_missing_font(&renderer, quiet);

    // The theme in effect at the end of the timeline (final frames).
    let final_theme = timeline
        .theme_timeline
        .last()
        .map_or(&header.theme, |(_, t)| t);
    let mut exit = ExitKind::Success;
    for out in outputs {
        let path = Path::new(out);
        let result = match extension(out) {
            ext @ (".gif" | ".mp4" | ".webm" | "/") => {
                let spec = ReplaySpec {
                    max_fps: header.max_fps,
                    playback_speed: header.playback_speed,
                    loop_offset: header.loop_offset,
                    cursor_blink: header.cursor_blink,
                    initial_theme: header.theme.clone(),
                    theme_timeline: timeline.theme_timeline.clone(),
                };
                let size = (header.cols, header.rows);
                if ext == ".gif" {
                    replay::encode_gif(path, &spec, &mut renderer, events, size)
                } else {
                    replay::encode_video(out, &spec, &mut renderer, events, size)
                }
            }
            ".png" => {
                let term = final_screen(events, header.cols, header.rows);
                renderer.set_theme(final_theme.clone());
                png::write_png(path, renderer.render(&term.snapshot()))
            }
            ".txt" => {
                let term = final_screen(events, header.cols, header.rows);
                txt::write_capture(path, &term.text())
            }
            ".cast" => cast::write_cast(
                path,
                &cast::CastMeta {
                    cols: header.cols,
                    rows: header.rows,
                    command: Some(header.shell.clone()).filter(|s| !s.is_empty()),
                    title: None,
                    env: vec![("TERM".into(), "xterm-256color".into())],
                },
                events,
            ),
            _ => unreachable!("outputs validated above"),
        };
        match result {
            Ok(()) => {
                if !quiet {
                    eprintln!("  wrote {out}");
                }
            }
            Err(e) => {
                eprintln!("vhs-rs: failed to write {out}: {e}");
                exit = ExitKind::Runtime;
            }
        }
    }

    exit
}

/// Feeds the (retimed) events through a fresh emulator and returns the final
/// screen.
fn final_screen(events: &[SessionEvent], cols: usize, rows: usize) -> Term {
    let mut term = Term::new(cols, rows);
    for ev in events {
        match &ev.kind {
            SessionEventKind::Output(s) => term.feed(s),
            SessionEventKind::Resize(c, r) => term.resize(*c, *r),
            SessionEventKind::Visibility(_) | SessionEventKind::Exit => {}
        }
    }
    term
}

/// The extension including its dot, or `/` for a directory.
fn extension(path: &str) -> &str {
    if path.ends_with('/') {
        return "/";
    }
    path.rfind('.').map_or("", |i| &path[i..])
}

/// Loads either input format into the normalized shape. `.cast` files carry
/// no style metadata, so they get vhs_rs defaults (override with `--theme`
/// etc.).
fn load(input: &str) -> Result<Timeline, String> {
    match extension(input) {
        ".jsonl" => read_timeline(Path::new(input)).map_err(|e| e.to_string()),
        ".cast" => {
            let c = cast::read_cast(Path::new(input)).map_err(|e| e.to_string())?;
            let (theme, render) = (theme::default_theme(), RenderOptions::default());
            Ok(Timeline {
                header: TimelineHeader::plain(c.cols, c.rows, theme, render),
                events: c.events,
                theme_timeline: Vec::new(),
                markers: Vec::new(),
                warnings: c.warnings,
            })
        }
        other => Err(format!(
            "unsupported input format {other:?}: expected .jsonl or .cast"
        )),
    }
}
