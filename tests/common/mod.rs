//! Helpers shared across integration test binaries.

// Each test binary compiles this module independently and uses a different
// subset of it.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub fn vhs_rs() -> Command {
    Command::new(env!("CARGO_BIN_EXE_vhs-rs"))
}

/// Fresh scratch directory; runs use it as their cwd. `tag` must be unique
/// within a test binary.
pub fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vhs_rs-{tag}-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clear stale scratch");
    }
    std::fs::create_dir_all(&dir).expect("create scratch");
    dir
}

/// Runs vhs-rs with `args` in `dir`, feeding it `stdin`.
pub fn with_stdin(dir: &Path, args: &[&str], stdin: &str) -> Output {
    run_with_stdin(vhs_rs().args(args).current_dir(dir), stdin)
}

pub fn run_with_stdin(cmd: &mut Command, stdin: &str) -> Output {
    use std::io::Write as _;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn vhs-rs");
    let mut pipe = child.stdin.take().expect("stdin");
    pipe.write_all(stdin.as_bytes()).expect("write stdin");
    drop(pipe);
    child.wait_with_output().expect("wait for vhs-rs")
}

/// RAII temp tape file with a unique absolute path (per process and thread,
/// so parallel test binaries and threads never collide).
pub struct TempTape(PathBuf);

impl TempTape {
    pub fn new(tag: &str, contents: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "vhs_rs_test_{}_{}_{tag}.tape",
            std::process::id(),
            std::thread::current()
                .name()
                .unwrap_or("t")
                .replace("::", "_"),
        ));
        std::fs::write(&path, contents).expect("write temp tape");
        TempTape(path)
    }

    pub fn path(&self) -> &str {
        self.0.to_str().expect("utf-8 temp path")
    }
}

impl Drop for TempTape {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
