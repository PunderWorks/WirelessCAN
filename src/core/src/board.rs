//! The whole board: the gateway and, when it has one, its own DroneCAN node. The firmware's tasks
//! share one of these.
//!
//! The node sees every frame the gateway puts on the wire or takes from it (TWAI doesn't show a
//! controller its own transmissions), and its own frames go out through the gateway to both.

use pundercan::dronecan::types::punderworks::wireless::{LinkStatus, Peer as LinkPeer, Peers};

use crate::frame::Frame;
use crate::gateway::Gateway;
use crate::node::{Condition, Node};
use crate::peers::Mac;
use crate::protocol::{MAX_PAYLOAD, Role};
use crate::ring::Ring;
use crate::update::FlashOp;

/// How long after starting a missing peer isn't reported yet: long enough for every board in the
/// droid to power up and say HELLO.
pub const PEER_GRACE_US: u64 = 5_000_000;
/// How long an echo keeps the health at WARNING.
pub const LOOP_HOLD_US: u64 = 10_000_000;
/// Room for the node's frames between hand-offs to the gateway: a GetNodeInfo answer is about a
/// dozen frames.
const PENDING: usize = 32;

pub struct Board {
    gateway: Gateway,
    node: Option<Node>,
    channel: u8,
    bus_off: bool,
    loops_seen: u32,
    last_loop_us: Option<u64>,
    pending: Ring<Frame, PENDING>,
}

impl Board {
    /// `channel` is reported in LinkStatus. 0 means the board is off the air (not set up, or the
    /// radio failed): what the gateway would send is discarded, and only the node runs.
    pub fn new(gateway: Gateway, node: Option<Node>, channel: u8) -> Self {
        Self {
            gateway,
            node,
            channel,
            bus_off: false,
            loops_seen: 0,
            last_loop_us: None,
            pending: Ring::new(),
        }
    }

    pub fn gateway(&self) -> &Gateway {
        &self.gateway
    }

    /// For the radio and CAN tasks' queue handling.
    pub fn gateway_mut(&mut self) -> &mut Gateway {
        &mut self.gateway
    }

    pub fn node(&self) -> Option<&Node> {
        self.node.as_ref()
    }

    /// A frame from the local bus.
    pub fn on_wire_frame(&mut self, frame: Frame, now_us: u64) {
        let accepted = self.gateway.on_wire_frame(frame, now_us);
        self.note_loops(now_us);
        if accepted {
            let c = self.condition(now_us);
            if let Some(node) = &mut self.node {
                let pending = &mut self.pending;
                node.on_frame(&frame, now_us, &c, &mut |f| {
                    let _ = pending.push(f);
                });
            }
        }
        self.flush(now_us);
    }

    /// An ESP-NOW payload from `mac`.
    pub fn on_air_packet(&mut self, mac: &Mac, payload: &[u8], rssi_dbm: i8, now_us: u64) {
        let c = self.condition(now_us);
        let (node, pending) = (&mut self.node, &mut self.pending);
        self.gateway
            .on_air_packet_with(mac, payload, rssi_dbm, now_us, |frame| {
                if let Some(node) = node {
                    node.on_frame(frame, now_us, &c, &mut |f| {
                        let _ = pending.push(f);
                    });
                }
            });
        self.note_loops(now_us);
        self.flush(now_us);
    }

    /// Lets the node publish when due. `bus_off` is the CAN controller's state.
    pub fn tick(&mut self, now_us: u64, bus_off: bool) {
        self.bus_off = bus_off;
        let c = self.condition(now_us);
        let link = self.link_status(now_us);
        if let Some(node) = &mut self.node {
            let pending = &mut self.pending;
            node.tick(now_us, &c, || link, &mut |f| {
                let _ = pending.push(f);
            });
        }
        self.flush(now_us);
        if self.channel == 0 {
            let mut scratch = [0u8; MAX_PAYLOAD];
            while self.gateway.poll_air(now_us, &mut scratch).is_some() {}
        }
    }

    pub fn on_the_air(&self) -> bool {
        self.channel != 0
    }

    /// The firmware update's next flash op, if any. `tx_failed`: frames the controller has failed
    /// to send since boot. After the op, call [`Board::flash_done`].
    pub fn poll_update(&mut self, now_us: u64, tx_failed: u32) -> Option<FlashOp> {
        let node = self.node.as_mut()?;
        let pending = &mut self.pending;
        let op = node.poll_update(now_us, self.bus_off, tx_failed, &mut |f| {
            let _ = pending.push(f);
        });
        self.flush(now_us);
        op
    }

    pub fn flash_done(&mut self, ok: bool, now_us: u64) {
        if let Some(node) = &mut self.node {
            node.flash_done(ok, now_us);
        }
    }

    /// The soonest of the gateway's and the node's deadlines.
    pub fn next_deadline(&self) -> u64 {
        let node = self.node.as_ref().map_or(u64::MAX, Node::next_deadline);
        self.gateway.next_deadline().min(node)
    }

    /// What the node reports, from the gateway's state.
    pub fn condition(&self, now_us: u64) -> Condition {
        let recent_loop = self
            .last_loop_us
            .is_some_and(|t| now_us.saturating_sub(t) < LOOP_HOLD_US);
        Condition {
            bus_off: self.bus_off,
            degraded: recent_loop || self.gateway.peer_missing(now_us, PEER_GRACE_US),
            peers_online: self.gateway.online_peers(now_us).count() as u16,
        }
    }

    /// The board's LinkStatus message.
    pub fn link_status(&self, now_us: u64) -> LinkStatus {
        let s = self.gateway.stats();
        let mut peers = Peers::new();
        for p in self.gateway.peers() {
            peers.push(LinkPeer {
                node_id: p.node_id,
                role: match p.role {
                    Some(Role::AirNode) => LinkPeer::ROLE_AIR_NODE,
                    Some(Role::Monitor) => LinkPeer::ROLE_MONITOR,
                    Some(Role::Gateway) | None => LinkPeer::ROLE_GATEWAY,
                },
                rssi_dbm: p.rssi_dbm,
                last_heard_ms: p.last_heard_ms(now_us),
                packets_rx: p.stats.packets_rx,
                packets_lost: p.stats.packets_lost,
                packets_duplicate: p.stats.packets_duplicate,
            });
        }
        LinkStatus {
            frames_to_air: s.frames_to_air,
            frames_from_air: s.frames_from_air,
            wire_tx_dropped: s.wire_tx_dropped,
            air_tx_failed: s.air_tx_failed,
            loop_suspect: s.loop_suspect.min(u16::MAX as u32) as u16,
            channel: self.channel,
            peers,
        }
    }

    /// Notes when the gateway last counted an echo.
    fn note_loops(&mut self, now_us: u64) {
        let loops = self.gateway.stats().loop_suspect;
        if loops != self.loops_seen {
            self.loops_seen = loops;
            self.last_loop_us = Some(now_us);
        }
    }

    fn flush(&mut self, now_us: u64) {
        while let Some(f) = self.pending.pop() {
            self.gateway.send_own(f, now_us);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::Config;
    use crate::node::{Identity, LISTEN_US, NAME, State};
    use pundercan::dronecan::frame::{Header, priority};
    use pundercan::dronecan::tx::frames;
    use pundercan::dronecan::types::protocol::{GetNodeInfo, GetNodeInfoRequest, NodeStatus};
    use pundercan::dronecan::types::{Message, Payload, Service};
    use pundercan::update::descriptor::AppDescriptor;

    const PEER: Mac = [0x02, 0, 0, 0, 0, 2];
    const NET: u32 = 0xC0FF_EE00;
    const KEY: [u8; 16] = [5; 16];
    const BOOT: u32 = 7;

    fn config(network_id: u32) -> Config {
        Config {
            network_id,
            key: KEY,
            boot_id: BOOT,
            node_id: 42,
            sw_version: (0, 2),
            batch_us: 1000,
        }
    }

    fn node() -> Node {
        Node::new(
            42,
            Identity {
                descriptor: AppDescriptor::new(NAME, 1, 0, 0, 0, 2, 0, 0),
                hardware: (1, 0),
                unique_id: [0; 16],
            },
            0,
        )
    }

    /// A board with a node, which has heard an ANNOUNCE from each of `peers`.
    fn board(peers: &[Mac]) -> Board {
        let mut b = Board::new(Gateway::new(config(NET), 0), Some(node()), 1);
        for mac in peers {
            b.on_air_packet(mac, &announce(), -70, 0);
        }
        b
    }

    fn air_header(kind: crate::protocol::Kind, seq: u32) -> crate::protocol::Header {
        crate::protocol::Header {
            kind,
            network_id: NET,
            boot_id: 9,
            seq,
            time_us: 0,
        }
    }

    fn announce() -> Vec<u8> {
        use crate::protocol::{Announce, Kind, encode_announce};
        let mut out = [0u8; MAX_PAYLOAD];
        let a = Announce {
            role: Role::AirNode,
            node_id: 43,
        };
        let n = encode_announce(&air_header(Kind::Announce, 0), &a, &KEY, &mut out);
        out[..n].to_vec()
    }

    fn drain_wire(b: &mut Board, now: u64) -> Vec<Frame> {
        core::iter::from_fn(|| b.gateway_mut().next_wire_frame(now)).collect()
    }

    fn request(to: u8) -> Frame {
        let mut buf = [0u8; 1];
        let n = GetNodeInfoRequest.encode(&mut buf).unwrap();
        let h = Header::request(priority::LOW, GetNodeInfo::ID, 10, to);
        let f = frames(&h, 0, GetNodeInfo::SIGNATURE, &buf[..n])
            .next()
            .unwrap();
        Frame::data(f.id, true, f.data()).unwrap()
    }

    fn from_air(frame: Frame, seq: u32) -> Vec<u8> {
        use crate::protocol::{Kind, encode_frames};
        let mut out = [0u8; MAX_PAYLOAD];
        let h = air_header(Kind::Frames, seq);
        let n = encode_frames(&h, &[frame], &KEY, BOOT, &mut out);
        out[..n].to_vec()
    }

    fn hello(seq: u32) -> Vec<u8> {
        use crate::protocol::{Hello, Kind, encode_hello};
        let mut out = [0u8; MAX_PAYLOAD];
        let h = air_header(Kind::Hello, seq);
        let hello = Hello {
            role: Role::AirNode,
            node_id: 43,
            uptime_s: 0,
            sw_version: (0, 2),
            max_payload: MAX_PAYLOAD as u16,
        };
        let n = encode_hello(&h, &hello, &KEY, BOOT, &mut out);
        out[..n].to_vec()
    }

    fn source(f: &Frame) -> u8 {
        Header::from_can_id(f.id()).source
    }

    #[test]
    fn publishes_to_the_wire_once_online() {
        let mut b = board(&[]);
        b.tick(LISTEN_US - 1, false);
        assert!(drain_wire(&mut b, LISTEN_US).is_empty());
        assert_eq!(
            b.next_deadline(),
            LISTEN_US.min(b.gateway().next_deadline())
        );
        b.tick(LISTEN_US, false);
        let out = drain_wire(&mut b, LISTEN_US);
        assert!(!out.is_empty());
        assert!(out.iter().all(|f| source(f) == 42));
        let first = Header::from_can_id(out[0].id());
        assert_eq!(first.data_type_id, NodeStatus::ID);
        assert_eq!(b.node().unwrap().state(), State::Online);
    }

    #[test]
    fn answers_requests_from_the_wire_and_the_air() {
        let mut b = board(&[PEER]);
        b.tick(LISTEN_US, false);
        drain_wire(&mut b, LISTEN_US);

        b.on_wire_frame(request(42), 2_000_000);
        let answer = drain_wire(&mut b, 2_000_000);
        assert!(!answer.is_empty());
        let h = Header::from_can_id(answer[0].id());
        assert_eq!((h.source, h.destination), (42, 10));

        b.on_air_packet(&PEER, &from_air(request(42), 1), -40, 2_100_000);
        let wire = drain_wire(&mut b, 2_100_000);
        // The request itself goes on the wire too, with the answer.
        assert!(wire.contains(&request(42)));
        assert_eq!(wire.len(), answer.len() + 1);
        // Requests for other nodes aren't answered.
        b.on_wire_frame(request(43), 2_200_000);
        assert!(drain_wire(&mut b, 2_200_000).is_empty());
    }

    #[test]
    fn health_follows_the_gateway() {
        let mut b = board(&[PEER]);
        // A missing peer is only reported after the grace period.
        assert_eq!(b.condition(0), Condition::default());
        assert!(b.condition(PEER_GRACE_US).degraded);
        b.tick(PEER_GRACE_US, true);
        assert!(b.condition(PEER_GRACE_US).bus_off);
        b.on_air_packet(&PEER, &hello(1), -40, PEER_GRACE_US);
        let c = b.condition(PEER_GRACE_US);
        assert!(!c.degraded);
        assert_eq!(c.peers_online, 1);
    }

    #[test]
    fn an_echo_warns_for_a_while() {
        let mut b = Board::new(Gateway::new(config(NET), 0), None, 1);
        b.on_air_packet(&PEER, &hello(1), -40, 0);
        let f = Frame::data(0x1234, true, &[1]).unwrap();
        b.on_air_packet(&PEER, &from_air(f, 2), -40, 0);
        assert_eq!(drain_wire(&mut b, 0), vec![f]);
        assert!(!b.condition(0).degraded);
        // Heard back on the wire: another gateway is on it.
        b.on_wire_frame(f, 100);
        assert_eq!(b.gateway().stats().loop_suspect, 1);
        assert!(b.condition(100).degraded);
        let later = 100 + LOOP_HOLD_US;
        b.on_air_packet(&PEER, &hello(3), -40, later);
        assert!(b.condition(later - 1).degraded);
        assert!(!b.condition(later).degraded);
        // Without a node, the board is just the gateway.
        assert_eq!(b.next_deadline(), b.gateway().next_deadline());
        b.tick(later, false);
        assert!(b.node().is_none());
        assert!(drain_wire(&mut b, later).is_empty());
    }

    #[test]
    fn off_the_air_only_the_node_runs() {
        let gw = Gateway::new(config(0), 0);
        let mut b = Board::new(gw, Some(node()), 0);
        assert!(!b.on_the_air());
        b.on_wire_frame(Frame::data(0x1234, true, &[1]).unwrap(), 0);
        b.tick(LISTEN_US, false);
        // Its NodeStatus and LinkStatus still reach the wire, but nothing waits for the air.
        assert!(!drain_wire(&mut b, LISTEN_US).is_empty());
        let mut out = [0u8; MAX_PAYLOAD];
        assert_eq!(b.gateway_mut().poll_air(LISTEN_US, &mut out), None);
        assert_eq!(b.gateway().stats().air_queue_dropped, 0);
        assert!(board(&[]).on_the_air());
    }

    #[test]
    fn update_requests_go_out_through_the_gateway() {
        use crate::update::{self, Updater};
        use pundercan::dronecan::types::file::{
            BeginFirmwareUpdate, BeginFirmwareUpdateRequest, GetInfo, Path,
        };
        let (u, _) = Updater::new(
            update::board(true),
            Some(update::slot(0x20_0000, 0x1F_0000)),
            None,
            0,
        );
        let n = node().with_updater(u);
        let mut b = Board::new(Gateway::new(config(NET), 0), Some(n), 1);
        b.tick(LISTEN_US, false);
        drain_wire(&mut b, LISTEN_US);
        let req = BeginFirmwareUpdateRequest {
            source_node_id: 0,
            image_file_remote_path: Path {
                path: "wcan.bin".into(),
            },
        };
        let mut buf = [0u8; 256];
        let len = req.encode(&mut buf).unwrap();
        let h = Header::request(priority::LOW, BeginFirmwareUpdate::ID, 10, 42);
        for f in frames(&h, 0, BeginFirmwareUpdate::SIGNATURE, &buf[..len]) {
            b.on_wire_frame(Frame::data(f.id, true, f.data()).unwrap(), 2_000_000);
        }
        drain_wire(&mut b, 2_000_000); // the response
        assert_eq!(b.poll_update(2_000_000, 0), None);
        let wire = drain_wire(&mut b, 2_000_000);
        let first = Header::from_can_id(wire[0].id());
        assert_eq!(first.data_type_id, GetInfo::ID as u16);
        assert_eq!((first.source, first.destination), (42, 10));
        b.flash_done(false, 2_000_000); // nothing out: no effect

        let mut bare = Board::new(Gateway::new(config(NET), 0), None, 1);
        assert_eq!(bare.poll_update(0, 0), None);
        bare.flash_done(true, 0);
    }

    #[test]
    fn link_status_reports_the_gateway() {
        let mut b = board(&[PEER]);
        let l = b.link_status(500);
        assert_eq!(l.channel, 1);
        assert_eq!(l.peers.len(), 1);
        let p = l.peers.as_slice()[0];
        assert_eq!(
            (p.node_id, p.role, p.rssi_dbm, p.packets_rx),
            (43, LinkPeer::ROLE_AIR_NODE, -70, 0)
        );

        b.on_air_packet(
            &PEER,
            &from_air(Frame::data(0x55, true, &[]).unwrap(), 1),
            -61,
            1000,
        );
        let l = b.link_status(3000);
        assert_eq!(l.frames_from_air, 1);
        let p = l.peers.as_slice()[0];
        assert_eq!((p.rssi_dbm, p.last_heard_ms, p.packets_rx), (-61, 2, 1));
    }
}
