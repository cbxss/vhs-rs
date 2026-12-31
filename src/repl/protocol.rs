//! Version 1 SDK transport. One JSON request produces one result; execution
//! is shared with the tape REPL. EOF means the client has departed (use close
//! to drain and finalize normally).

use super::*;
use serde_json::{Value, json};
use tokio::sync::watch;

pub(super) mod request;
use request::{Operation, Request, commands};

const MAX_REQUEST: usize = 1024 * 1024;
const MAX_ID: u64 = 9_007_199_254_740_991;

// A bounded blocking reader keeps stdin compatible with both pipes and files.
// The separate EOF notification interrupts an active wait when its owner dies.
fn input() -> (
    mpsc::Receiver<Result<String, String>>,
    watch::Receiver<bool>,
) {
    let (tx, rx) = mpsc::channel(8);
    let (gone_tx, gone_rx) = watch::channel(false);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        loop {
            let mut bytes = Vec::new();
            let mut limited = std::io::Read::take(&mut reader, (MAX_REQUEST + 1) as u64);
            match limited.read_until(b'\n', &mut bytes) {
                Ok(0) => break,
                Ok(_) if bytes.len() > MAX_REQUEST => {
                    let _ = tx.blocking_send(Err("request exceeds 1 MiB".into()));
                    break;
                }
                Ok(_) => {
                    let line = String::from_utf8(bytes).map_err(|e| e.to_string());
                    if tx.blocking_send(line).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e.to_string()));
                    break;
                }
            }
        }
        let _ = gone_tx.send(true);
    });
    (rx, gone_rx)
}

async fn departed(gone: &mut watch::Receiver<bool>) {
    if *gone.borrow() {
        return;
    }
    let _ = gone.changed().await;
}

fn failure(id: Value, reason: &str, message: impl Into<String>) -> Value {
    json!({"kind":"result", "id":id, "status":"failed", "failure":{"reason":reason,"message":message.into()}})
}

fn invalid(id: Value, message: impl Into<String>) -> Value {
    failure(id, "invalid_request", message)
}

/// A request ready to execute: its ID, and what to run (`None` to close).
type Prepared = (Value, Option<(Vec<Command>, Vec<Resolved>)>);

/// Validates one line of input; `Err` is the response to send.
fn prepare(line: &str, last_id: &mut u64, spawned: bool) -> Result<Prepared, Value> {
    let raw: Value = serde_json::from_str(line).map_err(|e| invalid(Value::Null, e.to_string()))?;
    let id = raw.get("id").cloned().unwrap_or(Value::Null);
    let request: Request =
        serde_json::from_value(raw).map_err(|e| invalid(id.clone(), e.to_string()))?;
    if request.id <= *last_id || request.id > MAX_ID {
        return Err(invalid(id, "IDs must be increasing positive safe integers"));
    }
    *last_id = request.id;
    if matches!(request.command, Operation::Close) {
        return Ok((id, None));
    }
    if matches!(request.command, Operation::Configure { .. }) && spawned {
        return Err(invalid(id, "configure must precede session actions"));
    }
    let cmds = commands(request.command).map_err(|e| invalid(id.clone(), e))?;
    let resolved = resolve_commands(&cmds).map_err(|e| invalid(id.clone(), e))?;
    Ok((id, Some((cmds, resolved))))
}

pub(super) async fn run(req: &ReplRequest, redactor: Redactor) -> i32 {
    let mut out = std::io::stdout().lock();
    if !write_json_line(
        &mut out,
        &json!({"kind":"ready","version":1,"binary_version":env!("CARGO_PKG_VERSION")}),
    ) {
        return 4;
    }
    let mut state = ReplState::new(req.strict, req.quiet, req.record.as_deref(), redactor);
    let (mut lines, mut gone) = input();
    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();
    let deadline = req.timeout.map(|d| tokio::time::Instant::now() + d);
    let mut last_id = 0;
    let mut close_id = None;
    loop {
        let active = state.engine.as_ref().is_some_and(|e| !e.exited());
        let next = tokio::select! {
            line = lines.recv() => Next::Line(line),
            changed = wait_pty(state.engine.as_mut()), if active => Next::Pty(changed),
            _ = wait_deadline(deadline), if deadline.is_some() => Next::Timeout,
            _ = recv_signal(&mut sigterm) => Next::Signal("SIGTERM"),
            _ = recv_signal(&mut sigint) => Next::Signal("SIGINT"),
        };
        let line = match next {
            Next::Line(Some(Ok(line))) => line,
            Next::Pty(Ok(_)) => continue,
            Next::Line(None) => {
                state.stop("interrupted", "client disconnected");
                break;
            }
            Next::Line(Some(Err(e))) => {
                state.send(&mut out, &failure(Value::Null, "protocol_error", &e));
                state.stop("protocol_error", &e);
                break;
            }
            Next::Pty(Err(e)) => {
                state.stop("runtime_error", e.to_string());
                break;
            }
            Next::Timeout => {
                state.stop("run_timeout", "session timeout");
                break;
            }
            Next::Signal(sig) => {
                state.stop("interrupted", sig);
                break;
            }
        };
        let (id, work) = match prepare(&line, &mut last_id, state.engine.is_some()) {
            Ok(prepared) => prepared,
            Err(response) => {
                if !state.send(&mut out, &response) {
                    return 4;
                }
                continue;
            }
        };
        let Some((cmds, resolved)) = work else {
            close_id = Some(id);
            break;
        };
        let mut events = Vec::new();
        let mut interrupted = None;
        for (cmd, res) in cmds.iter().zip(&resolved) {
            let outcome = tokio::select! {
                _ = handle_command(&mut state, &mut events, 1, cmd, res, deadline) => None,
                _ = departed(&mut gone) => Some(("interrupted", "client disconnected")),
                _ = recv_signal(&mut sigterm) => Some(("interrupted", "SIGTERM")),
                _ = recv_signal(&mut sigint) => Some(("interrupted", "SIGINT")),
                _ = wait_deadline(deadline), if deadline.is_some() => Some(("run_timeout", "session timeout")),
            };
            if let Some((reason, message)) = outcome {
                state.stop(reason, message);
                interrupted = Some(failure(id.clone(), reason, message));
                break;
            }
            if state.exit != ExitKind::Success {
                break;
            }
        }
        let response = interrupted.unwrap_or_else(|| command_result(id, &events));
        if !state.send(&mut out, &response) {
            state.write_forensics();
            return 4;
        }
        if state.exit != ExitKind::Success {
            break;
        }
    }
    if let Some(id) = close_id {
        let (code, report) = finalize(state).await;
        let response = json!({"kind":"result","id":id,"status":if code == 0 {"ok"} else {"failed"},"failure":report.get("failure"),"report":report});
        if !write_json_line(&mut out, &response) {
            return 4;
        }
        code
    } else {
        finish(state, &mut out).await
    }
}

/// Folds the response lines one request produced into its result.
pub(super) fn command_result(id: Value, events: &[u8]) -> Value {
    let records: Vec<Value> = events
        .split(|b| *b == b'\n')
        .filter(|s| !s.is_empty())
        .map(|line| serde_json::from_slice(line).expect("written by write_json_line"))
        .collect();
    let mut response = json!({"kind":"result","id":id,"status":"ok","events":records});
    if let Some(failed) = records.iter().find(|e| e["status"] == "failed") {
        response["status"] = "failed".into();
        response["failure"] = failed["failure"].clone();
        if let Some(detail) = failed.get("detail") {
            response["detail"] = detail.clone();
        }
    } else if let Some(detail) = records.last().and_then(|e| e.get("detail")) {
        response["detail"] = detail.clone();
    }
    response
}
