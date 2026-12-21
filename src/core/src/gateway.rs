//! A gateway: one wired segment's link to the air (docs/firmware.md, "Forwarding rules").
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
//! The firmware feeds it what the TWAI and ESP-NOW drivers receive, takes what it says to send,
//! and wakes it at [`Gateway::next_deadline`]. It holds no hardware and never blocks.

use crate::air_queue::AirQueue;
use crate::frame::Frame;
use crate::loop_detect::History;
use crate::peers::{Mac, Peer, PeerListError, PeerTable};
use crate::protocol::{
    Body, DecodeError, FRAMES_ROOM, Header, Hello, Kind, MAX_PAYLOAD, Role, decode, encode_frames,
    encode_hello,
};
use crate::sequence::Verdict;
use crate::wire_queue::{Origin, WireQueue};

/// How often a HELLO is broadcast.
pub const HELLO_INTERVAL_US: u64 = 1_000_000;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub network_id: u32,
    /// Random at each boot.
    pub boot_id: u16,
    /// This board's DroneCAN node ID, for its HELLO; 0 if it has none.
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
    /// Our packets that were malformed, for another network or from a MAC not in the peer list.
    pub packets_rejected: u32,
}

/// What [`Gateway::poll_air`] wrote, and where it goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outgoing {
    /// A HELLO of this length: broadcast it.
    Hello(usize),
    /// A FRAMES packet of this length: unicast it to each of [`Gateway::online_peers`].
    Frames(usize),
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
    seq: u16,
    started_us: u64,
    last_hello_us: Option<u64>,
    /// A peer appeared or restarted: answer with a HELLO now rather than at the next second.
    hello_soon: bool,
    stats: Stats,
}

impl Gateway {
    pub fn new(config: Config, peers: &[Mac], now_us: u64) -> Result<Self, PeerListError> {
        Ok(Self {
            config,
            peers: PeerTable::new(peers)?,
            air: AirQueue::new(config.batch_us),
            wire: WireQueue::new(),
            put_on_wire: History::new(),
            sent_to_air: History::new(),
            seq: 0,
            started_us: now_us,
            last_hello_us: None,
            hello_soon: false,
            stats: Stats::default(),
        })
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
        let (header, body) = match decode(payload) {
            Ok(decoded) => decoded,
            Err(DecodeError::Foreign) => {
                self.stats.packets_foreign = self.stats.packets_foreign.wrapping_add(1);
                return;
            }
            Err(_) => return self.reject(),
        };
        if header.network_id != self.config.network_id {
            return self.reject();
        }
        let Some(index) = self.peers.find(mac) else {
            return self.reject();
        };
        match self.peers.on_packet(index, &header, rssi_dbm, now_us) {
            Verdict::Duplicate => return,
            Verdict::Fresh => self.hello_soon = true,
            Verdict::InOrder { .. } => {}
        }
        match body {
            Body::Hello(hello) => self.peers.on_hello(index, &hello, now_us),
            Body::Frames(frames) => {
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
        }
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

    /// Writes the next packet due, if any, into `out`. Call when the radio is free. A HELLO goes
    /// first when one is due. Frames due with no peer online are dropped (and counted).
    pub fn poll_air(&mut self, now_us: u64, out: &mut [u8; MAX_PAYLOAD]) -> Option<Outgoing> {
        if self.hello_due(now_us) {
            self.last_hello_us = Some(now_us);
            self.hello_soon = false;
            let hello = Hello {
                role: Role::Gateway,
                node_id: self.config.node_id,
                uptime_s: (now_us.saturating_sub(self.started_us) / 1_000_000) as u32,
                sw_version: self.config.sw_version,
                max_payload: MAX_PAYLOAD as u16,
            };
            let header = self.next_header(Kind::Hello, now_us);
            return Some(Outgoing::Hello(encode_hello(&header, &hello, out)));
        }
        if !self.air.is_due(now_us) {
            return None;
        }
        if self.peers.online(now_us).next().is_none() {
            let n = self.air.clear() as u32;
            self.stats.frames_no_peer = self.stats.frames_no_peer.wrapping_add(n);
            return None;
        }
        let mut frames = [Frame::default(); FRAMES_ROOM / 5];
        let (n, first_us) = self.air.take_packet(&mut frames);
        self.stats.frames_to_air = self.stats.frames_to_air.wrapping_add(n as u32);
        for f in &frames[..n] {
            self.sent_to_air.record(*f, 0, now_us);
        }
        let header = self.next_header(Kind::Frames, first_us);
        Some(Outgoing::Frames(encode_frames(&header, &frames[..n], out)))
    }

    fn hello_due(&self, now_us: u64) -> bool {
        self.hello_soon
            || self
                .last_hello_us
                .is_none_or(|t| now_us.saturating_sub(t) >= HELLO_INTERVAL_US)
    }

    fn next_header(&mut self, kind: Kind, time_us: u64) -> Header {
        let header = Header {
            kind,
            network_id: self.config.network_id,
            boot_id: self.config.boot_id,
            seq: self.seq,
            time_us: time_us as u32,
        };
        self.seq = self.seq.wrapping_add(1);
        header
    }

    /// Where a FRAMES packet goes: the peers heard from recently.
    pub fn online_peers(&self, now_us: u64) -> impl Iterator<Item = &Mac> {
        self.peers.online(now_us).map(|p| &p.mac)
    }

    /// The radio's report for one unicast.
    pub fn on_air_sent(&mut self, acknowledged: bool) {
        if !acknowledged {
            self.stats.air_tx_failed = self.stats.air_tx_failed.wrapping_add(1);
        }
    }

    /// When [`Gateway::poll_air`] next has something to send: the next HELLO or the air queue's
    /// deadline, whichever is sooner. Frames for the wire are wanted whenever the TWAI has room.
    pub fn next_deadline(&self) -> u64 {
        let hello = match self.last_hello_us {
            Some(t) if !self.hello_soon => t.saturating_add(HELLO_INTERVAL_US),
            _ => 0,
        };
        self.air.deadline().map_or(hello, |d| d.min(hello))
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

    /// True while the board has peers and is past `grace_us` since it started, but one of them
    /// isn't online.
    pub fn peer_missing(&self, now_us: u64, grace_us: u64) -> bool {
        now_us.saturating_sub(self.started_us) >= grace_us
            && self.peers.iter().any(|p| !p.is_online(now_us))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::HEADER_LEN;

    const ME: Mac = [0x02, 0, 0, 0, 0, 1];
    const PEER: Mac = [0x02, 0, 0, 0, 0, 2];
    const NET: u32 = 0xC0FF_EE00;

    fn config() -> Config {
        Config {
            network_id: NET,
            boot_id: 0x1111,
            node_id: 40,
            sw_version: (0, 1),
            batch_us: 1000,
        }
    }

    fn gateway() -> Gateway {
        Gateway::new(config(), &[PEER], 0).unwrap()
    }

    fn ext(prio: u8, tag: u8) -> Frame {
        Frame::data((prio as u32) << 24 | 0x55, true, &[tag]).unwrap()
    }

    fn header(kind: Kind, seq: u16) -> Header {
        Header {
            kind,
            network_id: NET,
            boot_id: 0x2222,
            seq,
            time_us: 0,
        }
    }

    fn hello_packet(seq: u16) -> Vec<u8> {
        let mut buf = [0; MAX_PAYLOAD];
        let hello = Hello {
            role: Role::Gateway,
            node_id: 41,
            uptime_s: 0,
            sw_version: (0, 1),
            max_payload: 250,
        };
        let n = encode_hello(&header(Kind::Hello, seq), &hello, &mut buf);
        buf[..n].to_vec()
    }

    fn frames_packet(seq: u16, frames: &[Frame]) -> Vec<u8> {
        let mut buf = [0; MAX_PAYLOAD];
        let n = encode_frames(&header(Kind::Frames, seq), frames, &mut buf);
        buf[..n].to_vec()
    }

    /// Brings PEER online and clears the HELLOs that causes: the boot HELLO, and the answer to
    /// PEER's first HELLO.
    fn online(g: &mut Gateway, now: u64) {
        let mut out = [0; MAX_PAYLOAD];
        while let Some(Outgoing::Hello(_)) = g.poll_air(now, &mut out) {}
        g.on_air_packet(&PEER, &hello_packet(0), -50, now);
        assert!(matches!(
            g.poll_air(now, &mut out),
            Some(Outgoing::Hello(_))
        ));
    }

    #[test]
    fn says_hello_at_boot_and_every_second() {
        let mut g = gateway();
        let mut out = [0; MAX_PAYLOAD];
        assert_eq!(g.next_deadline(), 0);
        let Some(Outgoing::Hello(n)) = g.poll_air(0, &mut out) else {
            panic!("no hello")
        };
        let (h, Body::Hello(hello)) = decode(&out[..n]).unwrap() else {
            panic!()
        };
        assert_eq!((h.network_id, h.boot_id, h.seq), (NET, 0x1111, 0));
        assert_eq!(hello.node_id, 40);
        assert_eq!(hello.role, Role::Gateway);
        assert_eq!(g.poll_air(1, &mut out), None);
        assert_eq!(g.next_deadline(), HELLO_INTERVAL_US);
        let Some(Outgoing::Hello(n)) = g.poll_air(HELLO_INTERVAL_US, &mut out) else {
            panic!()
        };
        let (h, Body::Hello(hello)) = decode(&out[..n]).unwrap() else {
            panic!()
        };
        assert_eq!(h.seq, 1);
        assert_eq!(hello.uptime_s, 1);
    }

    #[test]
    fn sends_wire_frames_to_online_peers_after_the_window() {
        let mut g = gateway();
        online(&mut g, 0);
        assert_eq!(g.online_peers(0).copied().collect::<Vec<_>>(), [PEER]);
        g.on_wire_frame(ext(24, 1), 100);
        g.on_wire_frame(ext(24, 2), 200);
        assert_eq!(g.next_deadline(), 1100);
        let mut out = [0; MAX_PAYLOAD];
        assert_eq!(g.poll_air(1099, &mut out), None);
        let Some(Outgoing::Frames(n)) = g.poll_air(1100, &mut out) else {
            panic!()
        };
        let (h, Body::Frames(frames)) = decode(&out[..n]).unwrap() else {
            panic!()
        };
        assert_eq!(h.time_us, 100);
        assert_eq!(h.seq, 2, "after the boot HELLO and the answer");
        assert!(frames.eq([ext(24, 1), ext(24, 2)]));
        assert_eq!(g.stats().frames_to_air, 2);
    }

    #[test]
    fn drops_frames_when_no_peer_is_online() {
        let mut g = gateway();
        let mut out = [0; MAX_PAYLOAD];
        g.poll_air(0, &mut out);
        g.on_wire_frame(ext(8, 1), 10);
        assert_eq!(g.poll_air(10, &mut out), None);
        assert_eq!(g.stats().frames_no_peer, 1);
        assert_eq!(g.next_deadline(), HELLO_INTERVAL_US);
    }

    #[test]
    fn puts_air_frames_on_the_wire_but_never_back_on_the_air() {
        let mut g = gateway();
        online(&mut g, 0);
        g.on_air_packet(&PEER, &frames_packet(1, &[ext(24, 1), ext(16, 2)]), -50, 10);
        assert_eq!(g.stats().frames_from_air, 2);
        assert!(g.has_wire_frames());
        assert_eq!(g.next_wire_frame(10), Some(ext(16, 2)), "more urgent first");
        assert_eq!(g.next_wire_frame(10), Some(ext(24, 1)));
        assert_eq!(g.next_wire_frame(10), None);
        let mut out = [0; MAX_PAYLOAD];
        assert_eq!(
            g.poll_air(1_000_000 - 1, &mut out),
            None,
            "nothing for the air"
        );
    }

    #[test]
    fn own_frames_go_to_the_wire_and_the_air() {
        let mut g = gateway();
        online(&mut g, 0);
        g.send_own(ext(8, 9), 5);
        assert_eq!(g.next_wire_frame(5), Some(ext(8, 9)));
        let mut out = [0; MAX_PAYLOAD];
        assert!(matches!(g.poll_air(5, &mut out), Some(Outgoing::Frames(_))));
        // Its own frame isn't a loop if another node sends the same bytes.
        g.on_wire_frame(ext(8, 9), 6);
        assert_eq!(g.stats().loop_suspect, 0);
    }

    #[test]
    fn a_frame_coming_back_from_the_wire_is_a_suspected_loop() {
        let mut g = gateway();
        online(&mut g, 0);
        g.on_air_packet(&PEER, &frames_packet(1, &[ext(24, 1)]), -50, 10);
        let f = g.next_wire_frame(10).unwrap();
        g.on_wire_frame(f, 20);
        assert_eq!(g.stats().loop_suspect, 1);
        let mut out = [0; MAX_PAYLOAD];
        assert_eq!(g.poll_air(10_000, &mut out), None, "not forwarded");
    }

    #[test]
    fn answers_a_new_or_restarted_peer_at_once() {
        let mut g = gateway();
        let mut out = [0; MAX_PAYLOAD];
        g.poll_air(0, &mut out);
        g.on_air_packet(&PEER, &hello_packet(0), -50, 500);
        assert_eq!(g.next_deadline(), 0);
        assert!(matches!(
            g.poll_air(500, &mut out),
            Some(Outgoing::Hello(_))
        ));
        // Its next HELLO isn't new: no answer.
        g.on_air_packet(&PEER, &hello_packet(1), -50, 600);
        assert_eq!(g.poll_air(600, &mut out), None);
        assert_eq!(g.next_deadline(), 500 + HELLO_INTERVAL_US);
    }

    #[test]
    fn drops_its_own_frame_coming_back_over_the_air() {
        let mut g = gateway();
        online(&mut g, 0);
        g.on_wire_frame(ext(8, 1), 10);
        let mut out = [0; MAX_PAYLOAD];
        assert!(matches!(
            g.poll_air(10, &mut out),
            Some(Outgoing::Frames(_))
        ));
        g.on_air_packet(&PEER, &frames_packet(1, &[ext(8, 1)]), -50, 20);
        assert!(!g.has_wire_frames());
        assert_eq!(g.stats().loop_suspect, 1);
    }

    #[test]
    fn drops_a_frame_already_had_from_another_peer() {
        const OTHER: Mac = [0x02, 0, 0, 0, 0, 3];
        let mut g = Gateway::new(config(), &[PEER, OTHER], 0).unwrap();
        online(&mut g, 0);
        let f = ext(24, 1);
        // Still queued from PEER.
        g.on_air_packet(&PEER, &frames_packet(1, &[f]), -50, 10);
        g.on_air_packet(&OTHER, &frames_packet(1, &[f]), -50, 11);
        assert_eq!(g.next_wire_frame(12), Some(f));
        assert_eq!(g.next_wire_frame(12), None);
        // Already on the wire from PEER.
        g.on_air_packet(&OTHER, &frames_packet(2, &[f]), -50, 13);
        assert_eq!(g.next_wire_frame(14), None);
        assert_eq!(g.stats().loop_suspect, 2);
        // The same peer repeating the frame later is a new frame.
        g.on_air_packet(&PEER, &frames_packet(2, &[f]), -50, 15);
        assert_eq!(g.next_wire_frame(16), Some(f));
    }

    #[test]
    fn cancels_a_queued_copy_another_gateway_put_on_the_wire() {
        let mut g = gateway();
        online(&mut g, 0);
        g.on_air_packet(&PEER, &frames_packet(1, &[ext(24, 1)]), -50, 10);
        g.on_wire_frame(ext(24, 1), 11);
        assert!(!g.has_wire_frames());
        assert_eq!(g.stats().loop_suspect, 1);
    }

    #[test]
    fn rejects_what_isnt_for_it() {
        let mut g = gateway();
        g.on_air_packet(&PEER, b"wcb password and command", 0, 0);
        g.on_air_packet(&PEER, &[0xA5, 0x43, 9], 0, 0);
        let mut other = hello_packet(0);
        other[4] ^= 1; // another network
        g.on_air_packet(&PEER, &other, 0, 0);
        g.on_air_packet(&[0x02, 9, 9, 9, 9, 9], &hello_packet(0), 0, 0);
        g.on_air_packet(&ME, &hello_packet(0), 0, 0);
        let s = g.stats();
        assert_eq!(s.packets_foreign, 1);
        assert_eq!(s.packets_rejected, 4);
        assert_eq!(g.online_peers(0).count(), 0);
    }

    #[test]
    fn drops_repeated_packets() {
        let mut g = gateway();
        online(&mut g, 0);
        let p = frames_packet(1, &[ext(24, 1)]);
        g.on_air_packet(&PEER, &p, -50, 10);
        g.on_air_packet(&PEER, &p, -50, 11);
        assert_eq!(g.stats().frames_from_air, 1);
        assert_eq!(g.peers().next().unwrap().stats.packets_duplicate, 1);
    }

    #[test]
    fn counts_unacknowledged_sends_and_full_queues() {
        let mut g = gateway();
        g.on_air_sent(true);
        g.on_air_sent(false);
        assert_eq!(g.stats().air_tx_failed, 1);
        online(&mut g, 0);
        for seq in 1..=8u16 {
            let frames = [Frame::data(0x100, true, &[0; 8]).unwrap(); 18];
            g.on_air_packet(&PEER, &frames_packet(seq, &frames), -50, 10);
        }
        assert_eq!(g.stats().wire_tx_dropped, 8 * 18 - 64);
        for _ in 0..80 {
            g.on_wire_frame(ext(24, 0), 10);
        }
        assert_eq!(g.stats().air_queue_dropped, 80 - 72);
    }

    #[test]
    fn hands_accepted_air_frames_to_the_node() {
        let mut g = gateway();
        online(&mut g, 0);
        let mut seen = Vec::new();
        let p = frames_packet(1, &[ext(24, 1), ext(24, 2)]);
        g.on_air_packet_with(&PEER, &p, -50, 10, |f| seen.push(*f));
        g.on_air_packet_with(&PEER, &p, -50, 11, |f| seen.push(*f)); // a duplicate packet
        assert_eq!(seen, [ext(24, 1), ext(24, 2)]);
        assert!(g.on_wire_frame(ext(24, 9), 12));
        let f = g.next_wire_frame(13).unwrap();
        assert!(!g.on_wire_frame(f, 14), "an echo");
    }

    #[test]
    fn a_peer_is_missing_after_the_grace_period() {
        let mut g = gateway();
        assert!(!g.peer_missing(1_000, 5_000_000));
        assert!(g.peer_missing(5_000_000, 5_000_000));
        online(&mut g, 5_000_000);
        assert!(!g.peer_missing(5_000_001, 5_000_000));
        let alone = Gateway::new(config(), &[], 0).unwrap();
        assert!(
            !alone.peer_missing(10_000_000, 5_000_000),
            "no peers, none missing"
        );
    }

    #[test]
    fn rejects_a_bad_peer_list() {
        assert!(Gateway::new(config(), &[[0xFF; 6]], 0).is_err());
    }

    #[test]
    fn header_length_matches_the_spec() {
        assert_eq!(HEADER_LEN, 16);
    }
}
