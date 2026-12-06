# 3D models

Models for parts whose stock KiCad model is missing. Footprints in `../WirelessCAN.pretty`
reference them as `${KIPRJMOD}/libraries/3dmodels/...`.

Some manufacturer models can't be committed because their terms forbid redistributing them. Those
are gitignored, with download steps below. Without the file KiCad shows no body for that part; the
board, DRC and fab outputs are unaffected.

| File | Part | Source | In git |
|---|---|---|---|
| `ESP32-C3-MINI-1.STEP` | Espressif ESP32-C3-MINI-1 (U1) | [espressif/kicad-libraries](https://github.com/espressif/kicad-libraries) (`ecaaf2a`), CC-BY-SA 4.0 with the KiCad library exception | Yes |
| `TS-1187A-B-A-B.step` | XKB TS-1187A-B-A-B (SW_BOOT) | SnapEDA (SnapMagic), STEP | No: SnapEDA's terms allow use in your designs but not redistribution |

The ESP32-C3-MINI-1 footprint in `../WirelessCAN.pretty` also comes from Espressif's library,
unchanged except for the model path. It matches the recommended land pattern in the module
datasheet (v2.2, Figure 11-1).

## Getting the TS-1187A-B-A-B model

1. Search SnapEDA (snapeda.com) for **TS-1187A-B-A-B** (XKB Connectivity) and sign in.
2. Download the 3D model as **STEP**.
3. Save it here as `TS-1187A-B-A-B.step`. Rotate (90, 0, 0), no offset (already set in the
   footprint). If you have DroidCANBridge checked out, its copy is the same file.
