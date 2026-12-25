# Contributing

Bug reports with a small tape are very welcome, and so are VHS tapes that don't work here.

## Build and test

You need Rust 1.88 or newer and Bash. ffmpeg is optional; the video test skips itself without it.

```sh
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

For changes to the TypeScript SDK, you also need Node 22 or newer:

```sh
npm ci --prefix npm --ignore-scripts
npm run build --prefix npm
cargo build --release
node npm/scripts/stage.mjs linux-x64 target/release/vhs-rs   # or darwin-arm64, ...
npm test --prefix npm
npm run format:check --prefix npm
```

## Where things are

| Path | What it does |
| --- | --- |
| `src/lexer.rs`, `src/parser.rs` | The tape language, kept close to VHS |
| `src/evaluator.rs` | Runs commands against the terminal |
| `src/session.rs`, `src/pty.rs`, `src/term.rs` | The shell process and the emulated screen |
| `src/render/` | Fonts, themes, window chrome, pixels |
| `src/replay.rs`, `src/encode/` | Recorded sessions to GIF, video, PNG, text, asciicast |
| `src/repl.rs`, `src/repl/` | Live control: tape REPL, SDK protocol, MCP server |
| `npm/` | TypeScript SDK and release scripts |
| `action.yml`, `action/` | The GitHub Action |

Exit codes, the JSON report and the wire protocol are stable interfaces. Add to them; don't change what exists.

Add a line to `CHANGELOG.md` for anything a user would notice. Releases are described in [npm/RELEASING.md](npm/RELEASING.md).
