# Wireless CAN

A board that bridges a local CAN bus to other boards over ESP-NOW, so CAN frames reach buses that
have no wire between them. It is the CAN counterpart of Greg Hulette's Wireless Communication
Board (WCB), which does the same for serial devices.

## Design principles

Requirements and the decisions behind them go in [PCB/README.md](PCB/README.md). Read it before
changing the hardware, and add to it rather than re-deciding something already settled there.

- Keep it small and inexpensive. Don't add parts the job doesn't need.
- Prefer common parts (several makers, broadly stocked, one package per name).

## Repository layout

- `PCB/` — hardware. `PCB/stackup/` holds the Stackup design (`board.kdl`, `parts.kdl`),
  `PCB/datasheets/` the manufacturer datasheets (fetched with the `pcb-design` skill's
  `datasheet.py`, with source URL and hash in `manifest.json`), and the KiCad project
  (`WirelessCAN.*`) lives beside them.
- `src/` (with `include/` and `test/` once they exist) — firmware (PlatformIO, ESP32). Not
  started yet.
- `standoff/` — the printable 10 mm mounting standoff (Fusion `.f3d` source, with STEP/STL
  exported from it).
- `scripts/pcb/` — KiCad Python helpers (`place_v1.py` made the starting layout; don't rerun it
  once routing has started).
- `ci/` — the Cargo-locked Stackup CLI (`ci/stackup/`), the PCB sync check and the KiCad
  installer the workflow uses.
- `manifest.kdl` — pins the Stackup parts library (`stackup-eda/library`) by commit.

## Hardware design (Stackup)

The electrical design is Stackup KDL, not KiCad schematics (there are none). Hardware work
(circuit, parts, KDL, KiCad layout, BOM, fab orders) follows the `pcb-design` skill.

- Check the design with `stackup check PCB/stackup/board.kdl --locked`.
- After any change to the KDL, sync `PCB/WirelessCAN.kicad_pcb` from it with the Stackup KiCad
  plugin (never edit footprint nets by hand) and commit the PCB with the KDL. Footprints record
  their `board.kdl` line, so even reordering lines needs a resync.
- A part that isn't specific to this board belongs in the Stackup library, not in the board's
  `parts.kdl`.
- Logos are KiCad `board_only` footprints; the sync leaves them alone.
- SMD parts are assembled by JLCPCB; through-hole connectors and headers are hand-soldered. Give
  every hand-soldered part `hand=#true` in `board.kdl`, so the sync excludes it from the position
  files and the assembly BOM. Don't set those attributes by hand.
- CI (`.github/workflows/ci.yml`) runs the Cargo-locked Stackup check (`ci/stackup/`, CLI
  0.3.0) and the PCB sync check (`ci/check_pcb_sync.py`, against the Stackup v0.3.0 KiCad
  plugin) on changes to `PCB/`, `ci/` or `manifest.kdl`. The only required check on `main`
  should be `CI Result`; add any new job to its `needs` list.
- Export the purchasing BOM with
  `stackup bom PCB/stackup/board.kdl --locked -o wirelesscan-bom.csv`. Keep `value=`
  human-readable; put exact purchasing choices in `manufacturer=`, `mpn=` and distributor fields.
- Production files live in `PCB/production/{bom,gerbers,placement,jlcpcb,misc}`, the layout
  Amidala and SnipsControllers use. Regenerate them all with
  `python3 scripts/pcb/export_production.py` (see "Regenerating production files" in
  `PCB/README.md`) after syncing the PCB, and commit them with the change.

## Firmware (once it exists)

**Test coverage**
- All new logic gets unit tests in `test/`, running on the native PlatformIO environment
  (`pio test -e native`) with no hardware. Do not add test dependencies that need Arduino or
  physical hardware.
- Keep hardware-touching code (TWAI, ESP-NOW and NVS wrappers) thin; put frame filtering,
  packing, routing and loop prevention in plain, hardware-agnostic code that is compiled and
  covered natively.
- Every bug fix gets a regression test that would have caught it.
- Coverage thresholds catch regressions; they are not targets. Don't lower one to get a PR
  through.

**Build verification**
- Verify the real firmware build locally (`pio run`) before pushing. Fix a broken build before
  opening or merging a PR.

## Git workflow

**All changes go through pull requests — never push directly to `main`.** History is linear:
rebase, never merge. Land PRs with `gh pr merge --rebase`. The remote is `thePunderWoman`
(`PunderWorks/WirelessCAN`).

1. Create a feature branch, make the changes, then open a PR:
   ```
   git push thePunderWoman <branch>
   gh pr create ...
   ```
2. Because PRs land by rebase, `git branch -d` and `--merged` won't recognize a landed branch.
   Confirm via `git log --oneline` or `gh pr view <branch> --json state`, then
   `git branch -D <branch>`.
