"""Initial placement, outline, antenna keep-out and ground pours for WirelessCAN.kicad_pcb.

Run with KiCad's bundled Python, with the board closed in KiCad:

    /Applications/KiCad/KiCad.app/Contents/Frameworks/Python.framework/Versions/Current/bin/python3 \
        scripts/pcb/place_v1.py PCB/WirelessCAN.kicad_pcb

It sets every footprint's position and rotation, replaces the board outline, the antenna rule
area, the GND pours and the silkscreen labels it owns, and refills the zones. It does not route.
Coordinates are millimetres from the board's top-left corner. This is the one-time starting
layout; once routing starts, move parts in KiCad rather than rerunning this.
"""

import sys
from pathlib import Path

import pcbnew

ORIGIN = (100.0, 100.0)
W, H = 48.0, 32.0

# ref: (x, y, rotation degrees). Front side unless noted.
PLACEMENT = {
    # Module, top-right, antenna along the top edge (body y 0.3-16.9).
    "U3": (40.8, 8.6, 0),
    # Module supply, EN and strap parts, left of the module.
    "C5": (32.6, 8.0, 90),   # 100 nF at the 3V3 pin
    "C4": (32.6, 11.6, 90),  # 10 µF module bulk
    "R5": (30.6, 13.3, 90),  # EN pull-up
    "C6": (32.6, 15.0, 90),  # EN delay
    "R8": (28.6, 13.3, 90),  # IO2 pull-up
    # 5 V input, OR diodes and LDO.
    "J1": (6.0, 4.0, -90),   # WAGO, wire entry on the left edge
    "D1": (19.5, 4.0, 180),  # anode toward J1, cathode toward VSYS
    "C1": (25.0, 4.0, 90),   # VSYS bulk
    "D2": (22.5, 14.0, -90), # USB VBUS diode, cathode up toward VSYS
    "C2": (23.2, 9.0, 90),   # LDO input
    "U1": (27.0, 9.5, 0),    # AP2112K
    "C3": (30.7, 9.5, 90),   # LDO output
    # USB-C under the module, opening on the bottom edge.
    "J2": (40.0, 28.1, 0),
    "U2": (40.0, 20.6, 0),   # USBLC6
    "R3": (45.9, 18.7, 90),  # D+ 22 Ω, near the module
    "R4": (44.2, 18.7, 90),  # D- 22 Ω
    "R1": (46.6, 23.5, 90),  # CC1 5.1 kΩ
    "R2": (46.6, 26.7, 90),  # CC2 5.1 kΩ
    # Boot strap and button.
    "R6": (35.4, 19.4, 90),  # IO9 pull-up
    "R7": (37.0, 19.4, 90),  # IO8 pull-up
    "SW1": (30.6, 20.3, 0),
    # CAN, bottom-left, connectors on the bottom edge.
    "U4": (14.0, 21.0, 0),
    "C7": (8.6, 21.6, 90),
    "R9": (19.0, 21.0, 90),
    "J5": (22.0, 21.3, 90),
    "F1": (4.5, 21.0, 90),
    "J3": (3.5, 28.0, 0),
    "J4": (15.0, 28.0, 0),
    # Mechanical and BOM-only.
    "H1": (4.0, 14.5, 0),
    "H2": (28.5, 28.4, 0),
    "SH1": (22.0, 21.3, 90),  # outline only, drawn over J5
}

# Antenna keep-out: no copper of any kind on either layer under or beside the PCB antenna
# (ESP32-C3 HWDG §1.4.7). The module body starts 0.3 mm below the top edge; its antenna area is
# the top 5.4 mm, and its first pads start at y = 6.0.
KEEPOUT = (28.0, 0.0, 48.0, 5.8)

LOGO = ("PunderWorks_Logo_10mm", 20.0, 13.0)  # back silkscreen

# (text, x, y, size mm, layer)
LABELS = [
    ("G", 3.5, 24.6, 1.0, "F.SilkS"),
    ("L", 6.0, 24.6, 1.0, "F.SilkS"),
    ("H", 8.5, 24.6, 1.0, "F.SilkS"),
    ("G", 15.0, 24.6, 1.0, "F.SilkS"),
    ("L", 17.5, 24.6, 1.0, "F.SilkS"),
    ("H", 20.0, 24.6, 1.0, "F.SilkS"),
    ("CAN", 11.75, 24.6, 1.0, "F.SilkS"),
    ("TERM", 23.3, 18.4, 1.0, "F.SilkS"),
    ("BOOT", 30.6, 16.9, 1.0, "F.SilkS"),
    ("WirelessCAN", 14.0, 12.6, 1.2, "F.SilkS"),
    ("v1.0", 14.0, 14.8, 1.0, "F.SilkS"),
    ("+5V", 14.0, 4.0, 1.0, "B.SilkS"),
    ("GND", 14.0, 7.5, 1.0, "B.SilkS"),
]


def mm(x, y):
    return pcbnew.VECTOR2I(pcbnew.FromMM(ORIGIN[0] + x), pcbnew.FromMM(ORIGIN[1] + y))


def rect_outline(zone, x0, y0, x1, y1):
    zone.Outline().RemoveAllContours()
    zone.Outline().NewOutline()
    for x, y in ((x0, y0), (x1, y0), (x1, y1), (x0, y1)):
        zone.Outline().Append(mm(x, y))


def main(path):
    board = pcbnew.LoadBoard(path)
    fps = {fp.GetReference(): fp for fp in board.GetFootprints()}

    missing = sorted(set(PLACEMENT) - set(fps))
    unplaced = sorted(r for r in fps if r not in PLACEMENT and not r.startswith("LOGO"))
    if missing or unplaced:
        sys.exit(f"placement table out of step with the board: missing {missing}, unplaced {unplaced}")

    for ref, (x, y, rot) in PLACEMENT.items():
        fp = fps[ref]
        fp.SetPosition(mm(x, y))
        fp.SetOrientationDegrees(rot)

    # Replace what this script owns: Edge.Cuts, zones, its labels and the logo. Collect first,
    # then remove: KiCad's container accessors crash if read while items are being removed.
    doomed = [
        d for d in board.GetDrawings()
        if d.GetLayer() == pcbnew.Edge_Cuts
        or (isinstance(d, pcbnew.PCB_TEXT) and d.GetLayerName() in ("F.Silkscreen", "B.Silkscreen"))
    ]
    doomed += [board.GetArea(i) for i in range(board.GetAreaCount())]
    doomed += [fp for fp in board.GetFootprints() if fp.GetReference().startswith("LOGO")]
    for item in doomed:
        board.Remove(item)

    edge = pcbnew.PCB_SHAPE(board)
    edge.SetShape(pcbnew.SHAPE_T_RECT)
    edge.SetStart(mm(0, 0))
    edge.SetEnd(mm(W, H))
    edge.SetLayer(pcbnew.Edge_Cuts)
    edge.SetWidth(pcbnew.FromMM(0.05))
    board.Add(edge)

    both = pcbnew.LSET()
    both.AddLayer(pcbnew.F_Cu)
    both.AddLayer(pcbnew.B_Cu)

    keepout = pcbnew.ZONE(board)
    keepout.SetIsRuleArea(True)
    keepout.SetZoneName("antenna keep-out")
    keepout.SetLayerSet(both)
    keepout.SetDoNotAllowTracks(True)
    keepout.SetDoNotAllowVias(True)
    keepout.SetDoNotAllowPads(True)
    keepout.SetDoNotAllowZoneFills(True)
    keepout.SetDoNotAllowFootprints(False)
    rect_outline(keepout, *KEEPOUT)
    board.Add(keepout)

    gnd = board.FindNet("GND")
    for layer in (pcbnew.F_Cu, pcbnew.B_Cu):
        z = pcbnew.ZONE(board)
        z.SetLayer(layer)
        z.SetNet(gnd)
        z.SetZoneName(f"GND {board.GetLayerName(layer)}")
        z.SetLocalClearance(pcbnew.FromMM(0.3))
        z.SetMinThickness(pcbnew.FromMM(0.25))
        z.SetThermalReliefGap(pcbnew.FromMM(0.3))
        z.SetThermalReliefSpokeWidth(pcbnew.FromMM(0.5))
        z.SetPadConnection(pcbnew.ZONE_CONNECTION_THERMAL)
        rect_outline(z, 0, 0, W, H)
        board.Add(z)

    logo = pcbnew.FootprintLoad(
        str(Path(path).parent / "libraries" / "WirelessCAN.pretty"), LOGO[0]
    )
    logo.SetPosition(mm(LOGO[1], LOGO[2]))
    board.Add(logo)
    logo.Flip(logo.GetPosition(), pcbnew.FLIP_DIRECTION_LEFT_RIGHT)

    for text, x, y, size, layer in LABELS:
        t = pcbnew.PCB_TEXT(board)
        t.SetText(text)
        t.SetLayer(board.GetLayerID(layer))
        t.SetPosition(mm(x, y))
        t.SetTextSize(pcbnew.VECTOR2I(pcbnew.FromMM(size), pcbnew.FromMM(size)))
        t.SetTextThickness(pcbnew.FromMM(size * 0.15))
        if layer.startswith("B."):
            t.SetMirrored(True)
        board.Add(t)

    pcbnew.ZONE_FILLER(board).Fill(board.Zones())
    pcbnew.SaveBoard(path, board)
    print(f"placed {len(PLACEMENT)} footprints, outline {W} x {H} mm, 2 GND pours, 1 keep-out")


if __name__ == "__main__":
    main(sys.argv[1])
