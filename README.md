# Wireless CAN

<p align="center">
  <img src="PCB/assets/WirelessCAN-v1-assembled-front.JPG" alt="Assembled WirelessCAN v1.0, front: the WAGO 5 V terminal with orange levers top left, the ESP32-C3 module top right with its antenna past the board edge, two white JST-XH CAN connectors bottom left, the BOOT button, and the USB-C port bottom right" width="49%">
  <img src="PCB/assets/WirelessCAN-v1-assembled-rear.JPG" alt="Assembled WirelessCAN v1.0, back: the hand-soldered connector joints, the PunderWorks logo, a QR code and github.com/PunderWorks/WirelessCAN" width="49%">
</p>

<p align="center">
  <img src="PCB/assets/WirelessCAN-v1-front.png" alt="WirelessCAN v1.0, front: the WAGO 5 V terminal top left with + and - marked, the ESP32-C3 module top right with its antenna past the board edge, the CAN transceiver and two JST-XH CAN connectors along the bottom left, and the USB-C port and BOOT button bottom right" width="49%">
  <img src="PCB/assets/WirelessCAN-v1-rear.png" alt="WirelessCAN v1.0, back: the PunderWorks logo, a QR code and github.com/PunderWorks/WirelessCAN" width="49%">
</p>

A small board that carries CAN bus traffic over the air. Each board sits on a local CAN bus,
listens to its frames, and forwards them to the other boards over ESP-NOW, which put them back on
their own buses. Two droid sections, or a droid and a remote station, can then share one logical
CAN bus with no wire between them.

The idea follows Greg Hulette's
[Wireless Communication Board (WCB)](https://github.com/greghulette/Wireless_Communication_Board-WCB),
which bridges serial devices over ESP-NOW. This board does the same job for CAN.

- **MCU:** ESP32-C3-MINI-1 module: Wi-Fi for ESP-NOW and the built-in TWAI (CAN 2.0) controller
- **CAN:** SN65HVD230 transceiver, two JST-XH connectors for daisy-chaining and a jumper for the
  120 Ω terminator
- **Power:** 5 V on a WAGO terminal, or USB-C, which is also how it is flashed
- **Firmware:** Rust, in [`src/`](src/); design in [docs/firmware.md](docs/firmware.md)

Status: v1.0 board (two layers) built and assembled. Requirements, design decisions
and the GPIO table are in [PCB/README.md](PCB/README.md).

## Repository layout

| Folder | Contents |
|---|---|
| [`PCB/`](PCB/) | Hardware: the Stackup design (the electrical source of truth), the KiCad board, datasheets and production files |
| [`docs/`](docs/) | Firmware design and wire protocol |
| [`src/`](src/) | Firmware (Rust, ESP32-C3): `core/` holds the host-tested logic, `firmware/` the thin hardware adapters |
| `manifest.kdl` | Pins the Stackup parts library by commit |

## Building the hardware

The circuit is written in Stackup KDL rather than KiCad schematics. Check it with:

```sh
stackup check PCB/stackup/board.kdl --locked
```

then sync the KiCad board from it with the Stackup KiCad plugin. See [AGENTS.md](AGENTS.md) for
the full workflow.

## License

MIT. See [LICENSE](LICENSE).
