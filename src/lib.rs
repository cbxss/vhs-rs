//! vhs_rs — agent-first terminal automation.
//!
//! Executes VHS-compatible `.tape` scripts against a real PTY, models the
//! screen with an offscreen terminal emulator, supports event-driven `Wait`
//! and `Assert`, and renders PNG screenshots and GIFs natively, with no
//! browser. Only MP4 and WebM output needs ffmpeg.

// Curated lint posture (CI runs clippy with -D warnings, so these are
// enforced). Deliberately not pedantic-wholesale; `clippy::doc_markdown` is
// omitted because the docs are full of proper nouns (VHS, xterm.js, theme
// names) that it false-positives on.
#![warn(
    missing_debug_implementations,
    rust_2018_idioms,
    unreachable_pub,
    clippy::use_self,
    clippy::redundant_clone,
    clippy::inefficient_to_string,
    clippy::map_unwrap_or,
    clippy::items_after_statements,
    clippy::missing_errors_doc
)]

pub mod command;
pub mod error;
pub mod lexer;
pub mod parser;
pub mod snapshot;
pub mod token;
pub mod util;

pub mod keys;
pub mod pty;
pub mod session;
pub mod term;

pub mod theme;
pub mod render {
    mod boxes;
    pub mod chrome;
    mod fallback;
    pub mod font;
    pub mod grid;
    mod renderer;
    pub use renderer::*;
}
pub mod encode {
    /// Receives rendered frames with their session timestamps.
    pub trait FrameSink {
        /// Whether a frame pushed at `timestamp` would replace the previous one
        /// before it was ever shown, so that rendering both is wasted work.
        fn replaces_previous(&self, timestamp: std::time::Duration) -> bool;

        /// Shows `rgba` from `timestamp` until the next frame.
        ///
        /// # Errors
        /// Returns any I/O error from writing earlier frames.
        fn push_frame(
            &mut self,
            timestamp: std::time::Duration,
            rgba: &[u8],
        ) -> std::io::Result<()>;

        /// Writes what is still pending and finalizes the output.
        ///
        /// # Errors
        /// Returns any I/O error from finalizing the output.
        fn finish(self) -> std::io::Result<()>;
    }

    pub mod cast;
    pub mod gif;
    pub mod png;
    pub mod txt;
    pub mod video;
}

pub mod artifacts;
pub mod cli;
pub mod cmd_render;
pub mod evaluator;
mod output;
pub mod record;
pub mod redact;
pub mod repl;
pub mod replay;
pub mod report;
pub mod resolve;
mod respond;
pub mod timeline;

use error::ParseError;

/// Parses a tape and runs vhs_rs's validation pass; returns the commands and
/// all parse + validation errors (empty when the tape is clean).
pub fn parse_tape(src: &str) -> (Vec<command::Command>, Vec<ParseError>) {
    let mut p = parser::Parser::new(src);
    let cmds = p.parse();
    let mut errs = p.into_errors();
    errs.extend(parser::validate(&cmds));
    (cmds, errs)
}
