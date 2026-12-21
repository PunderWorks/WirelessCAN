//! Per-sender sequence tracking: finds lost, repeated and out-of-order packets, and restarts.

/// What a packet's sequence number says about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// The first packet heard from this sender, or the first since it restarted (new boot ID) or
    /// since tracking was reset. Accept it.
    Fresh,
    /// Newer than the last; `lost` packets were skipped. Accept it.
    InOrder { lost: u16 },
    /// The same as, or older than, the last accepted packet. Drop it.
    Duplicate,
}

/// The last accepted (boot ID, sequence number) of one sender.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tracker {
    last: Option<(u16, u16)>,
}

impl Tracker {
    /// Classifies a packet and, unless it's a duplicate, makes it the last accepted one.
    ///
    /// Sequence numbers wrap: a packet counts as newer when it is less than half the number space
    /// (32,768) ahead of the last. The caller resets the tracker when a sender has been silent long
    /// enough for that to be ambiguous ([`Tracker::reset`]).
    pub fn check(&mut self, boot_id: u16, seq: u16) -> Verdict {
        let verdict = match self.last {
            Some((boot, last)) if boot == boot_id => {
                let ahead = seq.wrapping_sub(last);
                if ahead == 0 || ahead >= 0x8000 {
                    return Verdict::Duplicate;
                }
                Verdict::InOrder { lost: ahead - 1 }
            }
            _ => Verdict::Fresh,
        };
        self.last = Some((boot_id, seq));
        verdict
    }

    pub fn reset(&mut self) {
        self.last = None;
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
    }

    #[test]
    fn handles_wrapping() {
        let mut t = Tracker::default();
        t.check(1, 0xFFFE);
        assert_eq!(t.check(1, 0xFFFF), Verdict::InOrder { lost: 0 });
        assert_eq!(t.check(1, 0x0001), Verdict::InOrder { lost: 1 });
        assert_eq!(t.check(1, 0xFFFF), Verdict::Duplicate);
    }

    #[test]
    fn a_new_boot_id_starts_over() {
        let mut t = Tracker::default();
        t.check(1, 500);
        assert_eq!(t.check(2, 0), Verdict::Fresh);
        assert_eq!(t.check(2, 1), Verdict::InOrder { lost: 0 });
    }

    #[test]
    fn reset_forgets_the_sender() {
        let mut t = Tracker::default();
        t.check(1, 100);
        t.reset();
        assert_eq!(t.check(1, 5), Verdict::Fresh);
    }
}
