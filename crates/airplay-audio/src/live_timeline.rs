//! Skip missing capture time instead of permanently sending late RTP packets.
use std::time::Duration;
use tokio::time::Instant;

/// A lag above this is a real gap in the capture (the source stopped, or a
/// stall): skip it at once, the packets would soon reach the receiver too late.
const IMMEDIATE_SKIP_MS: u64 = 60;
/// A smaller lag is skipped only once it has lasted this long. Windows wakes
/// threads every ~15.6 ms, so one block often arrives 5-15 ms late and the
/// next ones catch up: skipping that lag would cut audio for nothing.
const SMALL_LAG_MS: u64 = 20;
const SMALL_LAG_PERSISTENCE: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(crate) struct LiveTimeline {
    anchor: Option<(Instant, u64)>,
    offset: u64,
    /// Since when the lag has stayed above `SMALL_LAG_MS`.
    late_since: Option<Instant>,
}
impl LiveTimeline {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn timestamp(&mut self, frame: u64, now: Instant, rate: u32) -> (u32, u64) {
        let base = frame.saturating_add(self.offset);
        let (at, ts) = *self.anchor.get_or_insert((now, base));
        let expected = ts.saturating_add(
            (now.saturating_duration_since(at).as_nanos() * u128::from(rate) / 1_000_000_000)
                as u64,
        );
        let lag = expected.saturating_sub(base);
        let frames = |ms: u64| u64::from(rate) * ms / 1000;
        let skipped = if lag > frames(IMMEDIATE_SKIP_MS) {
            lag
        } else if lag > frames(SMALL_LAG_MS) {
            let since = *self.late_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= SMALL_LAG_PERSISTENCE {
                lag
            } else {
                0
            }
        } else {
            self.late_since = None;
            0
        };
        if skipped > 0 {
            self.late_since = None;
        }
        self.offset = self.offset.saturating_add(skipped);
        (frame.saturating_add(self.offset) as u32, skipped)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn continuous_audio_does_not_skip() {
        let mut t = LiveTimeline::default();
        let start = Instant::now();
        for n in 0..1000u64 {
            let frame = n * 352;
            let now = start + Duration::from_secs_f64(frame as f64 / 44100.0);
            assert_eq!(t.timestamp(frame, now, 44100), (frame as u32, 0));
        }
    }
    #[test]
    fn capture_gap_is_skipped_once_and_next_packet_stays_contiguous() {
        let mut t = LiveTimeline::default();
        let start = Instant::now();
        t.timestamp(0, start, 44100);
        let (ts, skip) = t.timestamp(352, start + Duration::from_secs(1), 44100);
        assert_eq!((ts, skip), (44100, 43748));
        assert_eq!(
            t.timestamp(
                704,
                start + Duration::from_secs_f64(1.0 + 352.0 / 44100.0),
                44100
            ),
            (44452, 0)
        );
    }
    #[test]
    fn jitter_inside_twenty_ms_does_not_jump() {
        let mut t = LiveTimeline::default();
        let start = Instant::now();
        t.timestamp(0, start, 44100);
        assert_eq!(
            t.timestamp(352, start + Duration::from_millis(25), 44100),
            (352, 0)
        );
    }
    #[test]
    fn one_late_block_from_a_coarse_windows_wake_is_not_skipped() {
        // Blocks every 352 frames; one arrives 25 ms late, the next on time.
        let mut t = LiveTimeline::default();
        let start = Instant::now();
        let at = |frame: u64, late_ms: u64| {
            start
                + Duration::from_secs_f64(frame as f64 / 44100.0)
                + Duration::from_millis(late_ms)
        };
        assert_eq!(t.timestamp(0, at(0, 0), 44100), (0, 0));
        assert_eq!(t.timestamp(352, at(352, 25), 44100), (352, 0));
        assert_eq!(t.timestamp(704, at(704, 0), 44100), (704, 0));
        // Late again much later: the earlier episode does not count.
        assert_eq!(t.timestamp(1056, at(1056, 25), 44100), (1056, 0));
    }
    #[test]
    fn a_lasting_small_lag_is_skipped_after_the_persistence_delay() {
        let mut t = LiveTimeline::default();
        let start = Instant::now();
        t.timestamp(0, start, 44100);
        // From now on every block arrives 30 ms behind real time.
        let mut skipped = Vec::new();
        for n in 1..=40u64 {
            let frame = n * 352;
            let now = start
                + Duration::from_secs_f64(frame as f64 / 44100.0)
                + Duration::from_millis(30);
            let (_, skip) = t.timestamp(frame, now, 44100);
            if skip > 0 {
                skipped.push((n, skip));
            }
        }
        // Skipped once, ~200 ms (25 blocks of 8 ms) after the lag began.
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        let (block, frames) = skipped[0];
        assert!((25..=27).contains(&block), "{block}");
        assert!((1300..=1330).contains(&frames), "{frames}");
    }
    #[test]
    fn reset_discards_previous_skip_and_wrap_is_preserved() {
        let mut t = LiveTimeline::default();
        let start = Instant::now();
        t.timestamp(0, start, 44100);
        t.timestamp(352, start + Duration::from_secs(1), 44100);
        t.reset();
        let frame = u64::from(u32::MAX) - 100;
        assert_eq!(t.timestamp(frame, start, 44100), (frame as u32, 0));
        assert_eq!(
            t.timestamp(
                frame + 352,
                start + Duration::from_secs_f64(352.0 / 44100.0),
                44100
            ),
            ((frame + 352) as u32, 0)
        );
    }
}
