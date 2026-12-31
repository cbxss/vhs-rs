# vhs-rs

**Turn your VHS tapes into tests: fail CI when the terminal shows the wrong thing.**

One binary records or scripts a real terminal, checks what appears on screen, and records
it as a GIF, screenshot or video. Use `.tape` files, TypeScript, or let an AI
agent drive.

<img alt="vhs-rs edits a file in vi, verifies the saved result, and captures a screenshot" src="https://raw.githubusercontent.com/cbxss/vhs-rs/main/examples/readme.gif" width="700" />

[![CI](https://github.com/cbxss/vhs-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/cbxss/vhs-rs/actions/workflows/ci.yml)
[![npm](https://img.shields.io/npm/v/@cbxss/vhs-rs)](https://www.npmjs.com/package/@cbxss/vhs-rs)
[![crates.io](https://img.shields.io/crates/v/vhs-rs)](https://crates.io/crates/vhs-rs)

[Showcase source](https://github.com/cbxss/vhs-rs/blob/main/examples/readme.tape) ·
[More examples](https://github.com/cbxss/vhs-rs/tree/main/examples)

## Compared to VHS

vhs-rs runs [VHS](https://github.com/charmbracelet/vhs)'s tape language and adds
checks, reports and live control. Compared with VHS 2:

|  | VHS | vhs-rs |
| --- | --- | --- |
| Needs installed | ffmpeg | A shell |
| Fail when the screen is wrong | Compare text output yourself | `Assert /regex/`, exit code 1, screenshot of the failure |
| Record by hand | Writes a tape to edit and run | Writes the GIF |
| Machine-readable results | No | JSON report |
| Change theme or speed later | Run the tape again | Re-render the recording |
| Live control | No | TypeScript, JSON REPL, MCP |
| GIF, PNG | Yes | Yes |
| MP4, WebM | Yes | Yes, with ffmpeg installed |
| Windows | Yes | No |

All 108 valid tapes in VHS's repository pass `vhs-rs check`, and so do
285 of 300 tapes sampled from public GitHub projects; the rest use other tools'
extensions or refer to missing files. Output
looks similar to VHS's but is not pixel-identical. Rendering the
14-second GIF above from its recording takes about a quarter of a second on a
4-core Linux machine.

## Install

```sh
# Linux and macOS, x64 and ARM64
curl -fsSL https://raw.githubusercontent.com/cbxss/vhs-rs/main/install.sh | sh

# Homebrew
brew tap cbxss/vhs-rs https://github.com/cbxss/vhs-rs
brew install vhs-rs

# npm (Node 22+), including the TypeScript SDK
npm install @cbxss/vhs-rs

# Cargo
cargo install --locked vhs-rs
```

The install script writes to `~/.local/bin`; add it to your `PATH` if needed.
Binaries are also on the [releases page](https://github.com/cbxss/vhs-rs/releases).
Native Windows isn't supported; use WSL.

## Try it

### Record by hand

```sh
vhs-rs record demo.gif
```

Use the terminal as usual, then type `exit`. You get a styled GIF with long
pauses shortened. Your commands run once, as you type them. Add `--columns` and
`--rows` for another size, `--theme`, `--my-shell` to keep your own prompt and
aliases, or `-- htop` to record one program.

A GIF shows whatever was on screen, so watch for tokens and private paths, or
[mask them](#mask-secrets).

### Script it

A tape can be re-run whenever your program changes, and can test it too.
`vhs-rs new demo.tape` writes a starter tape. Or save this one, which computes a
value, checks the result, and produces a GIF and screenshot:

```elixir
Output demo.gif
Set Theme "Catppuccin Mocha"
Set WindowBar Colorful

Type "echo $((6 * 7))"
Enter
Wait
Assert /(?m)^42$/
Screenshot proof.png
Sleep 1s
```

```sh
vhs-rs demo.tape
# Or, with the npm package:
npx vhs-rs demo.tape
```

You get `demo.gif`, `proof.png`, and `proof.txt`. The assertion checks an output
line containing exactly `42`; the typed expression does not contain the result.

## Record a demo

Tapes are plain text: type commands, press keys, wait for output, and capture
the terminal. Themes, window bars, timing, and hidden setup let you control
the presentation.

```sh
vhs-rs run --record session.jsonl demo.tape
vhs-rs render session.jsonl -o replay.gif -o final.png -o final.txt
```

Recording and rendering are separate, so you can replay a session with a new
theme or speed without running its commands again. Existing asciicast v2/v3
recordings can also be rendered. Outputs include GIF, PNG, text, asciicast,
numbered PNG frames, and, with ffmpeg installed, MP4 and WebM.

## Test terminal behavior

`Wait` waits for a screen pattern or the shell prompt. `Assert` fails the tape
when a screen pattern does not match. Request JSON for command results and
failure evidence:

```sh
vhs-rs run --json --timeout 30s demo.tape
```

On failure, vhs-rs saves the final screen as `<stem>.failure.png` and
`<stem>.failure.txt`. This example deliberately expects `42` while the program
prints `41`, and exits with code `1`:

<img alt="An intentional assertion failure: the terminal prints 41 while the tape expects 42" src="https://raw.githubusercontent.com/cbxss/vhs-rs/main/examples/failure-forensics.png" width="700" />

[Run the failure example](https://github.com/cbxss/vhs-rs/blob/main/examples/failure-demo.tape).

| Exit code | Meaning |
| --- | --- |
| 0 | Tape completed successfully |
| 1 | Assertion failed |
| 2 | Parse or validation error |
| 3 | Wait timed out |
| 4 | Runtime, I/O, PTY, interruption, or run-budget error |
| 5 | The command run by `vhs-rs exec` failed |

**Screen assertions inspect visible text, including echoed input and earlier
output.** `Assert /hello/` can match the command `echo hello` itself. Use
`Assert+Output` to check only what the most recent command printed:

```elixir
Type "npm test"
Enter
Wait+Output@60s /PASS:/
Wait
Assert+Output /0 failed/
```

An echoed `PASS:` or one left over from an earlier command doesn't count.
[How it works](https://github.com/cbxss/vhs-rs/blob/main/docs/REFERENCE.md#checking-one-commands-output).

`Wait` returning means its pattern matched. Tape success is not a check of each
shell command's exit status: `false` followed by `Wait` can complete successfully.
To check one command's own status, [run it with `exec`](#check-a-commands-exit-status).
Inside a longer shell session, print it immediately and assert on the output:

```elixir
Type "false; printf 'command-status:%s\n' $?"
Enter
Wait
Assert /(?m)^command-status:0$/
```

This fails as intended because the command prints `command-status:1`.

### Check a command's exit status

`vhs-rs exec` runs one program directly in the terminal, without a shell, waits
for it to exit, and reports its exit code or signal next to the recording:

```sh
vhs-rs exec --json --timeout 5m -o test.gif -- cargo test
```

```json
"process": { "argv": ["cargo", "test"], "status": "exited", "exit_code": 101 }
```

vhs-rs itself exits with 0 if the program did, and with 5 if it returned
another code or was killed. Add `--tape keys.tape` to send keys and check the
screen while it runs. See the
[reference](https://github.com/cbxss/vhs-rs/blob/main/docs/REFERENCE.md#run-one-command).

## Mask secrets

Name the strings that must not be shared, and they become `*******` in every
GIF, screenshot, recording, text file and report:

```sh
vhs-rs run --redact-env API_TOKEN --redact "$HOME" --record session.jsonl demo.tape
```

Masking happens before anything is written, also while a secret is being typed
or when it wraps over two lines. `render` can mask a recording you already have.
Only the strings you name are masked, so still look before you share.
[Details and limits](https://github.com/cbxss/vhs-rs/blob/main/docs/REFERENCE.md#redaction).

## Run it in CI

The GitHub Action installs vhs-rs and runs your tapes. A failed assertion fails
the job, is annotated on the tape's line, and has its screenshot uploaded:

```yaml
- uses: actions/checkout@v4
- uses: cbxss/vhs-rs@v0.4.0
  with:
    tapes: |
      demo.tape
      tests/**/*.tape
```

To keep a README GIF current, run its tape and commit the result:

```yaml
on:
  push:
    branches: [main]
    paths: [demo.tape, "src/**"]
permissions:
  contents: write
jobs:
  demo:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: cbxss/vhs-rs@v0.4.0
        with:
          tapes: demo.tape
      - run: |
          git config user.name "github-actions[bot]"
          git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
          git add demo.gif
          git diff --cached --quiet || { git commit -m "Update demo GIF" && git push; }
```

Leave `tapes` out to only install the binary.

## Give an AI agent a terminal

`vhs-rs mcp` is an MCP server. The agent can type, press keys, wait for output,
read the screen, look at screenshots, and save the session as a GIF, which
makes interactive programs usable and testable:

```sh
claude mcp add terminal -- npx -y @cbxss/vhs-rs mcp
```

Other clients take the same command in their configuration:

```json
{ "mcpServers": { "terminal": { "command": "npx", "args": ["-y", "@cbxss/vhs-rs", "mcp"] } } }
```

The agent gets a shell with your permissions, so treat it like any other shell
access. Agents without MCP can use the
[skill](https://github.com/cbxss/vhs-rs/blob/main/skills/vhs-rs/SKILL.md), which
teaches the command line; copy it to `~/.claude/skills/vhs-rs/`.

## Control a terminal from TypeScript

The npm package includes its native binary. Installation does not require
Cargo, global tools, a server, or a daemon; execution works offline afterward.

```ts
import { createSession } from "@cbxss/vhs-rs";

const session = await createSession({ typingSpeedMs: 0, timeoutMs: 30_000 });
try {
  await session.type("echo $((6 * 7))");
  await session.press("Enter");
  await session.waitFor();
  await session.assert("(?m)^42$");
  console.log((await session.screen()).screen_text);
  await session.screenshot("proof.png");
} finally {
  await session.close();
}
```

The CLI also supports stdin tapes and a persistent JSON REPL.

## Capabilities and limits

- Real PTY input, keys and chords, screen reads, regex waits and assertions.
- Native GIF/PNG rendering, text captures, JSON reports, and recording/replay.
- VHS-style `.tape` syntax and 348 built-in themes.
- Embedded JetBrains Mono, Nerd Font symbols and monochrome emoji. Color emoji,
  Chinese, Japanese, Korean and other scripts use the fonts installed on the
  machine, so install some (such as `fonts-noto-cjk`) in CI if you need them.
- Right-to-left text is drawn left to right without joining letters, and
  combined emoji such as 👩‍💻 are drawn as their parts.
- Screen behavior depends on the terminal emulator. Validate the apps you
  intend to automate; VHS syntax support does not imply identical rendering.
- Session history remains in memory even when recording to disk. Use bounded
  sessions; disk recording does not provide bounded memory retention.

## Documentation and examples

- [Tape, CLI, JSON reports, REPL, and replay reference](https://github.com/cbxss/vhs-rs/blob/main/docs/REFERENCE.md)
- [TypeScript API and lifecycle](https://github.com/cbxss/vhs-rs/blob/main/npm/vhs-rs/README.md)
- [JSON wire protocol](https://github.com/cbxss/vhs-rs/blob/main/npm/PROTOCOL.md)
- [Examples and asset regeneration](https://github.com/cbxss/vhs-rs/tree/main/examples)
- [Changelog](https://github.com/cbxss/vhs-rs/blob/main/CHANGELOG.md)
- [Contributing](https://github.com/cbxss/vhs-rs/blob/main/CONTRIBUTING.md)

## Credits

Built on [VHS](https://github.com/charmbracelet/vhs)'s tape language and theme
catalog, [asciinema](https://asciinema.org)'s
[avt](https://crates.io/crates/avt) terminal emulator and recording format,
[JetBrains Mono](https://www.jetbrains.com/lp/mono/), and
[Nerd Fonts](https://www.nerdfonts.com/) symbols, and
[Noto Emoji](https://github.com/googlefonts/noto-emoji). Font licenses are included.

MIT licensed.
