//! `vhs-rs mcp` over real stdio: handshake, a live session, failures, and
//! the files a session leaves behind.

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn start(dir: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_vhs-rs"))
            .arg("mcp")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn vhs-rs mcp");
        Self {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            next_id: 1,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id, "{response}");
        response
    }

    /// Calls a tool; returns (is_error, first content block).
    fn tool(&mut self, name: &str, args: Value) -> (bool, Value) {
        let r = self.request("tools/call", json!({"name": name, "arguments": args}));
        let result = &r["result"];
        (
            result["isError"].as_bool().expect("isError"),
            result["content"][0].clone(),
        )
    }

    fn ok(&mut self, name: &str, args: Value) -> String {
        let (is_error, content) = self.tool(name, args);
        assert!(!is_error, "{name}: {content}");
        content["text"].as_str().unwrap_or_default().to_string()
    }
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("vhs_rs-mcp-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn handshake_and_errors() {
    let dir = scratch("handshake");
    let mut c = Client::start(&dir);
    let init = c.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "vhs-rs");
    // Notifications get no response; the next reply must be ping's.
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert_eq!(c.request("ping", json!({}))["result"], json!({}));

    let tools = c.request("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    assert!(tools.iter().any(|t| t["name"] == "terminal_type"));

    assert_eq!(c.request("nope", json!({}))["error"]["code"], -32601);
    let r = c.request("tools/call", json!({"name": "nope"}));
    assert_eq!(r["error"]["code"], -32602);
    // A bad argument is a tool error the model can read and correct.
    let (is_error, content) = c.tool("terminal_type", json!({"txt": "x"}));
    assert!(is_error && content["text"].as_str().unwrap().contains("txt"));

    drop(c.stdin);
    assert!(c.child.wait().unwrap().success());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn live_session() {
    let dir = scratch("session");
    let mut c = Client::start(&dir);
    c.ok("terminal_open", json!({"columns": 60, "rows": 12}));
    c.ok("terminal_record", json!({"path": "session.gif"}));
    c.ok(
        "terminal_type",
        json!({"text": "stty size; echo $((6 * 7))", "submit": true}),
    );
    let screen = c.ok("terminal_wait", json!({"pattern": "(?m)^42$"}));
    assert!(screen.contains("\n12 60\n42\n"), "{screen}");

    let (is_error, content) = c.tool(
        "terminal_wait",
        json!({"pattern": "never", "timeout_ms": 50}),
    );
    assert!(is_error);
    let text = content["text"].as_str().unwrap();
    assert!(text.contains("timeout") && text.contains("42"), "{text}");

    let (is_error, image) = c.tool("terminal_screenshot", json!({"path": "shot.png"}));
    assert!(!is_error);
    assert_eq!(image["mimeType"], "image/png");
    // Base64 of the PNG signature.
    assert!(image["data"].as_str().unwrap().starts_with("iVBORw0KGgo"));
    assert!(dir.join("shot.png").exists());

    // The program going away is reported, and a new terminal can be opened.
    c.ok("terminal_type", json!({"text": "exit", "submit": true}));
    let (is_error, content) = c.tool("terminal_type", json!({"text": "x"}));
    assert!(is_error && content["text"].as_str().unwrap().contains("terminal_open"));
    let closed = c.ok("terminal_close", json!({}));
    assert!(closed.contains("session.gif"), "{closed}");
    assert!(
        std::fs::read(dir.join("session.gif"))
            .unwrap()
            .starts_with(b"GIF89a")
    );
    assert!(c.ok("terminal_screen", json!({})).contains('>'));

    std::fs::remove_dir_all(&dir).unwrap();
    drop(c.stdin);
    c.child.wait().unwrap();
}

#[test]
fn recordings_cut_pauses_and_show_typing() {
    let dir = scratch("polish");
    let mut c = Client::start(&dir);
    c.ok("terminal_record", json!({"path": "demo.cast"}));
    c.ok(
        "terminal_type",
        json!({"text": "echo first", "submit": true}),
    );
    std::thread::sleep(std::time::Duration::from_secs(4));
    c.ok(
        "terminal_type",
        json!({"text": "echo second", "submit": true}),
    );
    c.ok("terminal_close", json!({}));

    let cast = std::fs::read_to_string(dir.join("demo.cast")).unwrap();
    let events: Vec<Value> = cast
        .lines()
        .skip(1)
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let gaps: Vec<f64> = events.iter().map(|e| e[0].as_f64().unwrap()).collect();
    assert!(gaps.iter().all(|&gap| gap < 2.1), "{gaps:?}");
    assert!(gaps.iter().any(|&gap| gap > 1.9), "{gaps:?}");
    // Each typed character is echoed on its own.
    assert!(events.iter().any(|e| e[2] == "s"), "{cast}");

    std::fs::remove_dir_all(&dir).unwrap();
    drop(c.stdin);
    c.child.wait().unwrap();
}

#[test]
fn tape_run_returns_the_report() {
    let dir = scratch("tape");
    let mut c = Client::start(&dir);
    let tape = "Set TypingSpeed 0ms\nType \"echo $((40 + 1))\"\nEnter\nWait\nAssert /(?m)^4N$/\n";
    let good = c.ok("tape_run", json!({"tape": tape.replace("4N", "41")}));
    assert_eq!(
        serde_json::from_str::<Value>(&good).unwrap()["status"],
        "success"
    );
    let (is_error, content) = c.tool("tape_run", json!({"tape": tape.replace("4N", "42")}));
    assert!(is_error);
    assert!(content["text"].as_str().unwrap().contains("assert_failed"));
    drop(c.stdin);
    c.child.wait().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
