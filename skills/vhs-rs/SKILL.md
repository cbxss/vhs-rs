---
name: vhs-rs
description: Drive, test and record terminal programs with vhs-rs. Use when a task involves an interactive terminal app (a TUI, editor, prompt or REPL) that needs keystrokes and screen reads, when checking how a CLI's output looks, when writing regression tests for terminal output, or when making a GIF, screenshot or video of a terminal for a README or docs.
---

# vhs-rs

vhs-rs runs a real shell in a real PTY, sends keystrokes, checks what is on screen, and renders it to GIF or PNG. If it isn't installed, `npx -y @cbxss/vhs-rs` works in place of `vhs-rs` everywhere below.

## Pick a mode

- **Scripted** (tests, GIFs): write a `.tape` and run `vhs-rs run --json file.tape`.
- **Exploring a program step by step**: use the `terminal_*` MCP tools if they are available. Otherwise pipe tape lines into `vhs-rs repl`, which answers each with a line of JSON.

## Write a tape

```elixir
Output demo.gif
Set Columns 80
Set Rows 20
Set TypingSpeed 40ms

Type "echo $((6 * 7))"
Enter
Wait
Assert /(?m)^42$/
Screenshot proof.png
Sleep 1s
```

- `Set` lines come first. `Output` accepts `.gif`, `.png`, `.txt`, `.cast`, and `.mp4`/`.webm` (these two need ffmpeg).
- `Wait` with no pattern waits for the shell prompt. Inside a full-screen program there is no prompt, so use `Wait+Screen /pattern/`.
- Keys: `Enter`, `Tab`, `Escape`, `Up 3`, `Ctrl+C`, `Alt+x`, `Shift+Tab`.
- `Hide` and `Show` cut setup steps out of the recording.
- Set `TypingSpeed 0ms` in tests. Keep it at 30-60ms, and end with `Sleep 1s` or more, in demos.

## Get assertions right

- Patterns match all visible text, **including the command you typed**. `Assert /hello/` passes on `echo hello` even if nothing ran. Use `Assert+Output /hello/`, which sees only what the most recent command printed.
- `Wait+Output@60s /PASS:/` waits for a command to print something. Follow it with a plain `Wait` before typing the next command.
- A failing command doesn't fail the tape. To check one program's exit status, use `vhs-rs exec --json -o out.gif -- program args` and read `process.exit_code` or `process.signal`; `--tape` sends it keys. In a shell session, type `cmd; echo "status:$?"` and assert `/(?m)^status:0$/`.
- Never use `Sleep` to wait for something to finish. Use `Wait`.

## Keep secrets out of what you share

Pass `--redact-env NAME` for each environment variable whose value could appear, and `--redact TEXT` for other strings such as a home directory. They are masked in every file and in the report. To mask a recording you already have, use `vhs-rs render old.jsonl --redact-env NAME -o clean.gif`.

## Read the result

`run --json` prints one object. Check `exit_code`: 0 passed, 1 assertion failed, 2 tape syntax error, 3 wait timed out, 4 runtime error, 5 the program run by `exec` failed. On failure, `failure.command_index` names the command, that command's `detail.screen_text` is exactly what was on screen, and `<name>.failure.png` is a picture of it. Read the screen text before changing the tape.

After making a GIF or screenshot, look at the image before calling it done.
