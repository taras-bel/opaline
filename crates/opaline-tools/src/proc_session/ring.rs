//! Byte ring buffer with absolute-offset addressing (O8-08). The design
//! constraint is the spec's honesty rule: a model polling a background
//! job must always know exactly which bytes it is looking at and which
//! bytes it can never see again. Offsets are therefore absolute positions
//! in the conceptual infinite stream (`total_bytes_written` is the write
//! end), not positions in the current ring content — an offset never
//! changes meaning as eviction proceeds, and a request for evicted bytes
//! is answerable with the exact truth instead of silent wrong data.

use std::collections::VecDeque;

pub struct RingBuffer {
    buf: VecDeque<u8>,
    cap: usize,
    total_written: u64,
}

/// What a read actually served — the raw positions, before any rendering
/// (ANSI stripping) happens downstream. Keeping this raw is what makes
/// cross-read escape-sequence reconstruction possible at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingWindow {
    pub bytes: Vec<u8>,
    /// Absolute offset of `bytes[0]` — after clamping into the available
    /// range, so it may differ from the requested offset (see `missed`).
    pub start: u64,
    /// Absolute offset one past the last byte — the natural value for the
    /// caller's next `from_offset` when polling forward.
    pub end: u64,
    /// The requested offset named bytes already evicted from the ring.
    /// The window is served from the earliest surviving byte instead —
    /// never silently, this flag is the whole point.
    pub missed_from_offset: bool,
}

impl RingBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap.min(1 << 20)),
            cap,
            total_written: 0,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.total_written = self.total_written.saturating_add(bytes.len() as u64);
        // A write larger than the cap discards its own unreachable head
        // directly — pushing it in and re-evicting is the same outcome at
        // quadratic cost.
        let bytes = if bytes.len() > self.cap {
            &bytes[bytes.len() - self.cap..]
        } else {
            bytes
        };
        self.buf.extend(bytes.iter().copied());
        let excess = self.buf.len().saturating_sub(self.cap);
        if excess > 0 {
            self.buf.drain(..excess);
        }
    }

    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Absolute offset of the oldest byte still in the ring — equal to the
    /// count of bytes evicted forever, which is why the read header can
    /// report `dropped=` honestly.
    pub fn earliest_offset(&self) -> u64 {
        self.total_written - self.len() as u64
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.earliest_offset()
    }

    /// Bytes in `[start, end)` clamped to the ring's surviving content.
    /// Out-of-range requests clamp rather than error: a reader polling at
    /// the write end when nothing new arrived legitimately gets an empty
    /// window at `total_written`, which is information, not a failure.
    pub fn read_range(&self, start: u64, end: u64) -> RingWindow {
        let earliest = self.earliest_offset();
        let total = self.total_written;
        let actual_start = start.clamp(earliest, total);
        let actual_end = end.clamp(actual_start, total);
        let lo = (actual_start - earliest) as usize;
        let hi = (actual_end - earliest) as usize;
        let mut bytes = Vec::with_capacity(hi - lo);
        // VecDeque is not contiguous; copy through the two-slice view.
        let (front, back) = self.buf.as_slices();
        for i in lo..hi {
            if i < front.len() {
                bytes.push(front[i]);
            } else {
                bytes.push(back[i - front.len()]);
            }
        }
        RingWindow {
            bytes,
            start: actual_start,
            end: actual_end,
            missed_from_offset: start < earliest,
        }
    }

    /// Look back at most `max_len` bytes before `pos` — the raw material
    /// the ANSI state machine needs to know whether `pos` lands inside an
    /// escape sequence that started earlier. Unavailable past eviction,
    /// which is honest degradation: the alternative is remembering
    /// everything, which is exactly what the cap forbids.
    pub fn lookback(&self, pos: u64, max_len: usize) -> Vec<u8> {
        let earliest = self.earliest_offset();
        let pos = pos.clamp(earliest, self.total_written);
        let from = pos.saturating_sub(max_len as u64).max(earliest);
        self.read_range(from, pos).bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_evicts_oldest_and_reports_dropped_exactly() {
        let mut r = RingBuffer::new(10);
        r.push(b"0123456789"); // fills exactly
        assert_eq!(r.len(), 10);
        assert_eq!(r.dropped_bytes(), 0);
        r.push(b"abcdef"); // 16 total, cap 10 -> first 6 evicted
        assert_eq!(r.len(), 10);
        assert_eq!(r.total_written(), 16);
        assert_eq!(r.dropped_bytes(), 6);
        assert_eq!(r.earliest_offset(), 6);
        let w = r.read_range(6, 16);
        assert_eq!(w.bytes, b"6789abcdef");
        assert_eq!((w.start, w.end), (6, 16));
        assert!(!w.missed_from_offset);
    }

    #[test]
    fn read_before_earliest_clamps_and_flags_missed() {
        let mut r = RingBuffer::new(4);
        r.push(b"0123456789");
        let w = r.read_range(0, 10);
        assert!(w.missed_from_offset);
        assert_eq!(w.start, 6, "served from the earliest survivor, honestly");
        assert_eq!(w.bytes, b"6789");
        // A request entirely inside the surviving range never flags.
        let w2 = r.read_range(7, 9);
        assert!(!w2.missed_from_offset);
        assert_eq!(w2.bytes, b"78");
    }

    #[test]
    fn write_larger_than_cap_keeps_only_its_own_tail() {
        let mut r = RingBuffer::new(4);
        r.push(b"0123456789");
        assert_eq!(r.len(), 4);
        assert_eq!(r.read_range(6, 10).bytes, b"6789");
        assert_eq!(r.dropped_bytes(), 6);
    }

    #[test]
    fn read_at_write_end_when_idle_is_empty_not_error() {
        let mut r = RingBuffer::new(16);
        r.push(b"abc");
        let w = r.read_range(3, 3 + 8192);
        assert_eq!(w.bytes, b"");
        assert_eq!((w.start, w.end), (3, 3));
    }

    #[test]
    fn lookback_returns_bounded_bytes_before_position() {
        let mut r = RingBuffer::new(32);
        r.push(b"0123456789");
        assert_eq!(r.lookback(10, 4), b"6789");
        assert_eq!(r.lookback(2, 64), b"01", "bounded by available, never errors");
    }

    #[test]
    fn memory_is_structurally_bounded_by_cap() {
        let mut r = RingBuffer::new(4096);
        // 8 MiB through a 4 KiB cap — the structural memory invariant
        // the spec demands: the ring length is cap-bounded no matter what.
        let chunk = [b'x'; 8192];
        for _ in 0..1024 {
            r.push(&chunk);
        }
        assert_eq!(r.total_written(), 8 * 1024 * 1024);
        assert!(r.len() <= 4096);
        assert!(r.dropped_bytes() > 8 * 1024 * 1024 - 4096 - 1);
    }
}
