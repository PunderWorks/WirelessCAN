//! The board's own DroneCAN node (docs/firmware.md, "The gateway's DroneCAN node"): NodeStatus
//! and LinkStatus once a second, and GetNodeInfo answered. Built on PunderCAN's crate.
//!
//! Like PunderCAN's C++ node, it listens before it talks: for 1.5 s after starting it only
//! receives, and a NodeStatus from its own ID in that time (or later, with an uptime more than a
//! second off its own) means another node has the ID. It then stops transmitting until restarted.

use pundercan::dronecan::frame::{Frame as CanFrame, Header, TransferKind, priority};
use pundercan::dronecan::node::node_info;
use pundercan::dronecan::rx::Reassembler;
use pundercan::dronecan::signature_for;
use pundercan::dronecan::tx::{TransferId, frames};
use pundercan::dronecan::types::protocol::{
    GetNodeInfo, GetNodeInfoResponse, Health, NodeStatus, mode,
};
use pundercan::dronecan::types::punderworks::wireless::LinkStatus;
use pundercan::dronecan::types::{Message, Payload, Service};
use pundercan::update::descriptor::AppDescriptor;

use crate::frame::Frame;

/// The name GetNodeInfo reports, which firmware images are matched on.
pub const NAME: &str = "com.punderworks.wirelesscan";
/// GetNodeInfo `hardware_version`: the PCB revision.
pub const HARDWARE: (u8, u8) = (1, 0);

/// This build's PunderWorks app descriptor: the node name and the hardware it runs on (this
/// revision only), with the firmware's version and commit. The firmware places it in
/// `.flash.appdesc.punderworks`, and GetNodeInfo reports from it, so the two can't disagree.
pub const fn app_descriptor(software: (u8, u8, u8), vcs_commit: u32) -> AppDescriptor {
    AppDescriptor::new(
        NAME, HARDWARE.0, HARDWARE.1, HARDWARE.1, software.0, software.1, software.2, vcs_commit,
    )
}

/// Silent this long after starting (longer than the NodeStatus period).
pub const LISTEN_US: u64 = 1_500_000;
pub const STATUS_INTERVAL_US: u64 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Receiving only, until [`LISTEN_US`] has passed.
    Listening,
    Online,
    /// Another node has this ID: transmitting stopped.
    IdConflict,
}

/// What the node reports about the board.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Condition {
    /// The CAN controller is bus-off: ERROR.
    pub bus_off: bool,
    /// A configured peer is offline, or an echo was seen recently: WARNING.
    pub degraded: bool,
    /// Reported as the vendor-specific status code.
    pub peers_online: u16,
}

/// The board's identity: what GetNodeInfo answers with.
#[derive(Clone, Copy, Debug)]
pub struct Identity {
    pub descriptor: AppDescriptor,
    /// Board hardware version (major, minor).
    pub hardware: (u8, u8),
    /// The eFuse MAC, zero-padded.
    pub unique_id: [u8; 16],
}

pub struct Node {
    id: u8,
    identity: Identity,
    state: State,
    started_us: u64,
    rx: Reassembler<2, 8>,
    status_tid: TransferId,
    link_tid: TransferId,
    next_status_us: u64,
    /// NodeStatus frames from our own ID that matched our uptime (echoes), for the log.
    own_echoes: u32,
}

impl Node {
    pub fn new(id: u8, identity: Identity, now_us: u64) -> Self {
        Self {
            id,
            identity,
            state: State::Listening,
            started_us: now_us,
            rx: Reassembler::new(id),
            status_tid: TransferId::new(0),
            link_tid: TransferId::new(0),
            next_status_us: now_us + LISTEN_US,
            own_echoes: 0,
        }
    }

    pub fn id(&self) -> u8 {
        self.id
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn own_echoes(&self) -> u32 {
        self.own_echoes
    }

    fn uptime_s(&self, now_us: u64) -> u32 {
        (now_us.saturating_sub(self.started_us) / 1_000_000) as u32
    }

    fn status(&self, now_us: u64, c: &Condition) -> NodeStatus {
        NodeStatus {
            uptime_sec: self.uptime_s(now_us),
            health: if c.bus_off {
                Health::Error
            } else if c.degraded {
                Health::Warning
            } else {
                Health::Ok
            },
            mode: mode::OPERATIONAL,
            sub_mode: 0,
            vendor_specific_status_code: c.peers_online,
        }
    }

    /// A frame seen on the bus, from the wire or the air. Answers GetNodeInfo through `out`.
    pub fn on_frame(&mut self, f: &Frame, now_us: u64, c: &Condition, out: &mut dyn FnMut(Frame)) {
        if !f.is_extended() || f.is_remote() || f.payload().is_empty() {
            return;
        }
        let Some(frame) = CanFrame::new(f.id(), f.payload()) else {
            return;
        };
        let now_ms = (now_us / 1000) as u32;
        let wanted = |h: &Header| {
            signature_for(
                h,
                TransferKind::Request,
                &[(GetNodeInfo::ID as u16, GetNodeInfo::SIGNATURE)],
            )
            .or_else(|| {
                signature_for(
                    h,
                    TransferKind::Message,
                    &[(NodeStatus::ID, NodeStatus::SIGNATURE)],
                )
            })
        };
        let Ok(Some(t)) = self.rx.accept(&frame, now_ms, wanted) else {
            return;
        };
        let (header, transfer_id) = (t.header, t.transfer_id);
        match header.kind {
            TransferKind::Message if header.source == self.id => {
                let Ok(status) = NodeStatus::decode(t.payload) else {
                    return;
                };
                let ours = self.uptime_s(now_us);
                if self.state == State::Listening || status.uptime_sec.abs_diff(ours) > 1 {
                    self.state = State::IdConflict;
                } else {
                    self.own_echoes = self.own_echoes.wrapping_add(1);
                }
            }
            TransferKind::Request if self.state == State::Online => {
                let info: GetNodeInfoResponse = node_info(
                    self.status(now_us, c),
                    &self.identity.descriptor,
                    self.identity.hardware,
                    self.identity.unique_id,
                    NAME,
                );
                let mut buf = [0u8; <GetNodeInfoResponse as Payload>::MAX_SIZE];
                if let Some(n) = info.encode(&mut buf) {
                    let response = Header::response_to(&header);
                    emit(
                        &response,
                        transfer_id,
                        GetNodeInfo::SIGNATURE,
                        &buf[..n],
                        out,
                    );
                }
            }
            _ => {}
        }
    }

    /// Publishes NodeStatus and `link`'s LinkStatus when they're due.
    pub fn tick(
        &mut self,
        now_us: u64,
        c: &Condition,
        link: impl FnOnce() -> LinkStatus,
        out: &mut dyn FnMut(Frame),
    ) {
        if self.state == State::Listening && now_us.saturating_sub(self.started_us) >= LISTEN_US {
            self.state = State::Online;
        }
        if self.state != State::Online || now_us < self.next_status_us {
            return;
        }
        self.next_status_us = now_us + STATUS_INTERVAL_US;

        let mut buf = [0u8; <LinkStatus as Payload>::MAX_SIZE];
        let status = self.status(now_us, c);
        if let Some(n) = status.encode(&mut buf) {
            let h = Header::message(priority::LOW, NodeStatus::ID, self.id);
            emit(
                &h,
                self.status_tid.take_next(),
                NodeStatus::SIGNATURE,
                &buf[..n],
                out,
            );
        }
        if let Some(n) = link().encode(&mut buf) {
            let h = Header::message(priority::LOW, LinkStatus::ID, self.id);
            emit(
                &h,
                self.link_tid.take_next(),
                LinkStatus::SIGNATURE,
                &buf[..n],
                out,
            );
        }
    }

    /// When [`Node::tick`] next has something to do.
    pub fn next_deadline(&self) -> u64 {
        match self.state {
            State::Listening => self.started_us + LISTEN_US,
            State::Online => self.next_status_us,
            State::IdConflict => u64::MAX,
        }
    }
}

fn emit(
    header: &Header,
    transfer_id: u8,
    signature: u64,
    payload: &[u8],
    out: &mut dyn FnMut(Frame),
) {
    for f in frames(header, transfer_id, signature, payload) {
        if let Some(frame) = Frame::data(f.id, true, f.data()) {
            out(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pundercan::dronecan::rx::Reassembler as Rx;
    use pundercan::dronecan::types::protocol::GetNodeInfoRequest;
    use pundercan::dronecan::types::punderworks::wireless::{Peer, Peers};

    const ME: u8 = 42;
    const AMIDALA: u8 = 10;

    fn identity() -> Identity {
        let mut unique_id = [0u8; 16];
        unique_id[..6].copy_from_slice(&[2, 0, 0, 0, 0, 1]);
        Identity {
            descriptor: app_descriptor((0, 2, 3), 0xABCD_1234),
            hardware: HARDWARE,
            unique_id,
        }
    }

    fn link() -> LinkStatus {
        LinkStatus {
            frames_to_air: 5,
            channel: 1,
            peers: Peers::from_slice(&[Peer {
                node_id: 41,
                role: Peer::ROLE_GATEWAY,
                rssi_dbm: -50,
                last_heard_ms: 12,
                ..Default::default()
            }]),
            ..Default::default()
        }
    }

    fn collect(f: impl FnOnce(&mut dyn FnMut(Frame))) -> Vec<Frame> {
        let mut v = Vec::new();
        f(&mut |fr| v.push(fr));
        v
    }

    /// Reassembles `frames` as Amidala would, returning (header, payload) per transfer.
    fn transfers(frames: &[Frame], sigs: &[(TransferKind, u16, u64)]) -> Vec<(Header, Vec<u8>)> {
        let mut rx: Rx<2, 256> = Rx::new(AMIDALA);
        let mut out = Vec::new();
        for f in frames {
            let cf = CanFrame::new(f.id(), f.payload()).unwrap();
            let got = rx
                .accept(&cf, 0, |h| {
                    sigs.iter()
                        .find(|(k, id, _)| *k == h.kind && *id == h.data_type_id)
                        .map(|s| s.2)
                })
                .unwrap();
            if let Some(t) = got {
                out.push((t.header, t.payload.to_vec()));
            }
        }
        out
    }

    fn node_status_from(source: u8, uptime: u32) -> Frame {
        let s = NodeStatus {
            uptime_sec: uptime,
            ..Default::default()
        };
        let mut buf = [0u8; 8];
        let n = s.encode(&mut buf).unwrap();
        let h = Header::message(priority::LOW, NodeStatus::ID, source);
        let f = frames(&h, 0, NodeStatus::SIGNATURE, &buf[..n])
            .next()
            .unwrap();
        Frame::data(f.id, true, f.data()).unwrap()
    }

    fn get_node_info_request(to: u8) -> Frame {
        let mut buf = [0u8; 1];
        let n = GetNodeInfoRequest.encode(&mut buf).unwrap();
        let h = Header::request(priority::LOW, GetNodeInfo::ID, AMIDALA, to);
        let f = frames(&h, 7, GetNodeInfo::SIGNATURE, &buf[..n])
            .next()
            .unwrap();
        Frame::data(f.id, true, f.data()).unwrap()
    }

    fn online_node() -> Node {
        let mut n = Node::new(ME, identity(), 0);
        n.tick(LISTEN_US, &Condition::default(), link, &mut |_| {});
        assert_eq!(n.state(), State::Online);
        n
    }

    #[test]
    fn listens_before_talking() {
        let mut n = Node::new(ME, identity(), 0);
        assert_eq!(n.next_deadline(), LISTEN_US);
        let out = collect(|o| n.tick(LISTEN_US - 1, &Condition::default(), link, o));
        assert!(out.is_empty());
        assert_eq!(n.state(), State::Listening);
        let out = collect(|o| n.tick(LISTEN_US, &Condition::default(), link, o));
        assert_eq!(n.state(), State::Online);
        let got = transfers(
            &out,
            &[
                (TransferKind::Message, NodeStatus::ID, NodeStatus::SIGNATURE),
                (TransferKind::Message, LinkStatus::ID, LinkStatus::SIGNATURE),
            ],
        );
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0.data_type_id, NodeStatus::ID);
        assert_eq!(got[0].0.source, ME);
        assert_eq!(got[0].0.priority, priority::LOW);
        let status = NodeStatus::decode(&got[0].1).unwrap();
        assert_eq!(
            (status.uptime_sec, status.health, status.mode),
            (1, Health::Ok, mode::OPERATIONAL)
        );
        assert_eq!(LinkStatus::decode(&got[1].1).unwrap(), link());
        assert_eq!(n.next_deadline(), LISTEN_US + STATUS_INTERVAL_US);
    }

    #[test]
    fn publishes_once_a_second_with_health() {
        let mut n = online_node();
        let t = LISTEN_US + STATUS_INTERVAL_US;
        assert!(collect(|o| n.tick(t - 1, &Condition::default(), link, o)).is_empty());
        let c = Condition {
            degraded: true,
            peers_online: 2,
            ..Condition::default()
        };
        let out = collect(|o| n.tick(t, &c, link, o));
        let got = transfers(
            &out,
            &[(TransferKind::Message, NodeStatus::ID, NodeStatus::SIGNATURE)],
        );
        let s = NodeStatus::decode(&got[0].1).unwrap();
        assert_eq!(
            (s.health, s.vendor_specific_status_code),
            (Health::Warning, 2)
        );
        let c = Condition {
            bus_off: true,
            degraded: true,
            ..Condition::default()
        };
        let out = collect(|o| n.tick(t + STATUS_INTERVAL_US, &c, link, o));
        let got = transfers(
            &out,
            &[(TransferKind::Message, NodeStatus::ID, NodeStatus::SIGNATURE)],
        );
        assert_eq!(NodeStatus::decode(&got[0].1).unwrap().health, Health::Error);
    }

    #[test]
    fn answers_get_node_info() {
        let mut n = online_node();
        let out = collect(|o| {
            n.on_frame(
                &get_node_info_request(ME),
                2_000_000,
                &Condition::default(),
                o,
            )
        });
        let got = transfers(
            &out,
            &[(
                TransferKind::Response,
                GetNodeInfo::ID as u16,
                GetNodeInfo::SIGNATURE,
            )],
        );
        assert_eq!(got.len(), 1);
        let (h, payload) = &got[0];
        assert_eq!((h.source, h.destination), (ME, AMIDALA));
        let info = GetNodeInfoResponse::decode(payload).unwrap();
        assert_eq!(info.name.as_slice(), NAME.as_bytes());
        assert_eq!(
            (info.software_version.major, info.software_version.minor),
            (0, 2)
        );
        assert_eq!(info.software_version.vcs_commit, 0xABCD_1234);
        assert_eq!(
            (info.hardware_version.major, info.hardware_version.minor),
            (1, 0)
        );
        assert_eq!(info.hardware_version.unique_id, identity().unique_id);
        assert_eq!(info.status.uptime_sec, 2);
    }

    #[test]
    fn ignores_what_isnt_for_it() {
        let mut n = online_node();
        let c = Condition::default();
        for f in [
            get_node_info_request(43),
            Frame::data(0x123, false, &[1]).unwrap(),
            Frame::remote(0x100, true, 0).unwrap(),
            Frame::data(0x100, true, &[]).unwrap(),
            node_status_from(41, 99),
        ] {
            assert!(collect(|o| n.on_frame(&f, 2_000_000, &c, o)).is_empty());
        }
        assert_eq!(n.state(), State::Online);
        // While listening, a GetNodeInfo request isn't answered.
        let mut quiet = Node::new(ME, identity(), 0);
        assert!(collect(|o| quiet.on_frame(&get_node_info_request(ME), 10, &c, o)).is_empty());
    }

    #[test]
    fn our_id_heard_while_listening_is_a_conflict() {
        let mut n = Node::new(ME, identity(), 0);
        n.on_frame(
            &node_status_from(ME, 0),
            100,
            &Condition::default(),
            &mut |_| {},
        );
        assert_eq!(n.state(), State::IdConflict);
        assert!(collect(|o| n.tick(10 * LISTEN_US, &Condition::default(), link, o)).is_empty());
        assert_eq!(n.next_deadline(), u64::MAX);
    }

    #[test]
    fn an_echo_of_our_status_is_not_a_conflict() {
        let mut n = online_node();
        n.on_frame(
            &node_status_from(ME, 3),
            3_200_000,
            &Condition::default(),
            &mut |_| {},
        );
        assert_eq!(n.state(), State::Online);
        assert_eq!(n.own_echoes(), 1);
        n.on_frame(
            &node_status_from(ME, 500),
            3_300_000,
            &Condition::default(),
            &mut |_| {},
        );
        assert_eq!(n.state(), State::IdConflict);
        assert_eq!(n.id(), ME);
    }
}
