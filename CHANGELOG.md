# Changelog

## 0.4.0 (unreleased)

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

- Zero-width characters (variation selectors, joiners, combining accents) no longer take up a cell, so lines containing `❤️` or decomposed accents stay aligned. This can change text captures and golden files that contain them.
- `Set FontFamily` with a font that isn't installed warns and uses the built-in font. It used to be ignored even when the font was installed.
- Programs that ask the terminal about its cursor, colors or features now get an answer. Before, some waited for a reply or picked colors for a light background.
- A `Set` that comes after commands is ignored with a warning, as in VHS, instead of rejecting the tape. `Env` and `Set Shell` count wherever they appear.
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
