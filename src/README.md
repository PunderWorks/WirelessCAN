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
                  # with the rollback bootloader and two-slot table in bootloader/
```

Logs go to the USB-C port (the C3's USB Serial/JTAG); `ESP_LOG` in `.cargo/config.toml` sets the
level at build time.

## Setting up a droid's network

The same port carries the setup console (type `help`). The boards find each other: each droid
needs only a network ID and a key, the same on every board. On the first board:

```
set network_id new          # a random ID
set key new                 # a random 128-bit key
key                         # prints the key, to copy to the other boards
```

Then, on every board (with the first board's values on the others):

```
set network_id 0x1A2B3C4D
set key 0f1e2d3c4b5a69788796a5b4c3d2e1f0
set channel 1               # Amidala's soft AP channel
set node_id 40              # 40-49, a different one per board; the board's DroneCAN node
save
reboot
```

Amidala takes the same network ID and key in its config. `show` says whether a key is set but
never prints it; `key` does.

`stats` shows the link (frames each way, drops, echoes and every peer found, with its state) and the node's
state and health. On the bus, each board publishes NodeStatus and `punderworks.wireless.LinkStatus`
once a second and answers GetNodeInfo. The settings and
their checks are in [docs/firmware.md](../docs/firmware.md#network-setup-and-config).
