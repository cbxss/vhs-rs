# @cbxss/vhs-rs

Script, test, and record real terminals from TypeScript with a bundled binary.
Needs Node 22+, Linux or macOS (x64 or ARM64), and a shell (bash by default). No
Cargo, global installation, install scripts, server, or daemon. Native Windows
is not supported.

```sh
npm install @cbxss/vhs-rs
npx vhs-rs demo.tape
```

The main package installs an exact-version platform package through npm optional
dependencies. Keep optional dependencies enabled. Execution works offline after
installation. Unsupported platforms and missing binary packages fail explicitly.

```ts
import { run, runFile, exec, check, createSession, render } from "@cbxss/vhs-rs";

const report = await run({
  tape: 'Type "echo $((6 * 7))"\nEnter\nWait\nAssert /(?m)^42$/\n',
  timeoutMs: 30_000,
});
if (report.status !== "success") console.error(report.failure);

const tests = await exec(["cargo", "test"], { outputs: ["tests.gif"] });
if (tests.process?.status === "exited") console.log(tests.process.exit_code);

const session = await createSession({
  cwd: process.cwd(),
  typingSpeedMs: 0,
  record: "session.jsonl",
  timeoutMs: 60_000,
});
try {
  await session.type("echo $((6 * 7))");
  await session.press("Enter");
  await session.waitFor(); // default shell prompt, current line
  await session.assert("(?m)^42$"); // Rust regex, full screen
  console.log((await session.screen()).screen_text);
  await session.screenshot("proof.png"); // also writes proof.txt
} finally {
  await session.close();
}
await render("session.jsonl", { outputs: ["replay.gif", "final.txt"] });
```

`exec(command, options)` runs one program directly, without a shell, and waits
for it to exit. The report's `process` has its own `exit_code`, or `signal` if it
was killed; `unfinished` means vhs-rs stopped it, for example on a timeout. A
failing program gives the report status `command_failed` and doesn't throw. With
`tape`, keys are sent and the screen is checked while it runs.

`redact: [process.env.API_TOKEN]` in the options of `run`, `runFile`,
`exec`, `createSession` or `render` masks those strings in every file, report and
response. See [Redaction](https://github.com/cbxss/vhs-rs/blob/main/docs/REFERENCE.md#redaction).

`runFile(path, options)` reads a tape file; `check({ tape })` returns diagnostics.
`run`/`runFile`/`exec` return a report even for parse errors, assertion failures, wait
timeouts and ordinary runtime errors. Transport/startup errors and cancellation
throw `VhsError`, with a stable `reason` and optional `detail`/`report`.

Session methods are `type(text, { speedMs? })`, `press(key, { count? })`,
`waitFor(pattern?, { scope?, timeoutMs? })`, `assert(pattern, options?)`,
`screen()`, `screenshot(path)`, `capture(path)`, `output(path)`, and `close()`.
Keys include `Enter`, arrows, `Escape`, and chords such as `Ctrl+C`. Chords do not
accept repeat counts. Patterns are strings in Rust regex syntax, not JavaScript
RegExp objects; inline flags such as `(?i)` are supported by the Rust engine.
A wait with a pattern defaults to full-screen matching; omitting it waits for
the prompt on the current line. Assertions default to an immediate check.
`{ scope: "output" }` matches only what the most recent shell command printed,
without the echoed command or earlier output.

Session command failures throw `VhsError`; `detail` includes the failure screen
where available. They leave the session usable unless `strict: true`, the shell
has exited, or the session budget has expired. A non-strict session's final
report can have status `success` despite failed individual command records.

Options include `cwd`, an `env` overlay, `signal`, and `timeoutMs` in milliseconds.
The initial session configuration also accepts `shell`, `typingSpeedMs`,
`waitTimeoutMs`, `width`, `height`, `columns`, `rows`, `fontSize`, `fontFamily`,
and a built-in `theme` name. Width/height are canvas pixels (200–4096);
`columns`/`rows` set the exact terminal size instead. Font size is 8–128. Declare final
outputs with `output(path)`; declare text/golden outputs before the first action.
Full tape settings remain available through `run` and `runFile`.

Commands execute in submission order. At most 32 requests may be pending;
individual requests are limited to 1 MiB and responses to 64 MiB. `close()` is
idempotent: it rejects new work, drains accepted work, finalizes artifacts, and
waits for exit. `shutdownTimeoutMs` (default 5000) bounds finalization after the
queue drains and sets the termination grace; increase it for expensive GIFs.
Always close sessions, preferably in `finally`. Aborting the supplied signal
terminates the whole session; it cannot then be reused. A session timeout or
unexpected exit rejects outstanding work. EOF from a departed SDK owner also
interrupts a live session. Cleanup covers the shell and ordinary shell jobs;
programs that explicitly detach into another session are outside that boundary.

Recordings stream to disk, but the current Rust session also retains terminal
events and command history in memory. Use bounded sessions; disk recording does
not provide bounded memory retention. Artifacts and relative paths resolve
against `cwd`. Shell commands run with your application's permissions.

The package is ESM. Import it from TypeScript/JavaScript in Node; CommonJS callers
can use dynamic `import()`. The `render` result lists absolute output paths; a
failed render throws and may have written partial artifacts.

Screen assertions include echoed input and earlier output. Use
`{ scope: "output" }` to check what a command printed. Session/tape
success does not check each shell command's exit status; use `exec`, or
print and assert on that status explicitly when it matters.
