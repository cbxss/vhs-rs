//! `vhs-rs record`: use a terminal by hand, get a GIF.
//!
//! The recorded shell runs on its own fixed-size PTY, and its emulated screen
//! is drawn into the user's terminal, so what they see is what the GIF shows
//! whatever size their window is. Commands run once; the GIF is made from the
//! captured output. Keystrokes are passed on and never stored, apart from the
//! command line being typed (to recognize the closing `exit`).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{self, IsTerminal as _, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use nix::libc;
use nix::sys::termios::{self, SetArg, Termios};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::cli::parse_timeout;
use crate::cmd_render;
use crate::error::ExitKind;
use crate::evaluator::{shell_argv, terminal_env};
use crate::redact::{RedactArgs, Redactor};
use crate::render::{BarStyle, MarginFill, RenderOptions};
use crate::repl::wait_deadline;
use crate::session::Session;
use crate::snapshot::{Cell, Color, GridSnapshot, SessionEvent, SessionEventKind};
use crate::theme::{self, Rgb, Theme};
use crate::timeline::{self, Timeline, TimelineHeader, TimelineWriter};

/// Redraw at most this often.
const FRAME: Duration = Duration::from_millis(16);
/// How long the last screen stays up before the GIF loops.
const END_HOLD: Duration = Duration::from_secs(2);
const MIN_SIZE: (usize, usize) = (20, 5);

/// `vhs-rs record`'s command line.
#[derive(Debug, clap::Args)]
pub struct RecordRequest {
    /// File to write; the extension picks the format (.gif, .mp4, .webm, .cast,
    /// ...). An existing file is replaced. Video needs ffmpeg
    #[arg(default_value = "demo.gif")]
    pub output: String,

    /// Width in characters (at most your window's)
    #[arg(long, default_value_t = 80)]
    pub columns: usize,

    /// Height in lines (at most your window's)
    #[arg(long, default_value_t = 24)]
    pub rows: usize,

    /// Colors: builtin theme name or inline JSON
    #[arg(long, default_value = "Catppuccin Mocha")]
    pub theme: String,

    /// Shorten pauses longer than this
    #[arg(long, value_parser = parse_timeout, value_name = "DURATION", default_value = "2s")]
    pub idle_limit: Duration,

    /// Use your own shell setup and prompt instead of a plain one
    #[arg(long)]
    pub my_shell: bool,

    /// Also keep the recording as a .jsonl, to restyle later with `render`.
    /// It holds everything that was on screen, so check it before sharing
    #[arg(long, value_name = "PATH")]
    pub save: Option<String>,

    #[command(flatten)]
    pub redact: RedactArgs,

    /// Record this program instead of a shell: `vhs-rs record -- htop`
    #[arg(last = true)]
    pub command: Vec<String>,
}

/// Runs a recording; returns the process exit code.
pub fn record(req: &RecordRequest) -> i32 {
    let redactor = match req.redact.load() {
        Ok(redactor) => redactor,
        Err(msg) => {
            eprintln!("vhs-rs: {msg}");
            return ExitKind::Parse as i32;
        }
    };
    let (theme, size) = match prepare(req) {
        Ok(ready) => ready,
        Err((kind, msg)) => {
            eprintln!("vhs-rs: {msg}");
            return kind as i32;
        }
    };
    let events = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .and_then(|rt| rt.block_on(capture(req, &theme, size, &redactor)));
    match events {
        Ok(events) => finish(req, theme, size, &events, &redactor),
        Err(e) => {
            eprintln!("vhs-rs: recording failed: {e}");
            ExitKind::Runtime as i32
        }
    }
}

/// Checks everything that could spoil the recording, before it starts.
fn prepare(req: &RecordRequest) -> Result<(Theme, (usize, usize)), (ExitKind, String)> {
    let usage = |msg: String| (ExitKind::Parse, msg);
    cmd_render::check_output(&req.output)?;
    if let Some(save) = &req.save
        && !save.ends_with(".jsonl")
    {
        return Err(usage(format!("--save {save}: the name must end in .jsonl")));
    }
    let theme =
        theme::parse(&req.theme).ok_or_else(|| usage(format!("unknown theme {:?}", req.theme)))?;
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(usage(
            "record needs an interactive terminal; use a tape to record from a script".into(),
        ));
    }
    // One line is kept for the status bar.
    let (cols, rows) = window_size();
    let size = (req.columns.min(cols), req.rows.min(rows.saturating_sub(1)));
    if size.0 < MIN_SIZE.0 || size.1 < MIN_SIZE.1 {
        return Err(usage(format!(
            "this terminal is too small to record in ({cols}x{rows})"
        )));
    }
    Ok((theme, size))
}

async fn capture(
    req: &RecordRequest,
    theme: &Theme,
    (cols, rows): (usize, usize),
    redactor: &Redactor,
) -> io::Result<Vec<SessionEvent>> {
    let login = std::env::var("SHELL").unwrap_or_else(|_| "bash".into());
    let (argv, env) = if !req.command.is_empty() {
        (req.command.clone(), terminal_env(&req.command))
    } else if req.my_shell {
        (
            vec![login, "-i".into()],
            vec![("TERM".into(), "xterm-256color".into())],
        )
    } else {
        let name = login.rsplit('/').next().unwrap_or_default();
        let known = ["bash", "zsh", "fish", "sh"].contains(&name);
        let argv = shell_argv(if known { name } else { "bash" });
        let env = terminal_env(&argv);
        (argv, env)
    };

    let mut session = Session::spawn(&argv, &env, cols, rows)?;
    session.set_theme(theme.clone());
    session.set_redactor(redactor.clone());
    let mut resized = signal(SignalKind::window_change())?;
    let mut terminated = signal(SignalKind::terminate())?;
    let mut hung_up = signal(SignalKind::hangup())?;
    let mut line = TypedLine::default();
    let hint = if req.command.is_empty() {
        "type exit to finish"
    } else {
        "quit the program to finish"
    };
    let mut screen = Screen::enter(format!("● Recording {} · {hint}", req.output))?;
    let mut input = read_stdin();
    let mut input_open = true;
    let mut next_draw = Some(Instant::now());

    while !session.exited() {
        tokio::select! {
            bytes = input.recv(), if input_open => match bytes {
                Some(bytes) => {
                    line.push(&bytes, session.elapsed());
                    session.write_input(&bytes).await?;
                }
                None => input_open = false,
            },
            changed = session.wait_change(Duration::from_secs(3600)) => {
                if changed? && next_draw.is_none() {
                    next_draw = Some(screen.last_draw + FRAME);
                }
            }
            () = wait_deadline(next_draw) => {
                next_draw = None;
                screen.draw(&session.term().snapshot(), session.input_modes())?;
            }
            _ = resized.recv() => {
                screen.drawn = None;
                next_draw = Some(Instant::now());
            }
            _ = terminated.recv() => break,
            _ = hung_up.recv() => break,
        }
    }
    drop(screen);
    let _ = session.shutdown().await;

    let end = if req.command.is_empty() {
        line.exit
    } else {
        None
    };
    Ok(trim(session.events(), end, req.idle_limit))
}

/// A plain thread: making the shared terminal nonblocking would affect the
/// user's shell after we exit.
fn read_stdin() -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel(64);
    std::thread::spawn(move || {
        let mut buf = [0; 1024];
        while let Ok(n @ 1..) = io::stdin().read(&mut buf) {
            if tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    rx
}

/// Writes the GIF, and the recording when asked to (or when the GIF fails:
/// the session can't be repeated).
fn finish(
    req: &RecordRequest,
    theme: Theme,
    (cols, rows): (usize, usize),
    events: &[SessionEvent],
    redactor: &Redactor,
) -> i32 {
    let render = style(&theme);
    let mut header = TimelineHeader::plain(cols, rows, theme, render);
    header.shell = redactor.text(&std::env::var("SHELL").unwrap_or_default());
    let mut code = ExitKind::Success as i32;
    if let Some(path) = &req.save {
        match save(path, &header, events) {
            Ok(()) => eprintln!(
                "  wrote {path} (holds everything that was on screen; check it before sharing)"
            ),
            Err(e) => {
                eprintln!("vhs-rs: failed to write {path}: {e}");
                code = ExitKind::Runtime as i32;
            }
        }
    }

    // The shell stays out of a .cast: it may not be what was recorded.
    let timeline = Timeline {
        header: TimelineHeader {
            shell: String::new(),
            ..header.clone()
        },
        events: Vec::new(),
        theme_timeline: Vec::new(),
        markers: Vec::new(),
        warnings: Vec::new(),
    };
    let rendered =
        cmd_render::write_outputs(&timeline, events, std::slice::from_ref(&req.output), false);
    if rendered == ExitKind::Success {
        return code;
    }
    if req.save.is_none() {
        let rescue = format!("{}.jsonl", req.output.trim_end_matches('/'));
        if !Path::new(&rescue).exists() && save(&rescue, &header, events).is_ok() {
            eprintln!("vhs-rs: kept the recording; try: vhs-rs render {rescue} -o demo.gif");
        }
    }
    rendered as i32
}

/// Readable by the owner only: a recording can contain secrets that are not
/// visible in the GIF.
fn save(path: &str, header: &TimelineHeader, events: &[SessionEvent]) -> io::Result<()> {
    let mut writer = TimelineWriter::create(Path::new(path), header)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    writer.sync(events)
}

fn style(theme: &Theme) -> RenderOptions {
    let Rgb(r, g, b) = theme.background;
    let dark = u32::from(r) + u32::from(g) + u32::from(b) < 384;
    let far = if dark {
        Rgb(255, 255, 255)
    } else {
        Rgb(0, 0, 0)
    };
    RenderOptions {
        padding: 24,
        margin: 24,
        margin_fill: MarginFill::Color(theme.background.lerp(theme.blue, 0.45).lerp(far, 0.1)),
        window_bar: Some(BarStyle::Colorful),
        window_bar_size: 40,
        border_radius: 12,
        ..RenderOptions::default()
    }
}

/// Drops everything from `end` on, shortens pauses, and holds the last screen.
fn trim(events: &[SessionEvent], end: Option<Duration>, idle: Duration) -> Vec<SessionEvent> {
    let kept: Vec<_> = events
        .iter()
        .filter(|e| e.kind != SessionEventKind::Exit && end.is_none_or(|end| e.time < end))
        .cloned()
        .collect();
    let mut out = timeline::cap_idle(&kept, idle);
    let last = out.last().map_or(Duration::ZERO, |e| e.time);
    out.push(SessionEvent {
        time: last + END_HOLD,
        kind: SessionEventKind::Exit,
    });
    out
}

/// The command line being typed, followed only closely enough to notice that
/// the session was ended with `exit` or Ctrl+D and when that began.
#[derive(Debug, Default)]
struct TypedLine {
    keys: Vec<(u8, Duration)>,
    /// When the last submitted line began, if it was a request to exit.
    exit: Option<Duration>,
}

impl TypedLine {
    fn push(&mut self, bytes: &[u8], now: Duration) {
        for &b in bytes {
            self.exit = None;
            match b {
                b'\r' | b'\n' | 0x04 => {
                    let start = self.keys.first().map_or(now, |k| k.1);
                    let text: Vec<u8> = self.keys.drain(..).map(|k| k.0).collect();
                    self.exit = match text.trim_ascii() {
                        // Ctrl+D also leaves other programs, reached by keys
                        // that aren't part of a command line.
                        _ if b == 0x04 => Some(now),
                        b"exit" | b"logout" => Some(start),
                        _ => None,
                    };
                }
                0x7f | 0x08 => {
                    self.keys.pop();
                }
                0x03 | 0x15 => self.keys.clear(),
                _ if self.keys.len() < 256 => self.keys.push((b, now)),
                _ => {}
            }
        }
    }
}

// ---- Drawing into the user's terminal -------------------------------------------

/// The window's (columns, rows).
fn window_size() -> (usize, usize) {
    let mut ws = unsafe { std::mem::zeroed::<libc::winsize>() };
    let ok = unsafe { libc::ioctl(io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 {
        (ws.ws_col.into(), ws.ws_row.into())
    } else {
        (80, 25)
    }
}

/// The user's terminal in raw mode on its alternate screen, restored on drop.
struct Screen {
    saved: Termios,
    status: String,
    drawn: Option<GridSnapshot>,
    modes: BTreeSet<u16>,
    last_draw: Instant,
}

impl Screen {
    fn enter(status: String) -> io::Result<Self> {
        let saved = termios::tcgetattr(io::stdin())?;
        let mut raw = saved.clone();
        termios::cfmakeraw(&mut raw);
        termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &raw)?;
        let screen = Self {
            saved,
            status,
            drawn: None,
            modes: BTreeSet::new(),
            last_draw: Instant::now(),
        };
        // Alternate screen; no line wrapping, so a full last column can't
        // disturb the next row.
        write_out("\x1b[?1049h\x1b[?7l\x1b[2J")?;
        Ok(screen)
    }

    /// Draws the rows that changed, and mirrors the input modes (arrow key
    /// encoding, mouse, paste) that decide what the terminal sends.
    fn draw(&mut self, snap: &GridSnapshot, modes: &BTreeSet<u16>) -> io::Result<()> {
        let mut out = String::from("\x1b[?2026h\x1b[?25l");
        for mode in self.modes.symmetric_difference(modes) {
            let set = if modes.contains(mode) { 'h' } else { 'l' };
            let _ = write!(out, "\x1b[?{mode}{set}");
        }
        self.modes.clone_from(modes);

        let (cols, rows) = window_size();
        if self.drawn.is_none() {
            out.push_str("\x1b[0m\x1b[2J");
            if rows > snap.rows {
                let status: String = self.status.chars().take(cols).collect();
                let _ = write!(out, "\x1b[{};1H\x1b[7m{status}\x1b[0m", snap.rows + 1);
            }
        }
        for row in 0..snap.rows.min(rows) {
            let cells = &snap.cells[row * snap.cols..][..snap.cols];
            let same = self
                .drawn
                .as_ref()
                .is_some_and(|d| d.cells[row * snap.cols..][..snap.cols] == *cells);
            if !same {
                draw_row(&mut out, row, cells, cols);
            }
        }
        let cursor = snap.cursor;
        if cursor.visible && cursor.row < rows {
            let col = (cursor.col + 1).min(snap.cols).min(cols);
            let _ = write!(out, "\x1b[{};{col}H\x1b[?25h", cursor.row + 1);
        }
        out.push_str("\x1b[?2026l");
        self.drawn = Some(snap.clone());
        self.last_draw = Instant::now();
        write_out(&out)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let mut out = String::new();
        for mode in &self.modes {
            let _ = write!(out, "\x1b[?{mode}l");
        }
        out.push_str("\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l");
        let _ = write_out(&out);
        let _ = termios::tcsetattr(io::stdin(), SetArg::TCSAFLUSH, &self.saved);
    }
}

fn write_out(s: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(s.as_bytes())?;
    stdout.flush()
}

/// Draws `cells` on `row`, whatever was there before.
pub(crate) fn draw_row(out: &mut String, row: usize, cells: &[Cell], max_cols: usize) {
    let _ = write!(out, "\x1b[{};1H\x1b[0m", row + 1);
    let plain = Cell::default();
    let style = |c: &Cell| (c.fg, c.bg, c.attrs);
    let mut current = style(&plain);
    // Terminals disagree on how wide some characters are, so the column is
    // set again after each one that isn't plain ASCII.
    let mut reposition = false;
    for (col, cell) in cells.iter().enumerate() {
        if cell.width == 0 {
            continue;
        }
        if col + usize::from(cell.width) > max_cols {
            break;
        }
        if reposition {
            let _ = write!(out, "\x1b[{}G", col + 1);
        }
        reposition = !cell.ch.is_ascii();
        if style(cell) != current {
            current = style(cell);
            out.push_str("\x1b[0");
            let a = cell.attrs;
            for (on, code) in [
                (a.bold, 1),
                (a.faint, 2),
                (a.italic, 3),
                (a.underline, 4),
                (a.blink, 5),
                (a.inverse, 7),
                (a.strikethrough, 9),
            ] {
                if on {
                    let _ = write!(out, ";{code}");
                }
            }
            for (color, base) in [(cell.fg, 38), (cell.bg, 48)] {
                let _ = match color {
                    None => Ok(()),
                    Some(Color::Indexed(i)) => write!(out, ";{base};5;{i}"),
                    Some(Color::Rgb(r, g, b)) => write!(out, ";{base};2;{r};{g};{b}"),
                };
            }
            out.push('m');
        }
        out.push(cell.ch);
    }
    out.push_str("\x1b[0m");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Types one byte every 10 ms, starting at 10.
    fn typed(keys: &[u8]) -> Option<Duration> {
        let mut line = TypedLine::default();
        for (i, b) in keys.iter().enumerate() {
            line.push(&[*b], ms(10 * (i as u64 + 1)));
        }
        line.exit
    }

    #[test]
    fn finds_where_the_closing_exit_began() {
        assert_eq!(typed(b"ls\rexit\r"), Some(ms(40)));
        assert_eq!(typed(b"ls\rexu\x7fit\r"), Some(ms(40)));
        assert_eq!(typed(b"ls\r\x04"), Some(ms(40)));
        // Keys pressed in a program, then Ctrl+D at the prompt.
        assert_eq!(typed(b"top\rq\x04"), Some(ms(60)));
        assert_eq!(typed(b"echo exit\r"), None);
        assert_eq!(typed(b"exit\rls\r"), None);
    }

    #[test]
    fn trims_and_holds() {
        let out = |t, s: &str| SessionEvent {
            time: ms(t),
            kind: SessionEventKind::Output(s.into()),
        };
        let exit = |t| SessionEvent {
            time: ms(t),
            kind: SessionEventKind::Exit,
        };
        let events = [out(10, "a"), out(9010, "b"), out(9100, "exit"), exit(9200)];
        assert_eq!(
            trim(&events, Some(ms(9100)), ms(1000)),
            [out(10, "a"), out(1010, "b"), exit(3010)]
        );
        assert_eq!(trim(&events, None, ms(1000)).last(), Some(&exit(3100)));
    }

    #[test]
    fn rows_draw_the_same_in_another_terminal() {
        use crate::term::Term;
        let mut inner = Term::new(20, 2);
        inner.feed(
            "a\x1b[1;31mred\x1b[0m 日本 🚀\x1b[48;2;1;2;3m x\r\n\x1b[7;4mlast column is full\u{e9}",
        );
        let want = inner.snapshot();
        let mut outer = Term::new(30, 2);
        let mut out = String::from("\x1b[?7l");
        for row in 0..2 {
            draw_row(&mut out, row, &want.cells[row * 20..][..20], 30);
        }
        outer.feed(&out);
        let got = outer.snapshot();
        for row in 0..2 {
            for col in 0..20 {
                assert_eq!(got.cell(col, row), want.cell(col, row), "{col},{row}");
            }
        }
    }
}
