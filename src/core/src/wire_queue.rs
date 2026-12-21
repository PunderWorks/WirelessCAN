//! Frames waiting to go on the local CAN bus: a stable priority queue (docs/firmware.md,
//! "Forwarding rules").
//!
//! The most urgent frame by CAN arbitration goes first, and frames that tie keep their order, so a
//! DroneCAN multi-frame transfer (whose frames share one ID) stays in order.

use crate::frame::Frame;
use crate::ring::Ring;

pub const CAPACITY: usize = 64;

/// Where a queued frame came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Origin {
    /// Received over the air from the peer with this index in the peer table.
    Air(u8),
    /// This board's own DroneCAN node.
    #[default]
    Own,
}

#[derive(Clone, Copy, Default, Debug)]
struct Queued {
    frame: Frame,
    origin: Origin,
}

#[derive(Clone, Debug, Default)]
pub struct WireQueue {
    frames: Ring<Queued, CAPACITY>,
    dropped: u32,
}

impl WireQueue {
    pub fn new() -> Self {
        Self::default()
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

    /// Queues `frame`. When full, the least urgent frame is dropped (the newest of equals), which
    /// may be `frame` itself.
    pub fn push(&mut self, frame: Frame, origin: Origin) {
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
            self.frames.remove(worst);
        }
        self.frames
            .push(Queued { frame, origin })
            .expect("room was made");
    }

    /// Removes the oldest queued copy of `frame` that came from the air from a peer `accept`
    /// allows. True if there was one.
    pub fn take_from_air(&mut self, frame: &Frame, accept: impl Fn(u8) -> bool) -> bool {
        let found = self.frames.iter().position(|q| {
            q.frame == *frame && matches!(q.origin, Origin::Air(peer) if accept(peer))
        });
        found.and_then(|i| self.frames.remove(i)).is_some()
    }

    /// True if a copy of `frame` from the air, from a peer `accept` allows, is queued.
    pub fn has_from_air(&self, frame: &Frame, accept: impl Fn(u8) -> bool) -> bool {
        self.frames
            .iter()
            .any(|q| q.frame == *frame && matches!(q.origin, Origin::Air(peer) if accept(peer)))
    }

    /// Takes the frame to transmit next.
    pub fn pop(&mut self) -> Option<(Frame, Origin)> {
        let (best, _) = self
            .frames
            .iter()
            .enumerate()
            .min_by_key(|&(i, q)| (q.frame.arbitration_key(), i))?;
        let q = self.frames.remove(best)?;
        Some((q.frame, q.origin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(id: u32, tag: u8) -> Frame {
        Frame::data(id, true, &[tag]).unwrap()
    }

    #[test]
    fn sends_the_most_urgent_first_and_keeps_ties_in_order() {
        let mut q = WireQueue::new();
        q.push(ext(300, 1), Origin::Air(0));
        q.push(ext(100, 1), Origin::Own);
        q.push(ext(300, 2), Origin::Air(0));
        q.push(ext(100, 2), Origin::Air(0));
        let order: Vec<_> = core::iter::from_fn(|| q.pop()).collect();
        assert_eq!(
            order,
            [
                (ext(100, 1), Origin::Own),
                (ext(100, 2), Origin::Air(0)),
                (ext(300, 1), Origin::Air(0)),
                (ext(300, 2), Origin::Air(0)),
            ]
        );
        assert!(q.is_empty());
    }

    #[test]
    fn takes_back_a_queued_air_frame() {
        let mut q = WireQueue::new();
        q.push(ext(1, 1), Origin::Own);
        q.push(ext(1, 1), Origin::Air(2));
        assert!(q.has_from_air(&ext(1, 1), |p| p == 2));
        assert!(!q.has_from_air(&ext(1, 1), |p| p != 2));
        assert!(!q.take_from_air(&ext(1, 1), |p| p != 2));
        assert!(!q.take_from_air(&ext(1, 9), |_| true));
        assert!(q.take_from_air(&ext(1, 1), |p| p == 2));
        assert_eq!(q.pop(), Some((ext(1, 1), Origin::Own)));
        assert!(q.is_empty());
    }

    #[test]
    fn when_full_drops_the_least_urgent_frame() {
        let mut q = WireQueue::new();
        for n in 0..CAPACITY as u8 {
            q.push(ext(500, n), Origin::Air(0));
        }
        q.push(ext(600, 0), Origin::Air(0));
        assert_eq!(q.dropped(), 1);
        assert_eq!(q.len(), CAPACITY);
        q.push(ext(400, 0), Origin::Air(0));
        assert_eq!(q.dropped(), 2);
        assert_eq!(q.pop().unwrap().0, ext(400, 0));
        // The newest of the 500s went.
        let rest: Vec<_> = core::iter::from_fn(|| q.pop()).map(|(f, _)| f).collect();
        assert_eq!(rest.len(), CAPACITY - 1);
        assert_eq!(*rest.last().unwrap(), ext(500, CAPACITY as u8 - 2));
    }
}
