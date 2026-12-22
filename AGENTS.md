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
- `docs/firmware.md` — the firmware design: forwarding rules, the ESP-NOW wire protocol, config
  and the plan. Read it before changing the firmware, and add to it rather than re-deciding.
- `src/` — firmware (Rust, ESP32-C3), a Cargo workspace like DroidPowerSense's: `src/core/`
  (`wcan-core`, all logic, `no_std`, host-tested) and `src/firmware/` (`wcan-firmware`, thin
  adapters).
- `bootloader/` — the ESP-IDF bootloader with rollback and the two-slot partition table, for
  firmware updates over CAN; `espflash.toml` points `cargo flash` at them. Rebuild it only as its
  README says.
- `standoff/` — the printable 10 mm mounting standoff (Fusion `.f3d` source, with STEP/STL
  exported from it).
- `CHANGELOG.md` — every firmware release's notes, newest first; `scripts/changelog.py` reads it
  (see [Releases](#releases)).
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

## Firmware

Rust on DroidPowerSense's stack (esp-hal, esp-rtos/embassy, esp-radio for ESP-NOW). The DroneCAN
code comes from PunderCAN's shared Rust crate (`rust/` in PunderCAN), pinned by tag; don't copy
DroneCAN types or logic into this repo. The ESP-NOW wire protocol in `docs/firmware.md` is shared
with the C++ client library: change it only with a version bump and updated golden vectors.

**Test coverage**
- All new logic gets unit tests that run on the host (`cargo test`) with no hardware. Do not add
  test dependencies that need the ESP32 or physical hardware.
- Keep hardware-touching code (TWAI, ESP-NOW, flash and USB console adapters) thin; put packing,
  batching, sequence tracking, forwarding, loop detection and config parsing in `wcan-core`.
- Every bug fix gets a regression test that would have caught it.
- Coverage thresholds catch regressions; they are not targets. Don't lower one to get a PR
  through.

**Build verification**
- Verify the real firmware build locally (`cargo fw`) before pushing. Fix a broken build before
  opening or merging a PR.
- The C3 is `riscv32imc`, with no atomic instructions: use `portable-atomic` or critical-section
  mutexes.

## Releases

**Every firmware release has an entry in `CHANGELOG.md`, and that entry is its release notes**:
the GitHub release page shows it. Lead with what matters most: anything a builder must do before
updating, then new features, then fixes. This is Amidala's and DroidPowerSense's changelog setup
(`scripts/changelog.py` is the same script, pointed at this repo).

CI's `changelog` job runs on every PR and fails if `version` in `src/firmware/Cargo.toml` has no
dated entry (`python3 scripts/changelog.py check`). So a version bump brings its entry in the same
PR. Every entry is a release: there's no `## Unreleased` section (the check refuses one), so the
changelog only ever lists what shipped. Whoever bumps the version writes the entry from the PRs
since the last release (`git log --oneline vX.Y.Z..HEAD`).

To cut a release:
1. Open a PR that bumps `version` in `src/firmware/Cargo.toml` (and `src/core/Cargo.toml`, to
   match) and adds the entry, newest first, in the form
   `## [X.Y.Z](https://github.com/PunderWorks/WirelessCAN/releases/tag/vX.Y.Z) - YYYY-MM-DD`.
   Use `###` headings inside it (Before you update, Added, Changed, Fixed, ...), and give PR
   numbers.
2. Once it lands, publish the release from that commit, with the notes taken from the changelog:
   ```
   gh release create vX.Y.Z --target main --title vX.Y.Z --notes-file <(python3 scripts/changelog.py notes X.Y.Z --release)
   ```
   `--release` adds the "Installing" section. Publishing starts `release.yml`, which builds the
   firmware from the tag and attaches `wirelesscan-X.Y.Z-app.bin`, the image Amidala sends over
   CAN. It fails, attaching nothing, if the tag doesn't match the version or has no changelog
   entry (`scripts/changelog.py tag`). Run it by hand with the tag to rebuild a release's image.
3. Fix a typo in a published release's notes in `CHANGELOG.md` too, or the next look at the file
   disagrees with the release page.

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
