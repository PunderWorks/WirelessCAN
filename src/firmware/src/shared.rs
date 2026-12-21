//! State the tasks share: the board (gateway and node), the CAN status, the flash, and the
//! signals that wake the transmit paths and the node. Every board and wire lock is a short
//! critical section that never awaits; the flash is behind an async mutex, since erasing takes
//! tens of milliseconds.

use core::cell::RefCell;

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex as AsyncMutex;
use embassy_sync::signal::Signal;
use embassy_time::Instant;
use wcan_core::board::Board;
use wcan_core::console::WireStatus;

use crate::storage::Storage;

type Shared<T> = Mutex<CriticalSectionRawMutex, RefCell<T>>;

/// The forwarding logic and the board's node; `None` only until `main` installs it.
static BOARD: Shared<Option<Board>> = Mutex::new(RefCell::new(None));
static WIRE: Shared<WireStatus> = Mutex::new(RefCell::new(WireStatus {
    frames_rx: 0,
    frames_tx: 0,
    tx_failed: 0,
    rx_error_count: 0,
    tx_error_count: 0,
    bus_off: false,
}));

/// Frames are waiting for the wire.
pub static WIRE_READY: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// Something for the air was queued, so its deadline may be sooner.
pub static AIR_READY: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// A frame reached the node: a firmware update may have a chunk to write or a request to send.
pub static NODE_READY: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// The settings record and the OTA slots; `None` without usable flash.
pub static STORAGE: AsyncMutex<CriticalSectionRawMutex, Option<Storage>> = AsyncMutex::new(None);

pub fn now_us() -> u64 {
    Instant::now().as_micros()
}

pub fn install_board(board: Board) {
    BOARD.lock(|b| *b.borrow_mut() = Some(board));
}

/// Runs `f` on the board, once it's installed.
pub fn with_board<R>(f: impl FnOnce(&mut Board) -> R) -> Option<R> {
    BOARD.lock(|b| b.borrow_mut().as_mut().map(f))
}

pub fn with_wire<R>(f: impl FnOnce(&mut WireStatus) -> R) -> R {
    WIRE.lock(|w| f(&mut w.borrow_mut()))
}
