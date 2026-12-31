//! Unix PTY engine: forkpty + tokio `AsyncFd` (ported from asciinema's
//! `src/pty.rs` pattern).
//!
//! The child process runs on the slave side of the PTY; the parent keeps the
//! master fd nonblocking and drives it through tokio's reactor. `EIO` on read
//! is mapped to EOF (`Ok(0)`) — that is how Linux reports "child gone" on a
//! PTY master.
//!
//! Fork safety: everything the child needs to exec — argv, the merged
//! environment, the PATH-resolved candidate paths, and the raw pointer
//! tables for `execve` — is allocated in [`ExecImage::prepare`] BEFORE
//! `forkpty`. Between fork and exec only async-signal-safe calls are made
//! (`signal`, `execve`, `_exit`): if the parent process has other threads,
//! any lock they hold at fork time (malloc, the env lock) is copied into
//! the child in a locked state, and touching it would deadlock.
//!
//! Lifecycle guarantees:
//! - [`Pty::shutdown`] terminates gracefully: SIGHUP/SIGTERM, up to ~2s of polling,
//!   draining exit output, then SIGKILL + close master + reap.
//! - [`Drop`] is a shorter best-effort version of the same, so no zombie
//!   children survive even on panic/error paths.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

use nix::errno::Errno;
use nix::fcntl::{self, FcntlArg, FdFlag, OFlag};
use nix::libc;
use nix::pty::{self, ForkptyResult, Winsize};
use nix::sys::signal::{self, SigHandler, Signal};
use nix::unistd::{self, Pid};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

/// How the child terminated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    /// Normal exit with the given code.
    Exited(i32),
    /// Killed by the given signal number.
    Signaled(i32),
}

impl ExitStatus {
    /// The signal's name, e.g. `SIGKILL`. `None` for a normal exit and for
    /// signals without a name (Linux real-time signals).
    pub fn signal_name(&self) -> Option<&'static str> {
        match self {
            Self::Exited(_) => None,
            Self::Signaled(n) => Signal::try_from(*n).ok().map(Signal::as_str),
        }
    }
}

impl std::fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exited(code) => write!(f, "exited with code {code}"),
            Self::Signaled(n) => match self.signal_name() {
                Some(name) => write!(f, "was killed by {name}"),
                None => write!(f, "was killed by signal {n}"),
            },
        }
    }
}

/// `waitpid`, returning `None` while the child is still running. Not nix's
/// wrapper: that fails on real-time signals after the child is already reaped,
/// which would lose the status.
fn waitpid(child: Pid, flags: libc::c_int) -> io::Result<Option<ExitStatus>> {
    let mut status = 0;
    let pid = Errno::result(unsafe { libc::waitpid(child.as_raw(), &mut status, flags) })?;
    Ok(if pid == 0 {
        None
    } else if libc::WIFEXITED(status) {
        Some(ExitStatus::Exited(libc::WEXITSTATUS(status)))
    } else if libc::WIFSIGNALED(status) {
        Some(ExitStatus::Signaled(libc::WTERMSIG(status)))
    } else {
        None
    })
}

/// A spawned child process attached to a pseudo-terminal.
#[derive(Debug)]
pub struct Pty {
    child: Pid,
    master: Option<AsyncFd<OwnedFd>>,
    /// Cached wait status once the child has been reaped (waitpid can only
    /// succeed once per child).
    status: Option<ExitStatus>,
    /// Why the program could not be started, if it could not.
    exec_error: Option<Errno>,
}

impl Pty {
    /// Forks a child running `command` (`command[0]` is looked up on `PATH`,
    /// execvp-style, unless it contains `/`) on a fresh PTY of
    /// `winsize = (cols, rows)`, with `env` applied on top of the inherited
    /// environment.
    ///
    /// Must be called from within a tokio runtime (the master fd registers
    /// with the reactor).
    ///
    /// # Errors
    /// Returns `InvalidInput` for an empty `command` or a NUL byte in any
    /// argument or environment entry, or any OS error from `forkpty`,
    /// setting the master nonblocking, or reactor registration.
    pub fn spawn(
        command: &[String],
        env: &[(String, String)],
        winsize: (u16, u16),
    ) -> io::Result<Self> {
        if command.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty command"));
        }

        // Everything the child touches is allocated before the fork.
        let image = ExecImage::prepare(command, env)?;

        let (cols, rows) = winsize;
        let ws = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        let (exec_result, exec_failed) = unistd::pipe()?;
        for fd in [&exec_result, &exec_failed] {
            fcntl::fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        }

        match unsafe { pty::forkpty(Some(&ws), None) }.map_err(io::Error::from)? {
            ForkptyResult::Parent { child, master } => {
                set_nonblocking(&master)?;
                let master = AsyncFd::new(master)?;
                drop(exec_failed);

                Ok(Self {
                    child,
                    master: Some(master),
                    status: None,
                    exec_error: read_exec_error(&exec_result),
                })
            }

            ForkptyResult::Child => image.exec(&exec_failed),
        }
    }

    /// Why the program could not be started (not found, not executable, ...).
    /// The child then exits with 127, which on its own looks the same as a
    /// program that ran and returned 127.
    pub fn exec_error(&self) -> Option<io::Error> {
        self.exec_error.map(io::Error::from)
    }

    /// Reads available output from the child. `Ok(0)` means EOF (the child
    /// has exited and the PTY is drained). Awaits until the fd is readable.
    ///
    /// # Errors
    /// Returns any read error on the master fd (`EIO` maps to EOF, not an
    /// error).
    pub async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(master) = &self.master else {
            return Ok(0);
        };
        master
            .async_io(Interest::READABLE, |_| self.try_read(buf))
            .await
    }

    /// Nonblocking read. Returns `Ok(0)` on EOF and
    /// `Err(kind = WouldBlock)` when no data is currently available.
    ///
    /// # Errors
    /// `WouldBlock` when no data is buffered; any other read error on the
    /// master fd (`EIO` maps to EOF).
    pub fn try_read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(master) = &self.master else {
            return Ok(0);
        };
        match unistd::read(master.get_ref(), buf) {
            Ok(n) => Ok(n),
            Err(Errno::EIO) => Ok(0), // child gone: EOF
            Err(e) => Err(e.into()),  // EAGAIN maps to ErrorKind::WouldBlock
        }
    }

    /// Nonblocking write of as much of `bytes` as fits right now.
    ///
    /// # Errors
    /// `WouldBlock` when the child's input buffer is full; any other write
    /// error on the master fd.
    pub fn try_write(&self, bytes: &[u8]) -> io::Result<usize> {
        let master = self.master.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
        unistd::write(master.get_ref(), bytes).map_err(io::Error::from)
    }

    /// Writes all of `bytes` to the child's input, awaiting writability as
    /// needed.
    ///
    /// # Errors
    /// Returns any write error on the master fd, or `WriteZero` if the PTY
    /// stops accepting bytes.
    pub async fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        let master = self.master.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
        while !bytes.is_empty() {
            let n = master
                .async_io(Interest::WRITABLE, |fd| {
                    unistd::write(fd, bytes).map_err(io::Error::from)
                })
                .await?;

            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }

            bytes = &bytes[n..];
        }

        Ok(())
    }

    /// Updates the PTY window size (TIOCSWINSZ); the child receives SIGWINCH.
    pub fn resize(&self, cols: u16, rows: u16) {
        let ws = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        if let Some(master) = &self.master {
            unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        }
    }

    /// The child's process id.
    pub fn pid(&self) -> i32 {
        self.child.as_raw()
    }

    /// Nonblocking check whether the child has exited (reaps it if so).
    /// Returns the cached status on subsequent calls.
    ///
    /// # Errors
    /// Returns an error if `waitpid` fails (e.g. the child was already
    /// reaped elsewhere).
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_some() {
            return Ok(self.status);
        }

        self.status = waitpid(self.child, libc::WNOHANG)?;
        Ok(self.status)
    }

    /// Graceful teardown: hang up the terminal job and shell, poll for up to
    /// ~2s while draining exit output, then SIGKILL, close the master and
    /// reap. Idempotent; returns the child's exit status.
    ///
    /// # Errors
    /// Returns an error if `waitpid` fails while reaping the child.
    pub async fn shutdown(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_some() {
            return Ok(self.status);
        }

        self.hangup();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);

        loop {
            self.drain_shutdown_output();
            if self.try_wait()?.is_some() {
                return Ok(self.status);
            }

            if tokio::time::Instant::now() >= deadline {
                break;
            }

            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        self.kill_terminal_group(Signal::SIGKILL);
        let _ = signal::kill(self.child, Signal::SIGKILL);
        // On macOS, closing the slave can wait for unread terminal output
        // even after SIGKILL. Release the master before blocking in waitpid.
        self.master.take();

        // Anything unexpected counts as SIGKILL so Drop won't retry.
        self.status = waitpid(self.child, 0)
            .ok()
            .flatten()
            .or(Some(ExitStatus::Signaled(Signal::SIGKILL as i32)));

        Ok(self.status)
    }

    /// Interactive shells ignore SIGTERM. SIGHUP asks them to terminate their
    /// job table as well; the foreground job can be in a separate process group.
    /// This does not claim ownership of programs that detach from the terminal.
    fn hangup(&self) {
        self.kill_terminal_group(Signal::SIGHUP);
        let _ = signal::kill(self.child, Signal::SIGHUP);
        let _ = signal::kill(self.child, Signal::SIGTERM);
    }

    fn kill_terminal_group(&self, sig: Signal) {
        if let Some(master) = &self.master
            && let Ok(group) = unistd::tcgetpgrp(master)
            && group.as_raw() > 0
            && group != unistd::getpgrp()
        {
            let _ = signal::killpg(group, sig);
        }
    }

    /// Discards shutdown output, but keeps consuming it so an exit trap or macOS slave close can finish.
    /// A bounded batch per poll preserves the grace deadline even when a
    /// child continuously writes output instead of responding to SIGHUP.
    fn drain_shutdown_output(&self) {
        let mut buf = [0u8; 4096];
        for _ in 0..16 {
            match self.try_read(&mut buf) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
        }
    }
}

impl Drop for Pty {
    /// Best-effort: never leave a zombie, even on error/panic paths.
    fn drop(&mut self) {
        if self.status.is_none() {
            self.hangup();
            // Give an interactive shell a bounded opportunity to forward the
            // hangup to its background jobs before resorting to SIGKILL.
            let deadline = std::time::Instant::now() + Duration::from_millis(100);
            while std::time::Instant::now() < deadline {
                self.drain_shutdown_output();
                match self.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
            self.kill_terminal_group(Signal::SIGKILL);
            let _ = signal::kill(self.child, Signal::SIGKILL);
            self.master.take();
            let _ = waitpid(self.child, 0);
        }
    }
}

/// Fallback PATH when neither the overrides nor the inherited environment
/// define one (mirrors the spirit of execvp's confstr default).
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// Everything the child needs to exec, fully allocated before `forkpty`:
/// argv, the merged environment, the execvp-style PATH candidates, and the
/// NULL-terminated pointer tables `execve` consumes. The child side —
/// [`ExecImage::exec`] — makes only async-signal-safe calls.
struct ExecImage {
    /// Candidate executable paths, tried in order. A `command[0]` containing
    /// `/` yields exactly one; otherwise one per PATH entry.
    candidates: Vec<CString>,
    /// Owning storage for the strings the pointer tables reference. The
    /// `CString` heap buffers never move, so the pointers stay valid for the
    /// life of the image.
    _argv: Vec<CString>,
    _envp: Vec<CString>,
    argv_ptrs: Vec<*const libc::c_char>,
    envp_ptrs: Vec<*const libc::c_char>,
}

impl ExecImage {
    fn prepare(command: &[String], env: &[(String, String)]) -> io::Result<Self> {
        let argv: Vec<CString> = command
            .iter()
            .map(|s| cstring(s.as_bytes(), "argument"))
            .collect::<io::Result<_>>()?;

        // Merged environment: inherited, with `env` overrides applied on top
        // (later overrides win).
        let mut merged: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(k, _)| k != crate::redact::REDACT_VAR)
            .collect();
        for (k, v) in env {
            let key = OsStr::new(k);
            match merged.iter_mut().find(|(mk, _)| mk == key) {
                Some(slot) => slot.1 = v.into(),
                None => merged.push((k.into(), v.into())),
            }
        }

        let envp: Vec<CString> = merged
            .iter()
            .map(|(k, v)| {
                let mut kv = k.as_bytes().to_vec();
                kv.push(b'=');
                kv.extend_from_slice(v.as_bytes());
                cstring(&kv, "environment entry")
            })
            .collect::<io::Result<_>>()?;

        // execvp-style PATH resolution, done up front. The child just tries
        // each candidate in order; a nonexistent one fails with ENOENT and
        // the loop moves on, exactly like execvp.
        let name = command[0].as_str();
        let candidates: Vec<CString> = if name.contains('/') {
            vec![cstring(name.as_bytes(), "command")?]
        } else {
            let path = merged
                .iter()
                .find(|(k, _)| k == "PATH")
                .map_or_else(|| OsString::from(DEFAULT_PATH), |(_, v)| v.clone());
            std::env::split_paths(&path)
                .map(|dir| cstring(dir.join(name).as_os_str().as_bytes(), "command path"))
                .collect::<io::Result<_>>()?
        };

        let mut argv_ptrs: Vec<*const libc::c_char> = argv.iter().map(|c| c.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());
        let mut envp_ptrs: Vec<*const libc::c_char> = envp.iter().map(|c| c.as_ptr()).collect();
        envp_ptrs.push(std::ptr::null());

        Ok(Self {
            candidates,
            _argv: argv,
            _envp: envp,
            argv_ptrs,
            envp_ptrs,
        })
    }

    /// Child-side after fork: restore default SIGPIPE, exec the first
    /// candidate that works. Never returns; exits 127 if all fail (shell
    /// convention) after writing the errno to `failed`. Only
    /// async-signal-safe calls — no allocation, no env access.
    fn exec(&self, failed: &OwnedFd) -> ! {
        let _ = unsafe { signal::signal(Signal::SIGPIPE, SigHandler::SigDfl) };
        let mut error = Errno::ENOENT;

        for path in &self.candidates {
            // Only returns on failure; try the next PATH candidate.
            unsafe {
                libc::execve(
                    path.as_ptr(),
                    self.argv_ptrs.as_ptr(),
                    self.envp_ptrs.as_ptr(),
                )
            };
            // "Found but unusable" says more than "not in this directory".
            let errno = Errno::last();
            if !matches!(errno, Errno::ENOENT | Errno::ENOTDIR) {
                error = errno;
            }
        }

        let _ = unistd::write(failed, &(error as i32).to_ne_bytes());
        unsafe { libc::_exit(127) }
    }
}

/// Blocks until the child has exec'd (the close-on-exec pipe closes) or has
/// reported why it could not.
fn read_exec_error(pipe: &OwnedFd) -> Option<Errno> {
    let mut buf = [0u8; 4];
    loop {
        match unistd::read(pipe, &mut buf) {
            Ok(4) => return Some(Errno::from_raw(i32::from_ne_bytes(buf))),
            Err(Errno::EINTR) => {}
            _ => return None,
        }
    }
}

fn cstring(bytes: &[u8], what: &str) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("NUL byte in {what}: {:?}", String::from_utf8_lossy(bytes)),
        )
    })
}

fn set_nonblocking(fd: &OwnedFd) -> io::Result<()> {
    let flags = fcntl::fcntl(fd, FcntlArg::F_GETFL)?;
    let flags = OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK;
    fcntl::fcntl(fd, FcntlArg::F_SETFL(flags))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::wait::{self, WaitPidFlag};

    fn cmd(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    async fn read_to_eof(pty: &Pty) -> String {
        let mut buf = [0u8; 4096];
        let mut out = Vec::new();

        loop {
            let n = pty.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn spawn_read_shutdown_no_zombie() {
        let mut pty = Pty::spawn(&cmd(&["/bin/sh", "-c", "echo hi"]), &[], (80, 24)).unwrap();
        let pid = pty.pid();

        let output = read_to_eof(&pty).await;
        assert!(output.contains("hi"), "output: {output:?}");

        let status = pty.shutdown().await.unwrap();
        assert_eq!(status, Some(ExitStatus::Exited(0)));

        drop(pty);

        // Already reaped: the pid is no longer our child.
        let res = wait::waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG));
        assert_eq!(res, Err(Errno::ECHILD));
    }

    #[tokio::test]
    async fn drop_reaps_running_child() {
        let pty = Pty::spawn(&cmd(&["/bin/sh", "-c", "sleep 30"]), &[], (80, 24)).unwrap();
        let pid = pty.pid();

        drop(pty);

        let res = wait::waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG));
        assert_eq!(res, Err(Errno::ECHILD));
    }

    async fn shutdown_child(script: &str) -> Pty {
        let pty = Pty::spawn(&cmd(&["/bin/sh", "-c", script]), &[], (80, 24)).unwrap();
        let mut buf = [0u8; 4096];
        let mut output = String::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !output.contains("READY") {
                let n = pty.read(&mut buf).await.unwrap();
                assert!(n > 0, "child exited before READY: {output:?}");
                output.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        })
        .await
        .expect("child readiness");
        pty
    }

    #[tokio::test]
    async fn shutdown_drains_output_written_by_hangup_trap() {
        // More than a PTY buffer: without reading during shutdown, the trap
        // cannot finish and the child gets killed (or hangs in macOS close).
        let mut pty = shutdown_child(
            "trap '' TERM; trap 'dd if=/dev/zero bs=65536 count=1 2>/dev/null; exit 0' HUP; \
             echo READY; while :; do :; done",
        )
        .await;
        let pid = Pid::from_raw(pty.pid());
        assert_eq!(pty.shutdown().await.unwrap(), Some(ExitStatus::Exited(0)));
        assert_eq!(pty.shutdown().await.unwrap(), Some(ExitStatus::Exited(0)));
        assert_eq!(
            wait::waitpid(pid, Some(WaitPidFlag::WNOHANG)),
            Err(Errno::ECHILD)
        );
    }

    const IGNORE_HANGUP_AND_WRITE: &str =
        "trap '' HUP TERM; echo READY; while :; do printf 'still writing output\\n'; done";

    #[tokio::test]
    async fn shutdown_kills_writer_that_ignores_hangup() {
        let mut pty = shutdown_child(IGNORE_HANGUP_AND_WRITE).await;
        let pid = Pid::from_raw(pty.pid());
        let start = std::time::Instant::now();
        assert_eq!(
            pty.shutdown().await.unwrap(),
            Some(ExitStatus::Signaled(Signal::SIGKILL as i32))
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(
            wait::waitpid(pid, Some(WaitPidFlag::WNOHANG)),
            Err(Errno::ECHILD)
        );
    }

    #[tokio::test]
    async fn drop_reaps_writer_with_unread_output() {
        let pty = shutdown_child(IGNORE_HANGUP_AND_WRITE).await;
        let pid = Pid::from_raw(pty.pid());
        let start = std::time::Instant::now();
        drop(pty);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(
            wait::waitpid(pid, Some(WaitPidFlag::WNOHANG)),
            Err(Errno::ECHILD)
        );
    }

    #[tokio::test]
    async fn write_all_roundtrip() {
        let mut pty = Pty::spawn(&cmd(&["/bin/cat"]), &[], (80, 24)).unwrap();

        pty.write_all(b"foobar").await.unwrap();

        let mut buf = [0u8; 4096];
        let mut out = String::new();

        while !out.contains("foobar") {
            let n = pty.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF; got: {out:?}");
            out.push_str(&String::from_utf8_lossy(&buf[..n]));
        }

        assert_eq!(pty.try_wait().unwrap(), None);
        let status = pty.shutdown().await.unwrap();
        assert!(status.is_some());
    }

    #[tokio::test]
    async fn env_path_override_governs_resolution() {
        use std::os::unix::fs::PermissionsExt;

        // A bare name must resolve against the PATH the child will see (the
        // override), not the parent's.
        let dir = std::env::temp_dir().join(format!("vhs_rs-pty-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("vhs-rs-test-marker");
        std::fs::write(&bin, "#!/bin/sh\nprintf from-override\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = vec![("PATH".to_string(), dir.display().to_string())];
        let pty = Pty::spawn(&cmd(&["vhs-rs-test-marker"]), &env, (80, 24)).unwrap();

        let output = read_to_eof(&pty).await;
        assert!(output.contains("from-override"), "output: {output:?}");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn missing_binary_exits_127() {
        let mut pty = Pty::spawn(&cmd(&["definitely-not-a-binary-vhs-rs"]), &[], (80, 24)).unwrap();

        assert_eq!(
            pty.exec_error().map(|e| e.kind()),
            Some(io::ErrorKind::NotFound)
        );
        read_to_eof(&pty).await;
        let status = pty.shutdown().await.unwrap();
        assert_eq!(status, Some(ExitStatus::Exited(127)));
    }

    #[tokio::test]
    async fn nul_bytes_fail_before_forking() {
        let env = vec![("X".to_string(), "a\0b".to_string())];
        let err = Pty::spawn(&cmd(&["/bin/sh"]), &env, (80, 24)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let err = Pty::spawn(&cmd(&["/bin/e\0cho"]), &[], (80, 24)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn extra_env_reaches_child() {
        let env = vec![("VHS_RS_TEST_VAR".to_string(), "marker42".to_string())];
        let pty = Pty::spawn(
            &cmd(&["/bin/sh", "-c", "printf %s \"$VHS_RS_TEST_VAR\""]),
            &env,
            (80, 24),
        )
        .unwrap();

        let output = read_to_eof(&pty).await;
        assert!(output.contains("marker42"), "output: {output:?}");
    }
}
