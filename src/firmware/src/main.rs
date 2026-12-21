//! WirelessCAN firmware, ESP32-C3.
//!
//! The skeleton: it boots, logs what it is, and logs a heartbeat. CAN, ESP-NOW and the console
//! come in later PRs (docs/firmware.md, "PRs").
//!
//! Logs go to the module's USB-C (USB Serial/JTAG). Run it with `cargo flash`.

#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_backtrace as _;
use esp_hal::timer::timg::TimerGroup;
use log::info;
use wcan_core::build_info::{parse_commit, parse_u8};

esp_bootloader_esp_idf::esp_app_desc!();

const VERSION: (u8, u8, u8) = (
    parse_u8(env!("CARGO_PKG_VERSION_MAJOR")),
    parse_u8(env!("CARGO_PKG_VERSION_MINOR")),
    parse_u8(env!("CARGO_PKG_VERSION_PATCH")),
);
const COMMIT: u32 = parse_commit(env!("WCAN_VCS_COMMIT"));

/// How often the heartbeat line is logged.
const HEARTBEAT: Duration = Duration::from_secs(10);

#[esp_hal::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    let p = esp_hal::init(esp_hal::Config::default());
    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0);

    let (major, minor, patch) = VERSION;
    info!(
        "WirelessCAN {major}.{minor}.{patch} ({COMMIT:08x}), reset: {:?}",
        esp_hal::system::reset_reason()
    );

    spawner.spawn(heartbeat().unwrap());
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

#[embassy_executor::task]
async fn heartbeat() {
    loop {
        Timer::after(HEARTBEAT).await;
        info!("up {} s", Instant::now().as_secs());
    }
}
