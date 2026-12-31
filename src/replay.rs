//! Timeline replay: turns a recorded session event log back into pixels.
//!
//! This is the shared back half of every GIF vhs_rs produces — the batch
//! evaluator and the `render` subcommand both feed a `Vec<SessionEvent>`
//! (live or read back from a `.jsonl`/`.cast` timeline) through
//! [`encode_gif`], which replays it through a fresh emulator, rendering each
//! visible state change into the styled frame and streaming it to the
//! encoder.

use std::path::Path;
use std::time::Duration;

use crate::encode::{FrameSink, gif, video::FixedRate};
use crate::render::Renderer;
use crate::snapshot::{GridSnapshot, SessionEvent, SessionEventKind};
use crate::term::Term;
use crate::theme::Theme;

/// Half-period of the synthesized cursor blink (xterm-ish cadence).
pub const BLINK_HALF_PERIOD: Duration = Duration::from_millis(530);
/// Idle gaps longer than this get no synthesized blink frames (degenerate
/// tapes would otherwise balloon the GIF).
pub const BLINK_MAX_GAP: Duration = Duration::from_secs(30);

/// Everything a replay needs beyond the events themselves: the encode-time
/// settings (`Set Framerate/PlaybackSpeed/LoopOffset/CursorBlink` in a tape,
/// header fields in a recorded timeline) and the theme story.
#[derive(Debug, Clone)]
pub struct ReplaySpec {
    /// GIF frame-rate cap (frames closer than `1/max_fps` coalesce).
    pub max_fps: f64,
    /// Delay divisor (`Set PlaybackSpeed` / `render --speed`).
    pub playback_speed: f64,
    /// GIF loop start offset as a percentage, when set.
    pub loop_offset: Option<f64>,
    /// Whether to synthesize cursor blink frames.
    pub cursor_blink: bool,
    /// Theme at t = 0.
    pub initial_theme: Theme,
    /// Mid-run theme changes, in time order.
    pub theme_timeline: Vec<(Duration, Theme)>,
}

/// Replays `events` on a fresh `cols × rows` emulator and writes the GIF to
/// `path`. The renderer's theme is left at whatever the timeline ended on;
/// callers that render more afterwards (final PNG, forensics) restore their
/// own theme.
///
/// # Errors
/// Returns any I/O error from creating or writing the GIF.
pub fn encode_gif(
    path: &Path,
    spec: &ReplaySpec,
    renderer: &mut Renderer,
    events: &[SessionEvent],
    size: (usize, usize),
) -> std::io::Result<()> {
    let opts = renderer.options();
    let mut enc = gif::GifEncoder::create(
        path,
        gif::GifOptions {
            max_fps: spec.max_fps,
            playback_speed: spec.playback_speed,
            ..gif::GifOptions::new(opts.width as u16, opts.height as u16)
        },
    )?;
    if let Some(p) = spec.loop_offset {
        enc.set_loop_offset(p);
    }
    replay(enc, spec, renderer, events, size)
}

/// Like [`encode_gif`], for `.mp4`/`.webm` (needs ffmpeg on `PATH`) or, when
/// `path` ends in `/`, a directory of numbered PNG frames. `loop_offset` only
/// applies to looping GIFs and is ignored.
///
/// # Errors
/// Returns any I/O error from the output, or ffmpeg's error message.
pub fn encode_video(
    path: &str,
    spec: &ReplaySpec,
    renderer: &mut Renderer,
    events: &[SessionEvent],
    size: (usize, usize),
) -> std::io::Result<()> {
    let opts = renderer.options();
    let dims = (opts.width, opts.height);
    let create = if path.ends_with('/') {
        FixedRate::frames
    } else {
        FixedRate::video
    };
    let sink = create(Path::new(path), dims, spec.max_fps, spec.playback_speed)?;
    replay(sink, spec, renderer, events, size)
}

/// The shared replay loop behind every animated output.
fn replay<S: FrameSink>(
    mut enc: S,
    spec: &ReplaySpec,
    renderer: &mut Renderer,
    events: &[SessionEvent],
    (cols, rows): (usize, usize),
) -> std::io::Result<()> {
    let mut term = Term::new(cols, rows);
    // Start from the initial theme; apply mid-run changes at their time.
    renderer.set_theme(spec.initial_theme.clone());
    let mut theme_idx = 0;
    let mut visible = true;
    let blink = spec.cursor_blink;
    // Double-buffered snapshots: `last_snap` is the grid of the last pushed
    // frame (valid while `last_time` is `Some`; blink frames synthesize from
    // it), `scratch` receives the next snapshot, and the two swap after each
    // push — so per-event snapshotting allocates nothing at steady state.
    let mut last_snap = GridSnapshot::default();
    let mut scratch = GridSnapshot::default();
    let mut last_time: Option<Duration> = None;

    // Renders idle-gap blink toggles between the last frame and `until`.
    let synth = |renderer: &mut Renderer,
                 enc: &mut S,
                 last: Option<Duration>,
                 snap: &GridSnapshot,
                 until: Duration|
     -> std::io::Result<()> {
        let Some(since) = last else {
            return Ok(());
        };
        if !snap.cursor.visible || until.saturating_sub(since) > BLINK_MAX_GAP {
            return Ok(());
        }
        for (t, on) in blink_frames(since, until, BLINK_HALF_PERIOD) {
            let canvas = renderer.render_frame(snap, on);
            enc.push_frame(t, &canvas.buf)?;
        }
        Ok(())
    };

    let mut end_time = Duration::ZERO;
    // The grid changed since the last pushed frame. Output from inside a
    // hidden span stays pending until the Show that ends it.
    let mut stale = false;
    for (i, ev) in events.iter().enumerate() {
        while theme_idx < spec.theme_timeline.len() && spec.theme_timeline[theme_idx].0 <= ev.time {
            renderer.set_theme(spec.theme_timeline[theme_idx].1.clone());
            theme_idx += 1;
        }
        end_time = end_time.max(ev.time);
        // Skip a frame that the next output replaces before it is shown. A
        // program that prints nonstop makes thousands of those per second.
        let replaced = events.get(i + 1).is_some_and(|next| {
            matches!(next.kind, SessionEventKind::Output(_)) && enc.replaces_previous(next.time)
        });
        match &ev.kind {
            SessionEventKind::Output(s) => {
                if visible && blink && !replaced {
                    synth(renderer, &mut enc, last_time, &last_snap, ev.time)?;
                }
                term.feed(s);
                stale = true;
            }
            SessionEventKind::Resize(c, r) => {
                term.resize(*c, *r);
                last_time = None; // stale grid; don't synthesize from it
                stale |= !visible;
            }
            SessionEventKind::Visibility(v) => {
                visible = *v;
                if visible && stale && blink {
                    synth(renderer, &mut enc, last_time, &last_snap, ev.time)?;
                }
            }
            SessionEventKind::Exit => {
                // Blink through the trailing idle gap before the child exits.
                if visible && blink {
                    synth(renderer, &mut enc, last_time, &last_snap, ev.time)?;
                }
                break;
            }
        }
        if visible && stale && !replaced {
            term.snapshot_into(&mut scratch);
            let cursor_on = !blink || blink_phase_on(ev.time, BLINK_HALF_PERIOD);
            let canvas = renderer.render_frame(&scratch, cursor_on);
            enc.push_frame(ev.time, &canvas.buf)?;
            std::mem::swap(&mut last_snap, &mut scratch);
            last_time = Some(ev.time);
            stale = false;
        }
    }

    // Push the last grid again at the end, so the trailing pause counts and
    // the held final frame shows its cursor.
    if last_time.is_some() {
        let canvas = renderer.render_frame(&last_snap, true);
        enc.push_frame(end_time, &canvas.buf)?;
    }

    enc.finish()
}

/// Blink phase at absolute session time `t`: `true` = cursor shown.
pub fn blink_phase_on(t: Duration, half_period: Duration) -> bool {
    (t.as_millis() / half_period.as_millis()).is_multiple_of(2)
}

/// Blink toggle boundaries strictly inside `(start, end)`, each paired with
/// the phase that begins there (`true` = cursor shown). Pure so the boundary
/// math is unit-testable; phases align to absolute time, not the gap start,
/// so cadence stays continuous across frames.
pub fn blink_frames(
    start: Duration,
    end: Duration,
    half_period: Duration,
) -> Vec<(Duration, bool)> {
    let half_ms = half_period.as_millis() as u64;
    let mut frames = Vec::new();
    if half_ms == 0 || end <= start {
        return frames;
    }
    let start_ms = start.as_millis() as u64;
    let end_ms = end.as_millis() as u64;
    let mut k = start_ms / half_ms + 1; // first boundary after `start`
    while k * half_ms < end_ms {
        frames.push((Duration::from_millis(k * half_ms), k.is_multiple_of(2)));
        k += 1;
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::RenderOptions;
    use crate::theme;
    use ::gif::Frame; // the decoder crate, not `crate::encode::gif`

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn blink_phase_follows_half_periods() {
        let half = ms(530);
        // [0, 530) on, [530, 1060) off, [1060, 1590) on, ...
        assert!(blink_phase_on(ms(0), half));
        assert!(blink_phase_on(ms(529), half));
        assert!(!blink_phase_on(ms(530), half));
        assert!(!blink_phase_on(ms(1059), half));
        assert!(blink_phase_on(ms(1060), half));
        assert!(!blink_phase_on(ms(530 * 3), half));
    }

    #[test]
    fn blink_frames_boundary_math() {
        let half = ms(530);

        // Gap shorter than the half-period: no synthesized frames.
        assert!(blink_frames(ms(0), ms(529), half).is_empty());
        assert!(blink_frames(ms(600), ms(1000), half).is_empty());

        // Empty and inverted ranges.
        assert!(blink_frames(ms(100), ms(100), half).is_empty());
        assert!(blink_frames(ms(200), ms(100), half).is_empty());

        // A 2s gap from t=0 crosses boundaries at 530/1060/1590 with
        // alternating phases (off, on, off).
        let frames = blink_frames(ms(0), ms(2000), half);
        assert_eq!(
            frames,
            vec![(ms(530), false), (ms(1060), true), (ms(1590), false)]
        );

        // Boundaries are exclusive at both ends.
        let frames = blink_frames(ms(530), ms(1060), half);
        assert!(frames.is_empty(), "got {frames:?}");

        // Phase aligns to absolute time, not to the gap start: a gap starting
        // mid-phase still toggles at global boundaries.
        let frames = blink_frames(ms(700), ms(1700), half);
        assert_eq!(frames, vec![(ms(1060), true), (ms(1590), false)]);
    }

    fn at(v: u64, kind: SessionEventKind) -> SessionEvent {
        SessionEvent { time: ms(v), kind }
    }

    /// Replays `events` into a GIF; returns its bytes and frames.
    fn encode(
        name: &str,
        cursor_blink: bool,
        events: &[SessionEvent],
    ) -> (Vec<u8>, Vec<Frame<'static>>) {
        let render = RenderOptions {
            width: 200,
            height: 100,
            padding: 10,
            font_size: 16.0,
            ..RenderOptions::default()
        };
        let spec = ReplaySpec {
            max_fps: 50.0,
            playback_speed: 1.0,
            loop_offset: None,
            cursor_blink,
            initial_theme: theme::default_theme(),
            theme_timeline: Vec::new(),
        };
        let mut renderer = Renderer::new(render, theme::default_theme());
        let path =
            std::env::temp_dir().join(format!("vhs_rs-replay-{}-{name}.gif", std::process::id()));
        // Encoding twice with one renderer also shows that it can be reused.
        encode_gif(&path, &spec, &mut renderer, events, (16, 5)).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        encode_gif(&path, &spec, &mut renderer, events, (16, 5)).unwrap();
        assert_eq!(bytes, std::fs::read(&path).unwrap(), "replays differ");
        std::fs::remove_file(&path).ok();

        let mut decoder = ::gif::DecodeOptions::new().read_info(&bytes[..]).unwrap();
        assert_eq!((decoder.width(), decoder.height()), (200, 100));
        let mut frames = Vec::new();
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            frames.push(frame.clone());
        }
        (bytes, frames)
    }

    fn delays(frames: &[Frame<'_>]) -> Vec<u16> {
        frames.iter().map(|f| f.delay).collect()
    }

    /// Delays must match what the blink and coalescing rules predict.
    #[test]
    fn blink_frames_fill_idle_gaps() {
        // Blink half-period is 530ms: the 100→700ms gap synthesizes an
        // off-frame at 530, the 700→1200 gap an on-frame at 1060. The final
        // cursor-on push at 1200 matches that frame and extends it.
        let (_, frames) = encode(
            "blink",
            true,
            &[
                at(0, SessionEventKind::Output("hello".into())),
                at(100, SessionEventKind::Output("x".into())),
                at(700, SessionEventKind::Output("y".into())),
                at(1200, SessionEventKind::Exit),
            ],
        );
        assert_eq!(delays(&frames), vec![10, 43, 17, 36, 114]);
    }

    /// The hidden 8.9s must not play back as a freeze-frame, and what
    /// happened during it must be on screen from `Show` on.
    #[test]
    fn show_draws_what_happened_while_hidden() {
        let hidden = |setup: &str| {
            let events = crate::timeline::collapse_hidden(&[
                at(0, SessionEventKind::Output("a".into())),
                at(100, SessionEventKind::Visibility(false)),
                at(3000, SessionEventKind::Output(setup.into())),
                at(9000, SessionEventKind::Visibility(true)),
                at(9100, SessionEventKind::Exit),
            ]);
            encode("hidden", false, &events)
        };
        let (_, frames) = hidden("setup");
        assert_eq!(delays(&frames), vec![10, 110]);
        // Setup that leaves the screen as it was adds no frame.
        assert_eq!(delays(&hidden("x\u{8} \u{8}").1), vec![120]);

        // Hidden from the start: the first frame is the screen at Show.
        let shown = [at(0, SessionEventKind::Output("asetup".into()))];
        let from_start = [
            at(0, SessionEventKind::Visibility(false)),
            at(0, SessionEventKind::Output("asetup".into())),
            at(0, SessionEventKind::Visibility(true)),
        ];
        assert_eq!(
            encode("shown", false, &shown).0,
            encode("start", false, &from_start).0
        );
    }

    /// The pause after the last output counts whether or not the cursor
    /// blinks through it.
    /// Counts frames; each one replaces the last within 20ms of a new one.
    struct Counter<'a> {
        shown_at: Option<Duration>,
        pushed: &'a mut usize,
    }

    impl FrameSink for Counter<'_> {
        fn replaces_previous(&self, timestamp: Duration) -> bool {
            self.shown_at.is_some_and(|t| timestamp < t + ms(20))
        }

        fn push_frame(&mut self, timestamp: Duration, _: &[u8]) -> std::io::Result<()> {
            *self.pushed += 1;
            if !self.replaces_previous(timestamp) {
                self.shown_at = Some(timestamp);
            }
            Ok(())
        }

        fn finish(self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn output_faster_than_the_frame_rate_is_not_all_rendered() {
        // One second of output, ten events per millisecond.
        let events: Vec<_> = (0..10_000)
            .map(|i| at(i / 10, SessionEventKind::Output(format!("{i}\r\n"))))
            .collect();
        let spec = ReplaySpec {
            max_fps: 50.0,
            playback_speed: 1.0,
            loop_offset: None,
            cursor_blink: true,
            initial_theme: theme::default_theme(),
            theme_timeline: Vec::new(),
        };
        let render = RenderOptions {
            width: 200,
            height: 100,
            ..RenderOptions::default()
        };
        let mut renderer = Renderer::new(render, theme::default_theme());
        let mut pushed = 0;
        let sink = Counter {
            shown_at: None,
            pushed: &mut pushed,
        };
        replay(sink, &spec, &mut renderer, &events, (16, 5)).unwrap();
        assert!((50..=110).contains(&pushed), "rendered {pushed} frames");
    }

    #[test]
    fn trailing_pause_is_kept() {
        for (name, blink, output, end) in [
            ("no-blink", false, "a", 5000),
            ("hidden-cursor", true, "\u{1b}[?25la", 5000),
            ("long", true, "a", 40_000),
        ] {
            let (_, frames) = encode(
                name,
                blink,
                &[
                    at(0, SessionEventKind::Output(output.into())),
                    at(end, SessionEventKind::Exit),
                ],
            );
            assert_eq!(delays(&frames), vec![(end / 10) as u16 + 100], "{name}");
        }
    }
}
