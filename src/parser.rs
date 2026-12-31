//! Parser for the VHS-compatible tape language.
//!
//! Faithful port of vhs/parser/parser.go (two-token lookahead recursive
//! descent), extended with `Assert`, `Capture`, and `Screen`, plus a
//! `validate` pass that rejects things VHS accepts but vhs_rs cannot execute
//! (unknown output formats, bad or conflicting grid sizes) so `vhs_rs check`
//! catches them before a run.

use crate::command::Command;
use crate::error::ParseError;
use crate::lexer::Lexer;
use crate::token::{Token, TokenType, is_modifier, is_setting, lookup_identifier};
use crate::util::parse_duration;
use std::path::Path;

#[derive(Debug)]
pub struct Parser<'a> {
    lexer: Lexer<'a>,
    errors: Vec<ParseError>,
    cur: Token,
    peek: Token,
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a str) -> Self {
        let mut lexer = Lexer::new(input);
        let cur = lexer.next_token();
        let peek = lexer.next_token();
        Self {
            lexer,
            errors: Vec::new(),
            cur,
            peek,
        }
    }

    /// Parses the input into a list of commands.
    pub fn parse(&mut self) -> Vec<Command> {
        let mut cmds = Vec::new();
        while self.cur.token_type != TokenType::Eof {
            if self.cur.token_type == TokenType::Comment {
                self.next_token();
                continue;
            }
            cmds.extend(self.parse_command());
            self.next_token();
        }
        cmds
    }

    pub fn errors(&self) -> &[ParseError] {
        &self.errors
    }

    pub fn into_errors(self) -> Vec<ParseError> {
        self.errors
    }

    fn next_token(&mut self) {
        self.cur = std::mem::replace(&mut self.peek, self.lexer.next_token());
    }

    fn error(&mut self, token: Token, msg: impl Into<String>) {
        self.errors.push(ParseError::new(token, msg));
    }

    fn parse_command(&mut self) -> Vec<Command> {
        use TokenType::*;
        match self.cur.token_type {
            Space | Backspace | Delete | Insert | Enter | Escape | Tab | Down | Left | Right
            | Up | PageUp | PageDown | ScrollUp | ScrollDown | Home | End => {
                vec![self.parse_keypress(self.cur.token_type)]
            }
            Set => vec![self.parse_set()],
            Output => vec![self.parse_output()],
            Sleep => vec![self.parse_sleep()],
            Type => vec![self.parse_type()],
            Ctrl => vec![self.parse_ctrl()],
            Alt | Shift => vec![self.parse_modifier_chord(self.cur.token_type)],
            Hide => vec![Command::new(Hide, self.cur.clone())],
            Require => vec![self.parse_require()],
            Show => vec![Command::new(Show, self.cur.clone())],
            Wait => vec![self.parse_wait_like(Wait, "Line", false)],
            Source => self.parse_source(),
            Screenshot => vec![self.parse_path_command(Screenshot, ".png")],
            Copy => vec![self.parse_copy()],
            Paste => vec![Command::new(Paste, self.cur.clone())],
            Env => vec![self.parse_env()],
            Assert => vec![self.parse_wait_like(Assert, "Screen", true)],
            Capture => vec![self.parse_path_command(Capture, ".txt")],
            Screen => vec![Command::new(Screen, self.cur.clone())],
            _ => {
                self.error(
                    self.cur.clone(),
                    format!("Invalid command: {}", self.cur.literal),
                );
                vec![Command::new(Illegal, self.cur.clone())]
            }
        }
    }

    /// `Wait[+Line|+Screen|+Output][@<timeout>] [/regex/]` and
    /// `Assert[+Screen|+Line|+Output][@<timeout>] /regex/` (vhs_rs extension) share a
    /// grammar; they differ only in default scope and whether the regex is
    /// required (Wait falls back to the default WaitPattern, Assert errors —
    /// without a timeout an Assert checks immediately, with one it retries
    /// event-driven until the deadline).
    fn parse_wait_like(
        &mut self,
        cmd_type: TokenType,
        default_scope: &str,
        regex_required: bool,
    ) -> Command {
        let mut cmd = Command::new(cmd_type, self.cur.clone());
        let name = cmd_type.as_str();

        if self.peek.token_type == TokenType::Plus {
            self.next_token();
            let Some(scope) = scope_literal(&self.peek) else {
                self.error(
                    self.peek.clone(),
                    format!("{name}+ expects Line, Screen or Output"),
                );
                return cmd;
            };
            cmd.args = scope.into();
            self.next_token();
        } else {
            cmd.args = default_scope.into();
        }

        cmd.options = self.parse_speed();
        if !cmd.options.is_empty() {
            match parse_duration(&cmd.options) {
                Some(d) if !d.is_zero() => {}
                _ => {
                    self.error(
                        self.peek.clone(),
                        format!("{name} expects positive duration"),
                    );
                    return cmd;
                }
            }
        }

        if self.peek.token_type != TokenType::Regex {
            // The default WaitPattern is the prompt, which is never output.
            if regex_required || cmd.args == "Output" {
                self.error(self.cur.clone(), format!("{name} expects /regex/"));
            }
            // Otherwise fall back to the default WaitPattern.
            return cmd;
        }
        self.next_token();
        if let Err(err) = regex::Regex::new(&self.cur.literal) {
            self.error(
                self.cur.clone(),
                format!(
                    "Invalid regular expression '{}': {}",
                    self.cur.literal,
                    one_line(&err.to_string())
                ),
            );
            return cmd;
        }

        cmd.args.push(' ');
        cmd.args.push_str(&self.cur.literal);
        cmd
    }

    /// `@<time>` — optional speed/timeout suffix.
    fn parse_speed(&mut self) -> String {
        if self.peek.token_type == TokenType::At {
            self.next_token();
            self.parse_time()
        } else {
            String::new()
        }
    }

    /// Optional repeat count, defaults to "1". Rejects counts that don't fit
    /// a `usize` — the resolver would otherwise coerce them silently.
    fn parse_repeat(&mut self) -> String {
        if self.peek.token_type == TokenType::Number {
            let count = self.peek.literal.clone();
            if count.parse::<usize>().is_err() {
                self.error(self.peek.clone(), format!("Invalid repeat count: {count}"));
            }
            self.next_token();
            count
        } else {
            "1".into()
        }
    }

    /// `<number>[ms|s|m]` — bare numbers default to seconds.
    fn parse_time(&mut self) -> String {
        let mut t;
        if self.peek.token_type == TokenType::Number {
            t = self.peek.literal.clone();
            self.next_token();
        } else {
            self.error(
                self.cur.clone(),
                format!("Expected time after {}", self.cur.literal),
            );
            return String::new();
        }

        if matches!(
            self.peek.token_type,
            TokenType::Milliseconds | TokenType::Seconds | TokenType::Minutes
        ) {
            t.push_str(&self.peek.literal);
            self.next_token();
        } else {
            t.push('s');
        }
        // Every `@speed`, `Sleep`, and `Set WaitTimeout` time funnels through
        // here: reject values Duration can't represent (parse_duration
        // returns None for them) so `check` catches what would otherwise
        // surface at run time.
        if parse_duration(&t).is_none() {
            self.error(self.cur.clone(), format!("Invalid duration: {t}"));
        }
        t
    }

    /// `Ctrl[+Alt][+Shift]+<char>` — modifiers must precede the key.
    fn parse_ctrl(&mut self) -> Command {
        let cmd_token = self.cur.clone();
        let mut args: Vec<String> = Vec::new();
        let mut in_modifier_chain = true;

        while self.peek.token_type == TokenType::Plus {
            self.next_token();
            let peek = self.peek.clone();

            if is_modifier(lookup_identifier(&peek.literal)) {
                if !in_modifier_chain {
                    self.error(
                        self.cur.clone(),
                        "Modifiers must come before other characters",
                    );
                    // Clear args so the error is returned.
                    args.clear();
                    self.next_token();
                    continue;
                }
                args.push(peek.literal);
                self.next_token();
                continue;
            }

            in_modifier_chain = false;

            // Inner scope: the glob import must not shadow `String` for the
            // rest of the function (and items may not follow statements).
            {
                use TokenType::*;
                match peek.token_type {
                    Enter | Space | Backspace | Minus | At | LeftBracket | RightBracket | Caret
                    | Backslash | Left | Right | Up | Down => args.push(peek.literal),
                    String if peek.literal.len() == 1 => args.push(peek.literal),
                    _ => {
                        self.error(self.cur.clone(), "Not a valid modifier");
                        self.error(
                            self.cur.clone(),
                            format!("Invalid control argument: {}", self.cur.literal),
                        );
                    }
                }
            }

            self.next_token();
        }

        if args.is_empty() {
            self.error(
                self.cur.clone(),
                format!(
                    "Expected control character with args, got {}",
                    self.cur.literal
                ),
            );
        }

        let mut cmd = Command::new(TokenType::Ctrl, cmd_token);
        cmd.args = args.join(" ");
        cmd
    }

    /// `Alt+<character>` / `Shift+<char>`
    fn parse_modifier_chord(&mut self, tt: TokenType) -> Command {
        let cmd_token = self.cur.clone();
        if self.peek.token_type == TokenType::Plus {
            self.next_token();
            if matches!(
                self.peek.token_type,
                TokenType::String
                    | TokenType::Enter
                    | TokenType::LeftBracket
                    | TokenType::RightBracket
                    | TokenType::Tab
            ) {
                let c = self.peek.literal.clone();
                self.next_token();
                let mut cmd = Command::new(tt, cmd_token);
                cmd.args = c;
                return cmd;
            }
        }

        self.error(
            self.cur.clone(),
            format!(
                "Expected {} character, got {}",
                tt.as_str().to_lowercase(),
                self.cur.literal
            ),
        );
        Command::new(tt, cmd_token)
    }

    /// `Key[@<time>] [count]`
    fn parse_keypress(&mut self, t: TokenType) -> Command {
        let mut cmd = Command::new(t, self.cur.clone());
        cmd.options = self.parse_speed();
        cmd.args = self.parse_repeat();
        cmd
    }

    /// `Output <path>`
    fn parse_output(&mut self) -> Command {
        let mut cmd = Command::new(TokenType::Output, self.cur.clone());

        if self.peek.token_type != TokenType::String {
            self.error(self.cur.clone(), "Expected file path after output");
            return cmd;
        }

        let ext = Path::new(&self.peek.literal)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        if !ext.is_empty() {
            cmd.options = ext;
        } else {
            cmd.options = ".png".into();
            if !self.peek.literal.ends_with('/') {
                self.error(self.peek.clone(), "Expected folder with trailing slash");
            }
        }

        cmd.args = self.peek.literal.clone();
        self.next_token();
        cmd
    }

    /// `Set <setting> <value>`
    fn parse_set(&mut self) -> Command {
        let mut cmd = Command::new(TokenType::Set, self.cur.clone());

        if is_setting(self.peek.token_type) {
            cmd.options = self.peek.literal.clone();
        } else {
            self.error(
                self.peek.clone(),
                format!("Unknown setting: {}", self.peek.literal),
            );
        }
        self.next_token();

        let setting = self.cur.token_type;
        if setting == TokenType::WaitTimeout {
            cmd.args = self.parse_time();
            return cmd;
        }
        self.next_token();
        let value = self.cur.clone();
        cmd.args.clone_from(&value.literal);

        match setting {
            TokenType::WaitPattern if regex::Regex::new(&value.literal).is_err() => {
                let msg = format!("Invalid regexp pattern: {}", value.literal);
                self.error(value, msg);
            }
            TokenType::LoopOffset => {
                // Allow LoopOffset without '%': Set LoopOffset 20
                cmd.args.push('%');
                if self.peek.token_type == TokenType::Percent {
                    self.next_token();
                }
            }
            TokenType::TypingSpeed => {
                // Allow TypingSpeed to have bare units: Set TypingSpeed 10ms
                if matches!(
                    self.peek.token_type,
                    TokenType::Milliseconds | TokenType::Seconds
                ) {
                    cmd.args.push_str(&self.peek.literal);
                    self.next_token();
                } else {
                    cmd.args.push('s');
                }
                // A value that isn't a duration would be silently ignored at
                // runtime; reject it here where there's a line number.
                if parse_duration(&cmd.args).is_none() {
                    self.error(value, format!("Expected time after {}", cmd.options));
                }
            }
            // Validate against the renderer's single source of truth
            // (empty means "no bar", which is always valid).
            TokenType::WindowBar
                if !value.literal.is_empty()
                    && value.literal.parse::<crate::render::BarStyle>().is_err() =>
            {
                let msg = format!("{} is not a valid bar style.", value.literal);
                self.error(value, msg);
            }
            TokenType::MarginFill => {
                // Check if margin color is a valid hex string.
                if let Some(hex) = value.literal.strip_prefix('#')
                    && (u64::from_str_radix(hex, 16).is_err() || hex.len() != 6)
                {
                    let msg = format!("\"{}\" is not a valid color.", value.literal);
                    self.error(value, msg);
                }
            }
            TokenType::CursorBlink if value.token_type != TokenType::Boolean => {
                self.error(value, "expected boolean value.");
            }
            _ => {}
        }

        cmd
    }

    /// `Sleep <time>`
    fn parse_sleep(&mut self) -> Command {
        let mut cmd = Command::new(TokenType::Sleep, self.cur.clone());
        cmd.args = self.parse_time();
        cmd
    }

    /// `Require <binary>`
    fn parse_require(&mut self) -> Command {
        let mut cmd = Command::new(TokenType::Require, self.cur.clone());

        if self.peek.token_type != TokenType::String {
            self.error(
                self.peek.clone(),
                format!("{} expects one string", self.cur.literal),
            );
        }

        cmd.args = self.peek.literal.clone();
        self.next_token();
        cmd
    }

    /// `Type[@<time>] "string"...`
    fn parse_type(&mut self) -> Command {
        let cmd_token = self.cur.clone();
        let mut cmd = Command::new(TokenType::Type, cmd_token);

        cmd.options = self.parse_speed();
        cmd.args = self.collect_strings();
        cmd
    }

    /// Consumes consecutive string literals. Adjacent literals are joined with
    /// a single space; tokens must be whitespace-separated, so this is what
    /// the user intended.
    fn collect_strings(&mut self) -> String {
        if self.peek.token_type != TokenType::String {
            self.error(
                self.peek.clone(),
                format!("{} expects string", self.cur.literal),
            );
        }

        let mut args = String::new();
        while self.peek.token_type == TokenType::String {
            self.next_token();
            args.push_str(&self.cur.literal);
            if self.peek.token_type == TokenType::String {
                args.push(' ');
            }
        }
        args
    }

    /// `Copy "string"...`
    fn parse_copy(&mut self) -> Command {
        let mut cmd = Command::new(TokenType::Copy, self.cur.clone());
        cmd.args = self.collect_strings();
        cmd
    }

    /// `Env KEY "value"`
    fn parse_env(&mut self) -> Command {
        let mut cmd = Command::new(TokenType::Env, self.cur.clone());

        cmd.options = self.peek.literal.clone();
        self.next_token();

        if self.peek.token_type != TokenType::String {
            self.error(
                self.peek.clone(),
                format!("{} expects string", self.cur.literal),
            );
        }

        cmd.args = self.peek.literal.clone();
        self.next_token();
        cmd
    }

    /// `Source <path>.tape` — inlines the referenced tape (one level deep;
    /// `Source` and `Output` commands inside it are filtered out).
    fn parse_source(&mut self) -> Vec<Command> {
        let cmd = Command::new(TokenType::Source, self.cur.clone());

        if self.peek.token_type != TokenType::String {
            self.error(self.cur.clone(), "Expected path after Source");
            self.next_token();
            return vec![cmd];
        }

        let loaded = load_source(&self.peek.literal);
        let cmds = loaded.unwrap_or_else(|msg| {
            self.error(self.peek.clone(), msg);
            vec![cmd]
        });
        self.next_token();
        cmds
    }

    /// `Screenshot <path>.png` and `Capture <path>.txt` (vhs_rs extension:
    /// dump the screen as plain text) — a command taking one path argument
    /// with a required extension.
    fn parse_path_command(&mut self, tt: TokenType, ext: &str) -> Command {
        let mut cmd = Command::new(tt, self.cur.clone());

        if self.peek.token_type != TokenType::String {
            self.error(self.cur.clone(), format!("Expected path after {tt}"));
            self.next_token();
            return cmd;
        }

        let path = self.peek.literal.clone();
        if !path.ends_with(ext) {
            self.error(
                self.peek.clone(),
                format!("Expected file with {ext} extension"),
            );
            self.next_token();
            return cmd;
        }

        cmd.args = path;
        self.next_token();
        cmd
    }
}

fn load_source(src_path: &str) -> Result<Vec<Command>, String> {
    let path = Path::new(src_path);
    if path.extension().is_none_or(|e| e != "tape") {
        return Err("Expected file with .tape extension".into());
    }
    if !path.exists() {
        return Err(format!("File {src_path} not found"));
    }
    let src_tape =
        std::fs::read_to_string(path).map_err(|_| format!("Unable to read file: {src_path}"))?;
    if src_tape.is_empty() {
        return Err(format!("Source tape: {src_path} is empty"));
    }

    let mut parser = Parser::new(&src_tape);
    let mut cmds = parser.parse();
    if cmds.iter().any(|c| c.command_type == TokenType::Source) {
        return Err("Nested Source detected".into());
    }
    let errors = parser.errors().len();
    if errors > 0 {
        return Err(format!("{src_path} has {errors} errors"));
    }

    // Dropped so it can't overwrite the parent tape's output.
    cmds.retain(|c| c.command_type != TokenType::Output);
    for c in &mut cmds {
        c.source = src_path.into();
    }
    Ok(cmds)
}

fn scope_literal(token: &Token) -> Option<&'static str> {
    match token.token_type {
        TokenType::String if token.literal == "Line" => Some("Line"),
        TokenType::String if token.literal == "Screen" => Some("Screen"),
        TokenType::Screen => Some("Screen"),
        TokenType::Output => Some("Output"),
        _ => None,
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Output extensions vhs_rs can produce (besides `dir/` for PNG frames).
/// `.mp4` and `.webm` additionally need ffmpeg at run time.
pub(crate) const SUPPORTED_OUTPUTS: &[&str] = &[
    ".gif", ".mp4", ".webm", ".png", ".txt", ".ascii", ".test", ".cast", ".jsonl",
];

/// Upper bound for `Set Rows` / `Set Columns`; keeps canvases allocatable.
const MAX_GRID: usize = 1000;

/// Settings that may change mid-tape (everything else is frozen once the
/// terminal has spawned, because canvas geometry is fixed).
pub(crate) fn is_runtime_setting(name: &str) -> bool {
    matches!(
        name,
        "TypingSpeed" | "WaitTimeout" | "WaitPattern" | "PlaybackSpeed" | "Theme"
    )
}

/// Whether a command needs the terminal, so geometry is frozen from it on.
pub(crate) fn starts_commands(cmd: &Command) -> bool {
    use TokenType::*;
    !matches!(cmd.command_type, Set | Env | Output | Require | Illegal)
}

/// Post-parse validation: catches VHS-grammar-valid constructs that vhs_rs
/// cannot execute, so `vhs_rs check` fails fast with precise positions.
pub fn validate(commands: &[Command]) -> Vec<ParseError> {
    let mut errors = Vec::new();
    let mut started = false;
    let mut sized: Vec<&str> = Vec::new();

    for cmd in commands {
        match cmd.command_type {
            TokenType::Output => {
                let ext = cmd.options.as_str();
                if !cmd.args.ends_with('/') && !SUPPORTED_OUTPUTS.contains(&ext) {
                    errors.push(ParseError::new(
                        cmd.token.clone(),
                        format!(
                            "unsupported output format {}; vhs_rs supports {}",
                            ext,
                            SUPPORTED_OUTPUTS.join("/")
                        ),
                    ));
                }
            }
            TokenType::Set => {
                // Ignored at run time, with a warning, so nothing to check.
                if started && !is_runtime_setting(&cmd.options) {
                    continue;
                }
                let conflict = match cmd.options.as_str() {
                    "Width" => "Columns",
                    "Columns" => "Width",
                    "Height" => "Rows",
                    "Rows" => "Height",
                    _ => continue,
                };
                if sized.contains(&conflict) {
                    errors.push(ParseError::new(
                        cmd.token.clone(),
                        format!("cannot set both {conflict} and {}", cmd.options),
                    ));
                }
                sized.push(&cmd.options);
                if matches!(cmd.options.as_str(), "Rows" | "Columns")
                    && !cmd
                        .args
                        .parse()
                        .is_ok_and(|n: usize| (1..=MAX_GRID).contains(&n))
                {
                    errors.push(ParseError::new(
                        cmd.token.clone(),
                        format!(
                            "{} must be a whole number from 1 to {MAX_GRID}",
                            cmd.options
                        ),
                    ));
                }
            }
            _ => started |= starts_commands(cmd),
        }
    }

    errors
}
