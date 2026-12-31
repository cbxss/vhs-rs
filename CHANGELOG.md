# Changelog

## 0.5.0 (2026-12-31)

- **Known strings can be masked in everything vhs-rs writes**: `--redact-env NAME` and `--redact TEXT` on `run`, `exec`, `record`, `render`, `repl` and `mcp`, the `VHS_RS_REDACT` environment variable, and `redact` in the TypeScript SDK. They cover GIFs, videos, screenshots, text, recordings, reports and error messages. See [Redaction](docs/REFERENCE.md#redaction).
- `vhs-rs exec -- program args` runs one program in the terminal and reports its exit code or signal as `process` in the JSON report. A failing program gives the new exit code 5, `command_failed`. In TypeScript, use `exec(["program", "args"])`.
- `Assert+Output` and `Wait+Output` match only what the most recent command printed. The echoed command and earlier output can't satisfy them. Also `scope: "output"` in the TypeScript SDK, JSON protocol and MCP tools.
- `Wait` and `Assert` patterns ending in a backslash are reported as errors. They crashed `check` and `repl`, or swallowed the next line.
- `--timeout`, `Wait` and `Sleep` end on time while a program prints nonstop. A 3-second `--timeout` could take minutes.
- GIFs and videos of fast output encode several times faster. Frames that would be replaced before being shown are no longer drawn.
- GIFs and videos show the current screen as soon as `Show` runs. Work done while hidden stayed missing until the program printed again.
- The pause at the end of a tape is kept in GIFs when the cursor doesn't blink, when a program hides it, and when the pause is longer than 30 seconds.
- `install.sh` stops when it can't download the checksum. It used to install without checking.
- `ScrollUp` and `ScrollDown` work when a program's request for mouse input arrives in two pieces.
- `render` reports a damaged last line in a `.jsonl` recording when the line is valid JSON but not a valid event. It used to be skipped with a warning.

## 0.4.0 (2026-12-25)

### Added

- **`vhs-rs record demo.gif`** makes a GIF from using your terminal by hand: no tape needed. Long pauses are shortened, the closing `exit` is cut, and the result is styled. `--save` keeps the recording so `render` can change its theme or speed later.
- **Emoji, CJK and other scripts render** instead of showing empty boxes. Missing characters come from the fonts installed on the machine, with color emoji where available. A built-in emoji font covers machines without one, such as minimal CI images.
- `Set FontFamily` uses an installed font.
- `Set Rows` and `Set Columns` size the terminal exactly.
- `.mp4` and `.webm` output when ffmpeg is installed, and PNG frame directories (`Output frames/`).
- `vhs-rs mcp`: a Model Context Protocol server that gives AI agents a live terminal, and an [agent skill](skills/vhs-rs/SKILL.md).
- `vhs-rs new demo.tape` writes a starter tape.
- A [GitHub Action](README.md#run-it-in-ci) that runs tapes, annotates failures and uploads screenshots of them.
- Prebuilt binaries for Linux ARM64 and Intel Macs, a Homebrew formula, and `cargo binstall` support.
- `columns`, `rows` and `fontFamily` options for TypeScript sessions.

### Changed

- **Text is laid out as in VHS**: rows use the font's natural height instead of being squeezed together, so the default size now fits 16 rows instead of 21. Tapes that need more rows can set `Height`, `Rows` or `LineHeight`.
- Box-drawing and block characters join up without gaps at any font or line height.
- The bash and zsh prompts are purple, as in VHS, and programs are told that 24-bit color works (`COLORTERM=truecolor`).
- Zero-width characters (variation selectors, joiners, combining accents) no longer take up a cell, so lines containing `❤️` or decomposed accents stay aligned. This can change text captures and golden files that contain them.
- `Set FontFamily` with a font that isn't installed warns and uses the built-in font. It used to be ignored even when the font was installed.
- Programs that ask the terminal about its cursor, colors or features now get an answer. Before, some waited for a reply or picked colors for a light background.
- A `Set` that comes after commands is ignored with a warning, as in VHS, instead of rejecting the tape. `Env` and `Set Shell` count wherever they appear.
- Small colored details, such as a prompt, keep their exact color in GIFs with more than 256 shades. They used to turn grey.
- `Set LoopOffset` works on recordings with more than 256 colors.
- `install.sh` verifies the published checksum.
- npm packages are published with provenance.

## 0.3.2

- Quickstart, editor showcase, and failure screenshot in the README.
- Automated crates.io publishing.

## 0.3.1

- Fixed hangs during terminal shutdown.

## 0.3.0

- TypeScript SDK and npm packages.
