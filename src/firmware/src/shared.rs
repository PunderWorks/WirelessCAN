//! State the tasks share: the gateway, the CAN status, and the signals that wake the transmit
//! paths. Every lock is a short critical section that never awaits.

use core::cell::RefCell;

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::Instant;
use wcan_core::console::WireStatus;
use wcan_core::gateway::Gateway;

type Shared<T> = Mutex<CriticalSectionRawMutex, RefCell<T>>;

/// The forwarding logic; `None` while the board is off the air (not set up yet).
static GATEWAY: Shared<Option<Gateway>> = Mutex::new(RefCell::new(None));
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

pub fn now_us() -> u64 {
    Instant::now().as_micros()
}

pub fn install_gateway(gateway: Gateway) {
    GATEWAY.lock(|g| *g.borrow_mut() = Some(gateway));
}

/// Runs `f` on the gateway, if the board is on the air.
pub fn with_gateway<R>(f: impl FnOnce(&mut Gateway) -> R) -> Option<R> {
    GATEWAY.lock(|g| g.borrow_mut().as_mut().map(f))
}

pub fn with_wire<R>(f: impl FnOnce(&mut WireStatus) -> R) -> R {
    WIRE.lock(|w| f(&mut w.borrow_mut()))
}
