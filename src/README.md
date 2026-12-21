# Firmware

Rust firmware for the WirelessCAN board (ESP32-C3), a Cargo workspace rooted at the repo's
`Cargo.toml`. The design is in [docs/firmware.md](../docs/firmware.md); the testing and build rules
are in [AGENTS.md](../AGENTS.md).

| Crate | Path | Contents |
|---|---|---|
| `wcan-core` | [`core/`](core/) | All logic, `no_std`, tested on the host |
| `wcan-firmware` | [`firmware/`](firmware/) | The ESP32-C3 binary: thin hardware adapters around `wcan-core` |

```sh
cargo test        # host tests for wcan-core
cargo fw          # build the ESP32-C3 firmware
cargo fw-clippy   # lint it
cargo flash       # build, flash over USB-C and show the log (cargo install espflash --locked)
```

Logs go to the USB-C port (the C3's USB Serial/JTAG); `ESP_LOG` in `.cargo/config.toml` sets the
level at build time.
