//! The USB console: reads lines from the USB Serial/JTAG port and runs them through
//! `wcan_core::console`. Output goes through esp-println, which shares the port with the log.

use core::fmt::{self, Write};

use esp_hal::Async;
use esp_hal::rng::Rng;
use esp_hal::usb::usb_serial_jtag::UsbSerialJtagRx;
use esp_println::print;
use wcan_core::console::{Action, Console, Context, LineBuffer, write_stats};
use wcan_core::settings::Settings;

use crate::shared::{now_us, with_gateway, with_wire};
use crate::storage::Storage;

struct Out;

impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        print!("{s}");
        Ok(())
    }
}

#[embassy_executor::task]
pub async fn run(
    mut rx: UsbSerialJtagRx<'static, Async>,
    mut storage: Option<Storage>,
    settings: Settings,
    mac: [u8; 6],
) {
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
            };
            match console.run(line, &ctx, &mut Out) {
                Action::None => {}
                Action::Save => {
                    let ok = storage
                        .as_mut()
                        .is_some_and(|s| s.save(&console.staged).is_ok());
                    let _ = console.saved(ok, &mut Out);
                }
                Action::Reboot => esp_hal::system::software_reset(),
                Action::Stats => {
                    let wire = with_wire(|w| *w);
                    let now = now_us();
                    let printed = with_gateway(|g| write_stats(&mut Out, g, &wire, now));
                    if printed.is_none() {
                        let _ = writeln!(
                            Out,
                            "off the air (set network_id and a peer); wire rx {} tx {}",
                            wire.frames_rx, wire.frames_tx
                        );
                    }
                }
            }
        }
    }
}
