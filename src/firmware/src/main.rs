//! WirelessCAN firmware, ESP32-C3.
//!
//! Brings up the peripherals and runs the tasks around `wcan_core::gateway::Gateway`:
//!
//! - [`can`]: the TWAI at the configured bit rate (CAN_TX IO6, CAN_RX IO7).
//! - [`radio`]: ESP-NOW on the configured channel, once the board is set up.
//! - [`console`]: the setup console on the USB-C port.
//! - [`storage`]: the settings in flash.
//!
//! Logs go to the module's USB-C (USB Serial/JTAG), shared with the console. Run it with
//! `cargo flash`.

#![no_std]
#![no_main]

mod can;
mod console;
mod radio;
mod shared;
mod storage;

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::flash::{Config as FlashConfig, Flash};
use esp_hal::rng::Rng;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::twai::{TwaiConfiguration, TwaiMode};
use esp_hal::usb::usb_serial_jtag::{Config as UsbConfig, UsbSerialJtag};
use log::{error, info, warn};
use wcan_core::build_info::{parse_commit, parse_u8};
use wcan_core::console::MacFmt;
use wcan_core::gateway::{self, Gateway};
use wcan_core::settings::Settings;

esp_bootloader_esp_idf::esp_app_desc!();

const VERSION: (u8, u8, u8) = (
    parse_u8(env!("CARGO_PKG_VERSION_MAJOR")),
    parse_u8(env!("CARGO_PKG_VERSION_MINOR")),
    parse_u8(env!("CARGO_PKG_VERSION_PATCH")),
);
const COMMIT: u32 = parse_commit(env!("WCAN_VCS_COMMIT"));

/// esp-radio's buffers. The forwarding logic itself never allocates.
const HEAP_BYTES: usize = 64 * 1024;

#[esp_hal::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    esp_alloc::heap_allocator!(size: HEAP_BYTES);
    let p = esp_hal::init(esp_hal::Config::default());
    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0);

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

    // Console.
    match UsbSerialJtag::new(p.USB_DEVICE, p.GPIO19, p.GPIO18, UsbConfig::default()) {
        Ok(usb) => {
            let (rx, _tx) = usb.into_async().split();
            spawner.spawn(console::run(rx, storage, settings, mac).unwrap());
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

    // The air.
    if let Some(network_id) = settings.network_id.filter(|_| settings.air_ready()) {
        let config = gateway::Config {
            network_id,
            boot_id: Rng::new().random() as u16,
            node_id: settings.node_id.unwrap_or(0),
            sw_version: (major, minor),
            batch_us: settings.batch_us,
        };
        match Gateway::new(config, settings.peers(), shared::now_us()) {
            Ok(g) => shared::install_gateway(g),
            Err(e) => error!("peer list: {e:?}"),
        }
        match radio::start(p.WIFI, &settings) {
            Some((tx, rx)) => {
                spawner.spawn(radio::receive(rx).unwrap());
                spawner.spawn(radio::transmit(tx).unwrap());
                info!(
                    "on the air: network 0x{network_id:08X}, channel {}, {} peer(s)",
                    settings.channel,
                    settings.peers().len()
                );
            }
            None => error!("off the air: ESP-NOW failed to start"),
        }
    } else {
        warn!("off the air: set network_id and at least one peer on the console (type help)");
    }

    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}
