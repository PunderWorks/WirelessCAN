# Standoff

A printable base that holds the Wireless CAN board 6 mm above a 4 mm plate (10 mm overall).
Modelled in Fusion; `WirelessCAN-standoff.f3d` is the editable source (sizes are user parameters),
and the `.step` and `.stl` are exported from it. Print it base-down; it needs no supports.

| Feature | Size |
|---|---|
| Base | 48 × 32 × 4 mm (the board outline), 2 mm corner radius |
| Posts | Ø7 × 6 mm, on the board's three M3 holes (H1, H2, H3), 1 mm fillet at the root |
| Post holes | Ø2.5 × 9 mm deep (1 mm floor): M3 self-tapping (or thread-forming) screws, M3 × 8–10 through the board. Longer than 10 mm can poke through the bottom |
| Screw slots | Two, at 10 mm either side of the board centre on its horizontal centre line, 3.4 mm wide with 6 mm of front-to-back travel, counterbored 6.4 mm wide × 2 mm deep for M3 pan or button heads (2 mm floor under the head) |

Post positions, from the board's bottom-left corner seen from the top (KiCad positions, with y
measured from the bottom edge):

| Hole | x | y |
|---|---|---|
| H1 | 4.0 | 17.5 |
| H2 | 26.8 | 28.0 |
| H3 | 30.3 | 3.9 |

The slots run front to back rather than side to side because side-to-side travel would bring the
left counterbore into H1's post. Each counterbore stays at least 1.4 mm clear of every post fillet.

**Mounting.** Screw the base down through the slots, then screw the board onto the posts. To use
adhesive hook-and-loop (Velcro) instead, use the flat underside: all 48 × 32 mm of it is flat apart
from the two 3.4 mm slots, which a strip can cover. The plain areas are 12 × 32 mm on each side and
16 × 32 mm between the slots.

**Clearance.** The 6 mm posts leave room for the trimmed leads of the through-hole WAGO, JST-XH and
jumper. The base stops at the board outline, so nothing sits under the ESP32-C3 antenna, which hangs
off the top edge.

If the mounting holes move in `PCB/WirelessCAN.kicad_pcb`, move the posts to match and re-export.
