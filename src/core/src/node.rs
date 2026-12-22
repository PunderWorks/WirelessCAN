//! The board's own DroneCAN node (docs/firmware.md, "The gateway's DroneCAN node"): NodeStatus
//! and LinkStatus once a second, GetNodeInfo answered, and firmware updates over CAN through an
//! [`Updater`]. Built on PunderCAN's node core (`dronecan::node_core::Node`), which listens before
//! it talks, answers GetNodeInfo, publishes NodeStatus and detects another node with this ID: a
//! NodeStatus from its own ID while it listens for 1.5 s, or later with an uptime more than a
//! second off its own. It then stops transmitting until restarted.
//!
//! This module adds what is the board's own: its health from the gateway, LinkStatus, and the
//! update's requests and responses.

use pundercan::dronecan::client::{CallHandle, CallSpec};
use pundercan::dronecan::frame::{Frame as CanFrame, priority};
use pundercan::dronecan::node::with_update;
use pundercan::dronecan::node_core::{
    self, CanBus, Event, LISTEN_MS, NodeEvent, Received, Subscription, identity_from,
};
use pundercan::dronecan::tx::TransferId;
use pundercan::dronecan::types::file::{
    BeginFirmwareUpdate, BeginFirmwareUpdateRequest, BeginFirmwareUpdateResponse, GetInfo, Read,
};
use pundercan::dronecan::types::protocol::{GetNodeInfoResponse, Health, NodeStatus, mode};
use pundercan::dronecan::types::punderworks::wireless::LinkStatus;
use pundercan::dronecan::types::{Message, Payload, Service};
use pundercan::update::descriptor::AppDescriptor;

use crate::frame::Frame;
use crate::update::{Bus, FlashOp, Request, Updater};

/// The largest transfer the node reassembles: a `file.Read` response, or another node's
/// GetNodeInfo answer for the node table.
const RX_CAPACITY: usize = max(
    max(
        <<Read as Service>::Response as Payload>::MAX_SIZE,
        <GetNodeInfoResponse as Payload>::MAX_SIZE,
    ),
    max(
        <BeginFirmwareUpdateRequest as Payload>::MAX_SIZE,
        <<GetInfo as Service>::Response as Payload>::MAX_SIZE,
    ),
);

const fn max(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// The node core, sized for this board: 16 table rows, one subscription (BeginFirmwareUpdate),
/// two calls at a time (the update has one in flight), 64 queued frames, three transfers being
/// received.
type Core = node_core::Node<16, 2, 1, 2, 8, 4, 64, 3, RX_CAPACITY, 16>;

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
pub const LISTEN_US: u64 = LISTEN_MS as u64 * 1000;
pub const STATUS_INTERVAL_US: u64 = node_core::STATUS_PERIOD_MS as u64 * 1000;
/// How often the node core is ticked while it runs: its table's GetNodeInfo asks and call
/// timeouts need no finer timing.
pub const TICK_US: u64 = 100_000;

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
    /// A peer is offline, or an echo was seen recently: WARNING.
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

/// The node core's bus: every frame it sends goes to `out` (the board hands it to the gateway).
struct Out<'a>(&'a mut dyn FnMut(Frame));

impl CanBus for Out<'_> {
    fn send(&mut self, f: &CanFrame) -> bool {
        if let Some(frame) = Frame::data(f.id, true, f.data()) {
            (self.0)(frame);
        }
        true
    }
}

/// The update request in flight: its call, and the transfer ID the [`Updater`] gave it.
#[derive(Clone, Copy)]
struct InFlight {
    handle: CallHandle,
    transfer_id: u8,
}

pub struct Node {
    core: Core,
    started_us: u64,
    last_tick_us: u64,
    link_tid: TransferId,
    last_link_us: Option<u64>,
    /// Firmware updates; `None` where the firmware can't write flash.
    updater: Option<Updater>,
    in_flight: Option<InFlight>,
}

impl Node {
    pub fn new(id: u8, identity: Identity, now_us: u64) -> Self {
        let mut core = Core::new();
        let mut id_info = identity_from(&identity.descriptor, identity.hardware.1);
        id_info.hw_major = identity.hardware.0;
        id_info.unique_id = identity.unique_id;
        core.set_identity(id_info);
        core.subscribe(Subscription::request::<BeginFirmwareUpdate>());
        core.set_mode(mode::OPERATIONAL);
        core.start(id, ms(now_us));
        Self {
            core,
            started_us: now_us,
            last_tick_us: now_us,
            link_tid: TransferId::new(0),
            last_link_us: None,
            updater: None,
            in_flight: None,
        }
    }

    /// Lets the node take firmware updates.
    pub fn with_updater(mut self, updater: Updater) -> Self {
        self.updater = Some(updater);
        self
    }

    pub fn updater(&self) -> Option<&Updater> {
        self.updater.as_ref()
    }

    pub fn id(&self) -> u8 {
        self.core.node_id()
    }

    pub fn state(&self) -> State {
        match self.core.state() {
            node_core::State::Online => State::Online,
            node_core::State::IdConflict => State::IdConflict,
            node_core::State::Listening | node_core::State::Off => State::Listening,
        }
    }

    /// Frames from our own ID that weren't a conflict.
    pub fn own_echoes(&self) -> u32 {
        self.core.stats().own_id_echoes
    }

    /// Sets the health, mode and vendor status the node core reports, from the board's condition
    /// and the update's state.
    fn report(&mut self, now_us: u64, c: &Condition) {
        let now_ms = now_us / 1000;
        let (updating, failed) = self
            .updater
            .as_ref()
            .map_or((false, false), |u| (u.in_progress(), u.warning(now_ms)));
        let plain = NodeStatus {
            uptime_sec: 0,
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
        };
        let s = with_update(plain, updating, failed);
        self.core.set_health(s.health);
        self.core.set_mode(s.mode);
        self.core.set_vendor_status(s.vendor_specific_status_code);
    }

    /// A frame seen on the bus, from the wire or the air. Answers GetNodeInfo and
    /// BeginFirmwareUpdate through `out`.
    pub fn on_frame(&mut self, f: &Frame, now_us: u64, c: &Condition, out: &mut dyn FnMut(Frame)) {
        if !f.is_extended() || f.is_remote() || f.payload().is_empty() {
            return;
        }
        let Some(frame) = CanFrame::new(f.id(), f.payload()) else {
            return;
        };
        self.report(now_us, c);
        let mut bus = Out(out);
        let now_ms = now_us / 1000;
        match self.core.on_frame(&frame, ms(now_us), &mut bus) {
            Some(Received::Transfer(t)) => {
                let (header, transfer_id) = (t.header, t.transfer_id);
                let Ok(req) = BeginFirmwareUpdateRequest::decode(t.payload) else {
                    return;
                };
                let resp = match &mut self.updater {
                    Some(u) => u.begin(header.source, &req),
                    None => BeginFirmwareUpdateResponse {
                        error: BeginFirmwareUpdateResponse::ERROR_INVALID_MODE,
                        optional_error_message: "updates unavailable".into(),
                    },
                };
                let mut buf = [0u8; <BeginFirmwareUpdateResponse as Payload>::MAX_SIZE];
                if let Some(n) = resp.encode(&mut buf) {
                    self.core.respond(
                        &header,
                        transfer_id,
                        BeginFirmwareUpdate::SIGNATURE,
                        &buf[..n],
                        &mut bus,
                    );
                }
            }
            Some(Received::Response { handle, transfer }) => {
                let (Some(u), Some(f)) = (&mut self.updater, self.in_flight) else {
                    return;
                };
                if f.handle != handle {
                    return;
                }
                self.in_flight = None;
                let source = transfer.header.source;
                if transfer.header.data_type_id == GetInfo::ID as u16 {
                    if let Ok(r) = <GetInfo as Service>::Response::decode(transfer.payload) {
                        u.on_info(source, f.transfer_id, &r, now_ms);
                    }
                } else if let Ok(r) = <Read as Service>::Response::decode(transfer.payload) {
                    u.on_read(source, f.transfer_id, &r, now_ms);
                }
            }
            None => {}
        }
        self.drain_events(now_us);
    }

    /// Node-table events: a NodeStatus from the update's server tells the confirmer the bus works.
    fn drain_events(&mut self, now_us: u64) {
        while let Some(e) = self.core.next_event() {
            match e {
                Event::Node {
                    id,
                    event: NodeEvent::Status,
                } => {
                    if let Some(u) = &mut self.updater {
                        u.heard_node_status(id, now_us / 1000);
                    }
                }
                Event::CallEnded { handle, .. } => {
                    if self.in_flight.is_some_and(|f| f.handle == handle) {
                        self.in_flight = None;
                    }
                }
                Event::Node { .. } => {}
            }
        }
    }

    /// Runs the node core (NodeStatus when due) and publishes `link`'s LinkStatus with each
    /// NodeStatus.
    pub fn tick(
        &mut self,
        now_us: u64,
        c: &Condition,
        link: impl FnOnce() -> LinkStatus,
        out: &mut dyn FnMut(Frame),
    ) {
        self.last_tick_us = now_us;
        self.report(now_us, c);
        let mut bus = Out(out);
        self.core.tick(ms(now_us), &mut bus);
        self.drain_events(now_us);
        if self.state() != State::Online
            || self
                .last_link_us
                .is_some_and(|t| now_us.saturating_sub(t) < STATUS_INTERVAL_US)
        {
            return;
        }
        self.last_link_us = Some(now_us);
        let mut buf = [0u8; <LinkStatus as Payload>::MAX_SIZE];
        if let Some(n) = link().encode(&mut buf) {
            self.core.broadcast(
                LinkStatus::ID,
                LinkStatus::SIGNATURE,
                &mut self.link_tid,
                priority::LOW,
                &buf[..n],
                &mut bus,
            );
        }
    }

    /// The update's next flash op, sending its requests through `out` on the way. `bus_off` and
    /// `tx_failed` (frames the controller failed to send since boot) tell the confirmer whether
    /// the bus works.
    pub fn poll_update(
        &mut self,
        now_us: u64,
        bus_off: bool,
        tx_failed: u32,
        out: &mut dyn FnMut(Frame),
    ) -> Option<FlashOp> {
        let online = self.state() == State::Online;
        let bus = Bus {
            online: online && !bus_off,
            tx_failed,
        };
        let mut request = None;
        let op = self
            .updater
            .as_mut()?
            .poll(now_us / 1000, bus, &mut |r| request = Some(r));
        if let Some(r) = request.filter(|_| online) {
            self.send_request(r, &mut Out(out));
        }
        op
    }

    /// Sends one of the update's requests as a call of one try: the [`Updater`] times out and
    /// retries on its own, and takes the response under the transfer ID it chose.
    fn send_request(&mut self, r: Request, bus: &mut Out<'_>) {
        if let Some(f) = self.in_flight.take() {
            self.core.cancel(f.handle);
            self.drain_events(self.last_tick_us);
        }
        let mut buf = [0u8; RX_CAPACITY];
        let (spec, transfer_id, n) = match r {
            Request::GetInfo {
                server,
                transfer_id,
                request,
            } => (
                CallSpec::to::<GetInfo>(server),
                transfer_id,
                request.encode(&mut buf),
            ),
            Request::Read {
                server,
                transfer_id,
                request,
            } => (
                CallSpec::to::<Read>(server),
                transfer_id,
                request.encode(&mut buf),
            ),
        };
        let Some(n) = n else { return };
        let spec = CallSpec {
            priority: priority::LOW,
            tries: 1,
            timeout_ms: pundercan::update::transfer::TIMEOUT_MS as u32,
            ..spec
        };
        if let Some(handle) = self.core.call(&spec, &buf[..n], bus) {
            self.in_flight = Some(InFlight {
                handle,
                transfer_id,
            });
        }
    }

    /// The flash op from [`Node::poll_update`] finished.
    pub fn flash_done(&mut self, ok: bool, now_us: u64) {
        if let Some(u) = &mut self.updater {
            u.done(ok, now_us / 1000);
        }
    }

    /// When [`Node::tick`] next has something to do.
    pub fn next_deadline(&self) -> u64 {
        match self.state() {
            // Listening, it sends nothing and keeps no table yet.
            State::Listening => self.started_us + LISTEN_US,
            State::Online => self.last_tick_us + TICK_US,
            State::IdConflict => u64::MAX,
        }
    }
}

fn ms(us: u64) -> u32 {
    (us / 1000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use pundercan::dronecan::frame::{Header, TransferKind};
    use pundercan::dronecan::rx::Reassembler as Rx;
    use pundercan::dronecan::signature_for;
    use pundercan::dronecan::tx::frames;
    use pundercan::dronecan::types::protocol::GetNodeInfo;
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
        // Online, the core is ticked often, for its node table and call timeouts.
        assert_eq!(n.next_deadline(), LISTEN_US + TICK_US);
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

    // --- Firmware updates ------------------------------------------------------------------------

    use crate::update::{self, Updater, testing};
    use pundercan::dronecan::types::Bytes;
    use pundercan::dronecan::types::file::{
        EntryType, Error as FileError, GetInfoRequest, GetInfoResponse, Path, ReadRequest,
        ReadResponse,
    };
    use pundercan::update::image::CHIP_ID_ESP32C3;

    const NEXT: u32 = 0x20_0000;

    fn updating_node() -> Node {
        let (u, _) = Updater::new(
            update::board(true),
            Some(update::slot(NEXT, 0x1F_0000)),
            None,
            0,
        );
        let mut n = Node::new(ME, identity(), 0).with_updater(u);
        n.tick(LISTEN_US, &Condition::default(), link, &mut |_| {});
        n
    }

    fn begin_request(to: u8) -> Vec<Frame> {
        let req = BeginFirmwareUpdateRequest {
            source_node_id: 0,
            image_file_remote_path: Path {
                path: "wcan.bin".into(),
            },
        };
        let mut buf = [0u8; 256];
        let n = req.encode(&mut buf).unwrap();
        let h = Header::request(priority::LOW, BeginFirmwareUpdate::ID, AMIDALA, to);
        frames(&h, 3, BeginFirmwareUpdate::SIGNATURE, &buf[..n])
            .map(|f| Frame::data(f.id, true, f.data()).unwrap())
            .collect()
    }

    fn begin(n: &mut Node, now: u64) -> Option<BeginFirmwareUpdateResponse> {
        let mut out = Vec::new();
        for f in begin_request(ME) {
            n.on_frame(&f, now, &Condition::default(), &mut |fr| out.push(fr));
        }
        let got = transfers(
            &out,
            &[(
                TransferKind::Response,
                BeginFirmwareUpdate::ID as u16,
                BeginFirmwareUpdate::SIGNATURE,
            )],
        );
        got.first()
            .map(|(_, p)| BeginFirmwareUpdateResponse::decode(p).unwrap())
    }

    /// Amidala as the file server: answers the node's requests from `image`.
    struct Server {
        rx: Rx<2, 256>,
        image: Vec<u8>,
    }

    impl Server {
        fn answer(&mut self, f: &Frame) -> Vec<Frame> {
            let cf = CanFrame::new(f.id(), f.payload()).unwrap();
            let sigs = [
                (GetInfo::ID as u16, GetInfo::SIGNATURE),
                (Read::ID as u16, Read::SIGNATURE),
            ];
            let Ok(Some(t)) = self
                .rx
                .accept(&cf, 0, |h| signature_for(h, TransferKind::Request, &sigs))
            else {
                return Vec::new();
            };
            let (h, tid) = (t.header, t.transfer_id);
            let mut buf = [0u8; 300];
            let (sig, n) = if h.data_type_id == GetInfo::ID as u16 {
                GetInfoRequest::decode(t.payload).unwrap();
                let r = GetInfoResponse {
                    size: self.image.len() as u64,
                    error: FileError::default(),
                    entry_type: EntryType {
                        flags: EntryType::FLAG_FILE | EntryType::FLAG_READABLE,
                    },
                };
                (GetInfo::SIGNATURE, r.encode(&mut buf).unwrap())
            } else {
                let req = ReadRequest::decode(t.payload).unwrap();
                let at = (req.offset as usize).min(self.image.len());
                let end = (at + 256).min(self.image.len());
                let r = ReadResponse {
                    error: FileError::default(),
                    data: Bytes::from_slice(&self.image[at..end]),
                };
                (Read::SIGNATURE, r.encode(&mut buf).unwrap())
            };
            assert_eq!((h.source, h.destination), (ME, AMIDALA));
            frames(&Header::response_to(&h), tid, sig, &buf[..n])
                .map(|f| Frame::data(f.id, true, f.data()).unwrap())
                .collect()
        }
    }

    /// The data type of each request in `frames`, once per transfer (its first frame has the
    /// tail byte's start bit).
    fn requests(frames: &[Frame]) -> Vec<u16> {
        frames
            .iter()
            .filter(|f| f.payload().last().is_some_and(|tail| tail & 0x80 != 0))
            .map(|f| Header::from_can_id(f.id()))
            .filter(|h| h.kind == TransferKind::Request)
            .map(|h| h.data_type_id)
            .collect()
    }

    #[test]
    fn an_unanswered_update_request_is_sent_again() {
        let mut n = updating_node();
        begin(&mut n, 2_000_000).unwrap();
        let first = collect(|o| {
            n.poll_update(2_001_000, false, 0, o);
        });
        assert_eq!(requests(&first), [GetInfo::ID as u16]);
        // No answer. Past the updater's timeout it asks again; the first call is cancelled or
        // has timed out in the core, whichever comes first.
        let mut now = 2_001_000;
        let mut again = Vec::new();
        while again.is_empty() && now < 4_000_000 {
            now += 20_000;
            n.tick(now, &Condition::default(), link, &mut |_| {});
            n.poll_update(now, false, 0, &mut |f| again.push(f));
        }
        assert_eq!(requests(&again), [GetInfo::ID as u16]);
        // The server answers the retry, and the update moves on to reading.
        let mut server = Server {
            rx: Rx::new(AMIDALA),
            image: vec![0; 300],
        };
        for f in &again {
            for r in server.answer(f) {
                n.on_frame(&r, now, &Condition::default(), &mut |_| {});
            }
        }
        let mut next = Vec::new();
        for _ in 0..4 {
            now += 1000;
            n.poll_update(now, false, 0, &mut |f| next.push(f));
            if !next.is_empty() {
                break;
            }
            n.flash_done(true, now); // the erase before the first read
        }
        assert_eq!(requests(&next), [Read::ID as u16]);
    }

    #[test]
    fn asks_the_nodes_it_hears_who_they_are() {
        // The node core keeps a table of the bus: a node it hears is asked GetNodeInfo, after
        // a delay that depends on our ID, so boards don't all ask at once.
        let mut n = online_node();
        let t = LISTEN_US + 10_000;
        n.on_frame(
            &node_status_from(AMIDALA, 30),
            t,
            &Condition::default(),
            &mut |_| {},
        );
        let mut sent = Vec::new();
        let mut now = t;
        while now < t + 3_000_000 && requests(&sent).is_empty() {
            now += TICK_US;
            n.tick(now, &Condition::default(), link, &mut |f| sent.push(f));
        }
        assert_eq!(requests(&sent), [GetNodeInfo::ID as u16]);
        let h = Header::from_can_id(
            sent.iter()
                .find(|f| Header::from_can_id(f.id()).kind == TransferKind::Request)
                .unwrap()
                .id(),
        );
        assert_eq!((h.source, h.destination), (ME, AMIDALA));
    }

    #[test]
    fn takes_a_firmware_update_over_can() {
        let mut n = updating_node();
        let ok = begin(&mut n, 2_000_000).unwrap();
        assert_eq!(ok.error, BeginFirmwareUpdateResponse::ERROR_OK);
        assert!(n.updater().unwrap().in_progress());

        // NodeStatus says so.
        let out = collect(|o| n.tick(2_500_000, &Condition::default(), link, o));
        let got = transfers(
            &out,
            &[(TransferKind::Message, NodeStatus::ID, NodeStatus::SIGNATURE)],
        );
        assert_eq!(
            NodeStatus::decode(&got[0].1).unwrap().mode,
            mode::SOFTWARE_UPDATE
        );

        let image = testing::image(CHIP_ID_ESP32C3, &app_descriptor((0, 3, 0), 7), 2000);
        let mut server = Server {
            rx: Rx::new(AMIDALA),
            image: image.clone(),
        };
        let mut slot = vec![0xFFu8; 0x2000];
        let mut now = 2_600_000;
        let restarted = loop {
            now += 1000;
            assert!(
                now < 10_000_000,
                "stalled: {:?}",
                n.updater().unwrap().failure()
            );
            let mut sent = Vec::new();
            let op = n.poll_update(now, false, 0, &mut |f| sent.push(f));
            for f in &sent {
                for answer in server.answer(f) {
                    n.on_frame(&answer, now, &Condition::default(), &mut |_| {});
                }
            }
            match op {
                None => continue,
                Some(FlashOp::Erase { address }) => {
                    let at = (address - NEXT) as usize;
                    slot[at..at + 0x1000].fill(0xFF);
                }
                Some(FlashOp::Write { address, data, len }) => {
                    let at = (address - NEXT) as usize;
                    slot[at..at + len].copy_from_slice(&data[..len]);
                }
                Some(FlashOp::Activate { marker }) => {
                    assert_eq!((marker.slot_address, marker.source_node), (NEXT, AMIDALA));
                }
                Some(FlashOp::Restart) => break true,
                Some(other) => panic!("unexpected {other:?}"),
            }
            n.flash_done(true, now);
        };
        assert!(restarted);
        assert_eq!(&slot[..image.len()], &image[..]);
    }

    #[test]
    fn refuses_an_update_it_cannot_take() {
        // No flash access: refused.
        let mut n = online_node();
        let r = begin(&mut n, 2_000_000).unwrap();
        assert_eq!(r.error, BeginFirmwareUpdateResponse::ERROR_INVALID_MODE);
        assert_eq!(r.optional_error_message.as_slice(), b"updates unavailable");
        assert_eq!(n.poll_update(2_000_000, false, 0, &mut |_| panic!()), None);
        n.flash_done(true, 2_000_000);
        assert!(n.updater().is_none());

        // Not answered while listening, nor when meant for another node.
        let (u, _) = Updater::new(update::board(true), None, None, 0);
        let mut quiet = Node::new(ME, identity(), 0).with_updater(u);
        assert_eq!(begin(&mut quiet, 1000), None);
        let mut n = updating_node();
        let mut out = Vec::new();
        for f in begin_request(43) {
            n.on_frame(&f, 2_000_000, &Condition::default(), &mut |fr| out.push(fr));
        }
        assert!(out.is_empty());
    }

    #[test]
    fn a_new_image_is_confirmed_by_hearing_its_server() {
        use pundercan::update::confirm::BootFacts;
        use pundercan::update::marker::Marker;
        let facts = BootFacts {
            pending: true,
            running_slot: 0x1_0000,
            marker: Some(Marker {
                slot_address: 0x1_0000,
                source_node: AMIDALA,
            }),
        };
        let (u, _) = Updater::new(update::board(true), None, Some(facts), 0);
        let mut n = Node::new(ME, identity(), 0).with_updater(u);
        let mut confirmed = None;
        for s in 1..=30u64 {
            let now = s * 1_000_000;
            n.tick(now, &Condition::default(), link, &mut |_| {});
            n.on_frame(
                &node_status_from(AMIDALA, s as u32),
                now,
                &Condition::default(),
                &mut |_| {},
            );
            if let Some(op) = n.poll_update(now, false, 0, &mut |_| {}) {
                confirmed = Some((op, s));
                break;
            }
        }
        let (op, s) = confirmed.expect("confirmed");
        assert_eq!(op, FlashOp::Confirm);
        assert!(s <= 13, "after {s} s");
    }
}
