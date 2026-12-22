# Launch draft

Post only after 0.4.0 is published and the install commands in the README work.

## Show HN

**Title:** Show HN: vhs-rs – run VHS tapes without Chromium, ttyd or ffmpeg

I built vhs-rs because I wanted my terminal demos to double as tests. It runs
VHS-style tape files on its own terminal renderer, so there is one binary and
nothing else to install, and `Assert` fails the run with a screenshot when the
output is wrong.

The recording is separate from the rendering: you can change the theme or speed
of a GIF without running the commands again. There is also a GitHub Action, a
TypeScript SDK, and an MCP server so coding agents can use interactive programs.

It doesn't support Windows, and its output isn't pixel-identical to VHS.

I'd like to hear about tapes that don't work: https://github.com/cbxss/vhs-rs

## r/rust

Same text, plus how it works: `avt` for terminal emulation, `fontdue` for
glyphs, a damage-tracking renderer that only repaints changed rows, and a GIF
encoder that keeps exact colors in one shared palette when they fit.

## After posting

- Answer every issue the first week.
- Offer the Action to CLI projects that already keep `.tape` files, one
  considered pull request at a time, after checking that their tape looks right.
- Submit to awesome-rust, awesome-cli-apps and Terminal Trove.
