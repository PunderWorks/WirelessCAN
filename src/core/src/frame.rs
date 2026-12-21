//! A classic CAN 2.0 frame, as the bridge carries it: 11- or 29-bit ID, data or remote, 0–8 bytes.

/// Largest 11-bit (standard) ID.
pub const MAX_STANDARD_ID: u32 = 0x7FF;
/// Largest 29-bit (extended) ID.
pub const MAX_EXTENDED_ID: u32 = 0x1FFF_FFFF;
/// Data bytes in a classic CAN frame.
pub const MAX_DATA: usize = 8;

/// A valid classic CAN frame. Bytes past the length are always zero, so two frames with the same
/// ID, flags and data compare equal.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Frame {
    id: u32,
    extended: bool,
    remote: bool,
    dlc: u8,
    data: [u8; MAX_DATA],
}

impl Frame {
    /// A data frame, or `None` if the ID doesn't fit its format or there are more than 8 bytes.
    pub fn data(id: u32, extended: bool, data: &[u8]) -> Option<Self> {
        if !id_fits(id, extended) || data.len() > MAX_DATA {
            return None;
        }
        let mut bytes = [0; MAX_DATA];
        bytes[..data.len()].copy_from_slice(data);
        Some(Self {
            id,
            extended,
            remote: false,
            dlc: data.len() as u8,
            data: bytes,
        })
    }

    /// A remote (RTR) frame requesting `dlc` bytes, or `None` if the ID or DLC is out of range.
    pub fn remote(id: u32, extended: bool, dlc: u8) -> Option<Self> {
        if !id_fits(id, extended) || dlc as usize > MAX_DATA {
            return None;
        }
        Some(Self {
            id,
            extended,
            remote: true,
            dlc,
            data: [0; MAX_DATA],
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn is_extended(&self) -> bool {
        self.extended
    }

    pub fn is_remote(&self) -> bool {
        self.remote
    }

    /// The data length code: the data length for a data frame, the requested length for a remote
    /// frame.
    pub fn dlc(&self) -> u8 {
        self.dlc
    }

    /// The data bytes; empty for a remote frame.
    pub fn payload(&self) -> &[u8] {
        if self.remote {
            &[]
        } else {
            &self.data[..self.dlc as usize]
        }
    }

    /// The DroneCAN priority (CAN ID bits 24–28; lower is more urgent), for extended frames.
    /// Standard frames aren't DroneCAN and have none.
    pub fn dronecan_priority(&self) -> Option<u8> {
        self.extended.then_some((self.id >> 24) as u8 & 0x1F)
    }

    /// Orders frames as CAN arbitration would: the lower key wins the bus. A standard frame beats
    /// an extended frame with the same 11-bit base ID; data beats remote with the same ID.
    pub fn arbitration_key(&self) -> u64 {
        let id29 = if self.extended {
            self.id
        } else {
            self.id << 18
        };
        ((id29 as u64) << 2) | ((self.extended as u64) << 1) | self.remote as u64
    }
}

fn id_fits(id: u32, extended: bool) -> bool {
    id <= if extended {
        MAX_EXTENDED_ID
    } else {
        MAX_STANDARD_ID
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_data_frames() {
        let f = Frame::data(0x1234_5678 & MAX_EXTENDED_ID, true, &[1, 2, 3]).unwrap();
        assert_eq!(f.id(), 0x1234_5678);
        assert!(f.is_extended());
        assert!(!f.is_remote());
        assert_eq!(f.dlc(), 3);
        assert_eq!(f.payload(), &[1, 2, 3]);
        assert!(Frame::data(0, false, &[]).is_some());
        assert!(Frame::data(0, false, &[0; 8]).is_some());
    }

    #[test]
    fn rejects_out_of_range_frames() {
        assert!(Frame::data(0x800, false, &[]).is_none());
        assert!(Frame::data(0x2000_0000, true, &[]).is_none());
        assert!(Frame::data(1, true, &[0; 9]).is_none());
        assert!(Frame::remote(0x800, false, 0).is_none());
        assert!(Frame::remote(1, false, 9).is_none());
    }

    #[test]
    fn remote_frames_carry_a_dlc_but_no_data() {
        let f = Frame::remote(0x123, false, 4).unwrap();
        assert!(f.is_remote());
        assert_eq!(f.dlc(), 4);
        assert!(f.payload().is_empty());
    }

    #[test]
    fn reads_the_dronecan_priority_of_extended_frames() {
        let f = Frame::data(8 << 24 | 0x1234, true, &[]).unwrap();
        assert_eq!(f.dronecan_priority(), Some(8));
        let f = Frame::data(31 << 24, true, &[]).unwrap();
        assert_eq!(f.dronecan_priority(), Some(31));
        assert_eq!(
            Frame::data(0x10, false, &[]).unwrap().dronecan_priority(),
            None
        );
    }

    #[test]
    fn arbitration_follows_the_can_rules() {
        let key = |f: Option<Frame>| f.unwrap().arbitration_key();
        // Lower ID wins.
        assert!(key(Frame::data(1, true, &[])) < key(Frame::data(2, true, &[])));
        // A standard frame beats an extended frame with the same base ID.
        let base = 0x123;
        assert!(key(Frame::data(base, false, &[])) < key(Frame::data(base << 18, true, &[])));
        // ...but loses to an extended frame with a lower base ID.
        assert!(
            key(Frame::data((base - 1) << 18 | 0x3FFFF, true, &[]))
                < key(Frame::data(base, false, &[]))
        );
        // Data beats remote.
        assert!(key(Frame::data(5, false, &[])) < key(Frame::remote(5, false, 0)));
    }
}
