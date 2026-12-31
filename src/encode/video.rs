//! Fixed-frame-rate outputs: `.mp4`/`.webm` through an installed ffmpeg, and
//! directories of numbered PNG frames.
//!
//! The replay produces frames at irregular times; [`FixedRate`] resamples
//! them so frame `n` shows whatever was on screen at `n / fps` seconds.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::encode::{FrameSink, png};
use crate::render::Canvas;
use crate::util::ensure_parent;

/// How long the final frame is held, like the GIF encoder's.
const LAST_FRAME_HOLD: Duration = Duration::from_secs(1);

/// Whether an `Output` target of this kind needs ffmpeg.
pub fn needs_ffmpeg(ext: &str) -> bool {
    matches!(ext, ".mp4" | ".webm")
}

/// Consumes a frame shown for `repeat` consecutive ticks.
trait Ticks {
    fn write(&mut self, rgba: &[u8], repeat: u64) -> io::Result<()>;
    fn finish(self: Box<Self>) -> io::Result<()>;
}

/// Resamples timestamped frames to a constant rate.
pub struct FixedRate {
    out: Box<dyn Ticks>,
    fps: f64,
    playback_speed: f64,
    /// Timestamp of the first frame; time before it is cut.
    origin: Option<Duration>,
    pending: Vec<u8>,
    /// Ticks written so far.
    ticks: u64,
    last: Duration,
}

impl std::fmt::Debug for FixedRate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixedRate")
            .field("fps", &self.fps)
            .field("ticks", &self.ticks)
            .finish_non_exhaustive()
    }
}

impl FixedRate {
    /// Encodes to `path` (`.mp4` or `.webm`) with ffmpeg from `PATH`.
    ///
    /// # Errors
    /// Fails when the directory can't be created or ffmpeg can't start.
    pub fn video(
        path: &Path,
        (width, height): (usize, usize),
        fps: f64,
        playback_speed: f64,
    ) -> io::Result<Self> {
        Ok(Self::new(
            Box::new(Ffmpeg::spawn(path, width, height, fps)?),
            fps,
            playback_speed,
        ))
    }

    /// Writes `frame-00001.png`, `frame-00002.png`, ... into `dir`, replacing
    /// frames left there by an earlier run.
    ///
    /// # Errors
    /// Fails when the directory can't be created or cleared.
    pub fn frames(
        dir: &Path,
        (width, height): (usize, usize),
        fps: f64,
        playback_speed: f64,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(is_frame_name) {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(Self::new(
            Box::new(Frames {
                dir: dir.to_path_buf(),
                canvas: Canvas::new(width, height),
                next: 1,
            }),
            fps,
            playback_speed,
        ))
    }

    fn new(out: Box<dyn Ticks>, fps: f64, playback_speed: f64) -> Self {
        Self {
            out,
            fps,
            playback_speed,
            origin: None,
            pending: Vec::new(),
            ticks: 0,
            last: Duration::ZERO,
        }
    }

    /// The output tick at session time `time`.
    fn tick_at(&self, time: Duration) -> u64 {
        let origin = self.origin.unwrap_or_default();
        let secs = time.saturating_sub(origin).as_secs_f64() / self.playback_speed;
        // The epsilon keeps exact multiples of the tick from rounding down.
        (secs * self.fps + 1e-6).floor() as u64
    }

    /// Holds the pending frame until output time `until`.
    fn advance(&mut self, until: Duration) -> io::Result<()> {
        let target = self.tick_at(until);
        if target > self.ticks {
            self.out.write(&self.pending, target - self.ticks)?;
            self.ticks = target;
        }
        Ok(())
    }
}

impl FrameSink for FixedRate {
    fn replaces_previous(&self, timestamp: Duration) -> bool {
        self.origin.is_some() && self.tick_at(timestamp) <= self.ticks
    }

    fn push_frame(&mut self, timestamp: Duration, rgba: &[u8]) -> io::Result<()> {
        if self.origin.is_none() {
            self.origin = Some(timestamp);
        } else {
            self.advance(timestamp)?;
        }
        self.last = self.last.max(timestamp);
        self.pending.clear();
        self.pending.extend_from_slice(rgba);
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        if self.origin.is_some() {
            // The hold isn't subject to playback speed scaling of content,
            // but matching the GIF encoder (which divides it) keeps outputs
            // of one tape the same length.
            self.advance(self.last + LAST_FRAME_HOLD)?;
            if self.ticks == 0 {
                self.out.write(&self.pending, 1)?;
            }
        }
        self.out.finish()
    }
}

struct Ffmpeg {
    child: Child,
}

impl Ffmpeg {
    fn spawn(path: &Path, width: usize, height: usize, fps: f64) -> io::Result<Self> {
        ensure_parent(path)?;
        let codec: &[&str] = if path.extension().is_some_and(|e| e == "webm") {
            &[
                "-c:v",
                "libvpx-vp9",
                "-crf",
                "30",
                "-b:v",
                "0",
                "-cpu-used",
                "4",
                "-row-mt",
                "1",
            ]
        } else {
            &["-c:v", "libx264", "-movflags", "+faststart"]
        };
        // The prefix keeps ffmpeg from reading a leading `-` as a flag or
        // `x:` as a protocol.
        let mut target = std::ffi::OsString::from("file:");
        target.push(path);
        let child = Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-f", "rawvideo"])
            .args(["-pix_fmt", "rgba", "-s", &format!("{width}x{height}")])
            .args(["-r", &fps.to_string(), "-i", "-"])
            // 4:2:0 chroma needs even dimensions.
            .args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2"])
            .args(["-pix_fmt", "yuv420p"])
            .args(codec)
            .arg(target)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("could not run ffmpeg: {e}")))?;
        Ok(Self { child })
    }

    /// Waits for ffmpeg; its own message explains a failure best.
    fn wait(&mut self) -> io::Result<()> {
        drop(self.child.stdin.take());
        let mut message = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            stderr.read_to_string(&mut message)?;
        }
        let status = self.child.wait()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "ffmpeg failed ({status}): {}",
                message.trim()
            )))
        }
    }
}

impl Ticks for Ffmpeg {
    fn write(&mut self, rgba: &[u8], repeat: u64) -> io::Result<()> {
        for _ in 0..repeat {
            let stdin = self.child.stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
            if let Err(e) = stdin.write_all(rgba) {
                self.wait()?;
                return Err(e);
            }
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.wait()
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        // Only reached with a live child when encoding was abandoned.
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Frames {
    dir: PathBuf,
    canvas: Canvas,
    next: u64,
}

impl Ticks for Frames {
    fn write(&mut self, rgba: &[u8], repeat: u64) -> io::Result<()> {
        self.canvas.buf.copy_from_slice(rgba);
        let bytes = png::png_bytes(&self.canvas);
        for _ in 0..repeat {
            std::fs::write(self.dir.join(format!("frame-{:05}.png", self.next)), &bytes)?;
            self.next += 1;
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }
}

/// Exactly the names [`Frames`] writes, so nothing else is ever removed.
fn is_frame_name(name: &str) -> bool {
    name.strip_prefix("frame-")
        .and_then(|n| n.strip_suffix(".png"))
        .is_some_and(|n| n.len() >= 5 && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Log(Rc<RefCell<Vec<(u8, u64)>>>);
    impl Ticks for Log {
        fn write(&mut self, rgba: &[u8], repeat: u64) -> io::Result<()> {
            self.0.borrow_mut().push((rgba[0], repeat));
            Ok(())
        }
        fn finish(self: Box<Self>) -> io::Result<()> {
            Ok(())
        }
    }

    fn resample(fps: f64, speed: f64, frames: &[(u64, u8)]) -> Vec<(u8, u64)> {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut sink = FixedRate::new(Box::new(Log(Rc::clone(&log))), fps, speed);
        for &(ms, id) in frames {
            sink.push_frame(Duration::from_millis(ms), &[id]).unwrap();
        }
        sink.finish().unwrap();
        log.take()
    }

    #[test]
    fn frames_fill_the_time_they_were_shown() {
        // Starts at the first frame; the last one is held for a second.
        assert_eq!(
            resample(10.0, 1.0, &[(500, 1), (800, 2), (1000, 3)]),
            [(1, 3), (2, 2), (3, 10)]
        );
        assert_eq!(resample(10.0, 2.0, &[(0, 1), (1000, 2)]), [(1, 5), (2, 5)]);
        // Frames replaced within one tick are skipped, without drift.
        assert_eq!(
            resample(10.0, 1.0, &[(0, 1), (10, 2), (20, 3), (100, 4)]),
            [(3, 1), (4, 10)]
        );
    }

    #[test]
    fn frame_directory_replaces_only_its_own_files() {
        let dir = std::env::temp_dir().join(format!("vhs_rs-frames-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["frame-00099.png", "frame-cover.png", "notes.txt"] {
            std::fs::write(dir.join(name), "old").unwrap();
        }
        let mut sink = FixedRate::frames(&dir, (1, 1), 2.0, 1.0).unwrap();
        sink.push_frame(Duration::ZERO, &[1, 2, 3, 255]).unwrap();
        sink.finish().unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "frame-00001.png",
                "frame-00002.png",
                "frame-cover.png",
                "notes.txt"
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
