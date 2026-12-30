//! Lexer + parser integration tests, ported from VHS's Go test suites
//! (vhs/lexer/lexer_test.go, vhs/parser/parser_test.go), plus vhs_rs-specific
//! tests for the Assert/Capture extensions and the validate() pass.

use vhs_rs::lexer::Lexer;
use vhs_rs::parse_tape;
use vhs_rs::parser::Parser;
use vhs_rs::token::TokenType;

mod common;
use common::TempTape;

use TokenType::*;

fn assert_tokens(input: &str, expected: &[(TokenType, &str)]) {
    let mut lexer = Lexer::new(input);
    for (i, want) in expected.iter().enumerate() {
        let tok = lexer.next_token();
        assert_eq!((tok.token_type, tok.literal.as_str()), *want, "token {i}");
    }
}

/// Parses `tape` without errors and compares (type, options, args).
fn assert_commands(tape: &str, expected: &[(TokenType, &str, &str)]) {
    let mut p = Parser::new(tape);
    let cmds = p.parse();
    assert!(p.errors().is_empty(), "{tape}: {:?}", p.errors());
    let got: Vec<_> = cmds
        .iter()
        .map(|c| (c.command_type, c.options.as_str(), c.args.as_str()))
        .collect();
    assert_eq!(got, expected, "{tape}");
}

/// Port of TestNextToken (vhs/lexer/lexer_test.go).
#[test]
fn test_next_token() {
    let input = r#"
Output examples/out.gif
Set FontSize 42
Set Padding 5
Set CursorBlink false
Type "echo 'Hello, world!'"
Enter
Type@.1 "echo 'Hello, world!'"
Left 3
Sleep 1
Right@100ms 3
ScrollUp 3
ScrollDown@100ms 2
Sleep 500ms
Ctrl+C
Enter
Ctrl+@
Ctrl+\
Alt+]
Shift+[
Sleep .1
Sleep 100ms
Sleep 2
Wait+Screen@1m /foobar/
Wait+Screen@1m /foo\/bar/
Wait+Screen@1m /foo\\/
Wait+Screen@1m /foo\\\/bar/
# comment
50%
{ "a": 1 }"#;

    let expected: &[(TokenType, &str)] = &[
        (Output, "Output"),
        (String, "examples/out.gif"),
        (Set, "Set"),
        (FontSize, "FontSize"),
        (Number, "42"),
        (Set, "Set"),
        (Padding, "Padding"),
        (Number, "5"),
        (Set, "Set"),
        (CursorBlink, "CursorBlink"),
        (Boolean, "false"),
        (Type, "Type"),
        (String, "echo 'Hello, world!'"),
        (Enter, "Enter"),
        (Type, "Type"),
        (At, "@"),
        (Number, ".1"),
        (String, "echo 'Hello, world!'"),
        (Left, "Left"),
        (Number, "3"),
        (Sleep, "Sleep"),
        (Number, "1"),
        (Right, "Right"),
        (At, "@"),
        (Number, "100"),
        (Milliseconds, "ms"),
        (Number, "3"),
        (ScrollUp, "ScrollUp"),
        (Number, "3"),
        (ScrollDown, "ScrollDown"),
        (At, "@"),
        (Number, "100"),
        (Milliseconds, "ms"),
        (Number, "2"),
        (Sleep, "Sleep"),
        (Number, "500"),
        (Milliseconds, "ms"),
        (Ctrl, "Ctrl"),
        (Plus, "+"),
        (String, "C"),
        (Enter, "Enter"),
        (Ctrl, "Ctrl"),
        (Plus, "+"),
        (At, "@"),
        (Ctrl, "Ctrl"),
        (Plus, "+"),
        (Backslash, "\\"),
        (Alt, "Alt"),
        (Plus, "+"),
        (RightBracket, "]"),
        (Shift, "Shift"),
        (Plus, "+"),
        (LeftBracket, "["),
        (Sleep, "Sleep"),
        (Number, ".1"),
        (Sleep, "Sleep"),
        (Number, "100"),
        (Milliseconds, "ms"),
        (Sleep, "Sleep"),
        (Number, "2"),
        (Wait, "Wait"),
        (Plus, "+"),
        (Screen, "Screen"),
        (At, "@"),
        (Number, "1"),
        (Minutes, "m"),
        (Regex, "foobar"),
        (Wait, "Wait"),
        (Plus, "+"),
        (Screen, "Screen"),
        (At, "@"),
        (Number, "1"),
        (Minutes, "m"),
        (Regex, r"foo\/bar"),
        (Wait, "Wait"),
        (Plus, "+"),
        (Screen, "Screen"),
        (At, "@"),
        (Number, "1"),
        (Minutes, "m"),
        (Regex, r"foo\\"),
        (Wait, "Wait"),
        (Plus, "+"),
        (Screen, "Screen"),
        (At, "@"),
        (Number, "1"),
        (Minutes, "m"),
        (Regex, r"foo\\\/bar"),
        (Comment, " comment"),
        (Number, "50"),
        (Percent, "%"),
        (Json, "{ \"a\": 1 }"),
    ];

    assert_tokens(input, expected);
}

/// Port of TestParser (vhs/parser/parser_test.go).
#[test]
fn test_parser() {
    let input = r#"
Set TypingSpeed 100ms
Set WaitTimeout 1m
Set WaitPattern /foo/
Type "echo 'Hello, World!'"
Enter
Backspace@0.1 5
Backspace@.1 5
Backspace@1 5
Backspace@100ms 5
Delete 2
Insert 2
Right 3
Left 3
Up@50ms
Down 2
ScrollUp 4
ScrollDown@100ms 2
Ctrl+C
Ctrl+L
Alt+.
Sleep 100ms
Sleep 3
Wait
Wait+Screen
Wait@100ms /foobar/"#;

    let expected: &[(TokenType, &str, &str)] = &[
        (Set, "TypingSpeed", "100ms"),
        (Set, "WaitTimeout", "1m"),
        (Set, "WaitPattern", "foo"),
        (Type, "", "echo 'Hello, World!'"),
        (Enter, "", "1"),
        (Backspace, "0.1s", "5"),
        (Backspace, ".1s", "5"),
        (Backspace, "1s", "5"),
        (Backspace, "100ms", "5"),
        (Delete, "", "2"),
        (Insert, "", "2"),
        (Right, "", "3"),
        (Left, "", "3"),
        (Up, "50ms", "1"),
        (Down, "", "2"),
        (ScrollUp, "", "4"),
        (ScrollDown, "100ms", "2"),
        (Ctrl, "", "C"),
        (Ctrl, "", "L"),
        (Alt, "", "."),
        (Sleep, "", "100ms"),
        (Sleep, "", "3s"),
        (Wait, "", "Line"),
        (Wait, "", "Screen"),
        (Wait, "100ms", "Line foobar"),
    ];

    assert_commands(input, expected);
}

/// Port of TestParserErrors (vhs/parser/parser_test.go): error Display strings
/// must match VHS's " %2d:%-2d │ %s" format exactly.
#[test]
fn test_parser_errors() {
    let input = "
Type Enter
Type \"echo 'Hello, World!'\" Enter
Foo
Sleep Bar";

    let mut p = Parser::new(input);
    let _ = p.parse();

    let expected = [
        " 2:6  │ Type expects string",
        " 4:1  │ Invalid command: Foo",
        " 5:1  │ Expected time after Sleep",
        " 5:7  │ Invalid command: Bar",
    ];

    let errors: Vec<_> = p.errors().iter().map(ToString::to_string).collect();
    assert_eq!(errors, expected);
}

/// Port of TestParseTapeFile (vhs/parser/parser_test.go).
#[test]
fn test_parse_tape_file() {
    let input = include_str!("fixtures/all.tape");

    let theme_json = r##"{ "name": "Whimsy", "black": "#535178", "red": "#ef6487", "green": "#5eca89", "yellow": "#fdd877", "blue": "#65aef7", "purple": "#aa7ff0", "cyan": "#43c1be", "white": "#ffffff", "brightBlack": "#535178", "brightRed": "#ef6487", "brightGreen": "#5eca89", "brightYellow": "#fdd877", "brightBlue": "#65aef7", "brightPurple": "#aa7ff0", "brightCyan": "#43c1be", "brightWhite": "#ffffff", "background": "#29283b", "foreground": "#b3b0d6", "selectionBackground": "#3d3c58", "cursorColor": "#b3b0d6" }"##;

    let expected: &[(TokenType, &str, &str)] = &[
        (Output, ".gif", "examples/fixtures/all.gif"),
        (Output, ".mp4", "examples/fixtures/all.mp4"),
        (Output, ".webm", "examples/fixtures/all.webm"),
        (Set, "Shell", "fish"),
        (Set, "FontSize", "22"),
        (Set, "FontFamily", "DejaVu Sans Mono"),
        (Set, "Height", "600"),
        (Set, "Width", "1200"),
        (Set, "LetterSpacing", "1"),
        (Set, "LineHeight", "1.2"),
        (Set, "Theme", theme_json),
        (Set, "Theme", "Catppuccin Mocha"),
        (Set, "Padding", "50"),
        (Set, "Framerate", "60"),
        (Set, "PlaybackSpeed", "2"),
        (Set, "TypingSpeed", ".1s"),
        (Set, "LoopOffset", "60.4%"),
        (Set, "LoopOffset", "20.99%"),
        (Set, "CursorBlink", "false"),
        (Sleep, "", "1s"),
        (Sleep, "", "500ms"),
        (Sleep, "", ".5s"),
        (Sleep, "", "0.5s"),
        (Type, ".5s", "All"),
        (Type, "500ms", "All"),
        (Type, "", "Double Quote"),
        (Type, "", "\"Single\" Quote"),
        (Type, "", r#""Backtick" 'Quote'"#),
        (Backspace, "", "1"),
        (Backspace, "", "2"),
        (Backspace, "1s", "3"),
        (Delete, "", "1"),
        (Delete, "", "2"),
        (Delete, "1s", "3"),
        (Insert, "", "1"),
        (Insert, "", "2"),
        (Insert, "1s", "3"),
        (Down, "", "1"),
        (Down, "", "2"),
        (Down, "1s", "3"),
        (PageDown, "", "1"),
        (PageDown, "", "2"),
        (PageDown, "1s", "3"),
        (ScrollDown, "", "1"),
        (ScrollDown, "", "2"),
        (ScrollDown, "1s", "3"),
        (Enter, "", "1"),
        (Enter, "", "2"),
        (Enter, "1s", "3"),
        (Space, "", "1"),
        (Space, "", "2"),
        (Space, "1s", "3"),
        (Tab, "", "1"),
        (Tab, "", "2"),
        (Tab, "1s", "3"),
        (Left, "", "1"),
        (Left, "", "2"),
        (Left, "1s", "3"),
        (Right, "", "1"),
        (Right, "", "2"),
        (Right, "1s", "3"),
        (Up, "", "1"),
        (Up, "", "2"),
        (Up, "1s", "3"),
        (PageUp, "", "1"),
        (PageUp, "", "2"),
        (PageUp, "1s", "3"),
        (ScrollUp, "", "1"),
        (ScrollUp, "", "2"),
        (ScrollUp, "1s", "3"),
        (Down, "", "1"),
        (Down, "", "2"),
        (Down, "1s", "3"),
        (Ctrl, "", "C"),
        (Ctrl, "", "L"),
        (Ctrl, "", "R"),
        (Alt, "", "."),
        (Alt, "", "L"),
        (Alt, "", "i"),
        (Hide, "", ""),
        (Show, "", ""),
    ];

    assert_commands(input, expected);
}

/// Port of TestParseCtrl (vhs/parser/parser_test.go), via full parses.
#[test]
fn test_parse_ctrl() {
    for (tape, args) in [
        ("Ctrl+Shift+Alt+C", "Shift Alt C"),
        ("Ctrl+Left", "Left"),
        ("Ctrl+Right", "Right"),
        ("Ctrl+Up", "Up"),
        ("Ctrl+Down", "Down"),
        ("Ctrl+Alt+Left", "Alt Left"),
        ("Ctrl+Alt+Right", "Alt Right"),
        ("Ctrl+Alt+Up", "Alt Up"),
        ("Ctrl+Alt+Down", "Alt Down"),
        ("Ctrl+Backspace", "Backspace"),
        ("Ctrl+Space", "Space"),
    ] {
        assert_commands(tape, &[(Ctrl, "", args)]);
    }
    // Modifiers must come before the key.
    for tape in ["Ctrl+Shift+C+Alt", "Ctrl+Shift+C+Alt+C"] {
        assert!(!parse_errors_of(tape).is_empty(), "{tape}");
    }
}

fn parse_errors_of(tape: &str) -> Vec<vhs_rs::error::ParseError> {
    let mut p = Parser::new(tape);
    let _ = p.parse();
    p.into_errors()
}

/// Port of TestParseSource (vhs/parser/parser_test.go).
#[test]
fn test_parse_source_ok() {
    let src = TempTape::new("src_ok", "Type \"echo 'Welcome to VHS!'\"");
    let tape = format!("Source \"{}\"", src.path());

    let mut p = Parser::new(&tape);
    let cmds = p.parse();
    assert!(
        p.errors().is_empty(),
        "expected no errors, got {:?}",
        p.errors()
    );
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].command_type, Type);
    assert_eq!(cmds[0].args, "echo 'Welcome to VHS!'");
    assert_eq!(cmds[0].source, src.path());
}

#[test]
fn test_parse_source_not_found() {
    let missing = std::env::temp_dir().join(format!(
        "vhs_rs_test_{}_source_missing.tape",
        std::process::id()
    ));
    let missing = missing.to_string_lossy().into_owned();
    let errors = parse_errors_of(&format!("Source \"{missing}\""));
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, format!("File {missing} not found"));
}

#[test]
fn test_parse_source_wrong_extension() {
    let errors = parse_errors_of("Source x.vhs");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, "Expected file with .tape extension");
}

#[test]
fn test_parse_source_missing_path() {
    let errors = parse_errors_of("Source");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, "Expected path after Source");
}

#[test]
fn test_parse_source_nested() {
    let src = TempTape::new(
        "src_nested",
        "Type \"echo 'Welcome to VHS!'\"\nSource magic.tape\nType \"goodbye\"\n",
    );
    let errors = parse_errors_of(&format!("Source \"{}\"", src.path()));
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, "Nested Source detected");
}

/// Port of TestParseScreeenshot (vhs/parser/parser_test.go).
#[test]
fn test_parse_screenshot() {
    let errors = parse_errors_of("Screenshot step_one_screenshot.jpg");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, "Expected file with .png extension");

    let errors = parse_errors_of("Screenshot");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, "Expected path after Screenshot");
}

// ---------------------------------------------------------------------------
// vhs_rs extensions: Assert, Capture, validate(), Home
// ---------------------------------------------------------------------------

#[test]
fn test_assert_default_scope_is_screen() {
    assert_commands("Assert /foo/", &[(Assert, "", "Screen foo")]);
}

#[test]
fn test_assert_with_timeout() {
    assert_commands("Assert+Line@5s /x/", &[(Assert, "5s", "Line x")]);
}

#[test]
fn test_screen_command() {
    assert_commands("Screen", &[(Screen, "", "")]);
}

#[test]
fn test_assert_requires_regex() {
    let errors = parse_errors_of("Assert");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, "Assert expects /regex/");
}

/// The backslash used to swallow the line break, or crash at end of input.
#[test]
fn test_regex_ending_in_backslash() {
    let errors = parse_errors_of("Wait /foo\\");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].msg.starts_with("Invalid regular expression"));

    let errors = parse_errors_of("Wait /foo\\\nBogus\n");
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[1].msg, "Invalid command: Bogus");
}

#[test]
fn test_assert_rejects_bad_regex() {
    let errors = parse_errors_of("Assert /foo(/");
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].msg.contains("Invalid regular expression"),
        "unexpected message: {}",
        errors[0].msg
    );
}

#[test]
fn test_capture() {
    assert_commands("Capture out.txt", &[(Capture, "", "out.txt")]);

    let errors = parse_errors_of("Capture out.png");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].msg, "Expected file with .txt extension");
}

#[test]
fn test_validate_outputs() {
    for ok in ["x.gif", "x.mp4", "x.webm", "frames/"] {
        let (_, errors) = parse_tape(&format!("Output {ok}\nType \"hi\"\n"));
        assert!(errors.is_empty(), "{ok}: {errors:?}");
    }
    let (_, errors) = parse_tape("Output x.avi\n");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].msg.contains("unsupported output format .avi"));
}

#[test]
fn test_validate_grid_size() {
    let (_, errors) = parse_tape("Set Rows 10\nSet Columns 40\nType \"x\"\n");
    assert!(errors.is_empty(), "{errors:?}");
    for (tape, want) in [
        (
            "Set Width 900\nSet Columns 40\n",
            "cannot set both Width and Columns",
        ),
        (
            "Set Rows 4\nSet Height 900\n",
            "cannot set both Rows and Height",
        ),
        ("Set Rows 0\n", "Rows must be a whole number"),
        ("Set Columns 9999\n", "Columns must be a whole number"),
        ("Set Columns wide\n", "Columns must be a whole number"),
    ] {
        let (_, errors) = parse_tape(tape);
        assert_eq!(errors.len(), 1, "{tape}: {errors:?}");
        assert!(errors[0].msg.contains(want), "{tape}: {}", errors[0].msg);
    }
}

#[test]
fn test_validate_allows_mid_tape_geometry_set() {
    // VHS ignores these with a warning; tests/outputs.rs checks that we do.
    let (_, errors) = parse_tape("Type \"x\"\nSet FontSize 20\nSet Rows 0\n");
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
}

/// vhs_rs fix over VHS: `Home` is a working keypress (VHS defines the token but
/// never wires it into the parser).
#[test]
fn test_home_keypress() {
    assert_commands("Home 2", &[(Home, "", "2")]);
}
