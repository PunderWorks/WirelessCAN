# Wireless CAN — Hardware

The electrical design is Stackup KDL in [`stackup/`](stackup/) (`board.kdl`, plus the local parts in
`parts.kdl`). The KiCad board `WirelessCAN.kicad_pcb` is synced from it through
`WirelessCAN.stackup_sch`. Manufacturer datasheets are in [`datasheets/`](datasheets/), with their
source URLs and hashes in `datasheets/manifest.json`.

```sh
stackup check PCB/stackup/board.kdl --locked     # check the design
stackup bom PCB/stackup/board.kdl --locked -o wirelesscan-bom.csv
```

After changing the KDL, use **Sync PCB from stackup** in KiCad's PCB editor, or sync headless with
the board closed:

```sh
/Applications/KiCad/KiCad.app/Contents/Frameworks/Python.framework/Versions/Current/bin/python3 \
  <stackup checkout>/kicad-plugin/sync_headless.py PCB/WirelessCAN.kicad_pcb
```

Commit the synced PCB with the KDL.

## Requirements

| Area | Requirement |
|---|---|
| Size | As small as possible. Two layers (see Layout). Three M3 mounting holes, spread for support. |
| MCU | ESP32-C3-MINI-1-H4X module (ESP32-C3, 4 MB flash, PCB antenna) on the board, placed by JLCPCB. |
| CAN | The C3's built-in TWAI controller, classic CAN 2.0 only. PunderWorks CAN standard (reference designs DroidPowerSense v1, DroidCANBridge): two 3-pin JST-XH connectors (daisy-chain in/out), pinout `1 CAN_GND, 2 CANL, 3 CANH`, printed on the silkscreen. CAN_GND to board GND through a PTC. Jumper-selectable 120 Ω termination. No power on the CAN connector. |
| Power | 5 V in on a through-hole WAGO terminal, with reverse-polarity protection. No passthrough. USB VBUS may be present at the same time, so the WAGO and USB inputs each feed the board through a diode and neither back-feeds the other. |
| Programming | USB-C connected to the C3's built-in USB Serial/JTAG (GPIO18/19): flashing and serial console with no USB-serial chip and no buttons. |
| Assembly | SMD parts assembled by JLCPCB, top side only. The WAGO terminal, JST-XH connectors and termination jumper are through-hole and hand-soldered. |
| Indicators | None. |
| Wireless | ESP-NOW between boards. Whether boards talk only to each other in configurable groups or join a WCB mesh is a firmware decision, deferred; the hardware does not depend on it. |

## Circuit

| Block | Parts | Notes |
|---|---|---|
| 5 V in | J1 (WAGO 2601-1102), D1 (SS14) | Pin 1 +5V, pin 2 GND. D1 is the reverse-polarity protection and one half of the OR. |
| USB-C | J2 (HRO TYPE-C-31-M-12), R1/R2 5.1 kΩ, U2 (USBLC6-2SC6), D2 (SS14), R3/R4 22 Ω | 5.1 kΩ Rd on each CC (sink). U2 clamps D+/D- and VBUS at the connector. D2 ORs VBUS onto VSYS. R3/R4 sit near the module (HWDG §1.4.8). SBU unused. Shield to GND. |
| 3.3 V | U1 (AP2112K-3.3), C1 10 µF (VSYS), C2/C3 1 µF | |
| MCU | U3 (ESP32-C3-MINI-1-H4X), C4 10 µF, C5 100 nF, R5 10 kΩ + C6 1 µF (EN), R6/R7/R8 10 kΩ (straps), SW1 (BOOT) | EN RC per HWDG §1.3.3. SW1 pulls IO9 low: hold it through a reset (or power-up) to force download mode if USB auto-download is ever unavailable. |
| CAN | U4 (SN65HVD230DR), C7 100 nF, J3/J4 (JST-XH 3), F1 (MF-NSMF020X-2), R9 120 Ω + J5 (TERM) | RS tied to GND: high-speed mode. Vref unused. CAN_GND runs straight from J3 to J4 and reaches GND only through F1. Fit the TERM shunt (SH1) on the bus-end boards only. |

### GPIO table

ESP32-C3-MINI-1 pin numbers from the module datasheet v2.2, Table 3-1; reset states from the
ESP32-C3 datasheet Table 2-1; strap roles from module Table 4-3.

| Module pin | GPIO | Net | Use | Notes |
|---|---|---|---|---|
| 5 | IO2 | strap | R8 10 kΩ pull-up | Strap (no mode role, pull-up recommended against glitches). Floating at reset otherwise. |
| 8 | EN | EN | R5 10 kΩ + C6 1 µF | Chip enable, ~10 ms release delay. |
| 20 | IO6 | CAN_TX | TWAI TX → U4 D | No strap role, no pull at reset. U4's D has an internal pull-up, so the bus is recessive while the C3 is in reset. |
| 21 | IO7 | CAN_RX | TWAI RX ← U4 R | |
| 22 | IO8 | strap | R7 10 kΩ pull-up | Must be high for download mode; floats at reset. Free GPIO after boot (keep it high-impedance or high). |
| 23 | IO9 | BOOT | R6 10 kΩ pull-up, SW1 to GND | High = SPI boot, low = download. |
| 26 | IO18 | USB_DM | USB D- via R4 | Fixed USB Serial/JTAG. |
| 27 | IO19 | USB_DP | USB D+ via R3 | Fixed USB Serial/JTAG. |
| 12, 13, 6, 18, 19, 16 | IO0, IO1, IO3, IO4, IO5, IO10 | — | spare, `nc` | |
| 30, 31 | RXD0, TXD0 | — | spare, `nc` | UART0; the console is on USB. |

### DC operating points

| Node | Range | Limit (source) | OK |
|---|---|---|---|
| +5V_IN | 4.75-5.25 V (stated input) | SS14 VRRM 40 V | ✓ |
| VBUS | 4.4-5.25 V at the device | USBLC6 / SS14 | ✓ |
| VSYS | 3.85-5.25 V (higher input less ≤ 0.55 V, SS14 VF at 1 A) | AP2112K VIN 2.5-6 V; needs 3.35 V + dropout (≤ 0.2 V at 300 mA, ≤ 0.4 V at 600 mA, AP2112 p. 8) | ✓, 0.1 V margin at the USB low limit and full load |
| +3V3 | 3.25-3.35 V (±1.5%) | Module 3.0-3.6 V (Table 6-2); SN65HVD230 3.0-3.6 V (§8.3) | ✓ |
| +3V3 load | ≤ 368 mA peak: module 350 mA (802.11b 20.5 dBm, Table 6-4) + U4 17 mA + one strap pull-up held low | AP2112K 600 mA; Espressif asks for a ≥ 0.5 A supply (517 mA budgeted) | ✓ |
| CAN_TX | C3 VOH ≥ 0.8 × VDD = 2.6 V | SN65HVD230 D VIH 2.0 V, VIL 0.8 V | ✓ |
| CAN_RX | SN65HVD230 R VOH ≥ 2.4 V at 8 mA, VOL ≤ 0.4 V | C3 VIH 0.75 × VDD ≤ 2.51 V, VIL 0.25 × VDD ≥ 0.81 V | ✓ at the real µA load (VOH near VCC); the 8 mA datasheet figure alone would not show it |
| LDO dissipation | Wi-Fi receive (84 mA, Table 6-4) + U4: ~0.1 A × 1.6 V ≈ 0.16 W → ~30 °C rise at θJA 184 °C/W (SOT-23-5, AP2112 p. 3) | TJ 150 °C | ✓ for ESP-NOW's bursty transmit; continuous full-power transmit (~0.57 W) would reach thermal shutdown |

## Decisions

- **ESP32-C3 module on the board, not a carrier board.** The board has few parts, so a module
  placed by JLCPCB is simpler than soldering an ESP32-C3 SuperMini (made by many vendors, with
  varying pinouts and 5 V wiring) or a XIAO ESP32-C3 (no on-board antenna).
- **ESP32-C3 over the C6 or S3 (2026-12-06).** A classic CAN bridge is limited by radio airtime,
  not CPU: a fully loaded 500 kbit/s bus is about 3,700 frames/s, and ESP-NOW packets can carry
  about 19 packed frames each. Firmware batches and filters frames. The C3's single core shares
  time between Wi-Fi and the TWAI interrupt, so a full-load stress test belongs on the bench
  checklist. The ESP32-S3-MINI-1 (dual core, larger, different footprint) is the upgrade if that
  test drops frames.
- **H4X variant (2026-12-06).** Espressif lists the N4X and H4X as recommended and the N4 as NRND
  (module datasheet Table 1-1). The N4X is not stocked at LCSC or JLCPCB; the H4X (105 °C rating,
  same footprint) is stocked at JLCPCB (C41349510), Mouser and LCSC.
- **USB-C programming.** Uses the C3's built-in USB, so no USB-serial chip, and it enters
  download mode on its own. SW1 is a recovery path only.
- **SN65HVD230 instead of DroidCANBridge's TCAN334G (2026-12-06).** Classic CAN only needs a
  1 Mbps transceiver. The SN65HVD230DR is about a quarter of the price ($0.58 vs $2.48 at LCSC) and
  far better stocked (JLCPCB 117,720, Preferred Extended, vs 611). It has no TXD dominant
  time-out, which the TCAN334G has: a firmware fault holding CAN_TX low would block the bus until
  reset. The TCAN334G is a drop-in swap of the transceiver block if that matters more than cost.
- **CAN on IO6/IO7.** No strap role, no pull at reset, and not the USB or UART0 pins.
- **Antenna hanging off the board edge (2026-12-06).** Espressif's recommended placement
  (HWDG §1.4.7): the board's top edge is the module's antenna/pad boundary (footprint y = -2.9,
  datasheet Figure 10-1), so the whole 5.4 mm PCB antenna is clear of the board. That leaves the
  module's top row of pads 0.3 mm from the edge, inside the board-wide 0.5 mm copper-to-edge
  rule; `WirelessCAN.kicad_dru` allows 0.25 mm for the module's pads only. JLCPCB's minimum is
  0.2 mm from a routed edge. The overhang means this edge can't be V-scored, and JLCPCB's
  assembly panel needs its rails on the other sides or clear of the antenna.
- **10 µF as 25 V 0805 (CL21A106KAYNNNE).** A 10 V 0603 loses roughly half its capacitance at
  5 V DC bias, which would defeat the ≥ 10 µF Espressif asks for at the power entrance.

## Layout

`scripts/pcb/place_v1.py` made the starting layout: 48 x 32 mm, module top-right with its antenna
hanging off the top edge, WAGO on the left edge, CAN connectors and USB-C on the bottom edge, and
three M3 holes. Parts have since been moved by hand. Move parts in KiCad; don't rerun the script.

**USB-C position (checked 2026-12-06 against HRO's drawing).** J2 uses KiCad's stock footprint,
which cites HRO's 2018 drawing; `datasheets/HRO-TYPE-C-31-M-12.pdf` is the 2020 new-mold drawing
(rev A). Against it, the pin map, pad order, signal pads (8 × 0.30 mm at 0.50 mm pitch), pegs
(5.78 mm) and shell slots (8.65 × 4.18 mm) match. The four 0.60 mm power pads sit 0.05 mm further
out (±2.45/±3.25 mm against ±2.40/±3.20 mm, within the drawing's ±0.05 mm layout tolerance), and
the pads are 1.45 mm long where HRO draws 1.14 mm: they still cover the whole foot, with a longer
toe. The front shell slots are 1.2 mm long where HRO draws 1.4 mm; the front legs are 0.80 mm, so
they fit. HRO puts the board edge 5.79 mm in front of the pegs, so the receptacle overhangs the
edge by about 0.48 mm and a plug's overmold doesn't hit the board before it seats. J2 was 0.71 mm
too far back (6.50 mm, face 0.2 mm behind the edge) and has been moved to 5.79 mm. Keep it
there: the footprint carries no board-edge marker, so nothing else catches it.

### Stackup

Two layers, 1.6 mm FR4, 1 oz copper, with a GND pour on each side (islands removed on fill).

**Decision (2026-12-06): two layers, after trying four.** The board went to four layers (solid
GND on In1, +3V3 and a VSYS island on In2) while routing started. Once most of it was routed, a
two-layer trial showed the bottom GND pour stays one piece over about 80 % of the board, the top
pour breaks into a few pieces that each take one stitching via, and only two +3V3 connections
needed traces in place of the In2 plane. VSYS, +5V_IN and VBUS were already traces (0.5 mm:
≤ 0.37 A against about 1.4 A for a 10 °C rise on 1 oz outer copper, IPC-2221). The C3's USB is
Full Speed (12 Mbit/s), so the short D+/D- run doesn't need a controlled 90 Ω pair. Four layers
remain the fallback if range or USB turn out marginal on the bench; the four-layer version is
on the `routing` branch (commit "Route most of the board and clean up the silkscreen (4-layer)").

### Routing

- Espressif's two-layer rule (HWDG §1.4.1): a complete ground plane for the module on the
  bottom. **Accepted exception (2026-12-06):** the USB D+/D- pair reaches the module's IO18/IO19
  pads through short bottom stubs that enter about 3 mm under the module's lower edge (y 7.9-12),
  more than 10 mm from the antenna; there is no top-side route. The module has its own ground
  plane and shield, the guide's two-layer rule is written for chip-down designs ("no official
  two-layer modules"), and nothing crosses under the module or near the antenna end. Keep it
  that way.
- GND stitching (44 vias, 0.6/0.3 mm, tented): a GND via about 1 mm from each USB via (one at
  2.3 mm, the closest that fits below the module), a 1.5 mm row along the top edge and the
  module's sides (HWDG §1.4.7), and a 4 mm grid elsewhere. Added by script where a via fits
  inside both pours clear of pads, courtyards and the M3 screw heads; DRC-checked.
- +3V3 to U4 runs on B.Cu alongside CAN_TX, so the two make one slot in the bottom pour rather
  than two; keep that pairing if either moves.
- USB D+/D- together, short, as few vias as possible (HWDG §1.4.8).
- Power nets at the Power net class width (0.5 mm). C5 and C4 as close to module pin 3 as
  possible; C2 close to U1 VIN.
- CANH/CANL routed together.

Silkscreen: reference designators are hidden on the mounting holes (H1-H3), the BOM-only shunt
SH1 (drawn over J5), and C1 and C4, which have no room between H3 and the module. Their names
stay on F.Fab for the assembly drawing. J1's polarity is marked on the front, "+" and "−" (1.2 mm)
just right of the WAGO beside its + and − rows, where they stay visible with the terminal fitted
and wired. The back carries the 14 mm PunderWorks logo (as on DroidCANBridge and DroidPowerSense) and a QR code
(6.2 mm, KiCad barcode item, ECC L) for `HTTPS://GITHUB.COM/PUNDERWORKS/WIRELESSCAN`, upper case so
it encodes alphanumeric and stays small, as on DroidCANBridge. The QR code sits clear of vias
and through-hole pads so no drill hole breaks it up; keep it that way if vias move. The logo
prints over a few tented stitching vias, which is fine for artwork. `WirelessCAN.kicad_dru` lets the module, USB-C and WAGO
outlines run off the board edge, where the fab clips them.

DRC (routed): 0 violations, 0 unconnected pads. `WirelessCAN.kicad_dru` connects the module's GND
pads to the pours solid (it is reflowed, and its corner pads only have room for one spoke) and
accepts one spoke on J2's A12/B1 GND pad, which also has a trace to the shell. C3's GND pad has its
own via to the bottom pour.

## Ordering

The board is fabricated and assembled at JLCPCB.

| Setting | Value |
|---|---|
| Size | 48 × 32 mm (the module's antenna overhangs the top edge) |
| Layers | 2: F.Cu and B.Cu, each with a GND pour |
| Thickness | 1.6 mm |
| Copper | 1 oz |
| Minimum track, space and drill | 0.25 mm, 0.2 mm, 0.3 mm (vias are 0.6/0.3 and 0.8/0.4 mm) |
| Vias | Tented both sides |
| Mask and silkscreen | Blue mask, white silkscreen |
| Finish | ENIG |
| Assembly | Top side only, 25 parts. No fiducials |

Production files are in [production/](production/):

| File | Use |
|---|---|
| `jlcpcb/WirelessCAN_1_0.zip` | Upload to JLCPCB: Gerbers and drills from the Fabrication Toolkit plugin |
| `jlcpcb/WirelessCAN_1_0_bom.csv`, `jlcpcb/WirelessCAN_1_0_positions.csv` | JLCPCB's assembly BOM (LCSC numbers) and placement file, with the plugin's JLCPCB rotation corrections. Upload these, not `placement/`, to JLCPCB |
| `jlcpcb/WirelessCAN_1_0_designators.csv`, `jlcpcb/netlist.ipc` | The plugin's designator list and IPC netlist |
| `gerbers/WirelessCAN-gerbers.zip` | The same board for any other fab: Gerbers (Protel extensions), PTH and NPTH Excellon drills, the Gerber job file, and the IPC-D-356 netlist (`WirelessCAN.d356`) |
| `gerbers/*` | The same files unzipped, plus drill maps |
| `bom/WirelessCAN-bom-assembly.csv` | BOM for the assembler: only the 25 parts JLCPCB fits |
| `bom/WirelessCAN-bom.csv` | Full purchasing BOM from `stackup bom --locked`. It also lists the hand-fit parts (`Hand`/`DNP` = Yes) and the mounting holes |
| `placement/WirelessCAN-pos.csv` | KiCad's pick-and-place file (mm, top side, DNP excluded). Its designators match the assembly BOM's |
| `misc/` | Local only (ignored by git): the STEP model and the DRC report |

Before ordering, recheck stock for every line in the assembly BOM. In JLCPCB's placement preview,
check the orientation of U1 and U2 (SOT-23), U4 (SOIC-8), U3 (the module), D1/D2 (cathode bar)
and J2.

**Hand-fit parts.** All through-hole parts are left off the assembly order (`hand=#true` in
`board.kdl`, which the sync turns into "exclude from BOM" and "exclude from position files"):
- the WAGO power terminal (J1);
- the JST-XH CAN connectors (J3, J4);
- the termination header (J5) and its jumper shunt (SH1).

The M3 mounting holes (H1-H3) are drilled, not bought, so they have no MPN and are left out too.

### Regenerating production files

Run this after any layout or KDL change, from the repo root, with KiCad 10 and the Fabrication
Toolkit plugin installed:

```sh
python3 scripts/pcb/export_production.py
```

It runs the same commands as Amidala, against the saved board (it never writes the board):

```sh
K=kicad-cli; B=PCB/WirelessCAN.kicad_pcb; O=PCB/production
$K pcb drc --refill-zones --severity-all --format report -o $O/misc/WirelessCAN-drc.rpt $B
$K pcb export gerbers -l F.Cu,B.Cu,F.Paste,B.Paste,F.SilkS,B.SilkS,F.Mask,B.Mask,Edge.Cuts \
   --subtract-soldermask --check-zones -o $O/gerbers/ $B
$K pcb export drill --format excellon --excellon-units mm --excellon-separate-th \
   --generate-map --map-format gerberx2 -o $O/gerbers/ $B
$K pcb export pos --format csv --units mm --side both --exclude-dnp -o $O/placement/WirelessCAN-pos.csv $B
$K pcb export ipcd356 -o $O/gerbers/WirelessCAN.d356 $B
$K pcb export step --force -o $O/misc/WirelessCAN.step $B
stackup bom PCB/stackup/board.kdl --locked > $O/bom/WirelessCAN-bom.csv
```

Then it does the steps Amidala does by hand:
1. Builds `WirelessCAN-bom-assembly.csv` from `WirelessCAN-bom.csv`, keeping only the rows whose
   `DNP` is not `Yes` and that have an MPN.
2. Runs the Fabrication Toolkit on a scratch copy of the board, with the options in
   [`fabrication-toolkit-options.json`](fabrication-toolkit-options.json) (Snips' settings), and
   puts its files in `jlcpcb/`. In KiCad, the plugin's button writes the same files to
   `production/` itself; move them into `jlcpcb/`.
3. Rezips the Gerber, drill, job and `.d356` files.
4. Confirms that the assembly BOM, the placement file and the JLCPCB BOM and positions list the
   same parts.

It stops if DRC reports an error or an unconnected pad, if an assembled part has no LCSC number
(in the KDL, or in the board because it hasn't been synced), or if a hand-fit part reaches any
assembly file. Its filtering and checks are unit-tested (`python3 -m unittest discover -s
scripts/pcb`, run in CI). Commit `production/` with the change it came from.

## Open

- Bench checklist (first board): current-limited supply, VSYS and +3V3 with and without USB
  plugged in, no back-feed into a USB host with only the WAGO powered; EN rise; USB enumeration
  and flashing without SW1; SW1 recovery; CAN at 500 kbit/s and 1 Mbit/s with the terminator
  fitted and not; full bus load stress test for dropped frames; LDO temperature during sustained
  ESP-NOW traffic; range with the board in its enclosure.
