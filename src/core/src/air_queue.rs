//! Frames waiting to go over the air, and when to send them (docs/firmware.md, "Delivery").
//!
//! Frames leave in the order they arrived. A packet is due when the next frame wouldn't fit, when
//! the oldest frame has waited the batching window, or at once when an urgent frame (DroneCAN
//! priority 8 or more urgent) is queued.

use crate::frame::Frame;
use crate::protocol::{FRAMES_ROOM, MAX_RECORD_LEN, record_len};
use crate::ring::Ring;

/// About four full packets.
pub const CAPACITY: usize = 72;
/// Frames of this DroneCAN priority or more urgent (lower) go out at once.
pub const URGENT_PRIORITY: u8 = 8;

#[derive(Clone, Copy, Default, Debug)]
struct Queued {
    frame: Frame,
    at_us: u64,
}

/// Up to [`CAPACITY`] frames for the air.
#[derive(Clone, Debug)]
pub struct AirQueue {
    frames: Ring<Queued, CAPACITY>,
    batch_us: u32,
    /// The record bytes of every queued frame.
    bytes: usize,
    urgent: usize,
    dropped: u32,
}

fn is_urgent(f: &Frame) -> bool {
    f.dronecan_priority().is_some_and(|p| p <= URGENT_PRIORITY)
}

impl AirQueue {
    pub fn new(batch_us: u32) -> Self {
        Self {
            frames: Ring::new(),
            batch_us,
            bytes: 0,
            urgent: 0,
            dropped: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Frames dropped because the queue was full.
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Queues `frame`. When full, the least urgent frame (by CAN arbitration) is dropped, which may
    /// be `frame` itself.
    pub fn push(&mut self, frame: Frame, now_us: u64) {
        if self.frames.is_full() {
            let (worst, key) = self
                .frames
                .iter()
                .enumerate()
                .map(|(i, q)| (i, q.frame.arbitration_key()))
                .max_by_key(|&(i, key)| (key, i))
                .expect("full queue has frames");
            self.dropped = self.dropped.wrapping_add(1);
            if frame.arbitration_key() >= key {
                return;
            }
            let gone = self.frames.remove(worst).expect("index in range");
            self.forget(&gone.frame);
        }
        self.bytes += record_len(&frame);
        self.urgent += is_urgent(&frame) as usize;
        self.frames
            .push(Queued {
                frame,
                at_us: now_us,
            })
            .expect("room was made");
    }

    fn forget(&mut self, f: &Frame) {
        self.bytes -= record_len(f);
        self.urgent -= is_urgent(f) as usize;
    }

    /// A packet should be sent now.
    pub fn is_due(&self, now_us: u64) -> bool {
        self.deadline().is_some_and(|d| now_us >= d)
    }

    /// When the next packet becomes due, if anything is queued (`0` means now).
    pub fn deadline(&self) -> Option<u64> {
        let oldest = self.frames.front()?;
        if self.urgent > 0 || self.bytes + MAX_RECORD_LEN > FRAMES_ROOM {
            return Some(0);
        }
        Some(oldest.at_us.saturating_add(self.batch_us as u64))
    }

    /// Moves the oldest frames that fit one packet into `out`. Returns how many, and when the first
    /// of them was queued.
    pub fn take_packet(&mut self, out: &mut [Frame; FRAMES_ROOM / 5]) -> (usize, u64) {
        let first_us = self.frames.front().map_or(0, |q| q.at_us);
        let mut room = FRAMES_ROOM;
        let mut n = 0;
        while let Some(q) = self.frames.front() {
            let len = record_len(&q.frame);
            if len > room {
                break;
            }
            let q = self.frames.pop().expect("front exists");
            self.forget(&q.frame);
            room -= len;
            out[n] = q.frame;
            n += 1;
        }
        (n, first_us)
    }

    /// Drops everything queued (no peer to send to). Returns how many frames went.
    pub fn clear(&mut self) -> usize {
        let n = self.frames.len();
        self.frames.clear();
        self.bytes = 0;
        self.urgent = 0;
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(prio: u8, n: u32) -> Frame {
        Frame::data((prio as u32) << 24 | n, true, &[0; 8]).unwrap()
    }

    fn take(q: &mut AirQueue) -> Vec<Frame> {
        let mut out = [Frame::default(); FRAMES_ROOM / 5];
        let (n, _) = q.take_packet(&mut out);
        out[..n].to_vec()
    }

    #[test]
    fn waits_for_the_batching_window() {
        let mut q = AirQueue::new(1000);
        assert_eq!(q.deadline(), None);
        assert!(!q.is_due(0));
        q.push(ext(24, 1), 100);
        q.push(ext(24, 2), 600);
        assert_eq!(q.deadline(), Some(1100));
        assert!(!q.is_due(1099));
        assert!(q.is_due(1100));
        let mut out = [Frame::default(); FRAMES_ROOM / 5];
        assert_eq!(q.take_packet(&mut out), (2, 100));
        assert_eq!(out[0], ext(24, 1));
        assert!(q.is_empty());
    }

    #[test]
    fn an_urgent_frame_is_due_at_once() {
        let mut q = AirQueue::new(1000);
        q.push(ext(24, 1), 0);
        q.push(ext(8, 1), 10);
        assert!(q.is_due(10));
        assert_eq!(take(&mut q).len(), 2);
        q.push(ext(24, 1), 20);
        assert!(!q.is_due(20), "urgency cleared once sent");
        // Standard frames aren't DroneCAN and never urgent.
        q.push(Frame::data(0, false, &[]).unwrap(), 20);
        assert!(!q.is_due(20));
    }

    #[test]
    fn is_due_when_the_next_frame_would_not_fit() {
        let mut q = AirQueue::new(1_000_000);
        for n in 0..16 {
            q.push(ext(24, n), 0);
        }
        assert!(!q.is_due(0), "16 full frames leave room for one more");
        q.push(ext(24, 16), 0);
        assert!(q.is_due(0));
        assert_eq!(take(&mut q).len(), 17);
    }

    #[test]
    fn packs_short_frames_and_keeps_the_rest() {
        let mut q = AirQueue::new(0);
        for n in 0..50 {
            q.push(Frame::data(n, false, &[]).unwrap(), 0);
        }
        let first = take(&mut q);
        assert_eq!(first.len(), FRAMES_ROOM / 5);
        assert_eq!(first[0].id(), 0);
        assert_eq!(q.len(), 50 - FRAMES_ROOM / 5);
        assert_eq!(take(&mut q)[0].id(), (FRAMES_ROOM / 5) as u32);
    }

    #[test]
    fn when_full_drops_the_least_urgent_frame() {
        let mut q = AirQueue::new(1000);
        for n in 0..CAPACITY as u32 {
            q.push(ext(16, n), 0);
        }
        // Less urgent than everything: dropped itself.
        q.push(ext(24, 0), 0);
        assert_eq!(q.dropped(), 1);
        assert_eq!(q.len(), CAPACITY);
        // More urgent: the highest-ID frame goes instead.
        q.push(ext(8, 0), 0);
        assert_eq!(q.dropped(), 2);
        let all: Vec<Frame> = (0..5).flat_map(|_| take(&mut q)).collect();
        assert_eq!(all.len(), CAPACITY);
        assert!(!all.contains(&ext(16, CAPACITY as u32 - 1)));
        assert_eq!(*all.last().unwrap(), ext(8, 0), "order kept");
    }

    #[test]
    fn clear_empties_the_queue() {
        let mut q = AirQueue::new(1000);
        q.push(ext(8, 1), 0);
        assert_eq!(q.clear(), 1);
        assert_eq!(q.deadline(), None);
        q.push(ext(24, 1), 5);
        assert_eq!(q.deadline(), Some(1005));
    }
}
