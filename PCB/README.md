# Wireless CAN — Hardware

Requirements and design decisions for the board. Add to this file as decisions are made, and read
it before changing the hardware.

The board is a shield for an ESP32-C3 SuperMini, which sits on it and supplies the
microcontroller, radio and antenna. The shield adds the CAN transceiver, the CAN connectors and
the 5 V input.

## Requirements

| Area | Requirement |
|---|---|
| Size | As small as possible. |
| Carrier | ESP32-C3 SuperMini (ESP32-C3, on-board ceramic antenna, USB-C for programming). Mounted on soldered pads along its edge holes rather than headers, so the pair stays low. Keep copper and parts clear of the area under and around its antenna. |
| MCU | The C3's built-in TWAI controller, classic CAN 2.0 only. |
| CAN | PunderWorks CAN standard (reference designs DroidPowerSense v1, DroidCANBridge): two 3-pin JST-XH connectors (daisy-chain in/out), pinout `1 CAN_GND, 2 CANL, 3 CANH`, printed on the silkscreen. CAN_GND to board GND through a PTC. Jumper-selectable 120 Ω termination. No power on the CAN connector. |
| Power | 5 V in on a through-hole WAGO terminal, with reverse-polarity protection. No passthrough. The SuperMini's USB-C may be plugged in at the same time for programming, so neither supply may back-feed the other. |
| Assembly | SMD parts assembled by JLCPCB. The WAGO terminal, JST-XH connectors and termination jumper are through-hole and hand-soldered, as is the SuperMini. |
| Indicators, programming | None on the shield. The SuperMini's USB-C, LED and BOOT button cover them. |
| Wireless | ESP-NOW between boards. Whether boards talk only to each other in configurable groups or join a WCB mesh is a firmware decision, deferred; the hardware does not depend on it. |

## Decisions

- **ESP32-C3 SuperMini over the XIAO ESP32-C3.** The XIAO C3 has no on-board antenna (u.FL
  only). The SuperMini is made by many vendors, so the design must be checked against one
  specific board: its pin order, pitch and the 5 V pin's connection to USB VBUS are measured
  from the board actually used, not assumed.

## Open

- Which SuperMini variant to design for and buy, and how its 5 V pin is wired to VBUS.
- C3 pin assignment for TWAI TX/RX, avoiding the strapping pins (GPIO2, GPIO8, GPIO9) and the
  USB pins (GPIO18, GPIO19).
