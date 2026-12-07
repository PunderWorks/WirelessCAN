# 3D models

Models for parts whose stock KiCad model is missing. Footprints in `../WirelessCAN.pretty`
reference them as `${KIPRJMOD}/libraries/3dmodels/...`.

Some manufacturer models can't be committed because their terms forbid redistributing them. Those
are gitignored, with download steps below. Without the file KiCad shows no body for that part; the
board, DRC and fab outputs are unaffected.

| File | Part | Source | In git |
|---|---|---|---|
| `ESP32-C3-MINI-1.STEP` | Espressif ESP32-C3-MINI-1 (U3) | [espressif/kicad-libraries](https://github.com/espressif/kicad-libraries) (`ecaaf2a`), CC-BY-SA 4.0 with the KiCad library exception | Yes |
| `TS-1187A-B-A-B.step` | XKB TS-1187A-B-A-B (SW_BOOT) | SnapEDA (SnapMagic), STEP | No: SnapEDA's terms allow use in your designs but not redistribution |
| `USB_C_Receptacle_HRO_TYPE-C-31-M-12.step` | HRO TYPE-C-31-M-12 (J2) | EasyEDA/LCSC C165948, fetched with `easyeda2kicad`; the same file SnipsControllers uses | Yes, as in SnipsControllers |

The ESP32-C3-MINI-1 footprint in `../WirelessCAN.pretty` also comes from Espressif's library,
unchanged except for the model path. It matches the recommended land pattern in the module
datasheet (v2.2, Figure 11-1).

## Getting the TS-1187A-B-A-B model

1. Search SnapEDA (snapeda.com) for **TS-1187A-B-A-B** (XKB Connectivity) and sign in.
2. Download the 3D model as **STEP**.
3. Save it here as `TS-1187A-B-A-B.step`. Rotate (-90, 0, 0), no offset (already set in the
   footprint). If you have DroidCANBridge checked out, its copy is the same file.

The file is Y-up with its seating plane at y = 0 and the body above it (y 0 to 1.55, the
1.5 mm height code A). Rotating it +90 about X, as DroidCANBridge does, turns the body down into
the board, so only its base shows; -90 stands it on the board.

## Alignment of the HRO USB-C model

J2's footprint is KiCad's stock `Connector_USB:USB_C_Receptacle_HRO_TYPE-C-31-M-12`, which names a
model KiCad 10 doesn't ship. The Stackup library's `hro` package declares no model, so the board
footprint carries it by hand: `${KIPRJMOD}/libraries/3dmodels/USB_C_Receptacle_HRO_TYPE-C-31-M-12.step`,
rotated 180° about Z and offset -1.05 mm in Y so the shell legs, pegs and SMD tails land on the
pads (the alignment SnipsControllers worked out for the same footprint). The sync keeps a body set
by hand on a part whose design names none. If the footprint is ever replaced, the sync reports J2
as having no body rather than placing this one out of alignment; set it again with these values,
or move it into the Stackup library's `hro` package with `model … offset="0 -1.05 0" rotate="0 0 180"`.
