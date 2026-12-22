# Changelog

What's changed in each WirelessCAN firmware release, newest first. Each entry
is also that release's notes: the GitHub release page shows it. Lead with what
a builder must do before updating, then new features, then fixes.

A version bump has to bring its entry: CI fails a PR when
`src/firmware/Cargo.toml` names a version with no dated entry here. Every entry
is a release: there's no "Unreleased" section, and the PR that bumps the
version writes its entry. See "Releases" in `AGENTS.md`.

## [0.1.0](https://github.com/PunderWorks/WirelessCAN/releases/tag/v0.1.0) - 2026-12-21

The first firmware for the WirelessCAN board (ESP32-C3). It carries a droid's CAN bus over ESP-NOW between bus segments that have no wire between them (body, dome plate, dome), with Amidala as the body's gateway. That's PRs #10 to #23.

### Before you install
- **Every board in a droid needs the same network ID and key.** Set them over the USB-C console (`set network_id new`, `set key new`, then `key` to copy it to the other boards), with Amidala's soft-AP channel and a node ID from 40 to 49, different on each board. `src/README.md` walks through it. A board with no network ID or key stays off the air.
- **Amidala takes the same network ID and key** in its config, and is the body's gateway. A droid runs either WCB or WirelessCAN, never both at once.
- **Not yet tested on hardware.**

### Added
- **Bridges CAN over ESP-NOW.** Frames from the local bus are batched into packets (up to 17 frames each) and sent to the other boards in the droid. Each board writes what it hears to its own bus. Nothing is filtered, so Amidala sees all traffic. Echoes and loops are detected and dropped. (#13, #14)
- **Wire protocol v2.** Every packet carries the droid's network ID and a SipHash-2-4 tag made with its 128-bit key. Packets from another droid, or with a wrong key, are dropped, and so are replays, even across restarts. (#19)
- **Boards find each other.** There's no MAC to configure: up to 6 peers are found from their announcements and kept up to date. A board that's been gone for more than 30 s makes room for a new one when the table is full. (#19)
- **A DroneCAN node** when the board has a node ID: NodeStatus and `punderworks.wireless.LinkStatus` once a second, and answers to GetNodeInfo. It's built on PunderCAN v0.11.0's node core, and it asks the nodes it hears who they are. (#15, #22, #23)
- **Firmware updates over CAN** from Amidala's Network page, with a rollback bootloader and two OTA slots: an image that doesn't confirm itself is rolled back. Images built for another board or chip are refused. (#16)
- **A setup console on the USB-C port:** `help`, `show`, `set`, `key`, `save`, `reboot`, `defaults` and `stats` (frames each way, drops, echoes, and every peer with its state). Settings are kept in flash, and a zero network ID or an all-zero key is refused. A new key comes from the C3's hardware random number generator. (#14, #19, #20)
- **The design** is in `docs/firmware.md`: forwarding rules, the wire protocol with golden test vectors (`protocol/vectors/`) shared with the WirelessCANClient library, and the settings. (#10, #12, #17, #18, #21)
