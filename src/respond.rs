//! Answers the questions programs ask their terminal: where the cursor is,
//! what the terminal can do, and what its colors are. Programs that get no
//! answer wait, or guess wrong (a light theme on a dark background). Replies
//! follow xterm.js, the terminal VHS tapes were written against.

use crate::snapshot::{Color, Cursor};
use crate::theme::{Rgb, Theme};

/// Longest sequence worth buffering; every query is far shorter.
const MAX_SEQUENCE: usize = 256;

/// Private modes that make a terminal report the mouse.
pub(crate) const MOUSE_MODES: [u16; 3] = [1000, 1002, 1003];

/// Finds queries in a stream of output, across chunk boundaries.
#[derive(Debug, Default)]
pub(crate) struct Scanner {
    state: State,
    seq: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum State {
    #[default]
    Text,
    Escape,
    Csi,
    Osc,
    /// DCS, SOS, PM or APC: skipped, contents and all.
    Skip,
    /// ESC inside a string; `true` when that string is an OSC.
    StringEscape(bool),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Query {
    /// `CSI` parameters and final byte.
    Csi(String),
    /// `OSC` body, and the terminator to echo back.
    Osc(String, &'static str),
}

impl Scanner {
    /// Consumes one character; returns a sequence when it completes one that
    /// [`reply`] or [`input_modes`] may care about.
    pub(crate) fn push(&mut self, ch: char) -> Option<Query> {
        match (self.state, ch) {
            // CAN and SUB abort any sequence.
            (_, '\x18' | '\x1a') => self.state = State::Text,
            (State::Osc, '\x1b') => self.state = State::StringEscape(true),
            (State::Skip, '\x1b') => self.state = State::StringEscape(false),
            (State::StringEscape(osc), '\\') => {
                self.state = State::Text;
                if osc {
                    return Some(Query::Osc(std::mem::take(&mut self.seq), "\x1b\\"));
                }
            }
            (State::StringEscape(false), _) => self.state = State::Skip,
            (_, '\x1b') => self.state = State::Escape,
            // Not a terminator after all: the ESC started a new sequence.
            (State::Escape | State::StringEscape(true), _) => {
                self.seq.clear();
                self.state = match ch {
                    '[' => State::Csi,
                    ']' => State::Osc,
                    'P' | 'X' | '^' | '_' => State::Skip,
                    _ => State::Text,
                };
            }
            (State::Osc, '\x07') => {
                self.state = State::Text;
                return Some(Query::Osc(std::mem::take(&mut self.seq), "\x07"));
            }
            (State::Osc, _) => self.keep(ch),
            (State::Csi, ' '..='?') => self.keep(ch),
            (State::Csi, '@'..='~') => {
                self.keep(ch);
                self.state = State::Text;
                if matches!(ch, 'n' | 'c' | 'p' | 'h' | 'l') {
                    return Some(Query::Csi(std::mem::take(&mut self.seq)));
                }
            }
            (State::Text | State::Csi | State::Skip, _) => {}
        }
        None
    }

    fn keep(&mut self, ch: char) {
        if self.seq.len() < MAX_SEQUENCE {
            self.seq.push(ch);
        }
    }
}

/// The input-related private modes (`CSI ? … h/l`) a sequence turns on or off.
pub(crate) fn input_modes(query: &Query) -> Option<(Vec<u16>, bool)> {
    let Query::Csi(seq) = query else {
        return None;
    };
    let body = seq.strip_prefix('?')?;
    let (list, on) = match (body.strip_suffix('h'), body.strip_suffix('l')) {
        (Some(list), _) => (list, true),
        (_, Some(list)) => (list, false),
        _ => return None,
    };
    let known = [1, 1000, 1002, 1003, 1004, 1006, 1015, 2004];
    let modes = list.split(';').filter_map(|m| m.parse().ok());
    let mut modes: Vec<u16> = modes.filter(|m| known.contains(m)).collect();
    // As in xterm, turning any mouse mode off stops mouse reporting.
    if !on && modes.iter().any(|m| MOUSE_MODES.contains(m)) {
        modes.extend(MOUSE_MODES);
    }
    Some((modes, on))
}

/// The terminal's answer, or `None` for anything that isn't a known query.
pub(crate) fn reply(query: &Query, cursor: Cursor, cols: usize, theme: &Theme) -> Option<String> {
    match query {
        Query::Csi(seq) => {
            // The cursor can rest one past the last column (pending wrap).
            let (row, col) = (cursor.row + 1, (cursor.col + 1).min(cols));
            Some(match seq.as_str() {
                "5n" => "\x1b[0n".into(),
                "6n" => format!("\x1b[{row};{col}R"),
                "?6n" => format!("\x1b[?{row};{col}R"),
                "c" | "0c" => "\x1b[?1;2c".into(),
                ">c" | ">0c" => "\x1b[>0;276;0c".into(),
                // Synchronized output, grapheme clustering, color scheme
                // reports, in-band resize: not supported.
                "?2026$p" | "?2027$p" | "?2031$p" | "?2048$p" => {
                    format!("\x1b[{};0$y", &seq[..seq.len() - 2])
                }
                _ => return None,
            })
        }
        Query::Osc(body, end) => {
            let (color, rgb) = match body.as_str() {
                "10;?" => ("10", theme.foreground),
                "11;?" => ("11", theme.background),
                "12;?" => ("12", theme.cursor),
                _ => {
                    let color = body.strip_suffix(";?")?;
                    let index = color.strip_prefix("4;")?.parse().ok()?;
                    (color, theme.resolve(Color::Indexed(index)))
                }
            };
            let Rgb(r, g, b) = rgb;
            Some(format!(
                "\x1b]{color};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{end}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replies(output: &str) -> Vec<String> {
        let theme = Theme {
            background: Rgb(0x12, 0x34, 0x56),
            ..crate::theme::default_theme()
        };
        let cursor = Cursor {
            col: 80,
            row: 2,
            visible: true,
        };
        let mut scanner = Scanner::default();
        output
            .chars()
            .filter_map(|ch| scanner.push(ch))
            .filter_map(|q| reply(&q, cursor, 80, &theme))
            .collect()
    }

    #[test]
    fn answers_queries() {
        for (query, want) in [
            ("\x1b[6n", "\x1b[3;80R"),
            ("\x1b[?6n", "\x1b[?3;80R"),
            ("\x1b[5n", "\x1b[0n"),
            ("\x1b[c", "\x1b[?1;2c"),
            ("\x1b[>c", "\x1b[>0;276;0c"),
            ("\x1b[?2026$p", "\x1b[?2026;0$y"),
            ("\x1b]11;?\x07", "\x1b]11;rgb:1212/3434/5656\x07"),
            ("\x1b]11;?\x1b\\", "\x1b]11;rgb:1212/3434/5656\x1b\\"),
            ("\x1b]4;231;?\x07", "\x1b]4;231;rgb:ffff/ffff/ffff\x07"),
            // After a string cut off by a new sequence.
            ("\x1b]0;title\x1b[5n", "\x1b[0n"),
        ] {
            assert_eq!(replies(query), [want], "{query:?}");
        }
    }

    #[test]
    fn tracks_input_modes() {
        let mut scanner = Scanner::default();
        let seen: Vec<_> = "\x1b[?1h\x1b[?1002;1006;25h\x1b[4h\x1b[?2004l\x1b[?1006;1000l"
            .chars()
            .filter_map(|ch| scanner.push(ch))
            .filter_map(|q| input_modes(&q))
            .collect();
        let want = [
            (vec![1], true),
            (vec![1002, 1006], true),
            (vec![2004], false),
            (vec![1006, 1000, 1000, 1002, 1003], false),
        ];
        assert_eq!(seen, want);
    }

    #[test]
    fn stays_silent_otherwise() {
        for output in [
            "plain [6n text",
            "\x1b[31mred\x1b[0m\x1b[?25l\x1b[!p",
            // Replies echoed back must not trigger more replies.
            "\x1b[3;80R\x1b[?1;2c\x1b[>0;276;0c\x1b[?2026;0$y",
            "\x1b]11;rgb:1212/3434/5656\x07\x1b]11;#fff\x07\x1b]4;999;?\x07",
            // Inside a device control string.
            "\x1bPtmux;\x1b\x1b[6n\x1b\\",
        ] {
            assert!(replies(output).is_empty(), "{output:?}");
        }
    }
}
