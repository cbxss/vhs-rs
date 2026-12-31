//! Live session: PTY + terminal model + timestamped event log.
//!
//! # Concurrency model (single-task pull)
//!
//! There is no background reader task. The evaluator owns the [`Session`]
//! and pulls output itself:
//!
//! - [`Session::drain`] — synchronously consume everything currently
//!   buffered in the PTY without blocking (nonblocking reads until
//!   `WouldBlock`, or [`DRAIN_LIMIT`] if the child never stops printing).
//! - [`Session::wait_change`] — await the next output chunk (or child EOF)
//!   with a deadline; this powers event-driven `Wait` with zero polling.
//!
//! Because all reads happen on the evaluator's task there are no locks.

use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, Instant};

use crate::output::{CommandOutput, Position};
use crate::pty::{ExitStatus, Pty};
use crate::redact::{Painter, Redactor};
use crate::resolve::Scope;
use crate::respond::{self, Scanner};
use crate::snapshot::{GridSnapshot, SessionEvent, SessionEventKind};
use crate::term::Term;
use crate::theme::Theme;

/// Boundary-safe incremental UTF-8 decoder (ported from asciinema's
/// `src/util.rs`). Feeding byte chunks yields valid `String`s, holding back
/// incomplete trailing sequences until the next chunk completes them.
/// Invalid bytes decode to U+FFFD.
#[derive(Debug, Default)]
pub struct Utf8Decoder(Vec<u8>);

impl Utf8Decoder {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn feed(&mut self, input: &[u8]) -> String {
        let mut output = String::new();
        self.0.extend_from_slice(input);

        while !self.0.is_empty() {
            match std::str::from_utf8(&self.0) {
                Ok(valid_str) => {
                    output.push_str(valid_str);
                    self.0.clear();
                    break;
                }

                Err(e) => {
                    let n = e.valid_up_to();
                    output.push_str(&String::from_utf8_lossy(&self.0[..n]));
                    self.0.drain(..n);

                    match e.error_len() {
                        Some(len) => {
                            self.0.drain(..len);
                            output.push('\u{fffd}');
                        }

                        None => break, // incomplete sequence: hold back
                    }
                }
            }
        }

        output
    }
}

const READ_BUF_SIZE: usize = 64 * 1024;

/// The most one [`Session::drain`] reads. A child that prints nonstop refills
/// the PTY as fast as it is read, so "until empty" might never come. This is
/// more than a PTY holds, so everything printed before the call is still read.
const DRAIN_LIMIT: usize = 128 * 1024;

/// A running child on a PTY, mirrored into an offscreen terminal, with a
/// timestamped event log for later replay (GIF frames, `.cast` output).
#[derive(Debug)]
pub struct Session {
    pty: Pty,
    term: Term,
    events: Vec<SessionEvent>,
    start: Instant,
    decoder: Utf8Decoder,
    queries: Scanner,
    input_modes: BTreeSet<u16>,
    theme: Theme,
    redactor: Redactor,
    /// Present when there is something to redact.
    painter: Option<Painter>,
    exited: bool,
    input_pending: bool,
    output: CommandOutput,
    /// The real output, for [`Scope::Output`] checks while `events` is
    /// redacted. Empty otherwise; never written anywhere.
    raw: Vec<SessionEvent>,
}

impl Session {
    /// Spawns `command` on a fresh `cols × rows` PTY with `env` applied.
    /// Must be called within a tokio runtime.
    ///
    /// # Errors
    /// Returns any error from [`Pty::spawn`] (forkpty or reactor
    /// registration).
    pub fn spawn(
        command: &[String],
        env: &[(String, String)],
        cols: usize,
        rows: usize,
    ) -> io::Result<Self> {
        let pty = Pty::spawn(command, env, (cols as u16, rows as u16))?;

        Ok(Self {
            pty,
            term: Term::new(cols, rows),
            events: Vec::new(),
            start: Instant::now(),
            decoder: Utf8Decoder::new(),
            queries: Scanner::default(),
            input_modes: BTreeSet::new(),
            theme: crate::theme::default_theme(),
            redactor: Redactor::default(),
            painter: None,
            exited: false,
            input_pending: false,
            output: CommandOutput::new(),
            raw: Vec::new(),
        })
    }

    /// Sets the colors reported to programs that ask for them.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Masks strings in [`screen`](Self::screen) and in the event log, which
    /// then holds repaints of the masked screen instead of the raw output.
    /// Call it before reading any output.
    pub fn set_redactor(&mut self, redactor: Redactor) {
        let (cols, rows) = self.term.size();
        self.painter = (!redactor.is_empty()).then(|| Painter::new(redactor.clone(), cols, rows));
        self.redactor = redactor;
    }

    /// Consumes everything currently readable from the PTY without blocking,
    /// up to [`DRAIN_LIMIT`].
    /// Returns `true` if any state changed (output fed or EOF observed).
    ///
    /// # Errors
    /// Returns any PTY read error other than `WouldBlock` (which ends the
    /// drain normally).
    pub fn drain(&mut self) -> io::Result<bool> {
        let mut buf = [0u8; READ_BUF_SIZE];
        let mut changed = false;
        let mut total = 0;

        while !self.exited && total < DRAIN_LIMIT {
            match self.pty.try_read(&mut buf) {
                Ok(0) => {
                    self.note_exit();
                    changed = true;
                    break;
                }
                Ok(n) => {
                    self.ingest(&buf[..n]);
                    total += n;
                    changed = true;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }

        Ok(changed)
    }

    /// Awaits the next output chunk (or child EOF), up to `deadline`.
    /// Returns `true` if state changed, `false` on timeout or if the child
    /// has already exited. Callers typically follow up with [`drain`] to
    /// slurp everything else that arrived, then re-check their predicate.
    ///
    /// [`drain`]: Session::drain
    ///
    /// # Errors
    /// Returns any PTY read error.
    pub async fn wait_change(&mut self, deadline: Duration) -> io::Result<bool> {
        if self.exited {
            return Ok(false);
        }

        // With output always ready, a loop over this would never return to the
        // runtime, and neither `--timeout` nor a signal could end the run.
        tokio::task::yield_now().await;

        let mut buf = [0u8; READ_BUF_SIZE];

        match tokio::time::timeout(deadline, self.pty.read(&mut buf)).await {
            Err(_elapsed) => Ok(false),
            Ok(Ok(0)) => {
                self.note_exit();
                Ok(true)
            }
            Ok(Ok(n)) => {
                self.ingest(&buf[..n]);
                Ok(true)
            }
            Ok(Err(e)) => Err(e),
        }
    }

    /// Writes raw bytes (keystrokes) to the child's input.
    ///
    /// # Errors
    /// Returns any write error on the PTY master.
    pub async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        // Separate output that predates this input from its eventual response.
        // At zero typing speed the evaluator may otherwise observe an old
        // prompt immediately after sending Enter and declare the command done.
        self.drain()?;
        tokio::task::yield_now().await; // as in `wait_change`
        if !bytes.is_empty() {
            self.input_pending = true;
        }
        self.output.input(bytes);
        self.pty.write_all(bytes).await
    }

    /// Passes a person's keystrokes to the child. Unlike [`write`](Self::write)
    /// this doesn't read output first, so it can't get stuck behind a program
    /// that never stops printing.
    ///
    /// # Errors
    /// Returns any write error on the PTY master.
    pub(crate) async fn write_input(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.pty.write_all(bytes).await
    }

    /// The private modes the child has enabled that change what a terminal
    /// sends it: cursor keys, mouse, focus and bracketed paste.
    pub(crate) const fn input_modes(&self) -> &BTreeSet<u16> {
        &self.input_modes
    }

    pub(crate) fn input_pending(&self) -> bool {
        self.input_pending
    }

    /// Resizes both the PTY (child sees SIGWINCH) and the screen model, and
    /// records a Resize event.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.pty.resize(cols as u16, rows as u16);
        self.term.resize(cols, rows);
        let resize = SessionEventKind::Resize(cols, rows);
        if self.painter.is_some() {
            self.raw.push(SessionEvent {
                time: self.start.elapsed(),
                kind: resize.clone(),
            });
        }
        self.push_event(resize);
    }

    /// Records that the child exited (idempotent).
    pub fn note_exit(&mut self) {
        if !self.exited {
            self.exited = true;
            self.push_event(SessionEventKind::Exit);
        }
    }

    /// Records a Hide/Show visibility toggle in the event log.
    pub fn note_visibility(&mut self, visible: bool) {
        self.push_event(SessionEventKind::Visibility(visible));
    }

    /// Whether child EOF has been observed.
    pub fn exited(&self) -> bool {
        self.exited
    }

    /// Why the program could not be started, if it could not.
    pub fn exec_error(&self) -> Option<io::Error> {
        self.pty.exec_error()
    }

    /// The child's exit status, or `None` while it is still running. This can
    /// be known before EOF, when a background process keeps the terminal open.
    ///
    /// # Errors
    /// Returns an error if `waitpid` fails.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.pty.try_wait()
    }

    /// Graceful teardown: drains pending output, then ends (see [`Pty::shutdown`]) and
    /// reaps the child. Records the Exit event.
    ///
    /// # Errors
    /// Returns an error if reaping the child (`waitpid`) fails.
    pub async fn shutdown(&mut self) -> io::Result<Option<ExitStatus>> {
        let _ = self.drain();
        let status = self.pty.shutdown().await?;
        self.note_exit();

        Ok(status)
    }

    /// The visible screen, redacted: what may be stored, reported or drawn.
    pub fn screen(&self) -> GridSnapshot {
        self.redactor.screen(&self.term)
    }

    /// The screen model, never redacted: for matching patterns and encoding
    /// keys. Anything that leaves the process comes from
    /// [`screen`](Self::screen).
    pub fn term(&self) -> &Term {
        &self.term
    }

    /// Treats everything printed from here on as one command's output, for a
    /// child that is the command itself. Call it right after spawning.
    pub(crate) fn track_all_output(&mut self) {
        self.output = CommandOutput::everything(self.term.size());
    }

    /// Whether it is known where commands start, which [`Scope::Output`]
    /// needs: the shell reports it, or the child is the command.
    pub fn marks_commands(&self) -> bool {
        self.output.available()
    }

    /// The text a Wait/Assert with `scope` looks at. `None` for
    /// [`Scope::Output`] while there is no command to look at: none has run,
    /// or a line was just entered and hasn't started yet.
    pub fn scope_text(&mut self, scope: Scope) -> Option<String> {
        match scope {
            Scope::Line => Some(self.term.current_line()),
            Scope::Screen => Some(self.term.text()),
            Scope::Output => self
                .output
                .text(log(&self.painter, &self.raw, &self.events)),
        }
    }

    /// [`scope_text`](Self::scope_text), redacted: for reports and messages.
    pub fn shown_text(&mut self, scope: Scope) -> Option<String> {
        if scope == Scope::Output {
            let log = log(&self.painter, &self.raw, &self.events);
            return self.output.shown(log, &self.redactor);
        }
        let screen = self.screen();
        Some(match scope {
            Scope::Line => screen.line(screen.cursor.row),
            _ => screen.text(),
        })
    }

    /// The recorded event log (replayed at encode time).
    pub fn events(&self) -> &[SessionEvent] {
        &self.events
    }

    /// Time since the session started.
    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// Application cursor keys mode (DECCKM), tracked by the emulator, so
    /// arrows encode correctly for vim/fzf/etc. (see [`crate::keys`]).
    pub fn application_cursor(&self) -> bool {
        self.term.application_cursor()
    }

    /// Decodes a raw chunk, feeds the terminal, and logs the Output event.
    fn ingest(&mut self, bytes: &[u8]) {
        let text = self.decoder.feed(bytes);

        if text.is_empty() {
            return; // held back mid-sequence; nothing changed yet
        }

        // Feed up to each query before answering it: a cursor report must
        // reflect everything printed before the question and nothing after.
        let mut fed = 0;
        for (i, ch) in text.char_indices() {
            let Some(query) = self.queries.push(ch) else {
                continue;
            };
            let end = i + ch.len_utf8();
            self.term.feed(&text[fed..end]);
            fed = end;
            let at = Position {
                event: log(&self.painter, &self.raw, &self.events).len(),
                byte: end,
            };
            self.output
                .observe(&query, at, self.term.cursor(), self.term.size());
            if let Some((modes, on)) = respond::input_modes(&query) {
                for mode in modes {
                    if on {
                        self.input_modes.insert(mode);
                    } else {
                        self.input_modes.remove(&mode);
                    }
                }
                continue;
            }
            let (cursor, (cols, _)) = (self.term.cursor(), self.term.size());
            if let Some(reply) = respond::reply(&query, cursor, cols, &self.theme) {
                // Dropped if the child's input buffer is full or it is gone.
                let _ = self.pty.try_write(reply.as_bytes());
            }
        }
        self.term.feed(&text[fed..]);
        self.input_pending = false;
        let shown = match &mut self.painter {
            Some(painter) => {
                self.raw.push(SessionEvent {
                    time: self.start.elapsed(),
                    kind: SessionEventKind::Output(text),
                });
                painter.paint(&self.term)
            }
            None => Some(text),
        };
        if let Some(shown) = shown {
            self.push_event(SessionEventKind::Output(shown));
        }
    }

    fn push_event(&mut self, kind: SessionEventKind) {
        self.events.push(SessionEvent {
            time: self.start.elapsed(),
            kind,
        });
    }
}

/// The log with the program's real output. Not a method, so that `output` can
/// be borrowed mutably beside it.
fn log<'a>(
    painter: &Option<Painter>,
    raw: &'a [SessionEvent],
    events: &'a [SessionEvent],
) -> &'a [SessionEvent] {
    if painter.is_some() { raw } else { events }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn utf8_decoder_boundaries() {
        let mut decoder = Utf8Decoder::new();

        assert_eq!(decoder.feed(b"czarna "), "czarna ");
        assert_eq!(decoder.feed(&[0xc5, 0xbc, 0xc3]), "\u{17c}");
        assert_eq!(decoder.feed(&[0xb3, 0xc5, 0x82]), "\u{f3}\u{142}");
        assert_eq!(decoder.feed(&[0xc4]), "");
        assert_eq!(decoder.feed(&[0x87, 0x21]), "\u{107}!");
        assert_eq!(decoder.feed(&[0x80]), "\u{fffd}");
        assert_eq!(decoder.feed(&[]), "");
        assert_eq!(decoder.feed(&[0x80, 0x81]), "\u{fffd}\u{fffd}");
        assert_eq!(decoder.feed(&[0x23]), "#");
    }

    #[tokio::test]
    async fn wait_change_and_drain_collect_output() {
        let mut session = Session::spawn(
            &cmd(&["/bin/sh", "-c", "printf 'abc'; sleep 0.2; printf 'def'"]),
            &[],
            80,
            24,
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);

        while !session.term().text().contains("abcdef") {
            assert!(
                Instant::now() < deadline,
                "timed out; screen: {:?}",
                session.term().text()
            );

            session
                .wait_change(Duration::from_millis(250))
                .await
                .unwrap();
            session.drain().unwrap();
        }

        let outputs: Vec<&SessionEvent> = session
            .events()
            .iter()
            .filter(|e| matches!(e.kind, SessionEventKind::Output(_)))
            .collect();

        assert!(outputs.len() >= 2, "got {} output events", outputs.len());
        assert!(
            outputs.windows(2).all(|w| w[0].time <= w[1].time),
            "event times must be monotonic"
        );
        // The 0.2s sleep separates the first and last chunk.
        assert!(outputs.last().unwrap().time > outputs.first().unwrap().time);

        // Replaying the logged output through a fresh Term reproduces the
        // screen (the invariant the encoders rely on).
        let mut replay = Term::new(80, 24);
        for event in session.events() {
            if let SessionEventKind::Output(s) = &event.kind {
                replay.feed(s);
            }
        }
        assert_eq!(replay.text(), session.term().text());

        session.shutdown().await.unwrap();
        assert!(session.exited());
        assert!(
            session
                .events()
                .iter()
                .any(|e| matches!(e.kind, SessionEventKind::Exit))
        );
    }

    /// Bytes logged as output so far.
    fn output_len(session: &Session) -> usize {
        let len = |e: &SessionEvent| match &e.kind {
            SessionEventKind::Output(s) => s.len(),
            _ => 0,
        };
        session.events().iter().map(len).sum()
    }

    #[tokio::test]
    async fn drain_returns_while_the_child_keeps_printing() {
        let mut session = Session::spawn(&cmd(&["yes"]), &[], 80, 24).unwrap();
        // Let the child fill the PTY, so one drain starts with all it can hold.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(session.drain().unwrap());
        assert!(output_len(&session) < DRAIN_LIMIT + READ_BUF_SIZE);
    }

    #[tokio::test]
    async fn drain_limit_is_more_than_a_pty_holds() {
        let mut session = Session::spawn(&cmd(&["yes"]), &[], 80, 24).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Stopped, so whatever is read was already waiting.
        let pid = nix::unistd::Pid::from_raw(session.pty.pid());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGSTOP).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(session.drain().unwrap());
        assert!(!session.drain().unwrap(), "one drain left output behind");
        assert!(output_len(&session) < DRAIN_LIMIT);
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGCONT).unwrap();
    }

    #[tokio::test]
    async fn wait_change_times_out_quietly() {
        let mut session = Session::spawn(&cmd(&["/bin/sh", "-c", "sleep 5"]), &[], 80, 24).unwrap();

        // No output is coming; wait_change must return false, not hang.
        let changed = session
            .wait_change(Duration::from_millis(50))
            .await
            .unwrap();
        assert!(!changed);
        assert!(!session.exited());
    }

    #[tokio::test]
    async fn resize_logs_event_and_updates_term() {
        let mut session = Session::spawn(&cmd(&["/bin/sh", "-c", "sleep 1"]), &[], 80, 24).unwrap();

        session.resize(100, 30);

        assert_eq!(session.term().size(), (100, 30));
        assert!(
            session
                .events()
                .iter()
                .any(|e| matches!(e.kind, SessionEventKind::Resize(100, 30)))
        );
    }
}
