//! Per-sender sequence tracking (docs/firmware.md, "Sequence rules"): finds lost and repeated
//! packets, follows the sender's restarts, and refuses its retired boots.
//!
//! A sender numbers the unicasts it sends each receiver in order, starting above every number it
//! has used when it adds the receiver to its table, and 32 bits don't wrap, so tracking never resets
//! within a boot: a packet from the current boot must be ahead of the last.

/// How many of a sender's earlier boots are remembered and refused.
pub const RETIRED: usize = 4;

/// What a packet's boot ID and sequence number say about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// The first packet of a boot not seen before. Accept it.
    Fresh,
    /// Ahead of the last packet from the current boot; `lost` packets were skipped. Accept it.
    InOrder { lost: u32 },
    /// The same as, or older than, the last accepted packet from the current boot. Drop it.
    Duplicate,
    /// From one of the sender's earlier boots: a replay. Drop it.
    Retired,
}

impl Verdict {
    pub fn accepted(self) -> bool {
        matches!(self, Self::Fresh | Self::InOrder { .. })
    }
}

/// One sender's current boot and last accepted sequence number, and its retired boots.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tracker {
    current: Option<(u32, u32)>,
    retired: [Option<u32>; RETIRED],
    next_retired: usize,
}

impl Tracker {
    /// Classifies a tracked packet (a FRAMES or HELLO) and, if it's accepted, makes it the last
    /// one. A new boot retires the current one.
    pub fn check(&mut self, boot_id: u32, seq: u32) -> Verdict {
        let verdict = self.peek(boot_id, seq);
        if verdict == Verdict::Fresh
            && let Some((old, _)) = self.current
        {
            self.retired[self.next_retired] = Some(old);
            self.next_retired = (self.next_retired + 1) % RETIRED;
        }
        if verdict.accepted() {
            self.current = Some((boot_id, seq));
        }
        verdict
    }

    /// What [`Tracker::check`] would say, changing nothing.
    pub fn peek(&self, boot_id: u32, seq: u32) -> Verdict {
        match self.current {
            Some((boot, last)) if boot == boot_id => {
                if seq > last {
                    Verdict::InOrder {
                        lost: seq - last - 1,
                    }
                } else {
                    Verdict::Duplicate
                }
            }
            _ if self.is_retired(boot_id) => Verdict::Retired,
            _ => Verdict::Fresh,
        }
    }

    pub fn is_retired(&self, boot_id: u32) -> bool {
        self.retired.contains(&Some(boot_id))
    }

    /// The boot being tracked.
    pub fn boot(&self) -> Option<u32> {
        self.current.map(|(boot, _)| boot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_gaps_and_drops_repeats() {
        let mut t = Tracker::default();
        assert_eq!(t.check(1, 10), Verdict::Fresh);
        assert_eq!(t.check(1, 11), Verdict::InOrder { lost: 0 });
        assert_eq!(t.check(1, 11), Verdict::Duplicate);
        assert_eq!(t.check(1, 14), Verdict::InOrder { lost: 2 });
        assert_eq!(t.check(1, 12), Verdict::Duplicate); // late, older
        assert_eq!(t.check(1, 15), Verdict::InOrder { lost: 0 });
        assert_eq!(t.boot(), Some(1));
    }

    #[test]
    fn never_wraps() {
        let mut t = Tracker::default();
        t.check(1, u32::MAX - 1);
        assert_eq!(t.check(1, u32::MAX), Verdict::InOrder { lost: 0 });
        assert_eq!(t.check(1, 0), Verdict::Duplicate);
        // Far ahead is still ahead: there's no window to fall out of.
        let mut t = Tracker::default();
        t.check(1, 0);
        assert_eq!(
            t.check(1, 0x9000_0000),
            Verdict::InOrder { lost: 0x8FFF_FFFF }
        );
    }

    #[test]
    fn a_new_boot_starts_over_and_retires_the_old_one() {
        let mut t = Tracker::default();
        t.check(1, 500);
        assert_eq!(t.check(2, 0), Verdict::Fresh);
        assert_eq!(t.check(2, 1), Verdict::InOrder { lost: 0 });
        assert_eq!(t.check(1, 501), Verdict::Retired);
        assert_eq!(t.boot(), Some(2), "a retired boot changes nothing");
    }

    #[test]
    fn remembers_the_last_four_boots() {
        let mut t = Tracker::default();
        for boot in 1..=6 {
            assert_eq!(t.check(boot, 0), Verdict::Fresh);
        }
        // 6 is current; 2–5 are retired; 1 has been forgotten.
        for boot in 2..=5 {
            assert_eq!(t.peek(boot, 9), Verdict::Retired);
        }
        assert_eq!(t.peek(1, 9), Verdict::Fresh);
    }

    #[test]
    fn peek_changes_nothing() {
        let mut t = Tracker::default();
        assert_eq!(t.peek(1, 0), Verdict::Fresh);
        assert_eq!(t.boot(), None);
        t.check(1, 5);
        assert_eq!(t.peek(1, 6), Verdict::InOrder { lost: 0 });
        assert_eq!(t.check(1, 6), Verdict::InOrder { lost: 0 });
        assert!(Verdict::Fresh.accepted() && !Verdict::Retired.accepted());
    }
}
