//! The TWAI (CAN) adapter: frames from the bus go to the gateway, and the gateway's frames go on
//! the bus one at a time, so its priority order holds.
//!
//! One task owns the controller. Receiving and transmitting run side by side until the controller
//! goes bus-off; then both stop, the controller recovers (128 × 11 recessive bits), and they start
//! again.

use embassy_futures::select::select;
use embassy_time::{Duration, Timer};
use esp_hal::Async;
use esp_hal::twai::{
    BaudRate, EspTwaiError, EspTwaiFrame, ExtendedId, Id, StandardId, TimingConfig, Twai, TwaiRx,
    TwaiTx,
};
use log::{info, warn};
use pundercan::dronecan::bit_timing::{ESP32_TWAI_1M, ESP32_TWAI_500K, TwaiTiming};
use wcan_core::frame::Frame;
use wcan_core::settings::Bitrate;

use crate::shared::{AIR_READY, NODE_READY, WIRE_READY, now_us, with_board, with_wire};

/// PunderCAN's TWAI timing (80 % sample point) for the configured bit rate.
pub fn baud_rate(bitrate: Bitrate) -> BaudRate {
    let t: TwaiTiming = match bitrate {
        Bitrate::M1 => ESP32_TWAI_1M,
        Bitrate::K500 => ESP32_TWAI_500K,
    };
    BaudRate::Custom(TimingConfig {
        baud_rate_prescaler: t.baud_rate_prescaler,
        sync_jump_width: t.sync_jump_width,
        tseg_1: t.tseg_1,
        tseg_2: t.tseg_2,
        triple_sample: false,
    })
}

fn from_twai(f: &EspTwaiFrame) -> Option<Frame> {
    let (id, extended) = match f.identifier() {
        Id::Standard(id) => (id.as_raw() as u32, false),
        Id::Extended(id) => (id.as_raw(), true),
    };
    if f.is_remote_request() {
        Frame::remote(id, extended, f.data_length_code() as u8)
    } else {
        Frame::data(id, extended, f.data())
    }
}

fn to_twai(f: &Frame) -> Option<EspTwaiFrame> {
    let id: Id = if f.is_extended() {
        ExtendedId::new(f.id())?.into()
    } else {
        StandardId::new(f.id() as u16)?.into()
    };
    if f.is_remote() {
        EspTwaiFrame::new_remote(id, f.dlc() as usize)
    } else {
        EspTwaiFrame::new(id, f.payload())
    }
}

#[embassy_executor::task]
pub async fn run(mut twai: Twai<'static, Async>) {
    loop {
        {
            let (rx, tx) = twai.split_mut();
            select(receive(rx), transmit(tx)).await;
        }
        warn!("CAN bus-off: recovering");
        with_wire(|w| w.bus_off = true);
        twai.initiate_recovery();
        while twai.is_bus_off() {
            Timer::after(Duration::from_millis(10)).await;
        }
        with_wire(|w| w.bus_off = false);
        info!("CAN recovered");
    }
}

async fn receive(rx: &mut TwaiRx<'static, Async>) {
    loop {
        match rx.receive_async().await {
            Ok(f) => {
                let Some(frame) = from_twai(&f) else { continue };
                with_wire(|w| w.frames_rx = w.frames_rx.wrapping_add(1));
                with_board(|b| b.on_wire_frame(frame, now_us()));
                // The frame goes to the air, and the node's answer to a request also to the wire.
                AIR_READY.signal(());
                WIRE_READY.signal(());
                NODE_READY.signal(());
            }
            Err(e) => warn!("CAN receive: {e:?}"),
        }
    }
}

/// Returns only when the controller goes bus-off.
async fn transmit(tx: &mut TwaiTx<'static, Async>) {
    loop {
        let frame = loop {
            if let Some(f) = with_board(|b| b.gateway_mut().next_wire_frame(now_us())).flatten() {
                break f;
            }
            WIRE_READY.wait().await;
        };
        let Some(f) = to_twai(&frame) else { continue };
        match tx.transmit_async(&f).await {
            Ok(()) => with_wire(|w| w.frames_tx = w.frames_tx.wrapping_add(1)),
            Err(EspTwaiError::BusOff) => {
                with_wire(|w| w.tx_failed = w.tx_failed.wrapping_add(1));
                return;
            }
            Err(e) => {
                with_wire(|w| w.tx_failed = w.tx_failed.wrapping_add(1));
                warn!("CAN transmit: {e:?}");
            }
        }
    }
}
