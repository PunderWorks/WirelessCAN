//! Short-lived frame histories, which catch a second gateway on the same wire (docs/firmware.md,
//! "Loop detection").
//!
//! The gateway keeps two: the frames it put on the wire from the air (tagged with the peer they
//! came from), and the frames it sent to the air. A frame that turns up again within
//! [`WINDOW_US`] where it shouldn't is an echo, and dropping it is what keeps a wiring fault from
//! looping.

use crate::frame::Frame;

pub const HISTORY: usize = 128;
pub const WINDOW_US: u64 = 50_000;

#[derive(Clone, Copy, Debug)]
struct Entry {
    frame: Frame,
    tag: u8,
    at_us: u64,
}

/// The last [`HISTORY`] frames recorded, each forgotten after [`WINDOW_US`].
#[derive(Clone, Debug)]
pub struct History {
    entries: [Option<Entry>; HISTORY],
    next: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    pub fn new() -> Self {
        Self {
            entries: [None; HISTORY],
            next: 0,
        }
    }

    /// Remembers `frame` with a caller-defined `tag`. The oldest entry makes room.
    pub fn record(&mut self, frame: Frame, tag: u8, now_us: u64) {
        self.entries[self.next] = Some(Entry {
            frame,
            tag,
            at_us: now_us,
        });
        self.next = (self.next + 1) % HISTORY;
    }

    /// True if `frame` was recorded within the window with a tag `accept` allows. The match is
    /// used up, so one recorded frame accounts for one echo. Expired entries are forgotten.
    pub fn take(&mut self, frame: &Frame, now_us: u64, accept: impl Fn(u8) -> bool) -> bool {
        for slot in &mut self.entries {
            if let Some(e) = slot {
                if now_us.saturating_sub(e.at_us) >= WINDOW_US {
                    *slot = None;
                } else if e.frame == *frame && accept(e.tag) {
                    *slot = None;
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(tag: u8) -> Frame {
        Frame::data(0x100, true, &[tag]).unwrap()
    }

    #[test]
    fn matches_a_recent_frame_once() {
        let mut h = History::new();
        h.record(f(1), 0, 0);
        assert!(!h.take(&f(2), 10, |_| true));
        assert!(h.take(&f(1), 10, |_| true));
        assert!(!h.take(&f(1), 20, |_| true), "used up");
    }

    #[test]
    fn matches_only_allowed_tags() {
        let mut h = History::new();
        h.record(f(1), 3, 0);
        assert!(!h.take(&f(1), 1, |t| t != 3));
        assert!(h.take(&f(1), 1, |t| t == 3));
    }

    #[test]
    fn forgets_after_the_window() {
        let mut h = History::new();
        h.record(f(1), 0, 0);
        assert!(!h.take(&f(1), WINDOW_US, |_| true));
    }

    #[test]
    fn keeps_only_the_newest_entries() {
        let mut h = History::new();
        h.record(f(0), 0, 0);
        for _ in 0..HISTORY {
            h.record(f(1), 0, 0);
        }
        assert!(!h.take(&f(0), 1, |_| true));
        assert!(h.take(&f(1), 1, |_| true));
    }
}
