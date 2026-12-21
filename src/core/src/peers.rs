//! The network's peers: the MACs this board accepts packets from, and what it knows about each.

use crate::protocol::{Header, Hello, Role};
use crate::sequence::{Tracker, Verdict};

/// The most peers a board takes, which is also LinkStatus's cap.
pub const MAX_PEERS: usize = 6;
/// A peer whose last HELLO is older than this is offline: no frames are sent to it.
pub const OFFLINE_US: u64 = 3_000_000;

pub type Mac = [u8; 6];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PeerListError {
    TooMany,
    Duplicate(Mac),
    /// Broadcast, multicast (group bit) or all zero: not a station address.
    NotUnicast(Mac),
}

/// Counters for one peer, since this board booted. They wrap.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PeerStats {
    pub packets_rx: u32,
    pub packets_lost: u32,
    pub packets_duplicate: u32,
}

/// One peer.
#[derive(Clone, Copy, Debug)]
pub struct Peer {
    pub mac: Mac,
    /// From its last HELLO.
    pub role: Option<Role>,
    pub node_id: u8,
    /// Of the last packet received from it.
    pub rssi_dbm: i8,
    pub stats: PeerStats,
    last_packet_us: Option<u64>,
    last_hello_us: Option<u64>,
    seq: Tracker,
}

impl Peer {
    fn new(mac: Mac) -> Self {
        Self {
            mac,
            role: None,
            node_id: 0,
            rssi_dbm: 0,
            stats: PeerStats::default(),
            last_packet_us: None,
            last_hello_us: None,
            seq: Tracker::default(),
        }
    }

    /// Heard a HELLO within [`OFFLINE_US`].
    pub fn is_online(&self, now_us: u64) -> bool {
        self.last_hello_us
            .is_some_and(|t| now_us.saturating_sub(t) < OFFLINE_US)
    }

    /// Milliseconds since the last packet of any kind, saturating at 65,535 (also when never
    /// heard), as LinkStatus reports it.
    pub fn last_heard_ms(&self, now_us: u64) -> u16 {
        self.last_packet_us.map_or(u16::MAX, |t| {
            (now_us.saturating_sub(t) / 1000).min(u16::MAX as u64) as u16
        })
    }
}

/// The configured peers, in configuration order.
#[derive(Clone, Debug)]
pub struct PeerTable {
    peers: [Option<Peer>; MAX_PEERS],
}

impl PeerTable {
    pub fn new(macs: &[Mac]) -> Result<Self, PeerListError> {
        if macs.len() > MAX_PEERS {
            return Err(PeerListError::TooMany);
        }
        let mut peers = [None; MAX_PEERS];
        for (i, &mac) in macs.iter().enumerate() {
            if mac[0] & 1 != 0 || mac == [0; 6] {
                return Err(PeerListError::NotUnicast(mac));
            }
            if macs[..i].contains(&mac) {
                return Err(PeerListError::Duplicate(mac));
            }
            peers[i] = Some(Peer::new(mac));
        }
        Ok(Self { peers })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Peer> {
        self.peers.iter().flatten()
    }

    /// The peers to send frames to now.
    pub fn online(&self, now_us: u64) -> impl Iterator<Item = &Peer> {
        self.iter().filter(move |p| p.is_online(now_us))
    }

    pub fn find(&self, mac: &Mac) -> Option<usize> {
        self.peers
            .iter()
            .position(|p| p.as_ref().is_some_and(|p| &p.mac == mac))
    }

    /// Records a packet from peer `index` and classifies it: drop a [`Verdict::Duplicate`] (also
    /// returned for an index out of range), accept the rest. Tracking starts over when the peer has
    /// been silent for [`OFFLINE_US`], so a long silence can't make its new packets look old.
    pub fn on_packet(
        &mut self,
        index: usize,
        header: &Header,
        rssi_dbm: i8,
        now_us: u64,
    ) -> Verdict {
        let Some(peer) = self.peers.get_mut(index).and_then(Option::as_mut) else {
            return Verdict::Duplicate;
        };
        if peer
            .last_packet_us
            .is_some_and(|t| now_us.saturating_sub(t) >= OFFLINE_US)
        {
            peer.seq.reset();
        }
        peer.last_packet_us = Some(now_us);
        peer.rssi_dbm = rssi_dbm;
        let verdict = peer.seq.check(header.boot_id, header.seq);
        match verdict {
            Verdict::Duplicate => {
                peer.stats.packets_duplicate = peer.stats.packets_duplicate.wrapping_add(1);
            }
            Verdict::InOrder { lost } => {
                peer.stats.packets_lost = peer.stats.packets_lost.wrapping_add(lost as u32);
                peer.stats.packets_rx = peer.stats.packets_rx.wrapping_add(1);
            }
            Verdict::Fresh => peer.stats.packets_rx = peer.stats.packets_rx.wrapping_add(1),
        }
        verdict
    }

    /// Records an accepted HELLO from peer `index`.
    pub fn on_hello(&mut self, index: usize, hello: &Hello, now_us: u64) {
        if let Some(peer) = self.peers.get_mut(index).and_then(Option::as_mut) {
            peer.role = Some(hello.role);
            peer.node_id = hello.node_id;
            peer.last_hello_us = Some(now_us);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Kind;

    const A: Mac = [0x02, 0, 0, 0, 0, 1];
    const B: Mac = [0x02, 0, 0, 0, 0, 2];

    fn header(boot_id: u16, seq: u16) -> Header {
        Header {
            kind: Kind::Frames,
            network_id: 1,
            boot_id,
            seq,
            time_us: 0,
        }
    }

    fn hello(node_id: u8) -> Hello {
        Hello {
            role: Role::Gateway,
            node_id,
            uptime_s: 0,
            sw_version: (0, 1),
            max_payload: 250,
        }
    }

    #[test]
    fn checks_the_list() {
        assert!(PeerTable::new(&[A, B]).is_ok());
        assert_eq!(PeerTable::new(&[A; 7]).unwrap_err(), PeerListError::TooMany);
        assert_eq!(
            PeerTable::new(&[A, B, A]).unwrap_err(),
            PeerListError::Duplicate(A)
        );
        let multicast = [0x01, 0, 0x5E, 0, 0, 1];
        assert_eq!(
            PeerTable::new(&[multicast]).unwrap_err(),
            PeerListError::NotUnicast(multicast)
        );
        assert_eq!(
            PeerTable::new(&[[0xFF; 6]]).unwrap_err(),
            PeerListError::NotUnicast([0xFF; 6])
        );
        assert_eq!(
            PeerTable::new(&[[0; 6]]).unwrap_err(),
            PeerListError::NotUnicast([0; 6])
        );
    }

    #[test]
    fn finds_peers_by_mac() {
        let t = PeerTable::new(&[A, B]).unwrap();
        assert_eq!(t.find(&B), Some(1));
        assert_eq!(t.find(&[0x02, 9, 9, 9, 9, 9]), None);
        assert_eq!(t.iter().count(), 2);
    }

    #[test]
    fn a_peer_is_online_for_three_seconds_after_a_hello() {
        let mut t = PeerTable::new(&[A, B]).unwrap();
        assert_eq!(t.online(0).count(), 0);
        t.on_hello(1, &hello(41), 1_000_000);
        let online: Vec<_> = t.online(1_000_000).map(|p| p.mac).collect();
        assert_eq!(online, [B]);
        assert_eq!(t.iter().nth(1).unwrap().node_id, 41);
        assert_eq!(t.iter().nth(1).unwrap().role, Some(Role::Gateway));
        assert_eq!(t.online(3_999_999).count(), 1);
        assert_eq!(t.online(4_000_000).count(), 0);
    }

    #[test]
    fn counts_packets_losses_and_duplicates() {
        let mut t = PeerTable::new(&[A]).unwrap();
        assert_eq!(t.on_packet(0, &header(1, 1), -40, 0), Verdict::Fresh);
        assert_eq!(
            t.on_packet(0, &header(1, 4), -41, 10),
            Verdict::InOrder { lost: 2 }
        );
        assert_eq!(t.on_packet(0, &header(1, 4), -42, 20), Verdict::Duplicate);
        let p = t.iter().next().unwrap();
        assert_eq!(
            p.stats,
            PeerStats {
                packets_rx: 2,
                packets_lost: 2,
                packets_duplicate: 1
            }
        );
        assert_eq!(p.rssi_dbm, -42);
    }

    #[test]
    fn a_long_silence_resets_sequence_tracking() {
        let mut t = PeerTable::new(&[A]).unwrap();
        t.on_packet(0, &header(1, 40_000), 0, 0);
        // Half the sequence space behind would otherwise be a duplicate.
        assert_eq!(
            t.on_packet(0, &header(1, 5_000), 0, OFFLINE_US),
            Verdict::Fresh
        );
        assert_eq!(t.iter().next().unwrap().stats.packets_lost, 0);
    }

    #[test]
    fn reports_how_long_ago_a_peer_was_heard() {
        let mut t = PeerTable::new(&[A]).unwrap();
        assert_eq!(t.iter().next().unwrap().last_heard_ms(0), u16::MAX);
        t.on_packet(0, &header(1, 1), 0, 1_000);
        let p = *t.iter().next().unwrap();
        assert_eq!(p.last_heard_ms(251_000), 250);
        assert_eq!(p.last_heard_ms(1_000_000_000), u16::MAX);
    }

    #[test]
    fn ignores_indexes_out_of_range() {
        let mut t = PeerTable::new(&[A]).unwrap();
        assert_eq!(t.on_packet(3, &header(1, 1), 0, 0), Verdict::Duplicate);
        assert_eq!(
            t.on_packet(MAX_PEERS, &header(1, 1), 0, 0),
            Verdict::Duplicate
        );
        t.on_hello(4, &hello(1), 0);
        assert_eq!(t.online(0).count(), 0);
    }
}
