//! WirelessCAN firmware, ESP32-C3.
//!
//! Brings up the peripherals and runs the tasks around `wcan_core::board::Board` (the gateway and
//! the board's own DroneCAN node):
//!
//! - [`can`]: the TWAI at the configured bit rate (CAN_TX IO6, CAN_RX IO7).
//! - [`radio`]: ESP-NOW on the configured channel, once the board is set up.
//! - [`node`]: the node's NodeStatus and LinkStatus, and firmware updates over CAN, when it has a
//!   node ID.
//! - [`console`]: the setup console on the USB-C port.
//! - [`storage`]: the settings, the OTA slots and the update marker in flash.
//!
//! Logs go to the module's USB-C (USB Serial/JTAG), shared with the console. Run it with
//! `cargo flash`.

#![no_std]
#![no_main]

mod can;
mod console;
mod node;
mod radio;
mod shared;
mod storage;

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::flash::{Config as FlashConfig, Flash};
use esp_hal::rng::{Trng, TrngSource};
use esp_hal::timer::timg::TimerGroup;
use esp_hal::twai::{TwaiConfiguration, TwaiMode};
use esp_hal::usb::usb_serial_jtag::{Config as UsbConfig, UsbSerialJtag};
use log::{error, info, warn};
use pundercan::update::descriptor::AppDescriptor;
use wcan_core::board::Board;
use wcan_core::build_info::{parse_commit, parse_u8};
use wcan_core::console::MacFmt;
use wcan_core::gateway::{self, Gateway};
use wcan_core::node::{self as can_node, HARDWARE, Identity, Node};
use wcan_core::settings::Settings;
use wcan_core::update::{self, Updater};

esp_bootloader_esp_idf::esp_app_desc!();

/// The PunderWorks app descriptor (PunderCAN docs/design.md, "Firmware update"): what an updater
/// matches this image by. `.flash.appdesc.*` follows ESP-IDF's 256-byte descriptor, so it lands at
/// image offset 0x120. GetNodeInfo reports from it.
#[used]
#[unsafe(link_section = ".flash.appdesc.punderworks")]
pub static DESCRIPTOR: AppDescriptor = can_node::app_descriptor(VERSION, COMMIT);

const VERSION: (u8, u8, u8) = (
    parse_u8(env!("CARGO_PKG_VERSION_MAJOR")),
    parse_u8(env!("CARGO_PKG_VERSION_MINOR")),
    parse_u8(env!("CARGO_PKG_VERSION_PATCH")),
);
const COMMIT: u32 = parse_commit(env!("WCAN_VCS_COMMIT"));
/// The bootloader was built with rollback (`build.rs`); without it, updates are refused.
const ROLLBACK: bool = matches!(env!("WCAN_ROLLBACK").as_bytes(), b"true");

/// esp-radio's buffers. The forwarding logic itself never allocates.
const HEAP_BYTES: usize = 64 * 1024;

#[esp_hal::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    esp_alloc::heap_allocator!(size: HEAP_BYTES);
    let p = esp_hal::init(esp_hal::Config::default());
    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0);
    // True random numbers (the boot ID, `set key new`) need an entropy source: the ADC until the
    // radio starts, which is one itself.
    let trng = TrngSource::new(p.RNG, p.ADC1);

    let (major, minor, patch) = VERSION;
    let mac: [u8; 6] = esp_hal::efuse::base_mac_address()
        .as_bytes()
        .try_into()
        .expect("6-byte MAC");
    info!(
        "WirelessCAN {major}.{minor}.{patch} ({COMMIT:08x}), MAC {}, reset: {:?}",
        MacFmt(&mac),
        esp_hal::system::reset_reason()
    );

    // Settings.
    let mut storage = Flash::new(p.FLASH, FlashConfig::default())
        .inspect_err(|e| error!("flash unavailable: {e:?}"))
        .ok()
        .and_then(|flash| {
            storage::Storage::new(flash)
                .inspect_err(|e| error!("settings storage unavailable: {e:?}"))
                .ok()
        });
    let settings = match storage.as_mut().map(|s| s.load()) {
        Some(Ok(loaded)) => {
            if !loaded.stored {
                info!("no saved settings: using the defaults");
            }
            loaded.settings
        }
        Some(Err(e)) => {
            error!("settings unreadable: {e:?}");
            Settings::default()
        }
        None => Settings::default(),
    };

    // Firmware updates: the slot an update would write, and whether the running image is new.
    let now_ms = shared::now_us() / 1000;
    let (slot, facts) = match storage.as_mut() {
        Some(s) => (
            s.next_slot()
                .inspect_err(|e| warn!("no OTA slot, so no updates over CAN: {e:?}"))
                .ok(),
            s.boot_facts()
                .inspect_err(|e| warn!("can't read the OTA state: {e:?}"))
                .ok(),
        ),
        None => (None, None),
    };
    let (updater, clear) = Updater::new(update::board(ROLLBACK), slot, facts, now_ms);
    if clear && let Some(Err(e)) = storage.as_mut().map(|s| s.clear_marker()) {
        warn!("can't clear a stale update marker: {e:?}");
    }
    let pending = updater.confirming();
    if pending {
        info!("new image: confirming once it has worked on the bus");
    }
    *shared::STORAGE.lock().await = storage;

    // Console.
    match UsbSerialJtag::new(p.USB_DEVICE, p.GPIO19, p.GPIO18, UsbConfig::default()) {
        Ok(usb) => {
            let (rx, _tx) = usb.into_async().split();
            spawner.spawn(console::run(rx, settings, mac).unwrap());
        }
        Err(e) => error!("USB console unavailable: {e:?}"),
    }

    // CAN.
    let twai = TwaiConfiguration::new(
        p.TWAI0,
        p.GPIO7,
        p.GPIO6,
        can::baud_rate(settings.bitrate),
        TwaiMode::Normal,
    )
    .into_async()
    .start();
    spawner.spawn(can::run(twai).unwrap());
    info!("CAN at {} bit/s", settings.bitrate.bits_per_second());

    // The board: the gateway, on the air once set up, and the node if it has an ID.
    let now = shared::now_us();
    let network_id = settings.network_id.filter(|_| settings.air_ready());
    let config = gateway::Config {
        network_id: network_id.unwrap_or(0),
        key: settings.key.unwrap_or_default(),
        boot_id: boot_id(),
        node_id: settings.node_id.unwrap_or(0),
        sw_version: (major, minor),
        batch_us: settings.batch_us,
    };
    let gateway = Gateway::new(config, now);
    let node = settings.node_id.map(|id| {
        let mut unique_id = [0u8; 16];
        unique_id[..6].copy_from_slice(&mac);
        let identity = Identity {
            descriptor: DESCRIPTOR,
            hardware: HARDWARE,
            unique_id,
        };
        info!("DroneCAN node {id}");
        Node::new(id, identity, now).with_updater(updater)
    });
    if node.is_none() {
        warn!("no DroneCAN node: set node_id on the console for NodeStatus and LinkStatus");
        // Only a node takes updates, so an image pending without one has nothing to wait for.
        if pending {
            let mut storage = shared::STORAGE.lock().await;
            if let Some(Err(e)) = storage.as_mut().map(|s| {
                s.clear_marker()?;
                s.set_running_valid(true)
            }) {
                error!("can't confirm the running image: {e:?}");
            }
        }
    }

    // The air. The board goes in before any task that uses it starts.
    let radio = if network_id.is_some() {
        // The ADC source and Wi-Fi don't share the SAR ADC.
        drop(trng);
        radio::start(p.WIFI, &settings)
    } else {
        // Off the air, it stays on for `set key new`.
        core::mem::forget(trng);
        None
    };
    let channel = if radio.is_some() { settings.channel } else { 0 };
    shared::install_board(Board::new(gateway, node, channel));
    match (network_id, radio) {
        (Some(network_id), Some((manager, tx, rx))) => {
            spawner.spawn(radio::receive(rx).unwrap());
            spawner.spawn(radio::transmit(manager, tx, settings.phy_rate).unwrap());
            info!("on the air: network 0x{network_id:08X}, channel {channel}");
        }
        (Some(_), None) => error!("off the air: ESP-NOW failed to start"),
        (None, _) => {
            warn!("off the air: set network_id and key on the console (type help)")
        }
    }
    spawner.spawn(node::run().unwrap());

    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

/// A random, nonzero boot ID: peers bind what they send this boot to it. Needs the true random
/// source running.
fn boot_id() -> u32 {
    let rng = Trng::try_new().expect("the ADC entropy source is running");
    loop {
        let id = rng.random();
        if id != 0 {
            return id;
        }
    }
}
