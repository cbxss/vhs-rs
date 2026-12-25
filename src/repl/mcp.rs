//! `vhs-rs mcp`: a Model Context Protocol server over stdio that gives an AI
//! agent one live terminal at a time. Each tool maps onto the SDK protocol's
//! operations, so typing, waits and assertions behave exactly as they do in
//! tapes.

use super::protocol::command_result;
use super::protocol::request::{Operation, commands};
use super::*;
use serde_json::{Value, json};

/// Newest first; an unknown client version is answered with the first.
const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Drive a real terminal: type commands, press keys, wait for output, \
and read or photograph the screen. Use it for interactive programs (editors, TUIs, prompts, \
REPLs) that plain shell execution can't handle, and to check how a program looks. A terminal \
opens on first use. Prefer terminal_wait with a pattern over guessing delays. Patterns are Rust \
regexes matched against visible text, including the echoed command itself, so anchor them: \
(?m)^done$. To record a demo GIF call terminal_record first, then work \
at your own pace: long pauses are cut and typing is shown at a natural speed. To capture a \
demo that can be re-run later, write a tape and use tape_run.";

static REQUEST: ReplRequest = ReplRequest {
    json_input: true,
    strict: false,
    quiet: true,
    timeout: None,
    record: None,
};

/// Longest time spent showing one piece of text being typed in a recording.
const TYPING_MS: usize = 3000;

type State = ReplState<'static>;

/// A tool's outcome: content blocks, and whether the call failed.
struct Reply {
    content: Vec<Value>,
    is_error: bool,
}

impl Reply {
    fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![json!({"type": "text", "text": text.into()})],
            is_error: false,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::text(text)
        }
    }
}

/// Serves until stdin closes or a termination signal arrives; returns the
/// process exit code.
pub fn serve() -> i32 {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => {
            let code = rt.block_on(serve_inner());
            // The stdin reader may still be blocked in a read.
            rt.shutdown_background();
            code
        }
        Err(e) => {
            eprintln!("vhs-rs: failed to start runtime: {e}");
            ExitKind::Runtime as i32
        }
    }
}

async fn serve_inner() -> i32 {
    let mut out = std::io::stdout().lock();
    let mut terminal: Option<State> = None;
    let mut lines = stdin_lines();
    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();

    loop {
        let engine = terminal.as_mut().and_then(|t| t.engine.as_mut());
        let active = engine.as_ref().is_some_and(|e| !e.exited());
        let line = tokio::select! {
            line = lines.recv() => match line {
                Some(Ok(line)) => line,
                _ => break,
            },
            // Keep reading output between calls so a busy program never
            // blocks on a full PTY.
            changed = wait_pty(engine), if active => match changed {
                Ok(_) => continue,
                Err(_) => { terminal = None; continue; }
            },
            _ = recv_signal(&mut sigterm) => break,
            _ = recv_signal(&mut sigint) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(message) => tokio::select! {
                response = handle(&mut terminal, &message) => response,
                _ = recv_signal(&mut sigterm) => break,
                _ = recv_signal(&mut sigint) => break,
            },
            Err(e) => Some(rpc_error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(response) = response
            && !write_json_line(&mut out, &response)
        {
            break;
        }
    }

    if let Some(state) = terminal {
        finish(state, &mut Vec::new()).await;
    }
    ExitKind::Success as i32
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Handles one JSON-RPC message; `None` for notifications and responses.
async fn handle(terminal: &mut Option<State>, message: &Value) -> Option<Value> {
    let id = message.get("id").filter(|id| !id.is_null())?.clone();
    let Some(method) = message["method"].as_str() else {
        // A response to a request we never made, or garbage.
        return (message.get("result").is_none() && message.get("error").is_none())
            .then(|| rpc_error(id, -32600, "missing method"));
    };
    let params = &message["params"];
    let result = match method {
        "initialize" => {
            let requested = params["protocolVersion"].as_str().unwrap_or_default();
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|v| **v == requested)
                .unwrap_or(&PROTOCOL_VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "vhs-rs", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = match params.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(args) => args.clone(),
            };
            let Some(reply) = call(terminal, name, args).await else {
                return Some(rpc_error(id, -32602, &format!("unknown tool {name:?}")));
            };
            json!({"content": reply.content, "isError": reply.is_error})
        }
        _ => {
            return Some(rpc_error(id, -32601, &format!("unknown method {method:?}")));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tools() -> Value {
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
        })
    };
    let pattern = json!({"type": "string", "description": "Rust regex. (?m) makes ^ and $ match at line boundaries."});
    let scope = json!({"type": "string", "enum": ["screen", "line"], "description": "Match the whole screen (default with a pattern) or only the cursor's line."});
    json!([
        tool(
            "terminal_open",
            "Open a fresh terminal, closing the current one. Only needed to choose a size, shell or theme: the other tools open a default 100x30 bash terminal on first use.",
            json!({
                "shell": {"type": "string", "description": "bash (default), zsh, fish, sh, or a command line to run instead of a shell"},
                "columns": {"type": "integer", "minimum": 10, "maximum": 500},
                "rows": {"type": "integer", "minimum": 2, "maximum": 200},
                "theme": {"type": "string", "description": "Built-in theme name, e.g. Dracula"},
            }),
            &[],
        ),
        tool(
            "terminal_type",
            "Type text, optionally followed by Enter, and return the screen shortly afterwards. For a command that takes time, follow with terminal_wait.",
            json!({
                "text": {"type": "string"},
                "submit": {"type": "boolean", "description": "Press Enter after typing (default false)"},
            }),
            &["text"],
        ),
        tool(
            "terminal_press",
            "Press a key or chord and return the screen: Enter, Tab, Escape, Up, Down, Left, Right, Backspace, PageUp, PageDown, Home, End, Ctrl+C, Alt+x, Shift+Tab, ...",
            json!({
                "key": {"type": "string"},
                "count": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Repeat count (not for chords)"},
            }),
            &["key"],
        ),
        tool(
            "terminal_wait",
            "Wait until a pattern appears, or with no pattern until the shell prompt is back. Returns the screen; fails with the screen on timeout.",
            json!({
                "pattern": pattern,
                "scope": scope,
                "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 600_000, "description": "Default 15000"},
            }),
            &[],
        ),
        tool(
            "terminal_screen",
            "Read the visible screen as text, with the cursor position.",
            json!({}),
            &[],
        ),
        tool(
            "terminal_screenshot",
            "Take a picture of the screen, for checking colors and layout.",
            json!({"path": {"type": "string", "description": "Also save it to this .png file (with a .txt copy of the screen beside it)"}}),
            &[],
        ),
        tool(
            "terminal_record",
            "Record the session, from its start, as a styled demo; pauses over 2 seconds are shortened. Call it before typing so that typing is shown at a natural speed. Written by terminal_close; look at the result before sharing it.",
            json!({"path": {"type": "string", "description": ".gif, .cast (asciinema), or .mp4/.webm (need ffmpeg)"}}),
            &["path"],
        ),
        tool(
            "terminal_close",
            "Close the terminal and write any recordings.",
            json!({}),
            &[],
        ),
        tool(
            "tape_run",
            "Run a complete vhs-rs tape in its own terminal and return the JSON report. Tapes script a session and can write GIFs and screenshots, for example:\nOutput demo.gif\nType \"echo hi\"\nEnter\nWait\nAssert /(?m)^hi$/",
            json!({
                "tape": {"type": "string", "description": "Tape source"},
                "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 600_000, "description": "Default 60000"},
            }),
            &["tape"],
        ),
    ])
}

/// Runs one tool; `None` when there is no such tool.
async fn call(terminal: &mut Option<State>, name: &str, mut args: Value) -> Option<Reply> {
    let known = tools()
        .as_array()
        .and_then(|t| t.iter().find(|t| t["name"] == name).cloned())?;
    let Some(given) = args.as_object() else {
        return Some(Reply::error("arguments must be an object"));
    };
    if let Some(extra) = given
        .keys()
        .find(|k| known["inputSchema"]["properties"].get(k).is_none())
    {
        return Some(Reply::error(format!("unknown argument {extra:?}")));
    }

    Some(match name {
        "terminal_open" => match open(terminal, args).await {
            Ok(state) => screen(state, "").await,
            Err(reply) => reply,
        },
        "terminal_close" => match terminal.take() {
            None => Reply::text("No terminal was open."),
            Some(state) => close(state).await,
        },
        "tape_run" => run_tape(&args).await,
        _ => {
            if terminal.is_none()
                && let Err(reply) = open(terminal, json!({})).await
            {
                return Some(reply);
            }
            let state = terminal.as_mut().expect("opened above");
            match name {
                "terminal_type" => {
                    let submit = args["submit"].as_bool().unwrap_or(false);
                    args.as_object_mut().map(|a| a.remove("submit"));
                    if !state.outputs.is_empty() {
                        let chars = args["text"].as_str().map_or(0, |t| t.chars().count());
                        args["speed_ms"] = (TYPING_MS / chars.max(1)).min(40).into();
                    }
                    let mut ops = vec![("type", args)];
                    if submit {
                        ops.push(("press", json!({"key": "Enter"})));
                    }
                    act(state, ops).await
                }
                "terminal_press" => act(state, vec![("press", args)]).await,
                "terminal_wait" => act(state, vec![("wait", args)]).await,
                "terminal_screenshot" => screenshot(state, args).await,
                "terminal_record" => match run(state, "output", args).await {
                    Ok(_) => Reply::text("Recording; the file is written by terminal_close."),
                    Err(reply) => reply,
                },
                _ => screen(state, "").await,
            }
        }
    })
}

async fn open(terminal: &mut Option<State>, args: Value) -> Result<&mut State, Reply> {
    if let Some(old) = terminal.take() {
        finish(old, &mut Vec::new()).await;
    }
    let mut settings = json!({"columns": 100, "rows": 30, "typing_speed_ms": 0});
    if let (Some(settings), Value::Object(args)) = (settings.as_object_mut(), args) {
        settings.extend(args);
    }
    let mut state = State::new(&REQUEST);
    state.polish = true;
    run(&mut state, "configure", json!({"settings": settings})).await?;
    // Spawns the shell and waits for its prompt.
    run(&mut state, "screen", json!({})).await?;
    Ok(terminal.insert(state))
}

/// Executes one protocol operation and returns its detail, if any.
async fn run(state: &mut State, op: &str, mut args: Value) -> Result<Option<Value>, Reply> {
    args["op"] = op.into();
    let op: Operation = serde_json::from_value(args)
        .map_err(|e| Reply::error(format!("invalid arguments: {e}")))?;
    let cmds = commands(op).map_err(Reply::error)?;
    let resolved = resolve_commands(&cmds).map_err(Reply::error)?;
    let mut events = Vec::new();
    for (cmd, res) in cmds.iter().zip(&resolved) {
        handle_command(state, &mut events, 1, cmd, res, None).await;
    }
    let result =
        command_result(Value::Null, &events).map_err(|e| Reply::error(format!("internal: {e}")))?;
    if result["status"] == "ok" {
        return Ok(result.get("detail").cloned());
    }
    let mut message = result["failure"]["message"]
        .as_str()
        .unwrap_or("command failed")
        .to_string();
    if result["failure"]["reason"] == "child_exited" {
        message.push_str("\nThe program has exited; call terminal_open for a new terminal.");
    }
    if let Some(text) = result["detail"]["screen_text"].as_str() {
        message.push_str("\n\nScreen:\n");
        message.push_str(text.trim_end());
    }
    Err(Reply::error(message))
}

async fn act(state: &mut State, ops: Vec<(&str, Value)>) -> Reply {
    for (op, args) in ops {
        if let Err(reply) = run(state, op, args).await {
            return reply;
        }
    }
    let exited = match state.engine.as_mut() {
        Some(engine) => {
            engine.settle_output().await;
            engine.exited()
        }
        None => false,
    };
    screen(state, if exited { "The program exited.\n" } else { "" }).await
}

async fn screen(state: &mut State, note: &str) -> Reply {
    let Some(engine) = state.engine.as_mut() else {
        return Reply::error("the terminal failed to start");
    };
    let detail = engine.screen();
    let text = detail["screen_text"].as_str().unwrap_or_default();
    Reply::text(format!(
        "{note}{}\n[cursor: column {}, row {}]",
        text.trim_end(),
        detail["cursor"]["col"],
        detail["cursor"]["row"],
    ))
}

async fn screenshot(state: &mut State, args: Value) -> Reply {
    if args.get("path").is_some()
        && let Err(reply) = run(state, "screenshot", args).await
    {
        return reply;
    }
    match state.engine.as_mut() {
        None => Reply::error("the terminal failed to start"),
        Some(engine) => Reply {
            content: vec![json!({
                "type": "image",
                "mimeType": "image/png",
                "data": base64(&engine.screenshot_png()),
            })],
            is_error: false,
        },
    }
}

async fn close(state: State) -> Reply {
    let mut bytes = Vec::new();
    let code = finish(state, &mut bytes).await;
    let report: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    if code != 0 {
        let message = report["failure"]["message"].as_str().unwrap_or("failed");
        return Reply::error(message);
    }
    let files: Vec<_> = report["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["path"].as_str())
        .collect();
    Reply::text(if files.is_empty() {
        "Closed.".into()
    } else {
        format!(
            "Closed. Files written in this session: {}",
            files.join(", ")
        )
    })
}

/// Runs a tape in a child vhs-rs, leaving the live terminal alone.
async fn run_tape(args: &Value) -> Reply {
    let Some(tape) = args["tape"].as_str().map(String::from) else {
        return Reply::error("tape must be a string");
    };
    let timeout = args["timeout_ms"].as_u64().unwrap_or(60_000);
    let run = move || -> std::io::Result<std::process::Output> {
        use std::process::{Command, Stdio};
        let mut child = Command::new(std::env::current_exe()?)
            .args(["run", "--json", "--quiet", "--timeout"])
            .arg(format!("{timeout}ms"))
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(tape.as_bytes())?;
        }
        child.wait_with_output()
    };
    match tokio::task::spawn_blocking(run).await {
        Ok(Ok(output)) => Reply {
            is_error: !output.status.success(),
            ..Reply::text(String::from_utf8_lossy(&output.stdout))
        },
        Ok(Err(e)) => Reply::error(format!("could not run the tape: {e}")),
        Err(e) => Reply::error(format!("could not run the tape: {e}")),
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .chain(&[0, 0])
            .take(3)
            .fold(0u32, |n, &b| n << 8 | u32::from(b));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_vectors() {
        // RFC 4648 section 10.
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), want);
        }
    }
}
