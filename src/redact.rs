//! Masks known strings before anything is stored or written.
//!
//! Replacing text in raw terminal output can't work: a secret arrives one
//! echoed keystroke at a time, wrapped over two rows, or with escape codes in
//! the middle. So masking happens on the emulated screen, and the session's
//! event log holds repaints of the *masked* screen ([`Painter`]) instead of the
//! program's own output. Every artifact made from the log is clean because the
//! log is. Text that never was on screen (command names, patterns, messages)
//! goes through [`Redactor::text`].

use std::fmt::{self, Write as _};
use std::sync::Arc;

use regex::Regex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization as _;
use unicode_width::UnicodeWidthChar as _;

use crate::record::draw_row;
use crate::snapshot::{Cell, Cursor, GridSnapshot, SessionEvent, SessionEventKind};
use crate::term::Term;

/// A JSON array of strings to mask, for callers that can't put them in the
/// arguments, which other users of the machine can read. The recorded program
/// doesn't inherit it.
pub const REDACT_VAR: &str = "VHS_RS_REDACT";

const MASK: char = '*';
/// Fewer leading or trailing characters than this are not treated as part of a
/// secret, or every letter that starts one would flicker while typing.
const MIN_PART: usize = 2;
/// Shorter lines of a multi-line secret (such as `}`) are not masked alone.
const MIN_LINE: usize = 4;

/// The options for masking, shared by every subcommand that writes something.
#[derive(clap::Args, Clone, Default)]
pub struct RedactArgs {
    /// Mask this text in everything written; repeatable. Other users of this
    /// machine can see arguments, so use --redact-env for secrets
    #[arg(long = "redact", value_name = "TEXT")]
    text: Vec<String>,

    /// Mask the value of this environment variable in everything written;
    /// repeatable
    #[arg(long = "redact-env", value_name = "NAME")]
    env: Vec<String>,
}

impl fmt::Debug for RedactArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedactArgs")
            .field("env", &self.env)
            .finish_non_exhaustive()
    }
}

impl RedactArgs {
    /// Collects the strings from the arguments and [`REDACT_VAR`]. Anything
    /// that would leave a secret unmasked is an error, never a warning.
    pub(crate) fn load(&self) -> Result<Redactor, String> {
        let mut secrets = self.text.clone();
        for name in &self.env {
            let value = std::env::var(name).map_err(|e| format!("--redact-env {name}: {e}"))?;
            if value.trim().is_empty() {
                return Err(format!("--redact-env {name}: the variable is empty"));
            }
            secrets.push(value);
        }
        if let Some(list) = std::env::var_os(REDACT_VAR) {
            let list: Vec<String> = list
                .to_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .ok_or_else(|| format!("{REDACT_VAR} must be a JSON array of strings"))?;
            secrets.extend(list);
        }
        Redactor::new(secrets)
    }
}

#[derive(Default)]
struct Inner {
    secrets: Vec<String>,
    /// Characters as they appear on screen; whitespace runs are one space.
    needles: Vec<Vec<char>>,
    patterns: Vec<Regex>,
}

/// The strings to mask. Cheap to clone; the default masks nothing.
#[derive(Clone, Default)]
pub struct Redactor(Arc<Inner>);

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Redactor({} strings)", self.0.secrets.len())
    }
}

impl Redactor {
    /// # Errors
    /// When a string is blank, or too long to search for.
    pub fn new(secrets: Vec<String>) -> Result<Self, String> {
        let mut needles = Vec::new();
        let mut patterns = Vec::new();
        for secret in &secrets {
            if secret.trim().is_empty() {
                return Err("cannot redact a blank string".into());
            }
            let lines = secret.lines().map(str::trim);
            let lines = lines.filter(|l| l.chars().count() >= MIN_LINE);
            for part in std::iter::once(secret.trim()).chain(lines) {
                let words: Vec<String> = part.split_whitespace().map(on_screen).collect();
                let needle: Vec<char> = words.join(" ").chars().collect();
                if needle.is_empty() || needles.contains(&needle) {
                    continue;
                }
                needles.push(needle);
                // As written, inside a pattern, and in Rust's quoted form.
                let debug = format!("{part:?}");
                let mut forms = vec![
                    part.to_string(),
                    regex::escape(part),
                    debug[1..debug.len() - 1].to_string(),
                ];
                forms.dedup();
                for form in forms {
                    let words: Vec<String> = form.split_whitespace().map(regex::escape).collect();
                    let pattern = Regex::new(&words.join(r"\s+"))
                        .map_err(|_| "a string to redact is too long".to_string())?;
                    patterns.push(pattern);
                }
            }
        }
        Ok(Self(Arc::new(Inner {
            secrets,
            needles,
            patterns,
        })))
    }

    pub fn is_empty(&self) -> bool {
        self.0.needles.is_empty()
    }

    /// The strings in the form [`REDACT_VAR`] takes, for a child vhs-rs.
    pub(crate) fn to_env(&self) -> String {
        Value::from(self.0.secrets.clone()).to_string()
    }

    /// Masks every occurrence in `s`, keeping its length and line breaks.
    pub fn text(&self, s: &str) -> String {
        let mut hits = vec![false; s.len()];
        for pattern in &self.0.patterns {
            let mut at = 0;
            // Overlapping occurrences count too.
            while let Some(m) = pattern.find_at(s, at) {
                hits[m.range()].fill(true);
                at = m.start() + s[m.start()..].chars().next().map_or(1, char::len_utf8);
            }
        }
        s.char_indices()
            .map(|(i, c)| if hits[i] && c != '\n' { MASK } else { c })
            .collect()
    }

    /// Masks a command line, including strings that span several arguments.
    pub(crate) fn words(&self, words: &[String]) -> Vec<String> {
        let line = self.text(&words.join(" "));
        let mut chars = line.chars();
        words
            .iter()
            .map(|word| {
                let masked = chars.by_ref().take(word.chars().count()).collect();
                chars.next(); // the space
                masked
            })
            .collect()
    }

    /// Masks the strings in a JSON response, apart from the fields whose
    /// values are fixed words that clients switch on.
    pub(crate) fn json(&self, value: &mut Value) {
        if self.is_empty() {
            return;
        }
        match value {
            Value::String(s) => *s = self.text(s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.json(v)),
            Value::Object(fields) => {
                for (key, v) in fields.iter_mut() {
                    if !matches!(key.as_str(), "kind" | "status" | "reason" | "scope") {
                        self.json(v);
                    }
                }
            }
            _ => {}
        }
    }

    /// The visible screen with every occurrence masked.
    pub(crate) fn screen(&self, term: &Term) -> GridSnapshot {
        let mut snap = term.snapshot();
        self.mask(&mut snap);
        snap
    }

    /// Masks every occurrence in `snap`.
    pub(crate) fn mask(&self, snap: &mut GridSnapshot) {
        let mut hits = Vec::new();
        for needle in &self.0.needles {
            find(snap, needle, &mut hits);
        }
        for i in hits {
            // Wide characters become two masks, one per cell.
            snap.cells[i].ch = MASK;
            if snap.cells[i].width == 2 {
                snap.cells[i].width = 1;
                if let Some(rest) = snap.cells.get_mut(i + 1) {
                    rest.ch = MASK;
                    rest.width = 1;
                }
            }
        }
    }

    /// Rewrites a recording so that it only holds the masked screen.
    pub(crate) fn events(
        &self,
        events: Vec<SessionEvent>,
        cols: usize,
        rows: usize,
    ) -> Vec<SessionEvent> {
        if self.is_empty() {
            return events;
        }
        let mut term = Term::new(cols, rows);
        let mut painter = Painter::new(self.clone(), cols, rows);
        events
            .into_iter()
            .filter_map(|ev| {
                let kind = match ev.kind {
                    SessionEventKind::Output(s) => {
                        term.feed(&s);
                        SessionEventKind::Output(painter.paint(&term)?)
                    }
                    SessionEventKind::Resize(c, r) => {
                        term.resize(c, r);
                        ev.kind
                    }
                    other => other,
                };
                Some(SessionEvent { kind, ..ev })
            })
            .collect()
    }
}

/// `word` as the emulator shows it: see [`Term::feed`].
fn on_screen(word: &str) -> String {
    word.nfc()
        .filter(|c| c.width().is_some_and(|w| w > 0))
        .collect()
}

/// Turns screen changes into output that repaints the masked screen.
#[derive(Debug)]
pub(crate) struct Painter {
    redactor: Redactor,
    shown: GridSnapshot,
}

impl Painter {
    pub(crate) fn new(redactor: Redactor, cols: usize, rows: usize) -> Self {
        Self {
            redactor,
            shown: blank(cols, rows),
        }
    }

    /// Output that takes a terminal from the last painted screen to the
    /// current one; `None` when nothing visible changed.
    pub(crate) fn paint(&mut self, term: &Term) -> Option<String> {
        let next = self.redactor.screen(term);
        if next == self.shown {
            return None;
        }
        let mut out = String::new();
        if (next.cols, next.rows) != (self.shown.cols, self.shown.rows) {
            out.push_str("\x1b[0m\x1b[H\x1b[2J\x1b[?25h");
            self.shown = blank(next.cols, next.rows);
        }
        let rows = next.cells.chunks(next.cols);
        for (row, (cells, old)) in rows.zip(self.shown.cells.chunks(next.cols)).enumerate() {
            if cells == old {
                continue;
            }
            let end = cells
                .iter()
                .rposition(|c| *c != Cell::default())
                .map_or(0, |i| i + 1);
            draw_row(&mut out, row, &cells[..end], next.cols);
            if end < next.cols {
                out.push_str("\x1b[K");
            }
        }
        let cursor = next.cursor;
        let col = (cursor.col + 1).min(next.cols);
        let _ = write!(out, "\x1b[{};{col}H", cursor.row + 1);
        if cursor.visible != self.shown.cursor.visible {
            out.push_str(if cursor.visible {
                "\x1b[?25h"
            } else {
                "\x1b[?25l"
            });
        }
        self.shown = next;
        Some(out)
    }
}

fn blank(cols: usize, rows: usize) -> GridSnapshot {
    GridSnapshot {
        cols,
        rows,
        cells: vec![Cell::default(); cols * rows],
        cursor: Cursor {
            visible: true,
            ..Cursor::default()
        },
    }
}

// ---- Searching the screen -------------------------------------------------------

/// Adds the cells of every occurrence of `needle` to `hits`, including parts of
/// one that is still being typed or that the screen cuts off.
fn find(snap: &GridSnapshot, needle: &[char], hits: &mut Vec<usize>) {
    for start in 0..snap.cells.len() {
        if snap.cells[start].ch == needle[0] {
            follow(snap, needle, start, hits);
        }
    }
    // Where the beginning can be missing: scrolled off the top, deleted or
    // overwritten up to the cursor, or shortened with an ellipsis.
    let cursor = snap.cursor.row * snap.cols + snap.cursor.col;
    let top = (0..snap.cols).find(|&i| !is_margin(snap.cells[i].ch));
    let shortened = (1..snap.cells.len()).filter(|&i| {
        snap.cells[i - 1].ch == '…'
            || (i >= 3 && is_ellipsis(snap, i - 3)) && !is_ellipsis(snap, i - 2)
    });
    for start in top.into_iter().chain([cursor]).chain(shortened) {
        let Some(cell) = snap.cells.get(start) else {
            continue;
        };
        for skipped in 1..needle.len().saturating_sub(MIN_PART - 1) {
            if needle[skipped] == cell.ch && cell.ch != ' ' {
                follow(snap, &needle[skipped..], start, hits);
            }
        }
    }
}

/// Matches `needle` from cell `i` on. Adds the matched cells when all of it is
/// there, or up to the last point where the rest may be missing.
fn follow(snap: &GridSnapshot, needle: &[char], mut i: usize, hits: &mut Vec<usize>) {
    let before = hits.len();
    let mut keep = before;
    let mut wrapped = false;
    for (matched, &want) in needle.iter().enumerate() {
        if matched >= MIN_PART && !wrapped && is_cut(snap, i) {
            keep = hits.len();
        }
        wrapped = false;
        if want == ' ' {
            if let Some(next) = next_line(snap, i, true) {
                i = next;
                wrapped = true;
            } else if snap.cells.get(i).is_some_and(|c| c.ch == ' ') {
                while snap.cells.get(i).is_some_and(|c| c.ch == ' ') {
                    hits.push(i);
                    i += 1;
                }
            } else {
                return hits.truncate(keep);
            }
            continue;
        }
        let is_next = |i: usize| snap.cells.get(i).is_some_and(|c| c.ch == want);
        if !is_next(i) {
            match next_line(snap, i, false) {
                Some(next) if matched > 0 && is_next(next) => i = next,
                _ => return hits.truncate(keep),
            }
        }
        hits.push(i);
        i += usize::from(snap.cells[i].width.max(1));
    }
}

/// Whether text that ends before cell `i` may go on out of sight: the cursor is
/// there (also one drawn by the program), the row is full, or it is shortened.
fn is_cut(snap: &GridSnapshot, i: usize) -> bool {
    let cursor = snap.cursor.row * snap.cols + snap.cursor.col;
    if i == cursor || i.is_multiple_of(snap.cols) {
        return true;
    }
    let (cell, last) = (&snap.cells[i], &snap.cells[i - 1]);
    cell.attrs.inverse != last.attrs.inverse
        || matches!(cell.ch, '…' | '█' | '▌' | '▏' | '▎')
        || is_ellipsis(snap, i)
}

fn is_ellipsis(snap: &GridSnapshot, i: usize) -> bool {
    snap.cells
        .get(i..i + 3)
        .is_some_and(|dots| dots.iter().all(|c| c.ch == '.'))
}

/// Where text that stops at cell `i` continues on the next row: past the
/// padding and borders of whatever box the program wrapped it in. `None` when
/// something else follows on this row. `blank_rows` skips empty rows too.
fn next_line(snap: &GridSnapshot, i: usize, blank_rows: bool) -> Option<usize> {
    let margin = |i: usize| is_margin(snap.cells[i].ch);
    let mut row = i.div_ceil(snap.cols);
    if !(i..row * snap.cols).all(margin) {
        return None;
    }
    while row < snap.rows {
        let start = row * snap.cols;
        if let Some(next) = (start..start + snap.cols).find(|&i| !margin(i)) {
            return Some(next);
        }
        if !blank_rows {
            return None;
        }
        row += 1;
    }
    None
}

/// Blank, or a border.
fn is_margin(ch: char) -> bool {
    matches!(ch, ' ' | '|' | '\u{2500}'..='\u{259f}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn redactor(secrets: &[&str]) -> Redactor {
        Redactor::new(secrets.iter().map(|s| s.to_string()).collect()).unwrap()
    }

    /// The masked text of a 20x5 screen after `output`.
    fn shown(secret: &str, output: &str) -> String {
        let mut term = Term::new(20, 5);
        term.feed(output);
        let text = redactor(&[secret]).screen(&term).text();
        text.trim_end().to_string()
    }

    #[test]
    fn masks_whole_strings_however_they_were_printed() {
        assert_eq!(shown("hunter2", "a hunter2 b\r\n"), "a ******* b");
        assert_eq!(shown("hunter2", "hun\x1b[31mter\x1b[0m2\r\n"), "*******");
        assert_eq!(
            shown("hunter2", "ter2\rhun\x1b[Cr2\x1b[1;4Hter2\r\n"),
            "*******"
        );
        // The terminal's own wrapping, and a program's inside a box.
        assert_eq!(
            shown("hunter2", "0123456789abcdefhunter2 x\r\n"),
            "0123456789abcdef****\n*** x"
        );
        assert_eq!(
            shown("hunter2", "│ my hunt   │\r\n│ er2 ok    │\r\n"),
            "│ my ****   │\n│ *** ok    │"
        );
        assert_eq!(
            shown("correct horse", "a correct\r\n  horse b\r\n"),
            "a *******\n  ***** b"
        );
        assert_eq!(shown("日本語", "x日本語y\r\n"), "x******y");
        assert_eq!(shown("cafe\u{301}!", "cafe\u{301}!\r\n"), "*****");
        assert_eq!(shown("abab", "ababab\r\n"), "******");
    }

    #[test]
    fn masks_parts_at_the_cursor_and_the_edges() {
        assert_eq!(shown("hunter2", "> hunte"), "> *****");
        assert_eq!(shown("hunter2", "> h"), "> h");
        assert_eq!(
            shown("hunter2", "\x1b[?25l> hunte\x1b[7m \x1b[0m\r\n"),
            "> *****"
        );
        // Deleted from the front, and overwritten.
        assert_eq!(shown("hunter2", "> nter2\x1b[1;3H"), "> *****");
        assert_eq!(shown("hunter2", "hunter2\rLoad"), "Load***");
        // Cut off at the right, scrolled off the top, shortened.
        assert_eq!(
            shown("hunter2", "\x1b[?7l0123456789abcdefhunt\x1b[2;1H"),
            "0123456789abcdef****"
        );
        assert_eq!(
            shown("hunter2", "0123456789abcdefhunter2\r\n\n\n\n")
                .lines()
                .next(),
            Some("***")
        );
        assert_eq!(shown("hunter2", "hunt… hu... …er2\r\n"), "****… **... …***");
        // More than a screenful.
        let long: String = (0..300)
            .map(|i| char::from(b'a' + (i * i % 23) as u8))
            .collect();
        let text = shown(&long, &long);
        assert!(text.chars().all(|c| c == '*' || c == '\n'), "{text}");
    }

    #[test]
    fn leaves_other_text_alone() {
        for text in ["hunter 2", "hunter3 hunt er2", "the end\r\nh\r\nunter"] {
            let want = text.replace('\r', "");
            assert_eq!(shown("hunter2", &format!("{text}\r\n")), want);
        }
    }

    #[test]
    fn masks_every_line_of_a_multi_line_secret() {
        let key = "-----BEGIN-----\nabcdef\n}\n-----END-----\n";
        assert_eq!(shown(key, "x abcdef }\r\n"), "x ****** }");
        assert_eq!(
            shown(key, "abcdef\r\n}\r\n-----END-----\r\n"),
            "******\n*\n*************"
        );
    }

    #[test]
    fn masks_text_and_json() {
        let r = redactor(&["a.b c", "say \"hi\""]);
        assert_eq!(r.text("x a.b  c y"), "x ****** y");
        assert_eq!(r.text(r"Assert /a\.b c/"), "Assert /******/");
        assert_eq!(r.text(r#"["say \"hi\""]"#), r#"["**********"]"#);
        let argv = ["x", "a.b", "c", "", "é"].map(String::from);
        assert_eq!(r.words(&argv), ["x", "***", "*", "", "é"]);
        assert_eq!(redactor(&["abc", "cde"]).text("abcde"), "*****");
        let mut v = serde_json::json!({"status": "ok", "detail": ["ok"]});
        redactor(&["ok"]).json(&mut v);
        assert_eq!(v, serde_json::json!({"status": "ok", "detail": ["**"]}));
    }

    #[test]
    fn rejects_blanks_and_hides_itself() {
        assert!(Redactor::new(vec![" \n".into()]).is_err());
        assert!(!format!("{:?}", redactor(&["hunter2"])).contains("hunter2"));
    }

    #[test]
    fn replays_to_the_same_screen() {
        let chunks = [
            "\x1b]0;hunter2\x07plain \x1b[1;31mred\x1b[0m 日本",
            "\x1b[48;2;1;2;3m colored \x1b[0m\r\nhun",
            "ter2",
            "\r\nsecret gone\x1b[2J\x1b[Hhunter2\x1b[2J",
            "\x1b[?25l\x1b[3;1H0123456789abcdefghijklm",
            "\x1b[?25h\x1b[2;2H\x1b[7mend",
        ];
        let at = Duration::from_millis;
        let mut events: Vec<SessionEvent> = chunks
            .iter()
            .enumerate()
            .map(|(i, s)| SessionEvent {
                time: at(i as u64),
                kind: SessionEventKind::Output(s.to_string()),
            })
            .collect();
        events.insert(
            4,
            SessionEvent {
                time: at(4),
                kind: SessionEventKind::Resize(15, 4),
            },
        );
        let r = redactor(&["hunter2"]);
        let masked = r.events(events.clone(), 20, 5);
        assert!(!format!("{masked:?}").contains("hunter2"));

        let (mut raw, mut replay) = (Term::new(20, 5), Term::new(20, 5));
        let feed = |term: &mut Term, ev: &SessionEvent| match &ev.kind {
            SessionEventKind::Output(s) => term.feed(s),
            SessionEventKind::Resize(c, r) => term.resize(*c, *r),
            _ => {}
        };
        for i in 0..chunks.len() as u64 {
            events
                .iter()
                .filter(|e| e.time == at(i))
                .for_each(|e| feed(&mut raw, e));
            masked
                .iter()
                .filter(|e| e.time == at(i))
                .for_each(|e| feed(&mut replay, e));
            let (mut want, got) = (r.screen(&raw), replay.snapshot());
            want.cursor.col = want.cursor.col.min(want.cols - 1);
            assert_eq!(
                got,
                want,
                "after chunk {i}:\n{}\n--\n{}",
                got.text(),
                want.text()
            );
        }
    }
}
