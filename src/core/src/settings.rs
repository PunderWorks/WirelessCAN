//! The board's settings (docs/firmware.md, "Network setup and config"), their checks, and their
//! record in flash.
//!
//! The record lives in two flash slots. Each save goes to the slot not holding the newest record,
//! with a sequence number one higher, so losing power mid-save leaves the previous settings.

use pundercan::crc32::crc32;
use pundercan::node_ids::{WIRELESS_MAX, WIRELESS_MIN};

use crate::peers::{MAX_PEERS, Mac};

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
    PeerListFull,
    PeerExists,
    PeerUnknown,
    /// Broadcast, multicast or all zero.
    PeerNotUnicast,
    /// The board's own MAC.
    PeerIsSelf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Settings {
    /// Chosen at setup; the board stays off the air until it is set.
    pub network_id: Option<u32>,
    peers: [Mac; MAX_PEERS],
    peer_count: u8,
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
            peers: [[0; 6]; MAX_PEERS],
            peer_count: 0,
            channel: 1,
            node_id: None,
            bitrate: Bitrate::M1,
            batch_us: 1000,
            phy_rate: PhyRate::B1M,
        }
    }
}

fn is_unicast(mac: &Mac) -> bool {
    mac[0] & 1 == 0 && *mac != [0; 6]
}

impl Settings {
    pub fn peers(&self) -> &[Mac] {
        &self.peers[..self.peer_count as usize]
    }

    /// The board can join the air: it has a network ID and at least one peer.
    pub fn air_ready(&self) -> bool {
        self.network_id.is_some() && self.peer_count > 0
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

    /// Adds a peer; `own` is this board's MAC, which can't be its own peer.
    pub fn add_peer(&mut self, mac: Mac, own: &Mac) -> Result<(), SettingsError> {
        if !is_unicast(&mac) {
            return Err(SettingsError::PeerNotUnicast);
        }
        if mac == *own {
            return Err(SettingsError::PeerIsSelf);
        }
        if self.peers().contains(&mac) {
            return Err(SettingsError::PeerExists);
        }
        if self.peer_count as usize == MAX_PEERS {
            return Err(SettingsError::PeerListFull);
        }
        self.peers[self.peer_count as usize] = mac;
        self.peer_count += 1;
        Ok(())
    }

    pub fn remove_peer(&mut self, mac: &Mac) -> Result<(), SettingsError> {
        let i = self
            .peers()
            .iter()
            .position(|p| p == mac)
            .ok_or(SettingsError::PeerUnknown)?;
        let n = self.peer_count as usize;
        self.peers.copy_within(i + 1..n, i);
        self.peer_count -= 1;
        self.peers[n - 1] = [0; 6];
        Ok(())
    }

    pub fn clear_peers(&mut self) {
        self.peers = [[0; 6]; MAX_PEERS];
        self.peer_count = 0;
    }
}

// ── The flash record ────────────────────────────────────────────────────────

/// The record's size, a multiple of the flash's 4-byte write unit.
pub const RECORD_LEN: usize = 64;
const MAGIC: [u8; 4] = *b"WCFG";
const LAYOUT: u8 = 1;
const CRC_AT: usize = RECORD_LEN - 4;

/// Writes `settings` as a record with sequence number `seq`.
pub fn encode(settings: &Settings, seq: u32) -> [u8; RECORD_LEN] {
    let mut r = [0xFF; RECORD_LEN];
    r[0..4].copy_from_slice(&MAGIC);
    r[4] = LAYOUT;
    r[5] = settings.network_id.is_some() as u8 | (settings.node_id.is_some() as u8) << 1;
    r[6] = settings.channel;
    r[7] = settings.node_id.unwrap_or(0);
    r[8..12].copy_from_slice(&settings.network_id.unwrap_or(0).to_le_bytes());
    r[12..16].copy_from_slice(&seq.to_le_bytes());
    r[16] = settings.bitrate as u8;
    r[17] = settings.phy_rate.code();
    r[18] = settings.peer_count;
    r[19] = 0;
    r[20..24].copy_from_slice(&settings.batch_us.to_le_bytes());
    for (i, mac) in settings.peers.iter().enumerate() {
        r[24 + 6 * i..30 + 6 * i].copy_from_slice(mac);
    }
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
        network_id: (r[5] & 1 != 0).then(|| u32::from_le_bytes(r[8..12].try_into().unwrap())),
        bitrate: match r[16] {
            0 => Bitrate::M1,
            1 => Bitrate::K500,
            _ => return None,
        },
        phy_rate: PhyRate::from_code(r[17])?,
        ..Settings::default()
    };
    s.set_channel(r[6]).ok()?;
    s.set_node_id((r[5] & 2 != 0).then_some(r[7])).ok()?;
    s.set_batch_us(u32::from_le_bytes(r[20..24].try_into().unwrap()))
        .ok()?;
    let count = r[18] as usize;
    if count > MAX_PEERS {
        return None;
    }
    for i in 0..count {
        let mac: Mac = r[24 + 6 * i..30 + 6 * i].try_into().unwrap();
        // Own-MAC checking happens when peers are added; here only the list's shape matters.
        s.add_peer(mac, &[0; 6]).ok()?;
    }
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

    const OWN: Mac = [0x02, 0, 0, 0, 0, 0xAA];
    const P1: Mac = [0x02, 0, 0, 0, 0, 1];
    const P2: Mac = [0x02, 0, 0, 0, 0, 2];

    fn configured() -> Settings {
        let mut s = Settings {
            network_id: Some(0xDEAD_BEEF),
            bitrate: Bitrate::K500,
            phy_rate: PhyRate::G24M,
            ..Settings::default()
        };
        s.set_channel(6).unwrap();
        s.set_node_id(Some(42)).unwrap();
        s.set_batch_us(2500).unwrap();
        s.add_peer(P1, &OWN).unwrap();
        s.add_peer(P2, &OWN).unwrap();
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
    }

    #[test]
    fn manages_the_peer_list() {
        let mut s = Settings::default();
        assert_eq!(
            s.add_peer([0xFF; 6], &OWN),
            Err(SettingsError::PeerNotUnicast)
        );
        assert_eq!(s.add_peer([0; 6], &OWN), Err(SettingsError::PeerNotUnicast));
        assert_eq!(s.add_peer(OWN, &OWN), Err(SettingsError::PeerIsSelf));
        for n in 1..=MAX_PEERS as u8 {
            s.add_peer([0x02, 0, 0, 0, 0, n], &OWN).unwrap();
        }
        assert_eq!(
            s.add_peer([0x02, 0, 0, 0, 1, 0], &OWN),
            Err(SettingsError::PeerListFull)
        );
        assert_eq!(s.add_peer(P1, &OWN), Err(SettingsError::PeerExists));
        s.remove_peer(&P2).unwrap();
        assert_eq!(s.peers().len(), MAX_PEERS - 1);
        assert_eq!(s.peers()[1], [0x02, 0, 0, 0, 0, 3], "order kept");
        assert_eq!(s.remove_peer(&P2), Err(SettingsError::PeerUnknown));
        s.clear_peers();
        assert!(s.peers().is_empty());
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
        assert_eq!(with(4, 2), None, "layout");
        assert_eq!(with(6, 0), None, "channel");
        assert_eq!(with(7, 9), None, "node ID");
        assert_eq!(with(16, 2), None, "bit rate");
        assert_eq!(with(17, 99), None, "phy rate");
        assert_eq!(with(18, 7), None, "peer count");
        assert_eq!(with(22, 0xFF), None, "batch window");
        assert_eq!(with(24, 0xFF), None, "multicast peer");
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
