//! The USB console: reads lines from the USB Serial/JTAG port and runs them through
//! `wcan_core::console`. Output goes through esp-println, which shares the port with the log.

use core::fmt::{self, Write};

use esp_hal::Async;
use esp_hal::rng::{Rng, Trng};
use esp_hal::usb::usb_serial_jtag::UsbSerialJtagRx;
use esp_println::print;
use wcan_core::console::{Action, Console, Context, LineBuffer, write_stats};
use wcan_core::settings::Settings;

use crate::shared::{STORAGE, now_us, with_board, with_wire};

struct Out;

impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        print!("{s}");
        Ok(())
    }
}

#[embassy_executor::task]
pub async fn run(mut rx: UsbSerialJtagRx<'static, Async>, settings: Settings, mac: [u8; 6]) {
    let mut console = Console::new(settings);
    let mut lines = LineBuffer::new();
    let mut buf = [0u8; 64];
    loop {
        let Ok(n) = rx.read_async(&mut buf).await else {
            continue;
        };
        for &byte in &buf[..n] {
            let Some(line) = lines.push(byte) else {
                continue;
            };
            let ctx = Context {
                mac,
                random: Rng::new().random(),
                random_key: random_key(),
            };
            match console.run(line, &ctx, &mut Out) {
                Action::None => {}
                Action::Save => {
                    let ok = STORAGE
                        .lock()
                        .await
                        .as_mut()
                        .is_some_and(|s| s.save(&console.staged).is_ok());
                    let _ = console.saved(ok, &mut Out);
                }
                Action::Reboot => esp_hal::system::software_reset(),
                Action::Stats => {
                    let wire = with_wire(|w| *w);
                    let now = now_us();
                    with_board(|b| {
                        if !b.on_the_air() {
                            let _ = writeln!(Out, "off the air (set network_id and key)");
                        }
                        let _ = write_stats(&mut Out, b, &wire, now);
                    });
                }
            }
        }
    }
}

/// A key from the true random source (the radio, or the ADC source main keeps running while the
/// board is off the air), if one is running.
fn random_key() -> Option<[u8; 16]> {
    let trng = Trng::try_new().ok()?;
    let mut key = [0u8; 16];
    trng.read(&mut key);
    Some(key)
}
