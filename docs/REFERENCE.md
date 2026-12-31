# Reference

[Quickstart and examples](../README.md) · [TypeScript SDK](../npm/vhs-rs/README.md)

## For agents

This is the part built for scripts and AI agents driving vhs-rs in a loop.
The exit codes, JSON shape, forensics naming, and determinism rules below are
stable API.

`vhs-rs run --json` prints one JSON object on stdout: a record per command
(with line numbers and timing), every artifact written, and on failure the
exact screen text at the moment the check ran — so the caller can see *why* a
pattern missed without opening a single file.

```jsonc
{
  "version": 1,
  "tape": "demo.tape",
  "status": "assert_failed",        // success | assert_failed | parse_error
  "exit_code": 1,                   //   | wait_timeout | runtime_error | command_failed
  "term": { "cols": 77, "rows": 21, "shell": "bash" },
  "commands": [
    { "index": 3, "line": 9, "col": 1, "command": "Wait Line",
      "status": "ok", "elapsed_ms": 132 },
    // `command` is the rendered form; the tape syntax for this line is
    // `Assert+Screen /status: 42/`.
    { "index": 4, "line": 11, "col": 1, "command": "Assert Screen status: 42",
      "status": "failed",
      "detail": { "matched": false, "regex": "status: 42", "scope": "Screen",
                  "screen_text": "> echo status: 41\nstatus: 41\n>" } },
    { "index": 5, "line": 12, "col": 1, "command": "Screenshot proof.png",
      "status": "skipped" }          // commands after a failure are skipped
  ],
  "failure": { "command_index": 4, "reason": "assert_failed",
               "message": "Assert /status: 42/ did not match Screen" },
  "artifacts": [
    { "path": "demo.failure.txt", "kind": "failure_text" },
    { "path": "demo.failure.png", "kind": "failure_png" }
  ]
}
```

Details an agent can rely on:

- `run --json` prints a run report on **every** exit path, parse errors
  included (`status: "parse_error"`, plus a top-level `errors` array with
  `{line, col, message}` diagnostics) — one schema to parse, keyed on
  `status`. Even SIGINT/SIGTERM produce a final (partial) report.
- `failure.reason` matches `status` except when a more specific cause is
  known: `child_exited` (the shell or program exited — a longer timeout won't help),
  `run_timeout` (`--timeout` expired), or `interrupted` (signal).
- `vhs-rs run --timeout 60s …` puts a wall-clock budget on the whole run:
  on expiry it exits 4 with reason `run_timeout` — and still writes the
  report and failure forensics. Prefer this over killing the process.
- On a failed Wait/Assert, `detail.screen_text` is always the **full**
  screen; Line-scoped checks also carry `detail.line_text`, the single line
  the regex ran against, and Output-scoped checks carry `detail.output_text`,
  the last 200 lines of what the command printed (`null` if none had started).
- `Screen` is the cheap readback command: it drains the PTY and returns
  `{screen_text, cursor:{col,row,visible}}` in that command's `detail`.
- Tapes read from stdin (`vhs-rs run -`) name their forensics
  `stdin.failure.txt` / `stdin.failure.png`.

### Run one command

`vhs-rs exec [options] -- program args` runs a program directly in the terminal
and waits for it to exit. There is no shell, so arguments arrive exactly as
given and no command line is echoed; use `-- sh -c '...'` for pipes and
variables.

| option | |
| --- | --- |
| `-o`, `--output PATH` | write a recording or capture, repeatable; same formats as `Output` |
| `--record x.jsonl` | stream the timeline while the program runs |
| `--tape PATH` | tape that sends keys and checks the screen (`-` for stdin) |
| `--timeout 5m` | stop the program after this long; there is no limit by default |
| `--json`, `--quiet` | as for `run` |

The JSON report is the same as for `run`, plus `process`:

```jsonc
"process": { "argv": ["cargo", "test"], "status": "exited", "exit_code": 101 }
"process": { "argv": ["./server"], "status": "signaled", "signal": 9, "signal_name": "SIGKILL" }
"process": { "argv": ["./server"], "status": "unfinished" }
```

- `process.exit_code` is the program's. The top-level `exit_code` is vhs-rs's.
- A non-zero code or a signal gives the run `status: "command_failed"` and exit
  code 5. A failed `Wait` or `Assert`, a timeout or an interruption takes
  precedence, and `process` is still reported.
- `unfinished` means vhs-rs stopped the program because the run ended first.
- A program that can't be started is a `runtime_error` without `process`.
- `signal_name` is left out for signals without a name.
- `argv` is in the report, and in recordings, so [mask](#redaction) any secrets
  in it.
- Without `--tape`, `tape` is `"exec"` and failure screenshots are named after
  the first output, or `exec.failure.png`.

After the tape's last command the run continues until the program exits. A tape
starts at once instead of waiting for a prompt, so begin with
`Wait+Screen /pattern/`. Typing after the program exited fails with reason
`child_exited`. `Set Shell` is an error.

### Driving vhs-rs live

`vhs-rs repl` keeps one PTY alive while stdin supplies one tape-language line
at a time. Stdout is newline-delimited JSON only, flushed after every response;
warnings stay on stderr. The first line is `{"kind":"ready","version":1}`.
The shell spawns lazily on the first action command, then a one-time
`{"kind":"term","cols":77,"rows":21,"shell":"bash"}` follows.

Each input line produces at least one response:

```jsonc
{"kind":"command","index":0,"input_line":1,"command":"Type echo hi","status":"ok","elapsed_ms":512}
{"kind":"empty","input_line":2}
{"kind":"parse_error","input_line":3,"errors":[{"line":1,"col":1,"message":"Invalid command: Foo"}]}
{"kind":"report", "version":1, "status":"success", "exit_code":0, ...}
```

Multi-command lines emit one `command` response per command, with a
session-monotonic `index`. A line with parse errors is atomic: nothing from
that line runs. Failed commands do **not** abort the REPL unless `--strict` is
set; the agent can inspect the failure response and choose the next command.
Use `--timeout 60s` as the session budget and prefer bounded waits like
`Wait@2s /ready/`: a blocking `Wait` blocks the REPL until it matches or times
out. Long sessions keep the in-memory event log, so the intended long-running
workflow is `vhs-rs repl --record session.jsonl` followed by `vhs-rs render`;
bounded retention is a future extension, not part of protocol v1.

### Record by hand

`vhs-rs record [demo.gif]` opens a plain shell of the same kind as yours and
writes the file when it exits. Any `render` format works.

| option | default | |
| --- | --- | --- |
| `--columns`, `--rows` | 80, 24 | size, at most your window's |
| `--theme` | Catppuccin Mocha | |
| `--idle-limit` | 2s | shorten longer pauses to this |
| `--my-shell` | off | your own shell setup, prompt and aliases |
| `--save x.jsonl` | off | keep the recording for `render` |
| `-- program args` | | record this instead of a shell |

The size is fixed for the whole recording; resizing your window doesn't change
it. Keystrokes are not stored, so a hidden password prompt stays hidden. A saved
recording holds everything that was on screen, even if it was cleared later, and
is readable only by you. Check it before sharing.

### MCP server

`vhs-rs mcp` speaks the Model Context Protocol over stdio and manages one
terminal, opened on first use (100x30, bash) and closed with the connection.

| tool | what it does |
| --- | --- |
| `terminal_open` | fresh terminal with a chosen `shell`, `columns`, `rows`, `theme` |
| `terminal_type` | type `text`, with `submit` to press Enter |
| `terminal_press` | press a `key` or chord, `count` times |
| `terminal_wait` | wait for a `pattern`, or for the prompt |
| `terminal_screen` | screen text and cursor |
| `terminal_screenshot` | PNG image, also saved to `path` if given |
| `terminal_record` | save the session to `path` (`.gif`, `.cast`, ...) on close |
| `terminal_close` | end the session and write recordings |
| `tape_run` | run a whole tape separately and return its JSON report |

Actions return the screen shortly afterwards. Failures are tool errors that
include the screen.

### Record now, render later

`--record` on `run` or `repl` streams a native JSONL timeline as the session
runs. `Output x.jsonl` does the same from a tape. The first line is a header
with replay metadata:

```jsonc
{"kind":"header","version":1,"cols":77,"rows":21,"shell":"bash","tape":"demo.tape",
 "theme":{...},"render":{...},"cursor_blink":true,
 "max_fps":50.0,"playback_speed":1.0,"loop_offset":null}
```

Following lines are append-only events with microsecond timestamps:

```jsonc
{"kind":"output","t_us":1234,"data":"..."}
{"kind":"resize","t_us":2000,"cols":100,"rows":30}
{"kind":"visibility","t_us":3000,"visible":false}
{"kind":"theme","t_us":4000,"theme":{...}}
{"kind":"command","t_us":5000,"index":3,"line":9,"command":"Wait Line","status":"ok","elapsed_ms":132}
{"kind":"exit","t_us":6000}
```

Render without re-running:

```sh
vhs-rs render session.jsonl -o replay.gif -o final.png -o final.txt
vhs-rs render session.cast -o replay.gif --theme Dracula --idle-limit 2s --speed 1.5
```

The recorded grid is authoritative. Output dimensions are re-derived from the
grid, font, and render options, so changing `--theme` or `--font-size` changes
pixels without changing terminal content. `--idle-limit` caps long quiet gaps,
and hidden spans are cut the same way VHS cuts `Hide`/`Show` sections.

### Redaction

`run`, `exec`, `record`, `render`, `repl` and `mcp` can mask known strings:

| | |
| --- | --- |
| `--redact-env NAME` | mask the value of `$NAME`; repeatable |
| `--redact TEXT` | mask `TEXT`; repeatable. Other users of the machine can read arguments, so use it for names and paths, not secrets |
| `VHS_RS_REDACT` | a JSON array of strings, such as `["abc","def"]`, for programs that start vhs-rs. The recorded program doesn't inherit it |

An unset or empty variable, or a blank string, is an error (exit code 2) and
nothing runs. Each character becomes `*`, so the layout stays the same and the
length is visible.

**What is masked.** Pictures, video, `.txt`, `.cast` and `.jsonl` files, failure
forensics, the JSON report, REPL, SDK and MCP responses, and error messages,
including commands, patterns and file paths quoted in them. A file whose name
contains a string keeps its name on disk, but the report shows it masked.
`Wait` and `Assert` still match the real text. `record` shows you the real
screen while you work.

**How.** The screen is masked, not the program's output, so colors, cursor
movement, chunks and line wrapping (the terminal's, or a program's inside a box)
don't matter. From the second character on, a string is also masked while it is
incomplete at the cursor, at the right edge or top of the screen, or next to an
ellipsis. Each line of a multi-line string is masked too, if it has at least 4
characters. With redaction on, `.jsonl` and `.cast` files hold redraws of the
masked screen instead of the program's output, so window titles, text that was
never visible and scrollback are not in them.

**What is not.** Only the strings you give are masked, as written: not encoded
forms (base64, URL escapes), nor pieces shown on their own, such as the last
four characters, a string split over two `Type` commands in the report, or one
that wraps next to other text in side-by-side panes. Files that your commands
write themselves are not touched. Check what you share.

`vhs-rs check --json` prints `{"ok", "commands", "errors": [{"line", "col", "message"}]}`.

Two runs of the same tape produce byte-identical `.txt` artifacts — diff them
and you have a regression test (this repo's own test suite does exactly that,
see [`tests/golden.rs`](../tests/golden.rs)). vhs-rs makes this hold by pinning
the shell (`bash --noprofile --norc -i`), the prompts (`> `, which the
default `Wait` pattern matches, and `PS2="... "`, which deliberately doesn't —
a shell stuck on an unclosed quote times out instead of passing), `TERM`, `COLORTERM`, and
the locale, and by waiting for the prompt before the first keystroke. It also sets `VHS_RS=1` in the child so
your scripts can tell they're being recorded.

One caveat: everything else in the environment is inherited. If a command's
output depends on some variable, pin it in the tape:

```elixir
Env LS_COLORS "di=01;34:ex=01;32"
```

## The tape language

vhs-rs supports VHS-style tapes. Use `vhs-rs check` to identify unsupported
commands or settings before execution. Rendering and behavior can differ; the
following reference describes vhs-rs's supported commands and limits.

### Supported

`Type`, every key (`Enter`, `Tab`, `Backspace`, arrows, `PageUp`/`PageDown`,
`Home`/`End`, …) with `[@speed] [count]`, chords (`Ctrl+Shift+O`, `Alt+.`),
`Sleep`, `Wait[+Line|+Screen|+Output][@timeout] [/re/]`, `Screen`, `Screenshot`,
`Hide`/`Show`, `Require`, `Env`, `Source`, `Copy`/`Paste`,
`Output .gif/.mp4/.webm/.png/.txt/.ascii/.test/.cast/.jsonl` or a directory
such as `frames/`, and `Set` for the full VHS
settings list. Arrow keys respect application cursor mode, so vim and fzf
behave.

### New

| command | what it does |
| --- | --- |
| `Assert[+Screen\|+Line\|+Output][@timeout] /re/` | fail the run (exit 1) if the pattern isn't on screen; with `@timeout` it retries until the deadline |
| `Capture x.txt` | dump the screen as plain text, right now |
| `Screen` | return the current screen text and cursor in JSON command detail |
| `Output x.jsonl` | native vhs-rs timeline for later `render` |
| `Output x.cast` | asciicast v3 event log ([asciinema](https://asciinema.org) format) |
| `Output x.png` | final frame as a PNG |

### Checking one command's output

`Assert+Output /re/` and `Wait+Output /re/` see only what the most recent shell
command printed. The command line you typed, the prompts and everything printed
earlier are left out.

- The text reads as it would on screen, so a progress bar shows its last state,
  and lines wrap at the terminal's width. Up to 10,000 lines that scrolled off
  the screen are included. Blank lines at either end are dropped, so `/^ok$/`
  matches a command that printed only `ok`.
- After `Enter`, nothing matches until the new command starts. If the line runs
  nothing, because it was empty or had a syntax error, there is no output to
  match.
- Put a `Wait` between commands. A line typed while a command is still running
  counts as input to that command, and is part of its output if it is echoed.
- Inside a program such as `python3`, the output is everything that program has
  printed since it started, including what you type into it.
- With `vhs-rs exec`, the output is everything the program has printed.
- In a shell session it works in `bash`, `zsh` and `fish`, which vhs-rs sets up to report where
  commands start. In other shells it is a runtime error. Don't replace
  `PROMPT_COMMAND` or `PS0` in bash, or `PS1` or `PS2` in zsh: they carry those
  reports. Changing `PS1` in bash is fine.

### Different or dropped

- `Output x.mp4` / `x.webm` need ffmpeg on `PATH`. Without it the run fails
  before the first command, with exit code 4. `LoopOffset` applies to GIFs only.
- `Output frames/` (trailing slash) writes complete `frame-00001.png`, ... at
  `Framerate` frames per second and replaces frames from an earlier run. VHS
  writes separate text and cursor layers instead.
- `Copy`/`Paste` use an internal clipboard, never the system one.
- `Set FontFamily` takes an installed font or a comma-separated list, and falls
  back to the embedded JetBrains Mono with a warning. See [Fonts](#fonts).
- `ScrollUp`/`ScrollDown` send real mouse-wheel events when the program has
  enabled mouse reporting (vim, htop, fzf); otherwise they warn and do nothing.

### Things that will bite you exactly once

- Quote absolute paths: `/` starts a regex, so it's `Screenshot "/tmp/x.png"`.
- `Wait` defaults to scope `Line` (the cursor's row — right for "is the prompt
  back"). `Assert` defaults to `Screen` (right for "did it print anywhere").
- Strings have no escape sequences. `Type "printf '\n'"` sends a literal
  backslash-n to the shell, which is usually what you want.
- After the first action command, only `TypingSpeed`, `WaitTimeout`,
  `WaitPattern`, `PlaybackSpeed`, and `Theme` can still be `Set`. Others are
  ignored with a warning, because the picture's size is fixed by then. `Env`
  and `Set Shell` are the exception: they apply wherever they appear.
- Programs can ask the terminal for its cursor position, colors and type, and
  get the answers xterm.js gives.

### Fonts

Each character is drawn from the first of these that has it: the `FontFamily`
font, embedded JetBrains Mono, embedded Nerd Font symbols, any font installed on
the machine (color emoji and CJK fonts first), an embedded monochrome emoji
font, and finally `□`.

Installed fonts differ between machines, and so does the picture. For identical
images everywhere, set `VHS_RS_NO_SYSTEM_FONTS=1` in the environment that runs
vhs-rs; only embedded fonts are then used. Text output never depends on fonts.

### Settings

Defaults match VHS: 1200×600 canvas, padding 60, font size 22, typing speed
50ms, wait timeout 15s, wait pattern `>$`. `Columns` and `Rows` set the exact terminal
size instead of `Width` and `Height`. Plus `Theme` (348 built-in names or
inline JSON), `WindowBar` (`Colorful`, `ColorfulRight`, `Rings`, `RingsRight`),
`BorderRadius`, `Margin`/`MarginFill`, `LetterSpacing`, `LineHeight`,
`Framerate` (GIF max fps, capped at 50), `PlaybackSpeed`, `LoopOffset`,
`CursorBlink` (on by default), and `Shell` (`bash`, `sh`, `zsh`, `fish` — each
spawned with its no-config flags).
