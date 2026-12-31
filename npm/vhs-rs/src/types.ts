export type RunStatus =
  | "success"
  | "assert_failed"
  | "wait_timeout"
  | "runtime_error"
  | "parse_error"
  | "command_failed";
export interface Diagnostic {
  line: number;
  col: number;
  message: string;
}
export interface Failure {
  reason: string;
  message: string;
}
export interface Artifact {
  path: string;
  kind:
    | "gif"
    | "video"
    | "frames"
    | "png"
    | "text"
    | "golden"
    | "cast"
    | "timeline"
    | "failure_text"
    | "failure_png";
  command_index?: number;
}
export interface CommandRecord {
  index: number;
  line: number;
  col: number;
  command: string;
  status: "ok" | "failed" | "skipped";
  elapsed_ms: number;
  detail?: Record<string, unknown>;
}
/** How the program given to `exec` ended. */
export type ProcessResult = { argv: string[] } & (
  | { status: "exited"; exit_code: number }
  /** `signal_name` is missing for signals without a name. */
  | { status: "signaled"; signal: number; signal_name?: string }
  /** vhs-rs stopped the program: a check failed or the time ran out. */
  | { status: "unfinished" }
);
export interface RunReport {
  version: 1;
  tape: string;
  status: RunStatus;
  exit_code: number;
  duration_ms?: number;
  term?: { cols: number; rows: number; shell: string };
  /** Only from `exec`, and only if the program could be started. */
  process?: ProcessResult;
  commands: CommandRecord[];
  artifacts: Artifact[];
  failure?: Failure & { command_index?: number };
  errors?: Diagnostic[];
}
export interface CheckResult {
  ok: boolean;
  commands: number;
  errors: Diagnostic[];
}
export interface Screen {
  screen_text: string;
  cursor: { col: number; row: number; visible: boolean };
}
export interface ProcessOptions {
  cwd?: string;
  /** Merged with the Node process environment. */
  env?: Record<string, string>;
  /** Cancels the whole run/session. An interrupted session cannot be reused. */
  signal?: AbortSignal;
  /** Whole operation/session wall-clock budget, in milliseconds. */
  timeoutMs?: number;
  /** Grace period before force killing a process that fails to shut down. Default 5000. */
  shutdownTimeoutMs?: number;
}
export interface RedactOptions {
  /**
   * Strings to mask in every file, report and response. They are passed in the
   * environment, not the arguments, and the recorded program doesn't see them.
   */
  redact?: string[];
}
export interface RunFileOptions extends ProcessOptions, RedactOptions {
  record?: string;
}
export interface RunOptions extends RunFileOptions {
  tape: string;
}
export interface ExecOptions extends RunFileOptions {
  /** Tape source that sends keys to the program and checks its screen. */
  tape?: string;
  /** Files to write, in any format a tape's `Output` accepts. */
  outputs?: string[];
}
export interface SessionOptions extends ProcessOptions, RedactOptions {
  record?: string;
  strict?: boolean;
  shell?: string;
  typingSpeedMs?: number;
  waitTimeoutMs?: number;
  width?: number;
  height?: number;
  /** Exact terminal size, instead of `width`/`height` in pixels. */
  columns?: number;
  rows?: number;
  fontSize?: number;
  /** Installed font, or a comma-separated list. Default: built-in JetBrains Mono. */
  fontFamily?: string;
  theme?: string;
}
export interface MatchOptions {
  /** `output` is what the most recent shell command printed; it needs a pattern. */
  scope?: "line" | "screen" | "output";
  timeoutMs?: number;
}
export interface RenderOptions extends ProcessOptions, RedactOptions {
  outputs: string[];
  theme?: string;
  idleLimitMs?: number;
  speed?: number;
  framerate?: number;
  fontSize?: number;
}
export type Key =
  | "Enter"
  | "Space"
  | "Backspace"
  | "Delete"
  | "Insert"
  | "Escape"
  | "Tab"
  | "Down"
  | "Left"
  | "Right"
  | "Up"
  | "PageUp"
  | "PageDown"
  | "Home"
  | "End"
  | "ScrollUp"
  | "ScrollDown"
  | `Ctrl+${string}`
  | `Alt+${string}`
  | `Shift+${string}`;
