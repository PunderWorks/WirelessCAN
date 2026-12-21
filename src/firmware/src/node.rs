//! Ticks the board's own node, which publishes NodeStatus and LinkStatus once a second. Its
//! answers to GetNodeInfo are made where frames arrive, in the CAN and radio tasks.

use embassy_time::{Instant, Timer};

use crate::shared::{AIR_READY, WIRE_READY, now_us, with_board, with_wire};

/// The longest sleep: the node's deadlines are a second apart, but an off-the-air board also
/// discards what the gateway would send on these ticks.
const IDLE_US: u64 = 100_000;

#[embassy_executor::task]
pub async fn run() {
    loop {
        let now = now_us();
        let bus_off = with_wire(|w| w.bus_off);
        let deadline = with_board(|b| {
            b.tick(now, bus_off);
            b.node().map_or(u64::MAX, |n| n.next_deadline())
        })
        .unwrap_or(u64::MAX);
        WIRE_READY.signal(());
        AIR_READY.signal(());
        Timer::at(Instant::from_micros(deadline.min(now + IDLE_US))).await;
    }
}
