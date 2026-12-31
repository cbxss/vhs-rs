//! Finds what the most recent command printed, for `Wait+Output` and
//! `Assert+Output`.
//!
//! The shell marks its prompts and command starts in the output stream with
//! OSC 133 sequences, which terminals ignore ([`shell_marks`] sets them up).
//! [`CommandOutput`] turns them into a range of the session's event log. The
//! range is replayed into a blank terminal only when a check asks for it, so
//! progress bars and full-screen programs read as they do on screen while
//! the echoed command and earlier output are absent.

use crate::redact::Redactor;
use crate::respond::Query;
use crate::snapshot::{Cursor, SessionEvent, SessionEventKind};
use crate::term::Term;

/// Output lines kept once they scroll off the screen.
const SCROLLBACK: usize = 10_000;

/// Arguments and environment that make a shell mark its prompts and command
/// starts. Empty for shells with no way to do so.
pub(crate) fn shell_marks(
    argv: &[String],
    env: &[(String, String)],
) -> (Vec<String>, Vec<(String, String)>) {
    match argv.first().map(String::as_str) {
        Some("bash") => {
            // PS0 needs bash 4.4. macOS ships 3.2, where a DEBUG trap that
            // removes itself does the job; each prompt sets it again. `set -T`
            // extends it to a command line that is only a `( subshell )`.
            // The trap skips the prompt's own printf, which runs first when
            // the line entered ran nothing.
            let prompt = r#"printf '\033]133;A\007'; ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] < 404)) && set -T && trap 'trap - DEBUG; [[ $BASH_COMMAND == *"133;A"* ]] || printf "\033]133;C\007" >/dev/tty' DEBUG"#;
            let env = [("PROMPT_COMMAND", prompt), ("PS0", r"\e]133;C\a")];
            let env = env.map(|(k, v)| (k.to_string(), v.to_string()));
            (Vec::new(), env.to_vec())
        }
        Some("zsh") => {
            // Without startup files zsh has no hook for a command's start, but
            // it turns bracketed paste off right then; see `Prompt::Zle`. It
            // does so after every line, so continuation prompts are marked too.
            let env = env
                .iter()
                .filter(|(key, _)| key == "PS1" || key == "PS2")
                .map(|(key, prompt)| (key.clone(), format!("%{{\x1b]133;A;zle\x07%}}{prompt}")));
            (Vec::new(), env.collect())
        }
        Some("fish") => {
            let hooks = [
                ("prompt", "fish_prompt", 'A'),
                ("start", "fish_preexec", 'C'),
                ("end", "fish_postexec", 'D'),
            ]
            .map(|(name, event, mark)| {
                format!(
                    r"function __vhs_rs_{name} --on-event {event}; printf '\e]133;{mark}\a'; end"
                )
            });
            (vec!["-C".into(), hooks.join("; ")], Vec::new())
        }
        _ => (Vec::new(), Vec::new()),
    }
}

/// A point in the event log: an event, and a byte offset into its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Position {
    pub(crate) event: usize,
    pub(crate) byte: usize,
}

/// What the shell's prompt is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prompt {
    /// Not showing: a command is running, or the shell is starting.
    Away,
    Ready,
    /// Showing in zsh, where the end of bracketed paste starts the command.
    Zle,
}

#[derive(Debug)]
struct Region {
    start: Position,
    /// `None` while the command runs.
    end: Option<Position>,
    /// The terminal as the command found it.
    cursor: Cursor,
    size: (usize, usize),
    /// The replay so far, and the point it reached.
    replay: Option<(Term, Position)>,
}

/// Tracks the output of the most recent command.
#[derive(Debug)]
pub(crate) struct CommandOutput {
    prompt: Prompt,
    /// The shell has shown a marked prompt.
    marked: bool,
    /// A line was entered at the prompt and the shell hasn't reacted yet.
    submitted: bool,
    region: Option<Region>,
    /// The child is the command, so any marks are only part of its output.
    everything: bool,
}

impl CommandOutput {
    pub(crate) const fn new() -> Self {
        Self {
            prompt: Prompt::Away,
            marked: false,
            submitted: false,
            region: None,
            everything: false,
        }
    }

    /// Covers the whole session, for a child that is itself the command.
    pub(crate) fn everything(size: (usize, usize)) -> Self {
        Self {
            region: Some(Region {
                start: Position { event: 0, byte: 0 },
                end: None,
                cursor: Cursor::default(),
                size,
                replay: None,
            }),
            everything: true,
            ..Self::new()
        }
    }

    /// Notes input on its way to the child.
    pub(crate) fn input(&mut self, bytes: &[u8]) {
        if self.prompt != Prompt::Away && bytes.iter().any(|b| matches!(b, b'\r' | b'\n')) {
            self.submitted = true;
        }
    }

    /// Follows the shell's marks. `at` is just past the sequence, `cursor`
    /// and `size` the terminal's at that point.
    pub(crate) fn observe(
        &mut self,
        query: &Query,
        at: Position,
        cursor: Cursor,
        size: (usize, usize),
    ) {
        if self.everything {
            return;
        }
        let mark = match query {
            Query::Csi(seq) if seq == "?2004l" && self.prompt == Prompt::Zle => "C",
            Query::Osc(body, _) => match body.strip_prefix("133;") {
                Some(mark) => mark,
                None => return,
            },
            Query::Csi(_) => return,
        };
        let (kind, options) = mark.split_once(';').unwrap_or((mark, ""));
        match kind {
            // Only at the prompt: a program may print marks of its own.
            "C" if self.prompt != Prompt::Away => {
                self.prompt = Prompt::Away;
                self.submitted = false;
                self.region = Some(Region {
                    start: at,
                    end: None,
                    cursor,
                    size,
                    replay: None,
                });
            }
            "A" | "D" => {
                if let Some(region) = &mut self.region {
                    region.end.get_or_insert(at);
                }
                if kind == "A" {
                    if self.submitted {
                        // An empty line or a syntax error: nothing ran, and an
                        // older command's output must not stand in for it.
                        self.region = None;
                    }
                    self.submitted = false;
                    self.marked = true;
                    self.prompt = if options == "zle" {
                        Prompt::Zle
                    } else {
                        Prompt::Ready
                    };
                }
            }
            _ => {}
        }
    }

    /// Whether it is known where commands start.
    pub(crate) const fn available(&self) -> bool {
        self.marked || self.everything
    }

    /// The most recent command's output, without blank lines around it.
    /// `None` if no command has started since the last line was entered.
    pub(crate) fn text(&mut self, events: &[SessionEvent]) -> Option<String> {
        let term = self.replay(events)?;
        Some(term.all_text().trim_matches('\n').to_string())
    }

    /// [`text`](Self::text), redacted.
    pub(crate) fn shown(&mut self, events: &[SessionEvent], redactor: &Redactor) -> Option<String> {
        if redactor.is_empty() {
            return self.text(events);
        }
        let mut lines = self.replay(events)?.all_lines();
        redactor.mask(&mut lines);
        Some(lines.text().trim_matches('\n').to_string())
    }

    fn replay(&mut self, events: &[SessionEvent]) -> Option<&Term> {
        if self.submitted {
            return None;
        }
        let region = self.region.as_mut()?;
        let (term, fed) = region.replay.get_or_insert_with(|| {
            let (cols, rows) = region.size;
            let mut term = Term::with_scrollback(cols, rows, SCROLLBACK);
            let (row, col) = (region.cursor.row + 1, region.cursor.col + 1);
            term.feed(&format!("\x1b[{row};{col}H"));
            (term, region.start)
        });
        let end = region.end.unwrap_or(Position {
            event: events.len(),
            byte: 0,
        });
        for (index, event) in events.iter().enumerate().skip(fed.event) {
            if index > end.event {
                break;
            }
            match &event.kind {
                SessionEventKind::Output(text) => {
                    let from = if index == fed.event { fed.byte } else { 0 };
                    let to = if index == end.event {
                        end.byte
                    } else {
                        text.len()
                    };
                    term.feed(&text[from..to]);
                }
                SessionEventKind::Resize(cols, rows) => term.resize(*cols, *rows),
                _ => {}
            }
        }
        *fed = end;
        Some(term)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::respond::Scanner;
    use std::time::Duration;

    /// Feeds chunks as a session would and returns the tracker and its log.
    struct Log {
        output: CommandOutput,
        events: Vec<SessionEvent>,
        scanner: Scanner,
        term: Term,
    }

    impl Log {
        fn new() -> Self {
            Self {
                output: CommandOutput::new(),
                events: Vec::new(),
                scanner: Scanner::default(),
                term: Term::new(20, 5),
            }
        }

        fn print(&mut self, text: &str) -> &mut Self {
            let mut fed = 0;
            for (i, ch) in text.char_indices() {
                if let Some(query) = self.scanner.push(ch) {
                    let byte = i + ch.len_utf8();
                    self.term.feed(&text[fed..byte]);
                    fed = byte;
                    let at = Position {
                        event: self.events.len(),
                        byte,
                    };
                    self.output.observe(&query, at, self.term.cursor(), (20, 5));
                }
            }
            self.term.feed(&text[fed..]);
            self.events.push(SessionEvent {
                time: Duration::ZERO,
                kind: SessionEventKind::Output(text.into()),
            });
            self
        }

        fn enter(&mut self) -> &mut Self {
            self.output.input(b"\r");
            self
        }

        fn text(&mut self) -> Option<String> {
            self.output.text(&self.events)
        }
    }

    const A: &str = "\x1b]133;A\x07";
    const C: &str = "\x1b]133;C\x07";

    #[test]
    fn covers_only_the_command_that_ran_last() {
        let mut log = Log::new();
        assert_eq!(log.print("PASS: motd\r\n").text(), None);
        assert!(!log.output.available());
        log.print(&format!("{A}> echo one")).enter();
        // Entered but not started: nothing to match yet.
        assert_eq!(log.text(), None);
        log.print(&format!("\r\n{C}on")).print("e\r\n");
        assert_eq!(log.text().as_deref(), Some("one"));
        // The prompt and the next command's echo come after the end.
        log.print(&format!("two\r\n{A}> ")).print("echo PASS");
        assert_eq!(log.text().as_deref(), Some("one\ntwo"));
        assert_eq!(log.enter().text(), None);
        log.print(&format!("\r\n{C}"));
        assert_eq!(log.text().as_deref(), Some(""));
    }

    #[test]
    fn a_line_that_runs_nothing_clears_the_last_output() {
        let mut log = Log::new();
        log.print(A).enter().print(&format!("\r\n{C}PASS\r\n{A}> "));
        // A redrawn prompt alone, as after Ctrl+C, changes nothing.
        log.print(&format!("^C\r\n{A}> "));
        assert_eq!(log.text().as_deref(), Some("PASS"));
        log.enter().print(&format!("\r\nsyntax error\r\n{A}> "));
        assert_eq!(log.text(), None);
    }

    #[test]
    fn reads_like_a_screen_and_keeps_what_scrolled_off() {
        let mut log = Log::new();
        log.print(&format!("old\r\n{A}> x\r\n{C}10%\r100%\r\n"));
        for n in 0..9 {
            log.print(&format!("line {n}\r\n"));
        }
        let text = log.text().unwrap();
        assert!(text.starts_with("100%\nline 0\n"), "{text:?}");
        assert!(text.ends_with("\nline 8"), "{text:?}");
        // Marks a program prints while it runs don't restart the region.
        log.print(&format!("{C}more"));
        assert!(log.text().unwrap().starts_with("100%"));
    }

    #[test]
    fn zsh_commands_start_when_bracketed_paste_ends() {
        let zle = "\x1b]133;A;zle\x07";
        let mut log = Log::new();
        log.print(&format!("{zle}> \x1b[?2004hfor x")).enter();
        log.print(&format!("\x1b[?2004l\r\r\n{zle}... \x1b[?2004h"));
        log.print("done").enter().print("\x1b[?2004l\r\r\nout\r\n");
        assert_eq!(log.text().as_deref(), Some("out"));
        // A program's own bracketed paste is not a new command.
        log.print("\x1b[?2004h\x1b[?2004lend\r\n");
        assert_eq!(log.text().as_deref(), Some("out\nend"));
    }
}
