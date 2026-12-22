//! A gateway: one wired segment's link to the air (docs/firmware.md, "Forwarding rules" and
//! "Discovery").
//!
//! - Frames from the wire go to the air.
//! - Frames from the air go to the wire, never back to the air (split horizon).
//! - The board's own node sends to both.
//! - Echoes are dropped, so a second gateway on the same wire (a wiring fault) can't loop. Two
//!   short histories decide what an echo is ([`crate::loop_detect`]):
//!   - from the wire, a frame this gateway put there from the air, or one it still has queued
//!     from the air (another gateway got there first: the queued copy is cancelled);
//!   - from the air, a frame this gateway sent to the air (its own frame came back), or one it
//!     already has from a different peer.
//!
//!   A false match needs two segments sending identical frames within 50 ms, which DroneCAN's
//!   source node IDs and transfer IDs rule out.
//!
//! Peers are found by discovery: an ANNOUNCE broadcast every second, a HELLO to each peer every
//! second, and FRAMES to each online peer, every unicast sealed for its receiver's boot.
//!
//! The firmware feeds it what the TWAI and ESP-NOW drivers receive, sends what it says to send,
//! and wakes it at [`Gateway::next_deadline`]. It holds no hardware and never blocks.

use crate::air_queue::AirQueue;
use crate::frame::Frame;
use crate::loop_detect::History;
use crate::peers::{Admit, MAX_PEERS, Mac, Peer, PeerTable};
use crate::protocol::{
    Announce, Body, DecodeError, FRAMES_ROOM, Header, Hello, Key, Kind, MAX_PAYLOAD, Receiver,
    Role, decode, encode_announce, encode_frames, encode_hello,
};
use crate::ring::Ring;
use crate::sequence::Verdict;
use crate::wire_queue::{Origin, WireQueue};

/// How often the ANNOUNCE and the round of HELLOs go out.
pub const HELLO_INTERVAL_US: u64 = 1_000_000;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub network_id: u32,
    pub key: Key,
    /// Random and nonzero at each boot.
    pub boot_id: u32,
    /// This board's DroneCAN node ID, for its HELLO and ANNOUNCE; 0 if it has none.
    pub node_id: u8,
    pub sw_version: (u8, u8),
    /// The batching window.
    pub batch_us: u32,
}

/// Counters since boot. They wrap.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Frames sent in FRAMES packets (each counted once, however many peers got it).
    pub frames_to_air: u32,
    /// Frames received in accepted FRAMES packets.
    pub frames_from_air: u32,
    /// Frames from the air dropped because the wire queue was full.
    pub wire_tx_dropped: u32,
    /// Frames for the air dropped because the air queue was full.
    pub air_queue_dropped: u32,
    /// Frames dropped because no peer was online to send them to.
    pub frames_no_peer: u32,
    /// Unicasts the radio reported as not acknowledged.
    pub air_tx_failed: u32,
    /// Echoes dropped: frames seen again where they shouldn't be, which means another gateway is
    /// on this wire.
    pub loop_suspect: u32,
    /// Packets without our magic: WCB or other ESP-NOW traffic.
    pub packets_foreign: u32,
    /// Our packets that were malformed, for another network, failed their tag, or came from a
    /// peer's retired boot.
    pub packets_rejected: u32,
    /// Newcomers ignored because the peer table was full.
    pub peers_full: u32,
}

/// What [`Gateway::poll_air`] wrote, and where it goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outgoing {
    /// A packet of this length to broadcast (an ANNOUNCE).
    Broadcast(usize),
    /// A packet of this length for one peer (a HELLO or FRAMES).
    Unicast { to: Mac, len: usize },
}

/// A batch of frames on its way to the peers that were online when it was taken.
struct Staged {
    frames: [Frame; FRAMES_ROOM / 5],
    n: usize,
    first_us: u64,
    /// Peer indexes still to send it to, one bit each; never 0.
    to: u8,
}

pub struct Gateway {
    config: Config,
    peers: PeerTable,
    air: AirQueue,
    wire: WireQueue,
    /// Frames put on the wire from the air, tagged with their peer's index.
    put_on_wire: History,
    /// Frames sent to the air.
    sent_to_air: History,
    announce_seq: u32,
    started_us: u64,
    last_round_us: Option<u64>,
    announce_now: bool,
    staged: Option<Staged>,
    /// Peers replaced in the table, for the radio to forget.
    removed: Ring<Mac, MAX_PEERS>,
    stats: Stats,
}

impl Gateway {
    pub fn new(config: Config, now_us: u64) -> Self {
        Self {
            config,
            peers: PeerTable::new(),
            air: AirQueue::new(config.batch_us),
            wire: WireQueue::new(),
            put_on_wire: History::new(),
            sent_to_air: History::new(),
            announce_seq: 0,
            started_us: now_us,
            last_round_us: None,
            announce_now: false,
            staged: None,
            removed: Ring::new(),
            stats: Stats::default(),
        }
    }

    /// A frame received from the local bus. Returns false if it was dropped as an echo.
    pub fn on_wire_frame(&mut self, frame: Frame, now_us: u64) -> bool {
        if self.put_on_wire.take(&frame, now_us, |_| true)
            || self.wire.take_from_air(&frame, |_| true)
        {
            self.echo();
            return false;
        }
        self.air.push(frame, now_us);
        true
    }

    /// A frame from this board's own node: TWAI doesn't hear its own frames, so it goes to the wire
    /// and the air.
    pub fn send_own(&mut self, frame: Frame, now_us: u64) {
        self.wire.push(frame, Origin::Own);
        self.air.push(frame, now_us);
    }

    /// An ESP-NOW payload received from `mac`. Accepted frames are queued for the wire.
    pub fn on_air_packet(&mut self, mac: &Mac, payload: &[u8], rssi_dbm: i8, now_us: u64) {
        self.on_air_packet_with(mac, payload, rssi_dbm, now_us, |_| {});
    }

    /// [`Gateway::on_air_packet`], also handing each accepted frame to `accepted` (the board's own
    /// node, which TWAI can't show the frames this gateway transmits).
    pub fn on_air_packet_with(
        &mut self,
        mac: &Mac,
        payload: &[u8],
        rssi_dbm: i8,
        now_us: u64,
        mut accepted: impl FnMut(&Frame),
    ) {
        let me = Receiver {
            network_id: self.config.network_id,
            key: &self.config.key,
            boot_id: self.config.boot_id,
        };
        let (header, body) = match decode(payload, &me) {
            Ok(decoded) => decoded,
            Err(DecodeError::Foreign) => {
                self.stats.packets_foreign = self.stats.packets_foreign.wrapping_add(1);
                return;
            }
            Err(_) => return self.reject(),
        };
        let index = match self.peers.admit(mac, header.boot_id, now_us) {
            Admit::Known(index) => index,
            Admit::Added { index, replaced } => {
                if let Some(old) = replaced {
                    self.forget(index, old);
                }
                index
            }
            Admit::Full => {
                self.stats.peers_full = self.stats.peers_full.wrapping_add(1);
                return;
            }
        };
        let frames = match body {
            Body::Announce(announce) => {
                if !self
                    .peers
                    .on_announce(index, &header, &announce, rssi_dbm, now_us)
                {
                    self.reject();
                }
                return;
            }
            Body::Hello(hello) => {
                if self.track(index, &header, rssi_dbm, now_us) {
                    self.peers.on_hello(index, &hello, now_us);
                }
                return;
            }
            Body::Frames(frames) => {
                if !self.track(index, &header, rssi_dbm, now_us) {
                    return;
                }
                frames
            }
        };
        let peer = index as u8;
        for frame in frames {
            self.stats.frames_from_air = self.stats.frames_from_air.wrapping_add(1);
            let other = |p: u8| p != peer;
            if self.sent_to_air.take(&frame, now_us, |_| true)
                || self.put_on_wire.take(&frame, now_us, other)
                || self.wire.has_from_air(&frame, other)
            {
                self.echo();
                continue;
            }
            self.wire.push(frame, Origin::Air(peer));
            accepted(&frame);
        }
    }

    /// Sequence-checks a FRAMES or HELLO from the peer at `index`. Returns true to accept it.
    fn track(&mut self, index: usize, header: &Header, rssi_dbm: i8, now_us: u64) -> bool {
        match self.peers.on_packet(index, header, rssi_dbm, now_us) {
            Verdict::Retired => {
                self.reject();
                false
            }
            verdict => verdict.accepted(),
        }
    }

    /// The peer at `index` was replaced: it gets nothing more, and the radio forgets it.
    fn forget(&mut self, index: usize, mac: Mac) {
        if let Some(s) = &mut self.staged {
            s.to &= !(1 << index);
            if s.to == 0 {
                self.staged = None;
            }
        }
        let _ = self.removed.push(mac);
    }

    /// A peer MAC replaced in the table since the last call, for the radio to unregister.
    pub fn take_removed(&mut self) -> Option<Mac> {
        self.removed.pop()
    }

    fn echo(&mut self) {
        self.stats.loop_suspect = self.stats.loop_suspect.wrapping_add(1);
    }

    fn reject(&mut self) {
        self.stats.packets_rejected = self.stats.packets_rejected.wrapping_add(1);
    }

    /// The next frame to put on the local bus. Call when the TWAI can take one (keep at most one
    /// in its transmit buffer, so priority order holds).
    pub fn next_wire_frame(&mut self, now_us: u64) -> Option<Frame> {
        let (frame, origin) = self.wire.pop()?;
        if let Origin::Air(peer) = origin {
            self.put_on_wire.record(frame, peer, now_us);
        }
        Some(frame)
    }

    /// Writes the next packet due, if any, into `out`. Call when the radio is free, until it
    /// returns `None`. The ANNOUNCE goes first, then HELLOs, then frames. Frames due with no peer
    /// online are dropped (and counted).
    pub fn poll_air(&mut self, now_us: u64, out: &mut [u8; MAX_PAYLOAD]) -> Option<Outgoing> {
        if self
            .last_round_us
            .is_none_or(|t| now_us.saturating_sub(t) >= HELLO_INTERVAL_US)
        {
            self.last_round_us = Some(now_us);
            self.announce_now = true;
            self.peers.hello_all();
        }
        if self.announce_now {
            self.announce_now = false;
            let announce = Announce {
                role: Role::Gateway,
                node_id: self.config.node_id,
            };
            let header = self.header(Kind::Announce, self.announce_seq, now_us);
            self.announce_seq = self.announce_seq.wrapping_add(1);
            let len = encode_announce(&header, &announce, &self.config.key, out);
            return Some(Outgoing::Broadcast(len));
        }
        if let Some(index) = self.peers.take_hello() {
            let hello = Hello {
                role: Role::Gateway,
                node_id: self.config.node_id,
                uptime_s: (now_us.saturating_sub(self.started_us) / 1_000_000) as u32,
                sw_version: self.config.sw_version,
                max_payload: MAX_PAYLOAD as u16,
            };
            let (to, header, boot) = self.unicast_header(index, Kind::Hello, now_us);
            let len = encode_hello(&header, &hello, &self.config.key, boot, out);
            return Some(Outgoing::Unicast { to, len });
        }
        if self.staged.is_none() && self.air.is_due(now_us) {
            self.stage(now_us);
        }
        self.next_staged(out)
    }

    /// Takes the next batch from the air queue for every online peer.
    fn stage(&mut self, now_us: u64) {
        let to = self
            .peers
            .indexed()
            .filter(|(_, p)| p.is_online(now_us))
            .fold(0u8, |to, (i, _)| to | 1 << i);
        if to == 0 {
            let n = self.air.clear() as u32;
            self.stats.frames_no_peer = self.stats.frames_no_peer.wrapping_add(n);
            return;
        }
        let mut frames = [Frame::default(); FRAMES_ROOM / 5];
        let (n, first_us) = self.air.take_packet(&mut frames);
        self.stats.frames_to_air = self.stats.frames_to_air.wrapping_add(n as u32);
        for f in &frames[..n] {
            self.sent_to_air.record(*f, 0, now_us);
        }
        self.staged = Some(Staged {
            frames,
            n,
            first_us,
            to,
        });
    }

    /// The staged batch, sealed for the next peer it goes to.
    fn next_staged(&mut self, out: &mut [u8; MAX_PAYLOAD]) -> Option<Outgoing> {
        let s = self.staged.as_mut()?;
        let index = s.to.trailing_zeros() as usize;
        s.to &= !(1 << index);
        let (frames, n, first_us) = (s.frames, s.n, s.first_us);
        if s.to == 0 {
            self.staged = None;
        }
        let (to, header, boot) = self.unicast_header(index, Kind::Frames, first_us);
        let len = encode_frames(&header, &frames[..n], &self.config.key, boot, out);
        Some(Outgoing::Unicast { to, len })
    }

    /// The MAC, header and binding of the next unicast to the peer at `index`, which exists.
    fn unicast_header(&mut self, index: usize, kind: Kind, time_us: u64) -> (Mac, Header, u32) {
        let seq = self.peers.next_seq(index);
        let peer = self.peers.get(index).expect("a peer at the index");
        let (mac, boot) = (peer.mac, peer.boot_id);
        (mac, self.header(kind, seq, time_us), boot)
    }

    fn header(&self, kind: Kind, seq: u32, time_us: u64) -> Header {
        Header {
            kind,
            network_id: self.config.network_id,
            boot_id: self.config.boot_id,
            seq,
            time_us: time_us as u32,
        }
    }

    /// The peers heard from recently.
    pub fn online_peers(&self, now_us: u64) -> impl Iterator<Item = &Mac> {
        self.peers.online(now_us).map(|p| &p.mac)
    }

    /// The radio's report for one unicast.
    pub fn on_air_sent(&mut self, acknowledged: bool) {
        if !acknowledged {
            self.stats.air_tx_failed = self.stats.air_tx_failed.wrapping_add(1);
        }
    }

    /// When [`Gateway::poll_air`] next has something to send: now if anything is owed, else the
    /// next round or the air queue's deadline, whichever is sooner. Frames for the wire are wanted
    /// whenever the TWAI has room.
    pub fn next_deadline(&self) -> u64 {
        if self.announce_now || self.staged.is_some() || self.peers.hello_pending() {
            return 0;
        }
        let round = self
            .last_round_us
            .map_or(0, |t| t.saturating_add(HELLO_INTERVAL_US));
        self.air.deadline().map_or(round, |d| d.min(round))
    }

    pub fn has_wire_frames(&self) -> bool {
        !self.wire.is_empty()
    }

    pub fn stats(&self) -> Stats {
        Stats {
            wire_tx_dropped: self.wire.dropped(),
            air_queue_dropped: self.air.dropped(),
            ..self.stats
        }
    }

    pub fn peers(&self) -> impl Iterator<Item = &Peer> {
        self.peers.iter()
    }

    /// True once past `grace_us` since starting, while a peer that carries traffic (a gateway or
    /// air node, not a monitor, which comes and goes) isn't online.
    pub fn peer_missing(&self, now_us: u64, grace_us: u64) -> bool {
        now_us.saturating_sub(self.started_us) >= grace_us
            && self
                .peers
                .iter()
                .any(|p| p.role != Some(Role::Monitor) && !p.is_online(now_us))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ANNOUNCE_LEN, HELLO_LEN};

    const PEER: Mac = [0x02, 0, 0, 0, 0, 2];
    const OTHER: Mac = [0x02, 0, 0, 0, 0, 3];
    const NET: u32 = 0xC0FF_EE00;
    const KEY: Key = [0x42; 16];
    const MY_BOOT: u32 = 0x1111_1111;
    const PEER_BOOT: u32 = 0x2222_2222;

    fn config() -> Config {
        Config {
            network_id: NET,
            key: KEY,
            boot_id: MY_BOOT,
            node_id: 40,
            sw_version: (0, 2),
            batch_us: 1000,
        }
    }

    fn gateway() -> Gateway {
        Gateway::new(config(), 0)
    }

    fn ext(prio: u8, tag: u8) -> Frame {
        Frame::data((prio as u32) << 24 | 0x55, true, &[tag]).unwrap()
    }

    fn mac(i: u8) -> Mac {
        [0x02, 1, 1, 1, 1, i]
    }

    /// Packets from a remote peer, as it would seal them for this gateway.
    struct Remote {
        boot: u32,
        seq: u32,
        role: Role,
    }

    impl Remote {
        fn new() -> Self {
            Self::booted(PEER_BOOT)
        }

        fn booted(boot: u32) -> Self {
            Self {
                boot,
                seq: 0,
                role: Role::Gateway,
            }
        }

        fn header(&mut self, kind: Kind) -> Header {
            let seq = self.seq;
            self.seq += 1;
            Header {
                kind,
                network_id: NET,
                boot_id: self.boot,
                seq,
                time_us: 0,
            }
        }

        fn hello(&mut self) -> Vec<u8> {
            let hello = Hello {
                role: self.role,
                node_id: 41,
                uptime_s: 0,
                sw_version: (0, 2),
                max_payload: 250,
            };
            let mut buf = [0; MAX_PAYLOAD];
            let h = self.header(Kind::Hello);
            let n = encode_hello(&h, &hello, &KEY, MY_BOOT, &mut buf);
            buf[..n].to_vec()
        }

        fn announce(&mut self) -> Vec<u8> {
            let a = Announce {
                role: self.role,
                node_id: 41,
            };
            let mut buf = [0; MAX_PAYLOAD];
            let h = self.header(Kind::Announce);
            let n = encode_announce(&h, &a, &KEY, &mut buf);
            buf[..n].to_vec()
        }

        fn frames_for(&mut self, boot: u32, frames: &[Frame]) -> Vec<u8> {
            let mut buf = [0; MAX_PAYLOAD];
            let h = self.header(Kind::Frames);
            let n = encode_frames(&h, frames, &KEY, boot, &mut buf);
            buf[..n].to_vec()
        }

        fn frames(&mut self, frames: &[Frame]) -> Vec<u8> {
            self.frames_for(MY_BOOT, frames)
        }
    }

    fn me_as(boot_id: u32) -> Receiver<'static> {
        Receiver {
            network_id: NET,
            key: &KEY,
            boot_id,
        }
    }

    /// Everything poll_air has now.
    fn drain(g: &mut Gateway, now: u64) -> Vec<(Outgoing, Vec<u8>)> {
        let mut sent = Vec::new();
        let mut out = [0; MAX_PAYLOAD];
        while let Some(o) = g.poll_air(now, &mut out) {
            let len = match o {
                Outgoing::Broadcast(len) | Outgoing::Unicast { len, .. } => len,
            };
            sent.push((o, out[..len].to_vec()));
        }
        sent
    }

    /// Brings PEER online (a HELLO from it) and clears what that causes.
    fn online(g: &mut Gateway, remote: &mut Remote, now: u64) {
        drain(g, now);
        g.on_air_packet(&PEER, &remote.hello(), -50, now);
        drain(g, now);
        assert_eq!(g.online_peers(now).count(), 1);
    }

    #[test]
    fn announces_at_boot_and_every_second() {
        let mut g = gateway();
        assert_eq!(g.next_deadline(), 0);
        let sent = drain(&mut g, 0);
        assert_eq!(sent.len(), 1, "no peers yet: just the ANNOUNCE");
        assert_eq!(sent[0].0, Outgoing::Broadcast(ANNOUNCE_LEN));
        let (h, Body::Announce(a)) = decode(&sent[0].1, &me_as(12345)).unwrap() else {
            panic!()
        };
        assert_eq!((h.network_id, h.boot_id, h.seq), (NET, MY_BOOT, 0));
        assert_eq!(
            a,
            Announce {
                role: Role::Gateway,
                node_id: 40
            }
        );
        assert!(drain(&mut g, 1).is_empty());
        assert_eq!(g.next_deadline(), HELLO_INTERVAL_US);
        let sent = drain(&mut g, HELLO_INTERVAL_US);
        let (h, _) = decode(&sent[0].1, &me_as(1)).unwrap();
        assert_eq!(h.seq, 1);
    }

    #[test]
    fn an_announce_finds_a_peer_and_is_answered_with_a_hello() {
        let mut g = gateway();
        drain(&mut g, 0);
        let mut r = Remote::new();
        g.on_air_packet(&PEER, &r.announce(), -55, 10);
        let p = g.peers().next().unwrap();
        assert_eq!((p.mac, p.boot_id, p.node_id), (PEER, PEER_BOOT, 41));
        assert_eq!(
            g.online_peers(10).count(),
            0,
            "not online until it says HELLO"
        );
        assert_eq!(g.next_deadline(), 0);
        let sent = drain(&mut g, 10);
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].0,
            Outgoing::Unicast {
                to: PEER,
                len: HELLO_LEN
            }
        );
        // Sealed for the peer's boot, and nobody else's.
        let (h, Body::Hello(hello)) = decode(&sent[0].1, &me_as(PEER_BOOT)).unwrap() else {
            panic!()
        };
        assert_eq!((h.boot_id, h.seq), (MY_BOOT, 0));
        assert_eq!((hello.node_id, hello.sw_version), (40, (0, 2)));
        assert_eq!(
            decode(&sent[0].1, &me_as(PEER_BOOT + 1)).unwrap_err(),
            DecodeError::BadTag
        );
        // Its HELLO makes it online, with no second answer: it's already bound.
        g.on_air_packet(&PEER, &r.hello(), -55, 20);
        assert_eq!(g.online_peers(20).count(), 1);
        assert!(drain(&mut g, 20).is_empty());
    }

    #[test]
    fn a_hello_from_a_stranger_finds_it_too() {
        let mut g = gateway();
        drain(&mut g, 0);
        g.on_air_packet(&PEER, &Remote::new().hello(), -50, 5);
        assert_eq!(g.online_peers(5).count(), 1);
        let sent = drain(&mut g, 5);
        assert!(matches!(
            sent[..],
            [(Outgoing::Unicast { to: PEER, .. }, _)]
        ));
    }

    #[test]
    fn says_hello_to_every_peer_every_second() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        g.on_air_packet(&OTHER, &Remote::booted(0x3333).announce(), -50, 0);
        drain(&mut g, 0);
        let sent = drain(&mut g, HELLO_INTERVAL_US);
        let to: Vec<_> = sent.iter().map(|(o, _)| *o).collect();
        assert_eq!(
            to,
            [
                Outgoing::Broadcast(ANNOUNCE_LEN),
                Outgoing::Unicast {
                    to: PEER,
                    len: HELLO_LEN
                },
                Outgoing::Unicast {
                    to: OTHER,
                    len: HELLO_LEN
                },
            ]
        );
        let (h, Body::Hello(hello)) = decode(&sent[1].1, &me_as(PEER_BOOT)).unwrap() else {
            panic!()
        };
        assert_eq!(h.seq, 1, "PEER's second unicast");
        assert_eq!(hello.uptime_s, 1);
    }

    #[test]
    fn sends_wire_frames_to_each_online_peer_sealed_for_it() {
        const THIRD_BOOT: u32 = 0x3333_3333;
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        g.on_air_packet(&OTHER, &Remote::booted(THIRD_BOOT).hello(), -50, 0);
        drain(&mut g, 0);
        g.on_wire_frame(ext(24, 1), 100);
        g.on_wire_frame(ext(24, 2), 200);
        assert_eq!(g.next_deadline(), 1100);
        assert!(drain(&mut g, 1099).is_empty());
        let sent = drain(&mut g, 1100);
        assert_eq!(sent.len(), 2);
        for ((o, packet), (mac, boot)) in sent.iter().zip([(PEER, PEER_BOOT), (OTHER, THIRD_BOOT)])
        {
            assert!(matches!(o, Outgoing::Unicast { to, .. } if *to == mac));
            let (h, Body::Frames(frames)) = decode(packet, &me_as(boot)).unwrap() else {
                panic!()
            };
            assert_eq!(h.time_us, 100);
            assert!(frames.eq([ext(24, 1), ext(24, 2)]));
        }
        assert_eq!(g.stats().frames_to_air, 2, "counted once");
    }

    #[test]
    fn drops_frames_when_no_peer_is_online() {
        let mut g = gateway();
        drain(&mut g, 0);
        g.on_air_packet(&PEER, &Remote::new().announce(), -50, 0);
        drain(&mut g, 0);
        g.on_wire_frame(ext(8, 1), 10);
        assert!(drain(&mut g, 10).is_empty());
        assert_eq!(g.stats().frames_no_peer, 1);
        assert_eq!(g.next_deadline(), HELLO_INTERVAL_US);
    }

    #[test]
    fn puts_air_frames_on_the_wire_but_never_back_on_the_air() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        g.on_air_packet(&PEER, &r.frames(&[ext(24, 1), ext(16, 2)]), -50, 10);
        assert_eq!(g.stats().frames_from_air, 2);
        assert!(g.has_wire_frames());
        assert_eq!(g.next_wire_frame(10), Some(ext(16, 2)), "more urgent first");
        assert_eq!(g.next_wire_frame(10), Some(ext(24, 1)));
        assert_eq!(g.next_wire_frame(10), None);
        assert!(
            drain(&mut g, HELLO_INTERVAL_US - 1).is_empty(),
            "nothing for the air"
        );
    }

    #[test]
    fn own_frames_go_to_the_wire_and_the_air() {
        let mut g = gateway();
        online(&mut g, &mut Remote::new(), 0);
        g.send_own(ext(8, 9), 5);
        assert_eq!(g.next_wire_frame(5), Some(ext(8, 9)));
        assert_eq!(drain(&mut g, 5).len(), 1);
        // Its own frame isn't a loop if another node sends the same bytes.
        g.on_wire_frame(ext(8, 9), 6);
        assert_eq!(g.stats().loop_suspect, 0);
    }

    #[test]
    fn a_frame_coming_back_from_the_wire_is_a_suspected_loop() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        g.on_air_packet(&PEER, &r.frames(&[ext(24, 1)]), -50, 10);
        let f = g.next_wire_frame(10).unwrap();
        g.on_wire_frame(f, 20);
        assert_eq!(g.stats().loop_suspect, 1);
        assert!(drain(&mut g, 10_000).is_empty(), "not forwarded");
    }

    #[test]
    fn answers_a_restarted_peer_at_once() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        // Its next HELLO isn't new: no answer.
        g.on_air_packet(&PEER, &r.hello(), -50, 600);
        assert!(drain(&mut g, 600).is_empty());
        assert_eq!(g.next_deadline(), HELLO_INTERVAL_US);
        // It restarts and announces.
        g.on_air_packet(&PEER, &Remote::booted(PEER_BOOT + 1).announce(), -50, 700);
        let sent = drain(&mut g, 700);
        assert_eq!(sent.len(), 1);
        assert!(decode(&sent[0].1, &me_as(PEER_BOOT + 1)).is_ok());
    }

    #[test]
    fn refuses_a_restarted_peers_old_boot() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        let replay = r.frames(&[ext(24, 1)]);
        g.on_air_packet(&PEER, &Remote::booted(PEER_BOOT + 1).hello(), -50, 10);
        g.on_air_packet(&PEER, &replay, -50, 20);
        assert!(!g.has_wire_frames());
        assert_eq!(g.stats().packets_rejected, 1);
        assert_eq!(g.peers().next().unwrap().boot_id, PEER_BOOT + 1);
    }

    #[test]
    fn drops_its_own_frame_coming_back_over_the_air() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        g.on_wire_frame(ext(8, 1), 10);
        assert_eq!(drain(&mut g, 10).len(), 1);
        g.on_air_packet(&PEER, &r.frames(&[ext(8, 1)]), -50, 20);
        assert!(!g.has_wire_frames());
        assert_eq!(g.stats().loop_suspect, 1);
    }

    #[test]
    fn drops_a_frame_already_had_from_another_peer() {
        let mut g = gateway();
        let mut a = Remote::new();
        let mut b = Remote::booted(0x3333);
        online(&mut g, &mut a, 0);
        g.on_air_packet(&OTHER, &b.hello(), -50, 0);
        let f = ext(24, 1);
        // Still queued from PEER.
        g.on_air_packet(&PEER, &a.frames(&[f]), -50, 10);
        g.on_air_packet(&OTHER, &b.frames(&[f]), -50, 11);
        assert_eq!(g.next_wire_frame(12), Some(f));
        assert_eq!(g.next_wire_frame(12), None);
        // Already on the wire from PEER.
        g.on_air_packet(&OTHER, &b.frames(&[f]), -50, 13);
        assert_eq!(g.next_wire_frame(14), None);
        assert_eq!(g.stats().loop_suspect, 2);
        // The same peer repeating the frame later is a new frame.
        g.on_air_packet(&PEER, &a.frames(&[f]), -50, 15);
        assert_eq!(g.next_wire_frame(16), Some(f));
    }

    #[test]
    fn cancels_a_queued_copy_another_gateway_put_on_the_wire() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        g.on_air_packet(&PEER, &r.frames(&[ext(24, 1)]), -50, 10);
        g.on_wire_frame(ext(24, 1), 11);
        assert!(!g.has_wire_frames());
        assert_eq!(g.stats().loop_suspect, 1);
    }

    #[test]
    fn rejects_what_isnt_for_it() {
        let mut g = gateway();
        g.on_air_packet(&PEER, b"wcb password and command", 0, 0);
        g.on_air_packet(&PEER, &[0xA5, 0x43, 9], 0, 0);
        let mut other = Remote::new().hello();
        other[4] ^= 1; // another network
        g.on_air_packet(&PEER, &other, 0, 0);
        let mut forged = Remote::new().announce();
        forged[21] ^= 1; // the tag no longer matches
        g.on_air_packet(&PEER, &forged, 0, 0);
        // Sealed for an earlier boot of this board.
        let stale = Remote::new().frames_for(MY_BOOT ^ 1, &[ext(1, 1)]);
        g.on_air_packet(&PEER, &stale, 0, 0);
        let s = g.stats();
        assert_eq!(s.packets_foreign, 1);
        assert_eq!(s.packets_rejected, 4);
        assert_eq!(g.peers().count(), 0, "nothing unverified adds a peer");
    }

    #[test]
    fn drops_repeated_packets() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        let p = r.frames(&[ext(24, 1)]);
        g.on_air_packet(&PEER, &p, -50, 10);
        g.on_air_packet(&PEER, &p, -50, 11);
        assert_eq!(g.stats().frames_from_air, 1);
        assert_eq!(g.peers().next().unwrap().stats.packets_duplicate, 1);
    }

    #[test]
    fn a_full_table_takes_a_newcomer_only_in_place_of_a_long_gone_peer() {
        let mut g = gateway();
        drain(&mut g, 0);
        for i in 0..MAX_PEERS as u8 {
            g.on_air_packet(&mac(i), &Remote::booted(100 + i as u32).announce(), 0, 0);
        }
        let mut newcomer = Remote::new();
        g.on_air_packet(&PEER, &newcomer.announce(), 0, 1_000_000);
        assert_eq!(g.stats().peers_full, 1);
        assert_eq!(g.peers().filter(|p| p.mac == PEER).count(), 0);
        // Peer 0 comes online and gets a batch staged; the rest come online much later.
        g.on_air_packet(&mac(0), &Remote::booted(100).hello(), 0, 1_000_000);
        drain(&mut g, 1_000_000);
        g.on_wire_frame(ext(24, 1), 1_000_000);
        g.stage(1_001_000);
        assert!(g.staged.is_some());
        for i in 1..MAX_PEERS as u8 {
            g.on_air_packet(
                &mac(i),
                &Remote::booted(100 + i as u32).hello(),
                0,
                31_000_000,
            );
        }
        assert_eq!(g.take_removed(), None);
        // Peer 0 has been offline over 30 s: the newcomer takes its place, and its batch is dropped.
        g.on_air_packet(&PEER, &newcomer.announce(), 0, 31_000_002);
        assert_eq!(g.take_removed(), Some(mac(0)));
        assert_eq!(g.take_removed(), None);
        assert!(g.staged.is_none());
        assert_eq!(g.peers().filter(|p| p.mac == PEER).count(), 1);
    }

    #[test]
    fn counts_unacknowledged_sends_and_full_queues() {
        let mut g = gateway();
        g.on_air_sent(true);
        g.on_air_sent(false);
        assert_eq!(g.stats().air_tx_failed, 1);
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        for _ in 0..8 {
            let frames = [Frame::data(0x100, true, &[0; 8]).unwrap(); 17];
            g.on_air_packet(&PEER, &r.frames(&frames), -50, 10);
        }
        assert_eq!(g.stats().wire_tx_dropped, 8 * 17 - 64);
        for _ in 0..80 {
            g.on_wire_frame(ext(24, 0), 10);
        }
        assert_eq!(g.stats().air_queue_dropped, 80 - 72);
    }

    #[test]
    fn hands_accepted_air_frames_to_the_node() {
        let mut g = gateway();
        let mut r = Remote::new();
        online(&mut g, &mut r, 0);
        let mut seen = Vec::new();
        let p = r.frames(&[ext(24, 1), ext(24, 2)]);
        g.on_air_packet_with(&PEER, &p, -50, 10, |f| seen.push(*f));
        g.on_air_packet_with(&PEER, &p, -50, 11, |f| seen.push(*f)); // a duplicate packet
        assert_eq!(seen, [ext(24, 1), ext(24, 2)]);
        assert!(g.on_wire_frame(ext(24, 9), 12));
        let f = g.next_wire_frame(13).unwrap();
        assert!(!g.on_wire_frame(f, 14), "an echo");
    }

    #[test]
    fn a_peer_is_missing_after_the_grace_period_unless_its_a_monitor() {
        let mut g = gateway();
        assert!(
            !g.peer_missing(10_000_000, 5_000_000),
            "no peers, none missing"
        );
        let mut monitor = Remote {
            role: Role::Monitor,
            ..Remote::booted(0x3333)
        };
        g.on_air_packet(&OTHER, &monitor.announce(), 0, 0);
        assert!(!g.peer_missing(10_000_000, 5_000_000));
        let mut r = Remote::new();
        g.on_air_packet(&PEER, &r.announce(), 0, 0);
        assert!(!g.peer_missing(1_000, 5_000_000));
        assert!(g.peer_missing(5_000_000, 5_000_000));
        g.on_air_packet(&PEER, &r.hello(), 0, 5_000_000);
        assert!(!g.peer_missing(5_000_001, 5_000_000));
    }
}
