//! Firmware updates over CAN (docs/firmware.md, "Firmware update"; PunderCAN docs/design.md,
//! "Firmware update"). The rules are `pundercan::update`: the transfer, the image and descriptor
//! checks, the marker, and confirming or rolling back after the restart. [`Updater`] holds them
//! for the board's node and hands the firmware only the flash work, one [`FlashOp`] at a time.
//!
//! WirelessCAN has no rules of its own about when an update may run: forwarding goes on while the
//! image downloads, and the restart costs the link about a second. An update over the air works
//! the same way, because the node's requests and the file server's answers cross like any frame.

use pundercan::dronecan::types::file::{
    BeginFirmwareUpdateRequest, BeginFirmwareUpdateResponse, GetInfoRequest, GetInfoResponse,
    ReadRequest, ReadResponse,
};
use pundercan::update::confirm::{Action, BootFacts, BusHealth, Confirmer, State};
use pundercan::update::image::CHIP_ID_ESP32C3;
use pundercan::update::marker::Marker;
use pundercan::update::transfer::{self, Conditions, Failure, Slot, Step, Update};

use crate::node::{HARDWARE, NAME};

/// Flash address of the update marker's sector: the third sector of `nvs` (0x9000..0xD000), clear
/// of the settings record in its first two.
pub const MARKER_ADDRESS: u32 = 0xB000;
/// The flash erase unit, for the marker's sector and the OTA slot an update writes.
pub const SECTOR_SIZE: u32 = 0x1000;
/// The most data one `file.Read` returns, and so one [`FlashOp::Write`].
pub const CHUNK: usize = ReadResponse::MAX_DATA;
/// How often the confirmer checks the bus.
const CONFIRM_TICK_MS: u64 = 1_000;

const _: () = assert!(MARKER_ADDRESS >= 0xB000 && MARKER_ADDRESS + SECTOR_SIZE <= 0xD000);

/// What an update checks a received image's descriptor against. `rollback`: the bootloader was
/// built with rollback.
pub const fn board(rollback: bool) -> transfer::Board {
    transfer::Board {
        chip_id: CHIP_ID_ESP32C3,
        name: NAME.as_bytes(),
        hw_major: HARDWARE.0,
        hw_minor: HARDWARE.1,
        rollback,
    }
}

/// The OTA slot an update writes, at `address` with `size` bytes, erased a sector at a time.
pub const fn slot(address: u32, size: u32) -> Slot {
    Slot {
        address,
        size,
        sector_size: SECTOR_SIZE,
    }
}

/// Flash work for the firmware. After each, it calls [`Updater::done`].
// A chunk travels in `Write` itself: there is no heap, and it's moved once per chunk.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlashOp {
    /// Erase the sector at `address` in the update slot.
    Erase { address: u32 },
    /// Write `data[..len]` at `address` in the update slot.
    Write {
        address: u32,
        data: [u8; CHUNK],
        len: usize,
    },
    /// Write `marker` to the marker sector, then select the update slot with OTA state New.
    Activate { marker: Marker },
    /// Restart into the new image.
    Restart,
    /// Clear the marker and mark the running image Valid.
    Confirm,
    /// Clear the marker, mark the running image Invalid and restart into the previous one.
    RollBack,
}

/// A request the node sends for the update.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request {
    GetInfo {
        server: u8,
        transfer_id: u8,
        request: GetInfoRequest,
    },
    Read {
        server: u8,
        transfer_id: u8,
        request: ReadRequest,
    },
}

/// The CAN side, for confirming a new image.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Bus {
    /// The node is online (sending NodeStatus) and the controller isn't bus-off.
    pub online: bool,
    /// Frames the controller has failed to send since boot.
    pub tx_failed: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Out {
    Erase,
    Write,
    Activate,
}

pub struct Updater {
    board: transfer::Board,
    /// The OTA slot not running; `None` without a two-slot partition table.
    slot: Option<Slot>,
    update: Option<Update>,
    confirmer: Option<Confirmer>,
    /// A received chunk waiting to be written.
    write: Option<FlashOp>,
    /// The flash op handed out and not done yet.
    out: Option<Out>,
    next_confirm_ms: u64,
    tx_failed: u32,
}

impl Updater {
    /// `facts`: what the OTA state and marker say about the running image, if they could be read.
    /// Returns the updater, and whether the firmware must clear a stale marker now.
    pub fn new(
        board: transfer::Board,
        slot: Option<Slot>,
        facts: Option<BootFacts>,
        now_ms: u64,
    ) -> (Self, bool) {
        let (confirmer, clear) = match facts.map(|f| Confirmer::begin(f, now_ms)) {
            Some((c, clear)) => (Some(c), clear),
            None => (None, false),
        };
        let updater = Self {
            board,
            slot,
            update: None,
            confirmer,
            write: None,
            out: None,
            next_confirm_ms: now_ms + CONFIRM_TICK_MS,
            tx_failed: 0,
        };
        (updater, clear)
    }

    /// Answers `BeginFirmwareUpdate` from `caller`.
    pub fn begin(
        &mut self,
        caller: u8,
        req: &BeginFirmwareUpdateRequest,
    ) -> BeginFirmwareUpdateResponse {
        // Until this image is confirmed, the other slot holds the image a rollback goes back to.
        if self.confirming() {
            return refuse(
                BeginFirmwareUpdateResponse::ERROR_INVALID_MODE,
                "image not confirmed yet",
            );
        }
        let Some(slot) = self.slot else {
            return refuse(BeginFirmwareUpdateResponse::ERROR_UNKNOWN, "no OTA slot");
        };
        let board = self.board;
        self.update
            .get_or_insert_with(|| Update::new(board, slot))
            .begin(caller, req, Conditions::READY)
    }

    /// A `file.GetInfo` response from `server`.
    pub fn on_info(&mut self, server: u8, transfer_id: u8, resp: &GetInfoResponse, now_ms: u64) {
        if let Some(u) = &mut self.update {
            u.on_info(server, transfer_id, resp, now_ms);
        }
    }

    /// A `file.Read` response from `server`. Its data becomes a [`FlashOp::Write`].
    pub fn on_read(&mut self, server: u8, transfer_id: u8, resp: &ReadResponse, now_ms: u64) {
        let Some(u) = &mut self.update else { return };
        if let Some(address) = u.on_read(server, transfer_id, resp, now_ms) {
            let src = resp.data.as_slice();
            let mut data = [0u8; CHUNK];
            data[..src.len()].copy_from_slice(src);
            self.write = Some(FlashOp::Write {
                address,
                data,
                len: src.len(),
            });
        }
    }

    /// A NodeStatus arrived from `node`: the confirmer waits to hear the file server.
    pub fn heard_node_status(&mut self, node: u8, now_ms: u64) {
        if let Some(c) = &mut self.confirmer {
            c.heard_node_status(node, now_ms);
        }
    }

    /// The next flash op, sending any requests due on the way. Nothing while one is out.
    pub fn poll(
        &mut self,
        now_ms: u64,
        bus: Bus,
        requests: &mut dyn FnMut(Request),
    ) -> Option<FlashOp> {
        if self.out.is_some() {
            return None;
        }
        if let Some(op) = self.confirm(now_ms, bus) {
            return Some(op);
        }
        if let Some(op) = self.write.take() {
            self.out = Some(Out::Write);
            return Some(op);
        }
        let u = self.update.as_mut()?;
        while let Some(step) = u.poll(Conditions::READY, now_ms) {
            match step {
                Step::GetInfo {
                    server,
                    transfer_id,
                    path,
                } => requests(Request::GetInfo {
                    server,
                    transfer_id,
                    request: GetInfoRequest { path },
                }),
                Step::Read {
                    server,
                    transfer_id,
                    offset,
                    path,
                } => requests(Request::Read {
                    server,
                    transfer_id,
                    request: ReadRequest { offset, path },
                }),
                Step::Erase { address } => {
                    self.out = Some(Out::Erase);
                    return Some(FlashOp::Erase { address });
                }
                Step::Finish { marker } => {
                    self.out = Some(Out::Activate);
                    return Some(FlashOp::Activate { marker });
                }
                Step::Restart => return Some(FlashOp::Restart),
            }
        }
        None
    }

    /// The flash op last handed out finished; `ok` false if the flash failed.
    pub fn done(&mut self, ok: bool, now_ms: u64) {
        let (Some(out), Some(u)) = (self.out.take(), self.update.as_mut()) else {
            return;
        };
        if !ok {
            u.flash_failed(now_ms);
        } else if out == Out::Activate {
            u.activated(now_ms);
        }
    }

    /// Ticks the confirmer once a second; an action ends it.
    fn confirm(&mut self, now_ms: u64, bus: Bus) -> Option<FlashOp> {
        if now_ms < self.next_confirm_ms {
            return None;
        }
        self.next_confirm_ms = now_ms + CONFIRM_TICK_MS;
        let health = BusHealth {
            online: bus.online,
            transmit_ok: bus.online && bus.tx_failed == self.tx_failed,
        };
        self.tx_failed = bus.tx_failed;
        // The board's own checks: none beyond the bus. A new image that breaks the radio can't
        // hear a file server across the air, so it rolls back.
        match self.confirmer.as_mut()?.tick(health, true, now_ms) {
            Action::Nothing => None,
            Action::Confirm => Some(FlashOp::Confirm),
            Action::RollBack => Some(FlashOp::RollBack),
        }
    }

    /// A new image is running and not confirmed yet.
    pub fn confirming(&self) -> bool {
        self.confirmer
            .as_ref()
            .is_some_and(|c| c.state() == State::Waiting)
    }

    pub fn in_progress(&self) -> bool {
        self.update.as_ref().is_some_and(Update::in_progress)
    }

    /// An update failed recently: NodeStatus shows WARNING.
    pub fn warning(&self, now_ms: u64) -> bool {
        self.update.as_ref().is_some_and(|u| u.warning(now_ms))
    }

    /// Image bytes received so far.
    pub fn received(&self) -> u32 {
        self.update.as_ref().map_or(0, Update::received)
    }

    pub fn failure(&self) -> Option<Failure> {
        self.update.as_ref().and_then(Update::failure)
    }
}

fn refuse(error: u8, message: &str) -> BeginFirmwareUpdateResponse {
    BeginFirmwareUpdateResponse {
        error,
        optional_error_message: message.into(),
    }
}

/// ESP images for the tests, laid out as espflash writes them.
#[cfg(test)]
pub(crate) mod testing {
    use pundercan::update::descriptor::AppDescriptor;
    use sha2::{Digest, Sha256};

    /// A hashed C3 image of about `len` bytes, carrying `descriptor`.
    pub fn image(chip: u16, descriptor: &AppDescriptor, len: usize) -> Vec<u8> {
        // SAFETY: AppDescriptor is repr(C), 80 bytes, with no padding (PunderCAN asserts it).
        let desc: [u8; 80] = unsafe { core::mem::transmute(*descriptor) };
        let mut seg = desc.to_vec();
        let mut i = 0u32;
        while seg.len() < len {
            seg.push((i.wrapping_mul(2_654_435_761) >> 24) as u8);
            i += 1;
        }
        let mut img = vec![0xE9, 1, 2, 0x20];
        img.extend_from_slice(&0x4080_0000u32.to_le_bytes());
        img.extend_from_slice(&[0xEE, 0, 0, 0]);
        img.extend_from_slice(&chip.to_le_bytes());
        img.extend_from_slice(&[0; 9]);
        img.push(1); // hash appended
        img.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        img.extend_from_slice(&(seg.len() as u32).to_le_bytes());
        img.extend_from_slice(&seg);
        let checksum = seg.iter().fold(0xEF, |c, &b| c ^ b);
        while img.len() % 16 != 15 {
            img.push(0);
        }
        img.push(checksum);
        let digest = Sha256::digest(&img);
        img.extend_from_slice(digest.as_slice());
        img
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::app_descriptor;
    use pundercan::dronecan::types::file::{EntryType, Error as FileError, Path};
    use pundercan::update::image::CHIP_ID_ESP32C5;
    use pundercan::update::transfer::WARNING_MS;

    const SERVER: u8 = 10;
    const RUNNING: u32 = 0x1_0000;
    const NEXT: u32 = 0x20_0000;
    const SIZE: u32 = 0x1F_0000;
    const BUS_OK: Bus = Bus {
        online: true,
        tx_failed: 0,
    };

    fn updater() -> Updater {
        Updater::new(board(true), Some(slot(NEXT, SIZE)), None, 0).0
    }

    fn req() -> BeginFirmwareUpdateRequest {
        BeginFirmwareUpdateRequest {
            source_node_id: 0,
            image_file_remote_path: Path {
                path: "wcan.bin".into(),
            },
        }
    }

    fn ok() -> BeginFirmwareUpdateResponse {
        refuse(BeginFirmwareUpdateResponse::ERROR_OK, "")
    }

    /// Plays the file server and the flash until the updater asks to restart, or nothing happens
    /// for a second. Returns the slot's contents, the marker, and whether it got to the restart.
    fn run(u: &mut Updater, image: &[u8], fail_erase: bool) -> (Vec<u8>, Option<Marker>, bool) {
        let mut flash = vec![0u8; SIZE as usize];
        let mut marker = None;
        let mut idle = 0;
        let mut now = 0;
        while idle < 1000 {
            now += 1;
            let mut sent = Vec::new();
            let op = u.poll(now, BUS_OK, &mut |r| sent.push(r));
            for r in &sent {
                match *r {
                    Request::GetInfo {
                        server,
                        transfer_id,
                        ..
                    } => u.on_info(
                        server,
                        transfer_id,
                        &GetInfoResponse {
                            size: image.len() as u64,
                            error: FileError::default(),
                            entry_type: EntryType {
                                flags: EntryType::FLAG_FILE | EntryType::FLAG_READABLE,
                            },
                        },
                        now,
                    ),
                    Request::Read {
                        server,
                        transfer_id,
                        request,
                    } => {
                        let at = (request.offset as usize).min(image.len());
                        let end = (at + CHUNK).min(image.len());
                        let resp = ReadResponse {
                            error: FileError::default(),
                            data: pundercan::dronecan::types::Bytes::from_slice(&image[at..end]),
                        };
                        u.on_read(server, transfer_id, &resp, now);
                    }
                }
            }
            let Some(op) = op else {
                idle += usize::from(sent.is_empty());
                continue;
            };
            idle = 0;
            if op != FlashOp::Restart {
                assert_eq!(u.poll(now, BUS_OK, &mut |_| {}), None, "one op at a time");
            }
            let ok = match op {
                FlashOp::Erase { address } => {
                    let at = (address - NEXT) as usize;
                    flash[at..at + SECTOR_SIZE as usize].fill(0xFF);
                    !fail_erase
                }
                FlashOp::Write { address, data, len } => {
                    let at = (address - NEXT) as usize;
                    flash[at..at + len].copy_from_slice(&data[..len]);
                    true
                }
                FlashOp::Activate { marker: m } => {
                    marker = Some(m);
                    true
                }
                FlashOp::Restart => return (flash, marker, true),
                other => panic!("unexpected {other:?}"),
            };
            u.done(ok, now);
        }
        (flash, marker, false)
    }

    #[test]
    fn describes_this_board() {
        let b = board(true);
        assert_eq!(b.chip_id, CHIP_ID_ESP32C3);
        assert_eq!(b.name, NAME.as_bytes());
        assert_eq!((b.hw_major, b.hw_minor), HARDWARE);
        assert_eq!(slot(NEXT, SIZE).sector_size, SECTOR_SIZE);
    }

    #[test]
    fn downloads_checks_and_activates_an_image() {
        let mut u = updater();
        assert_eq!(u.begin(SERVER, &req()), ok());
        assert!(u.in_progress());
        let image = testing::image(CHIP_ID_ESP32C3, &app_descriptor((0, 3, 0), 1), 3000);
        let (flash, marker, restarted) = run(&mut u, &image, false);
        assert!(restarted, "failed: {:?}", u.failure());
        assert_eq!(&flash[..image.len()], &image[..]);
        assert_eq!(
            marker,
            Some(Marker {
                slot_address: NEXT,
                source_node: SERVER
            })
        );
    }

    #[test]
    fn rejects_an_image_for_another_chip() {
        let mut u = updater();
        u.begin(SERVER, &req());
        let image = testing::image(CHIP_ID_ESP32C5, &app_descriptor((0, 3, 0), 1), 1000);
        let (_, marker, restarted) = run(&mut u, &image, false);
        assert!(!restarted);
        assert_eq!(marker, None);
        assert!(u.failure().is_some());
        assert!(!u.in_progress());
    }

    #[test]
    fn a_flash_failure_ends_the_update_with_a_warning() {
        let mut u = updater();
        u.begin(SERVER, &req());
        let image = testing::image(CHIP_ID_ESP32C3, &app_descriptor((0, 3, 0), 1), 1000);
        let (_, _, restarted) = run(&mut u, &image, true);
        assert!(!restarted);
        assert_eq!(u.failure(), Some(Failure::Flash));
        assert!(u.warning(2000));
        assert!(!u.warning(2000 + WARNING_MS + 1000));
        // A done with nothing out changes nothing.
        u.done(false, 5000);
    }

    #[test]
    fn refuses_without_a_slot_or_rollback() {
        let (mut u, _) = Updater::new(board(true), None, None, 0);
        let r = u.begin(SERVER, &req());
        assert_eq!(r.error, BeginFirmwareUpdateResponse::ERROR_UNKNOWN);
        assert_eq!(r.optional_error_message.as_slice(), b"no OTA slot");
        assert_eq!(u.poll(0, BUS_OK, &mut |_| panic!()), None);

        let (mut u, _) = Updater::new(board(false), Some(slot(NEXT, SIZE)), None, 0);
        let r = u.begin(SERVER, &req());
        assert_eq!(r.error, BeginFirmwareUpdateResponse::ERROR_INVALID_MODE);
        assert!(!u.in_progress());
    }

    fn pending() -> BootFacts {
        BootFacts {
            pending: true,
            running_slot: RUNNING,
            marker: Some(Marker {
                slot_address: RUNNING,
                source_node: SERVER,
            }),
        }
    }

    /// Ticks once a second until an action, hearing the server while `hear` says so.
    fn confirm_until(
        u: &mut Updater,
        bus: impl Fn(u64) -> Bus,
        hear: impl Fn(u64) -> bool,
    ) -> (FlashOp, u64) {
        for s in 1..=120 {
            let now = s * 1000;
            if hear(now) {
                u.heard_node_status(SERVER, now);
            }
            if let Some(op) = u.poll(now, bus(now), &mut |_| {}) {
                return (op, now);
            }
        }
        panic!("no action");
    }

    #[test]
    fn confirms_an_image_once_the_bus_works() {
        let (mut u, clear) = Updater::new(board(true), Some(slot(NEXT, SIZE)), Some(pending()), 0);
        assert!(!clear);
        assert!(u.confirming());
        // No update while the old image is still the fallback.
        let r = u.begin(SERVER, &req());
        assert_eq!(r.error, BeginFirmwareUpdateResponse::ERROR_INVALID_MODE);
        let (op, at) = confirm_until(&mut u, |_| BUS_OK, |_| true);
        assert_eq!(op, FlashOp::Confirm);
        assert!(at <= 12_000, "confirmed at {at}");
        assert!(!u.confirming());
        assert_eq!(u.begin(SERVER, &req()), ok());
    }

    #[test]
    fn rolls_back_when_the_server_is_never_heard() {
        let (mut u, _) = Updater::new(board(true), Some(slot(NEXT, SIZE)), Some(pending()), 0);
        let (op, at) = confirm_until(&mut u, |_| BUS_OK, |_| false);
        assert_eq!(op, FlashOp::RollBack);
        assert!((60_000..=61_000).contains(&at), "rolled back at {at}");
    }

    #[test]
    fn transmit_failures_hold_the_confirmation() {
        let (mut u, _) = Updater::new(board(true), Some(slot(NEXT, SIZE)), Some(pending()), 0);
        // A frame fails every second: transmit never counts as working.
        let failing = |now: u64| Bus {
            online: true,
            tx_failed: (now / 1000) as u32,
        };
        let (op, _) = confirm_until(&mut u, failing, |_| true);
        assert_eq!(op, FlashOp::RollBack);
    }

    #[test]
    fn a_stale_marker_is_cleared() {
        let facts = BootFacts {
            pending: false,
            ..pending()
        };
        let (u, clear) = Updater::new(board(true), Some(slot(NEXT, SIZE)), Some(facts), 0);
        assert!(clear);
        assert!(!u.confirming());
    }
}
