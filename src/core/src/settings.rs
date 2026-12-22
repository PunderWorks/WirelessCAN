//! The board's settings (docs/firmware.md, "Network setup and config"), their checks, and their
//! record in flash.
//!
//! The record lives in two flash slots. Each save goes to the slot not holding the newest record,
//! with a sequence number one higher, so losing power mid-save leaves the previous settings.

use pundercan::crc32::crc32;
use pundercan::node_ids::{WIRELESS_MAX, WIRELESS_MIN};

use crate::protocol::Key;

/// Wi-Fi channels a board may use (2.4 GHz, 1–13).
pub const CHANNELS: core::ops::RangeInclusive<u8> = 1..=13;
/// The batching window's allowed range, µs.
pub const BATCH_US: core::ops::RangeInclusive<u32> = 100..=20_000;

/// The CAN bit rate. PunderWorks buses run at 1 Mbit/s; 500 kbit/s is for other buses.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Bitrate {
    #[default]
    M1,
    K500,
}

impl Bitrate {
    pub fn bits_per_second(self) -> u32 {
        match self {
            Self::M1 => 1_000_000,
            Self::K500 => 500_000,
        }
    }
}

/// The ESP-NOW transmit rate. The default is ESP-NOW's own (1 Mbit/s 802.11b); a faster rate is
/// chosen on the bench (docs/firmware.md, "Bench checklist").
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PhyRate {
    #[default]
    B1M,
    B2M,
    B5M5,
    B11M,
    G6M,
    G12M,
    G24M,
    G54M,
}

impl PhyRate {
    const ALL: [(Self, &'static str); 8] = [
        (Self::B1M, "1m"),
        (Self::B2M, "2m"),
        (Self::B5M5, "5.5m"),
        (Self::B11M, "11m"),
        (Self::G6M, "6m"),
        (Self::G12M, "12m"),
        (Self::G24M, "24m"),
        (Self::G54M, "54m"),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|(r, _)| *r == self).unwrap().1
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, n)| *n == name).map(|(r, _)| *r)
    }

    pub fn names() -> impl Iterator<Item = &'static str> {
        Self::ALL.iter().map(|(_, n)| *n)
    }

    fn code(self) -> u8 {
        Self::ALL.iter().position(|(r, _)| *r == self).unwrap() as u8
    }

    fn from_code(code: u8) -> Option<Self> {
        Self::ALL.get(code as usize).map(|(r, _)| *r)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsError {
    Channel,
    NodeId,
    BatchUs,
    /// 0, which clients use for "unset".
    NetworkId,
    /// All zeros, which clients use for "unset".
    Key,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Settings {
    /// Chosen at setup; the board stays off the air until it is set.
    pub network_id: Option<u32>,
    /// The network key, chosen at setup and the same on every member; the board stays off the air
    /// until it is set.
    pub key: Option<Key>,
    pub channel: u8,
    /// The board's DroneCAN node ID (40–49); its node stays off the bus until it is set.
    pub node_id: Option<u8>,
    pub bitrate: Bitrate,
    pub batch_us: u32,
    pub phy_rate: PhyRate,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            network_id: None,
            key: None,
            channel: 1,
            node_id: None,
            bitrate: Bitrate::M1,
            batch_us: 1000,
            phy_rate: PhyRate::B1M,
        }
    }
}

impl Settings {
    /// The board can join the air: it has a network ID and a key.
    pub fn air_ready(&self) -> bool {
        self.network_id.is_some() && self.key.is_some()
    }

    pub fn set_network_id(&mut self, id: u32) -> Result<(), SettingsError> {
        if id == 0 {
            return Err(SettingsError::NetworkId);
        }
        self.network_id = Some(id);
        Ok(())
    }

    pub fn set_key(&mut self, key: Key) -> Result<(), SettingsError> {
        if key == [0; 16] {
            return Err(SettingsError::Key);
        }
        self.key = Some(key);
        Ok(())
    }

    pub fn set_channel(&mut self, channel: u8) -> Result<(), SettingsError> {
        if !CHANNELS.contains(&channel) {
            return Err(SettingsError::Channel);
        }
        self.channel = channel;
        Ok(())
    }

    pub fn set_node_id(&mut self, id: Option<u8>) -> Result<(), SettingsError> {
        if id.is_some_and(|id| !(WIRELESS_MIN..=WIRELESS_MAX).contains(&id)) {
            return Err(SettingsError::NodeId);
        }
        self.node_id = id;
        Ok(())
    }

    pub fn set_batch_us(&mut self, us: u32) -> Result<(), SettingsError> {
        if !BATCH_US.contains(&us) {
            return Err(SettingsError::BatchUs);
        }
        self.batch_us = us;
        Ok(())
    }
}

// ── The flash record ────────────────────────────────────────────────────────

/// The record's size, a multiple of the flash's 4-byte write unit.
pub const RECORD_LEN: usize = 64;
const MAGIC: [u8; 4] = *b"WCFG";
const LAYOUT: u8 = 2;
const CRC_AT: usize = RECORD_LEN - 4;

/// Writes `settings` as a record with sequence number `seq`.
pub fn encode(settings: &Settings, seq: u32) -> [u8; RECORD_LEN] {
    let mut r = [0xFF; RECORD_LEN];
    r[0..4].copy_from_slice(&MAGIC);
    r[4] = LAYOUT;
    r[5] = settings.network_id.is_some() as u8
        | (settings.node_id.is_some() as u8) << 1
        | (settings.key.is_some() as u8) << 2;
    r[6] = settings.channel;
    r[7] = settings.node_id.unwrap_or(0);
    r[8..12].copy_from_slice(&settings.network_id.unwrap_or(0).to_le_bytes());
    r[12..16].copy_from_slice(&seq.to_le_bytes());
    r[16] = settings.bitrate as u8;
    r[17] = settings.phy_rate.code();
    r[18] = 0;
    r[19] = 0;
    r[20..24].copy_from_slice(&settings.batch_us.to_le_bytes());
    r[24..40].copy_from_slice(&settings.key.unwrap_or([0; 16]));
    r[40..CRC_AT].fill(0);
    let crc = crc32(&r[..CRC_AT]);
    r[CRC_AT..].copy_from_slice(&crc.to_le_bytes());
    r
}

/// Reads a record: its settings and sequence number, or `None` if it's blank, damaged, from
/// another layout, or holds a value the checks would refuse.
pub fn decode(r: &[u8; RECORD_LEN]) -> Option<(Settings, u32)> {
    if r[0..4] != MAGIC || r[4] != LAYOUT {
        return None;
    }
    let crc = u32::from_le_bytes(r[CRC_AT..].try_into().unwrap());
    if crc != crc32(&r[..CRC_AT]) {
        return None;
    }
    let mut s = Settings {
        bitrate: match r[16] {
            0 => Bitrate::M1,
            1 => Bitrate::K500,
            _ => return None,
        },
        phy_rate: PhyRate::from_code(r[17])?,
        ..Settings::default()
    };
    if r[5] & 1 != 0 {
        s.set_network_id(u32::from_le_bytes(r[8..12].try_into().unwrap()))
            .ok()?;
    }
    if r[5] & 4 != 0 {
        s.set_key(r[24..40].try_into().unwrap()).ok()?;
    }
    s.set_channel(r[6]).ok()?;
    s.set_node_id((r[5] & 2 != 0).then_some(r[7])).ok()?;
    s.set_batch_us(u32::from_le_bytes(r[20..24].try_into().unwrap()))
        .ok()?;
    let seq = u32::from_le_bytes(r[12..16].try_into().unwrap());
    Some((s, seq))
}

/// What [`load`] found, and where the next save goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Loaded {
    /// The newest valid record's settings, or the defaults if neither slot has one.
    pub settings: Settings,
    /// True if the settings came from flash.
    pub stored: bool,
    /// The slot (0 or 1) the next save goes to.
    pub next_slot: usize,
    /// The next save's sequence number.
    pub next_seq: u32,
}

/// Picks the newest valid record of the two slots. Sequence numbers wrap: the newer is the one
/// less than half the number space ahead.
pub fn load(slots: [&[u8; RECORD_LEN]; 2]) -> Loaded {
    let [a, b] = slots.map(decode);
    let newest = match (a, b) {
        (Some(a), Some(b)) => Some(if (b.1.wrapping_sub(a.1) as i32) > 0 {
            (1, b)
        } else {
            (0, a)
        }),
        (Some(a), None) => Some((0, a)),
        (None, Some(b)) => Some((1, b)),
        (None, None) => None,
    };
    match newest {
        Some((slot, (settings, seq))) => Loaded {
            settings,
            stored: true,
            next_slot: 1 - slot,
            next_seq: seq.wrapping_add(1),
        },
        None => Loaded {
            settings: Settings::default(),
            stored: false,
            next_slot: 0,
            next_seq: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> Settings {
        let mut s = Settings {
            network_id: Some(0xDEAD_BEEF),
            key: Some(*b"0123456789abcdef"),
            bitrate: Bitrate::K500,
            phy_rate: PhyRate::G24M,
            ..Settings::default()
        };
        s.set_channel(6).unwrap();
        s.set_node_id(Some(42)).unwrap();
        s.set_batch_us(2500).unwrap();
        s
    }

    #[test]
    fn defaults_are_off_the_air() {
        let s = Settings::default();
        assert!(!s.air_ready());
        assert_eq!((s.channel, s.batch_us), (1, 1000));
        assert_eq!(s.bitrate.bits_per_second(), 1_000_000);
        assert_eq!(s.node_id, None);
        assert!(configured().air_ready());
        let no_key = Settings {
            key: None,
            ..configured()
        };
        assert!(!no_key.air_ready());
        let no_network = Settings {
            network_id: None,
            ..configured()
        };
        assert!(!no_network.air_ready());
    }

    #[test]
    fn checks_values() {
        let mut s = Settings::default();
        assert_eq!(s.set_channel(0), Err(SettingsError::Channel));
        assert_eq!(s.set_channel(14), Err(SettingsError::Channel));
        assert_eq!(s.set_node_id(Some(39)), Err(SettingsError::NodeId));
        assert_eq!(s.set_node_id(Some(50)), Err(SettingsError::NodeId));
        assert_eq!(s.set_node_id(Some(10)), Err(SettingsError::NodeId));
        assert_eq!(s.set_node_id(None), Ok(()));
        assert_eq!(s.set_batch_us(99), Err(SettingsError::BatchUs));
        assert_eq!(s.set_batch_us(20_001), Err(SettingsError::BatchUs));
        assert_eq!(Bitrate::K500.bits_per_second(), 500_000);
        assert_eq!(s.set_network_id(0), Err(SettingsError::NetworkId));
        assert_eq!(s.set_key([0; 16]), Err(SettingsError::Key));
        assert_eq!((s.network_id, s.key), (None, None));
        s.set_network_id(1).unwrap();
        s.set_key([0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        assert!(s.air_ready());
    }

    #[test]
    fn phy_rates_have_names() {
        for name in PhyRate::names() {
            assert_eq!(PhyRate::from_name(name).unwrap().name(), name);
        }
        assert_eq!(PhyRate::from_name("7m"), None);
        assert_eq!(PhyRate::from_code(8), None);
    }

    #[test]
    fn records_round_trip() {
        let s = configured();
        let r = encode(&s, 7);
        assert_eq!(decode(&r), Some((s, 7)));
        let d = Settings::default();
        assert_eq!(decode(&encode(&d, 0)), Some((d, 0)));
    }

    #[test]
    fn rejects_bad_records() {
        let good = encode(&configured(), 1);
        assert_eq!(decode(&[0xFF; RECORD_LEN]), None, "erased flash");
        let mut r = good;
        r[30] ^= 1;
        assert_eq!(decode(&r), None, "bad CRC");
        let with = |at: usize, v: u8| {
            let mut r = good;
            r[at] = v;
            let crc = crc32(&r[..CRC_AT]);
            r[CRC_AT..].copy_from_slice(&crc.to_le_bytes());
            decode(&r)
        };
        assert_eq!(with(0, b'X'), None, "magic");
        assert_eq!(with(4, 1), None, "layout 1, from before the key");
        assert_eq!(with(6, 0), None, "channel");
        assert_eq!(with(7, 9), None, "node ID");
        assert_eq!(with(16, 2), None, "bit rate");
        assert_eq!(with(17, 99), None, "phy rate");
        assert_eq!(with(22, 0xFF), None, "batch window");
        // A stored zero network ID or key is out of range too.
        let mut zero = configured();
        zero.network_id = Some(0);
        assert_eq!(decode(&encode(&zero, 1)), None, "zero network ID");
        let mut zero = configured();
        zero.key = Some([0; 16]);
        assert_eq!(decode(&encode(&zero, 1)), None, "zero key");
        // A key byte is anything.
        assert_eq!(with(24, 0xFF).unwrap().0.key.unwrap()[0], 0xFF);
        // The key flag off: no key, whatever the bytes say.
        assert_eq!(with(5, 3).unwrap().0.key, None);
    }

    #[test]
    fn loads_the_newest_record() {
        let old = encode(&Settings::default(), 5);
        let new = encode(&configured(), 6);
        let blank = [0xFF; RECORD_LEN];
        let l = load([&old, &new]);
        assert_eq!(
            (l.settings, l.stored, l.next_slot, l.next_seq),
            (configured(), true, 0, 7)
        );
        let l = load([&new, &old]);
        assert_eq!((l.next_slot, l.next_seq), (1, 7));
        let l = load([&blank, &old]);
        assert_eq!(
            (l.settings, l.next_slot, l.next_seq),
            (Settings::default(), 0, 6)
        );
        let l = load([&new, &blank]);
        assert_eq!((l.next_slot, l.next_seq), (1, 7));
        let l = load([&blank, &blank]);
        assert_eq!((l.stored, l.next_slot, l.next_seq), (false, 0, 0));
        // Across the wrap, 0 is newer than u32::MAX.
        let wrapped = encode(&configured(), 0);
        let before = encode(&Settings::default(), u32::MAX);
        let l = load([&before, &wrapped]);
        assert_eq!((l.settings, l.next_slot, l.next_seq), (configured(), 0, 1));
    }
}
