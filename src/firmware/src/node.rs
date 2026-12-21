//! Runs the board's own node: NodeStatus and LinkStatus once a second, and a firmware update's
//! flash work. Its answers to GetNodeInfo and BeginFirmwareUpdate are made where frames arrive, in
//! the CAN and radio tasks; the rules for all of it are `wcan_core::node` and `wcan_core::update`.

use embassy_futures::select::select;
use embassy_time::{Duration, Instant, Timer};
use log::{error, info, warn};
use wcan_core::update::FlashOp;

use crate::shared::{AIR_READY, NODE_READY, STORAGE, WIRE_READY, now_us, with_board, with_wire};
use crate::storage::{Error, Storage};

/// The longest sleep: the node's deadlines are a second apart, but an off-the-air board also
/// discards what the gateway would send on these ticks.
const IDLE_US: u64 = 100_000;
/// While an update runs, how often it steps without a frame arriving (its timeouts are 500 ms).
const UPDATE_STEP_US: u64 = 20_000;

#[embassy_executor::task]
pub async fn run() {
    loop {
        let now = now_us();
        let wire = with_wire(|w| *w);
        let (deadline, busy) = with_board(|b| {
            b.tick(now, wire.bus_off);
            let busy = b
                .node()
                .and_then(|n| n.updater())
                .is_some_and(|u| u.in_progress() || u.confirming());
            (b.node().map_or(u64::MAX, |n| n.next_deadline()), busy)
        })
        .unwrap_or((u64::MAX, false));
        flash_work(wire.tx_failed).await;
        WIRE_READY.signal(());
        AIR_READY.signal(());
        let step = if busy { UPDATE_STEP_US } else { IDLE_US };
        let wake = Timer::at(Instant::from_micros(deadline.min(now + step)));
        select(wake, NODE_READY.wait()).await;
    }
}

/// Carries out every flash op the update has for now.
async fn flash_work(tx_failed: u32) {
    while let Some(op) = with_board(|b| b.poll_update(now_us(), tx_failed)).flatten() {
        WIRE_READY.signal(());
        AIR_READY.signal(());
        let ok = match op {
            FlashOp::Erase { address } => flash(|s| s.erase_slot(address)).await,
            FlashOp::Write { address, data, len } => {
                flash(|s| s.write_slot(address, &data[..len])).await
            }
            FlashOp::Activate { marker } => {
                info!("firmware image received and checked; switching to it");
                flash(|s| s.activate(&marker)).await
            }
            FlashOp::Restart => restart(Duration::from_millis(0)).await,
            FlashOp::Confirm => {
                let ok = flash(|s| {
                    s.clear_marker()?;
                    s.set_running_valid(true)
                })
                .await;
                if ok {
                    info!("new image confirmed");
                } else {
                    error!("can't confirm the new image; it rolls back at the next reset");
                }
                ok
            }
            FlashOp::RollBack => {
                error!("new image not confirmed in time; rolling back");
                flash(|s| {
                    s.clear_marker()?;
                    s.set_running_valid(false)
                })
                .await;
                // Restarting even if the state write failed: still pending, the bootloader
                // abandons it.
                restart(Duration::from_millis(20)).await
            }
        };
        if !ok {
            warn!("firmware update: flash operation failed");
        }
        with_board(|b| b.flash_done(ok, now_us()));
    }
}

/// Runs `f` on the flash; false if there is no flash or `f` failed.
async fn flash<T>(f: impl FnOnce(&mut Storage) -> Result<T, Error>) -> bool {
    match STORAGE.lock().await.as_mut().map(f) {
        Some(Ok(_)) => true,
        Some(Err(e)) => {
            error!("update flash access failed: {e:?}");
            false
        }
        None => false,
    }
}

/// Restarts after `delay`, letting queued frames go out first.
async fn restart(delay: Duration) -> bool {
    Timer::after(delay).await;
    esp_hal::system::software_reset()
}
