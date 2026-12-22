//! The network's peers, found by discovery (docs/firmware.md, "Discovery"): who is out there, the
//! boot their packets are bound to, and what this board knows about each.

use core::cmp::Reverse;

use crate::protocol::{Announce, Header, Hello, Role};
use crate::sequence::{Tracker, Verdict};

/// The most peers a board keeps, which is also LinkStatus's cap.
pub const MAX_PEERS: usize = 6;
/// A peer whose last HELLO is older than this is offline: no frames are sent to it.
pub const OFFLINE_US: u64 = 3_000_000;
/// With the table full, a newcomer replaces a peer only if it has been offline this long.
pub const REPLACE_AFTER_US: u64 = 30_000_000;

pub type Mac = [u8; 6];

/// Counters for one peer, since it was added. They wrap.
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
    /// From its last ANNOUNCE or HELLO.
    pub role: Option<Role>,
    pub node_id: u8,
    /// The boot ID the packets sent to it are bound to: from its latest ANNOUNCE, HELLO or FRAMES.
    pub boot_id: u32,
    /// Of the last packet received from it.
    pub rssi_dbm: i8,
    pub stats: PeerStats,
    added_us: u64,
    last_packet_us: Option<u64>,
    last_hello_us: Option<u64>,
    seq: Tracker,
    /// The sequence number of the next unicast to it.
    tx_seq: u32,
    /// It's new, or it restarted: send it a HELLO now rather than at the next second.
    hello_now: bool,
}

impl Peer {
    fn new(mac: Mac, boot_id: u32, tx_seq: u32, now_us: u64) -> Self {
        Self {
            mac,
            role: None,
            node_id: 0,
            boot_id,
            rssi_dbm: 0,
            stats: PeerStats::default(),
            added_us: now_us,
            last_packet_us: None,
            last_hello_us: None,
            seq: Tracker::default(),
            tx_seq,
            hello_now: true,
        }
    }

    /// Heard a HELLO within [`OFFLINE_US`].
    pub fn is_online(&self, now_us: u64) -> bool {
        self.last_hello_us
            .is_some_and(|t| now_us.saturating_sub(t) < OFFLINE_US)
    }

    /// How long it has been offline: since its last HELLO, or since it was added if it has sent
    /// none.
    fn offline_for(&self, now_us: u64) -> u64 {
        now_us.saturating_sub(self.last_hello_us.unwrap_or(self.added_us))
    }

    /// Milliseconds since the last packet of any kind, saturating at 65,535 (also when never
    /// heard), as LinkStatus reports it.
    pub fn last_heard_ms(&self, now_us: u64) -> u16 {
        self.last_packet_us.map_or(u16::MAX, |t| {
            (now_us.saturating_sub(t) / 1000).min(u16::MAX as u64) as u16
        })
    }

    fn heard(&mut self, rssi_dbm: i8, now_us: u64) {
        self.last_packet_us = Some(now_us);
        self.rssi_dbm = rssi_dbm;
    }

    /// Binds the packets sent to it to `boot_id`, answering at once if that's a change.
    fn bind(&mut self, boot_id: u32) {
        if self.boot_id != boot_id {
            self.boot_id = boot_id;
            self.hello_now = true;
        }
    }
}

/// What [`PeerTable::admit`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Admit {
    /// Already a peer, at this index.
    Known(usize),
    /// Added at this index, replacing the peer at `replaced` if the table was full.
    Added { index: usize, replaced: Option<Mac> },
    /// The table is full and no peer has been offline long enough to replace.
    Full,
}

/// The peers found so far.
#[derive(Clone, Debug, Default)]
pub struct PeerTable {
    peers: [Option<Peer>; MAX_PEERS],
    /// Above every sequence number sent to any peer so far: where a new peer's numbers start, so a
    /// peer dropped and found again never sees its numbers go backwards.
    seq_floor: u32,
}

impl PeerTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Peer> {
        self.peers.iter().flatten()
    }

    /// The peers with their indexes.
    pub fn indexed(&self) -> impl Iterator<Item = (usize, &Peer)> {
        self.peers
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p.as_ref()?)))
    }

    /// The peers to send frames to now.
    pub fn online(&self, now_us: u64) -> impl Iterator<Item = &Peer> {
        self.iter().filter(move |p| p.is_online(now_us))
    }

    pub fn get(&self, index: usize) -> Option<&Peer> {
        self.peers.get(index)?.as_ref()
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut Peer> {
        self.peers.get_mut(index)?.as_mut()
    }

    pub fn find(&self, mac: &Mac) -> Option<usize> {
        self.peers
            .iter()
            .position(|p| p.as_ref().is_some_and(|p| &p.mac == mac))
    }

    /// Finds `mac`, or adds it (bound to `boot_id`) in a free slot or in place of the peer that
    /// has been offline longest, if that's over [`REPLACE_AFTER_US`]. Call only for a packet whose
    /// tag verified.
    pub fn admit(&mut self, mac: &Mac, boot_id: u32, now_us: u64) -> Admit {
        if let Some(index) = self.find(mac) {
            return Admit::Known(index);
        }
        let (index, replaced) = match self.peers.iter().position(Option::is_none) {
            Some(free) => (free, None),
            None => {
                let Some((index, peer)) = self
                    .indexed()
                    .filter(|(_, p)| p.offline_for(now_us) > REPLACE_AFTER_US)
                    .min_by_key(|(_, p)| Reverse(p.offline_for(now_us)))
                else {
                    return Admit::Full;
                };
                (index, Some(peer.mac))
            }
        };
        self.peers[index] = Some(Peer::new(*mac, boot_id, self.seq_floor, now_us));
        Admit::Added { index, replaced }
    }

    /// Records a verified ANNOUNCE from peer `index`, which binds the peer to its boot ID unless
    /// that boot is retired. Returns false if it was ignored.
    pub fn on_announce(
        &mut self,
        index: usize,
        header: &Header,
        announce: &Announce,
        rssi_dbm: i8,
        now_us: u64,
    ) -> bool {
        let Some(peer) = self.get_mut(index) else {
            return false;
        };
        if peer.seq.is_retired(header.boot_id) {
            return false;
        }
        peer.heard(rssi_dbm, now_us);
        peer.role = Some(announce.role);
        peer.node_id = announce.node_id;
        peer.bind(header.boot_id);
        true
    }

    /// Records a verified FRAMES or HELLO from peer `index` and classifies it: accept a
    /// [`Verdict::Fresh`] or [`Verdict::InOrder`], drop the rest. An index out of range is
    /// [`Verdict::Duplicate`].
    pub fn on_packet(
        &mut self,
        index: usize,
        header: &Header,
        rssi_dbm: i8,
        now_us: u64,
    ) -> Verdict {
        let Some(peer) = self.get_mut(index) else {
            return Verdict::Duplicate;
        };
        let verdict = peer.seq.check(header.boot_id, header.seq);
        match verdict {
            Verdict::Retired => return verdict,
            Verdict::Duplicate => {
                peer.stats.packets_duplicate = peer.stats.packets_duplicate.wrapping_add(1);
            }
            Verdict::InOrder { lost } => {
                peer.stats.packets_lost = peer.stats.packets_lost.wrapping_add(lost);
                peer.stats.packets_rx = peer.stats.packets_rx.wrapping_add(1);
            }
            Verdict::Fresh => peer.stats.packets_rx = peer.stats.packets_rx.wrapping_add(1),
        }
        peer.heard(rssi_dbm, now_us);
        if verdict.accepted() {
            peer.bind(header.boot_id);
        }
        verdict
    }

    /// Records an accepted HELLO from peer `index`.
    pub fn on_hello(&mut self, index: usize, hello: &Hello, now_us: u64) {
        if let Some(peer) = self.get_mut(index) {
            peer.role = Some(hello.role);
            peer.node_id = hello.node_id;
            peer.last_hello_us = Some(now_us);
        }
    }

    /// The sequence number for the next unicast to peer `index`.
    pub fn next_seq(&mut self, index: usize) -> u32 {
        let floor = &mut self.seq_floor;
        let Some(peer) = self.peers.get_mut(index).and_then(Option::as_mut) else {
            return *floor;
        };
        let seq = peer.tx_seq;
        peer.tx_seq = seq.wrapping_add(1);
        *floor = (*floor).max(peer.tx_seq);
        seq
    }

    /// Asks for a HELLO to every peer now (the once-a-second round).
    pub fn hello_all(&mut self) {
        for p in self.peers.iter_mut().flatten() {
            p.hello_now = true;
        }
    }

    /// Takes the next peer owed a HELLO.
    pub fn take_hello(&mut self) -> Option<usize> {
        let index = self
            .peers
            .iter()
            .position(|p| p.as_ref().is_some_and(|p| p.hello_now))?;
        self.peers[index].as_mut()?.hello_now = false;
        Some(index)
    }

    pub fn hello_pending(&self) -> bool {
        self.iter().any(|p| p.hello_now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Kind;

    const A: Mac = [0x02, 0, 0, 0, 0, 1];
    const B: Mac = [0x02, 0, 0, 0, 0, 2];

    fn header(kind: Kind, boot_id: u32, seq: u32) -> Header {
        Header {
            kind,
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

    fn announce(role: Role, node_id: u8) -> Announce {
        Announce { role, node_id }
    }

    fn mac(i: u8) -> Mac {
        [0x02, 0, 0, 0, 1, i]
    }

    #[test]
    fn admits_new_peers_once() {
        let mut t = PeerTable::new();
        assert_eq!(
            t.admit(&A, 7, 0),
            Admit::Added {
                index: 0,
                replaced: None
            }
        );
        assert_eq!(t.admit(&A, 8, 0), Admit::Known(0));
        assert_eq!(t.get(0).unwrap().boot_id, 7, "admit doesn't rebind");
        assert_eq!(
            t.admit(&B, 9, 0),
            Admit::Added {
                index: 1,
                replaced: None
            }
        );
        assert_eq!(t.find(&B), Some(1));
        assert_eq!(t.find(&[0x02, 9, 9, 9, 9, 9]), None);
        assert_eq!(t.iter().count(), 2);
    }

    #[test]
    fn a_full_table_replaces_the_peer_offline_longest_after_thirty_seconds() {
        let mut t = PeerTable::new();
        for i in 0..MAX_PEERS as u8 {
            t.admit(&mac(i), 1, i as u64 * 1_000_000);
        }
        // Peer 2 says HELLO late, so peer 0 (added first, never online) is offline longest.
        t.on_hello(2, &hello(1), 10_000_000);
        assert_eq!(t.admit(&A, 1, REPLACE_AFTER_US), Admit::Full);
        let now = REPLACE_AFTER_US + 1;
        assert_eq!(
            t.admit(&A, 1, now),
            Admit::Added {
                index: 0,
                replaced: Some(mac(0))
            }
        );
        assert_eq!(t.find(&mac(0)), None);
        // Next in line: peer 1, added at 1 s.
        assert_eq!(
            t.admit(&B, 1, 1_000_000 + REPLACE_AFTER_US + 1),
            Admit::Added {
                index: 1,
                replaced: Some(mac(1))
            }
        );
        // Everyone else is too recent.
        assert_eq!(t.admit(&mac(9), 1, 32_000_000), Admit::Full);
    }

    #[test]
    fn a_peer_is_online_for_three_seconds_after_a_hello() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        t.admit(&B, 2, 0);
        assert_eq!(t.online(0).count(), 0);
        t.on_hello(1, &hello(41), 1_000_000);
        let online: Vec<_> = t.online(1_000_000).map(|p| p.mac).collect();
        assert_eq!(online, [B]);
        assert_eq!(t.get(1).unwrap().node_id, 41);
        assert_eq!(t.get(1).unwrap().role, Some(Role::Gateway));
        assert_eq!(t.online(3_999_999).count(), 1);
        assert_eq!(t.online(4_000_000).count(), 0);
    }

    #[test]
    fn counts_packets_losses_and_duplicates() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        let h = |seq| header(Kind::Frames, 1, seq);
        assert_eq!(t.on_packet(0, &h(1), -40, 0), Verdict::Fresh);
        assert_eq!(t.on_packet(0, &h(4), -41, 10), Verdict::InOrder { lost: 2 });
        assert_eq!(t.on_packet(0, &h(4), -42, 20), Verdict::Duplicate);
        let p = t.get(0).unwrap();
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
    fn announces_bind_and_ask_for_a_hello() {
        let mut t = PeerTable::new();
        t.admit(&A, 5, 0);
        assert_eq!(t.take_hello(), Some(0), "new: answer at once");
        assert_eq!(t.take_hello(), None);
        // The same boot again: nothing to answer.
        assert!(t.on_announce(
            0,
            &header(Kind::Announce, 5, 0),
            &announce(Role::AirNode, 45),
            -60,
            1
        ));
        assert!(!t.hello_pending());
        let p = t.get(0).unwrap();
        assert_eq!(
            (p.role, p.node_id, p.rssi_dbm),
            (Some(Role::AirNode), 45, -60)
        );
        assert_eq!(p.last_heard_ms(1_001), 1);
        assert!(!p.is_online(1), "an ANNOUNCE doesn't make a peer online");
        assert_eq!(p.stats.packets_rx, 0, "nor counts as a tracked packet");
        // It restarted: rebind and answer.
        assert!(t.on_announce(
            0,
            &header(Kind::Announce, 6, 0),
            &announce(Role::AirNode, 45),
            -60,
            2
        ));
        assert_eq!(t.get(0).unwrap().boot_id, 6);
        assert_eq!(t.take_hello(), Some(0));
    }

    #[test]
    fn a_new_boot_in_a_tracked_packet_rebinds_and_retires_the_old() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        t.take_hello();
        t.on_packet(0, &header(Kind::Hello, 1, 0), 0, 0);
        assert!(!t.hello_pending(), "already bound to boot 1");
        assert_eq!(
            t.on_packet(0, &header(Kind::Frames, 2, 0), 0, 1),
            Verdict::Fresh
        );
        assert_eq!(t.get(0).unwrap().boot_id, 2);
        assert_eq!(t.take_hello(), Some(0));
        // Boot 1 is retired: its packets and its ANNOUNCEs are refused, and change nothing.
        assert_eq!(
            t.on_packet(0, &header(Kind::Frames, 1, 9), 0, 2),
            Verdict::Retired
        );
        assert!(!t.on_announce(
            0,
            &header(Kind::Announce, 1, 9),
            &announce(Role::Gateway, 1),
            0,
            2
        ));
        assert_eq!(t.get(0).unwrap().boot_id, 2);
        assert_eq!(t.get(0).unwrap().last_heard_ms(1_001), 1);
        assert_eq!(t.get(0).unwrap().stats.packets_duplicate, 0);
    }

    #[test]
    fn a_duplicate_doesnt_rebind() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        t.on_packet(0, &header(Kind::Hello, 1, 5), 0, 0);
        // A stale ANNOUNCE points elsewhere; a duplicate from boot 1 doesn't point it back.
        t.on_announce(
            0,
            &header(Kind::Announce, 3, 0),
            &announce(Role::Gateway, 1),
            0,
            1,
        );
        t.on_packet(0, &header(Kind::Hello, 1, 5), 0, 2);
        assert_eq!(t.get(0).unwrap().boot_id, 3);
        // A fresh one does.
        t.on_packet(0, &header(Kind::Hello, 1, 6), 0, 3);
        assert_eq!(t.get(0).unwrap().boot_id, 1);
    }

    #[test]
    fn hello_rounds_visit_every_peer() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        t.admit(&B, 2, 0);
        while t.take_hello().is_some() {}
        t.hello_all();
        assert_eq!(t.take_hello(), Some(0));
        assert_eq!(t.take_hello(), Some(1));
        assert_eq!(t.take_hello(), None);
    }

    #[test]
    fn sequence_numbers_never_go_back_for_a_peer_found_again() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        t.admit(&B, 2, 0);
        assert_eq!(t.next_seq(0), 0);
        assert_eq!(t.next_seq(0), 1);
        assert_eq!(t.next_seq(1), 0, "each peer has its own numbers");
        assert_eq!(t.next_seq(9), 2, "out of range: the floor");
        // Fill the table, let A go stale and be replaced, then find it again.
        for i in 2..MAX_PEERS as u8 {
            t.admit(&mac(i), 1, 0);
        }
        let all_but_slot_0 = |t: &mut PeerTable, now| {
            for i in 1..MAX_PEERS {
                t.on_hello(i, &hello(1), now);
            }
        };
        all_but_slot_0(&mut t, REPLACE_AFTER_US);
        let r = REPLACE_AFTER_US;
        assert!(matches!(
            t.admit(&mac(9), 1, r + 1),
            Admit::Added { index: 0, .. }
        ));
        all_but_slot_0(&mut t, 2 * r + 1);
        assert_eq!(
            t.admit(&A, 1, 2 * r + 2),
            Admit::Added {
                index: 0,
                replaced: Some(mac(9))
            }
        );
        assert_eq!(t.next_seq(0), 2, "starts above what A was sent before");
    }

    #[test]
    fn reports_how_long_ago_a_peer_was_heard() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        assert_eq!(t.get(0).unwrap().last_heard_ms(0), u16::MAX);
        t.on_packet(0, &header(Kind::Frames, 1, 1), 0, 1_000);
        let p = *t.get(0).unwrap();
        assert_eq!(p.last_heard_ms(251_000), 250);
        assert_eq!(p.last_heard_ms(1_000_000_000), u16::MAX);
    }

    #[test]
    fn ignores_indexes_out_of_range() {
        let mut t = PeerTable::new();
        t.admit(&A, 1, 0);
        let h = header(Kind::Frames, 1, 1);
        assert_eq!(t.on_packet(3, &h, 0, 0), Verdict::Duplicate);
        assert_eq!(t.on_packet(MAX_PEERS, &h, 0, 0), Verdict::Duplicate);
        assert!(!t.on_announce(4, &h, &announce(Role::Gateway, 1), 0, 0));
        t.on_hello(4, &hello(1), 0);
        assert_eq!(t.online(0).count(), 0);
        assert!(t.get(MAX_PEERS).is_none());
    }
}
