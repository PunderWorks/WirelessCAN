# Wireless CAN — Hardware

Requirements and design decisions for the board. Add to this file as decisions are made, and read
it before changing the hardware.

## Requirements

| Area | Requirement |
|---|---|
| Size | As small as possible. |
| MCU | ESP32-C3-MINI-1-H4X module (ESP32-C3, 4 MB flash, PCB antenna) on the board, placed by JLCPCB. Antenna end at the board edge, with the module's antenna keep-out free of copper on every layer. |
| CAN | The C3's built-in TWAI controller, classic CAN 2.0 only. PunderWorks CAN standard (reference designs DroidPowerSense v1, DroidCANBridge): two 3-pin JST-XH connectors (daisy-chain in/out), pinout `1 CAN_GND, 2 CANL, 3 CANH`, printed on the silkscreen. CAN_GND to board GND through a PTC. Jumper-selectable 120 Ω termination. No power on the CAN connector. |
| Power | 5 V in on a through-hole WAGO terminal, with reverse-polarity protection. No passthrough. USB VBUS may be present at the same time, so the WAGO and USB inputs each feed the board through a diode and neither back-feeds the other. |
| Programming | USB-C connected to the C3's built-in USB Serial/JTAG (GPIO18/19): flashing and serial console with no USB-serial chip and no buttons. |
| Assembly | SMD parts (module, regulator, transceiver, passives, USB-C if an SMD part is chosen) assembled by JLCPCB. The WAGO terminal, JST-XH connectors and termination jumper are through-hole and hand-soldered. |
| Indicators | None required. |
| Wireless | ESP-NOW between boards. Whether boards talk only to each other in configurable groups or join a WCB mesh is a firmware decision, deferred; the hardware does not depend on it. |

## Decisions

- **ESP32-C3 module on the board, not a carrier board.** The board has few parts, so a module
  placed by JLCPCB is simpler than soldering an ESP32-C3 SuperMini (made by many vendors, with
  varying pinouts and 5 V wiring) or a XIAO ESP32-C3 (no on-board antenna).
- **ESP32-C3 over the C6 or S3 (2026-12-06).** A classic CAN bridge is limited by radio airtime,
  not CPU: a fully loaded 500 kbit/s bus is about 3,700 frames/s, and ESP-NOW packets can carry
  about 19 packed frames each. Firmware batches and filters frames. The C3's single core shares
  time between Wi-Fi and the TWAI interrupt, so a full-load stress test belongs on the bench
  checklist. The ESP32-S3-MINI-1 (dual core, larger, different footprint) is the
  upgrade if that test drops frames.
- **H4X variant (2026-12-06).** Mouser and DigiKey list the ESP32-C3-MINI-1-N4 as not recommended
  for new designs. The N4X is not stocked at LCSC or JLCPCB; the H4X (105 °C rating, same
  footprint) is active and stocked at JLCPCB (C41349510), Mouser and LCSC.
- **USB-C programming.** Uses the C3's built-in USB, so no USB-serial chip, and it enters
  download mode on its own.

## Open

- C3 pin assignment for TWAI TX/RX, avoiding the strapping pins and the USB pins.
- USB-C connector part, and the diode OR-ing of WAGO 5 V and VBUS.
- 3.3 V regulator part, sized for the C3's Wi-Fi transmit peaks plus the transceiver.
- ESP32-C3-MINI-1 part in the Stackup library.
