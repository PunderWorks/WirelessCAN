# WirelessCAN firmware design

Status: **draft for review** (2026-12-21). Code follows this document one PR at a time. Add to it
rather than re-deciding something settled here. The hardware is described in
[PCB/README.md](../PCB/README.md); the CAN bus and its DroneCAN rules are in PunderCAN's
[docs/design.md](https://github.com/PunderWorks/PunderCAN/blob/main/docs/design.md).

## Goal

A droid's CAN bus is split by things a wire can't cross easily: the slip ring under the dome, the
removable dome itself. WirelessCAN joins those pieces into **one logical CAN bus** over ESP-NOW.
Every frame sent on any piece reaches every other piece, so DroneCAN nodes behave as if they shared
one wire, and Amidala's CAN monitor sees the whole droid's traffic.

Typical droid (others will have more or fewer pieces):

```
   body bus ── Amidala (air node, built in) ─┐
                                             │  ESP-NOW, one network per droid
   dome plate bus ── WirelessCAN gateway ────┤
                                             │
   dome bus ── WirelessCAN gateway ──────────┘
```

## Decisions

Decided with Jessica on 2026-12-21 unless marked otherwise.

| Decision | Notes |
|---|---|
| Rust, on DroidPowerSense's stack | esp-hal 1.x, esp-rtos/embassy, esp-radio (ESP-NOW), esp-bootloader-esp-idf. Same toolchain pin as DPS. |
| Shared Rust DroneCAN crate in PunderCAN | Extracted from DPS's `dps-core` into PunderCAN `rust/`. Both DPS and WirelessCAN depend on it by tag. See [Shared crate](#shared-rust-dronecan-crate). |
| One gateway per wired segment | A *segment* is one piece of wire: body, dome plate, dome. Each has exactly one air node. Two gateways on one wire is a fault the firmware detects ([Loop detection](#loop-detection)). |
| Single hop, no relaying | Every air node hears every other directly. |
| No filtering | Every frame goes to every node, so Amidala can log everything. |
| One isolated network per droid | Set up once over the USB console or web installer: a network ID and the list of peer MACs. No encryption. |
| Static node IDs, block 40–49 | Set per board in config. The block is clear of Amidala (10), DPS (60–62) and the bridge block (70–99), and goes into PunderCAN's `punder_can/node_ids.h` so every board checks the same numbers. |
| Replaces the WCB link, coexists with it | Own packet format on the same channel. WCB packets are ignored, and WCB ignores ours. |
| Separate client library | A C++ PunderCAN `CanBus` adapter over ESP-NOW, plus a monitor mode. Amidala adopts it behind an enable option. Any ESP32 without CAN ports can then be a node. |
| Classic CAN 2.0, 1 Mbit/s, 80 % sample point | PunderCAN's bit timing. 29-bit frames are the norm; 11-bit and RTR frames are forwarded too. |

## Roles

| Role | Who | Wire | Air |
|---|---|---|---|
| **Gateway** | WirelessCAN board; Amidala with both TWAI and the air enabled | Yes | Yes |
| **Air node** | An ESP32 running the client library in node mode | No | Yes |
| **Monitor** | The client library in monitor mode (Amidala's logger) | Optional | Receive only |

Every role is a *peer*: a MAC in the network's peer list. A gateway is an air node that also has a
wire.

## Forwarding rules

1. **Wire to air.** Every frame received from the local bus is queued for the air.
2. **Air to wire.** Every frame received from the air is queued for the local bus.
3. **Never air to air (split horizon).** A frame from the air is never sent back to the air.
   With one gateway per segment and single hop, this is enough to prevent loops for any number
   of peers, and it meets PunderCAN's "bridges must not echo".
4. **The gateway's own node.** TWAI doesn't receive its own frames, so the gateway's DroneCAN node
   gets both inputs: frames from the wire and frames from the air. Its output goes to both the
   wire and the air. This is how Amidala reaches a gateway's node (status, GetNodeInfo, firmware
   update) from another segment.
5. **Order.** Frames from one sender reach every receiver in the order they were sent. Wire
   transmit is a stable priority queue (lowest CAN ID first, FIFO among equal IDs), so a DroneCAN
   multi-frame transfer, whose frames share one ID, stays in order.
6. **Errors stay local.** CAN error frames, bus-off and arbitration loss are counted, not
   forwarded.

### Loop detection

A second gateway on the same wire would loop: gateway B puts an air frame on the wire, gateway C
on the same wire hears it and sends it back to the air, B puts it on the wire again, and so on.
Air delivery isn't simultaneous, so C may hear the frame on its wire before (or without) getting
it over the air. Each gateway keeps two short histories (128 entries, 50 ms each): the frames it
put on the wire from the air, tagged with the peer they came from, and the frames it sent to the
air. It drops a frame as an echo, and counts a `loop_suspect`, when:

| Arrives from | Matches | Meaning |
|---|---|---|
| The wire | A frame it put on the wire from the air | Another gateway here re-sent it |
| The wire | A frame it still has queued from the air | Another gateway here got there first; the queued copy is cancelled too |
| The air | A frame it sent to the air | Its own segment's frame came back through another gateway |
| The air | A frame it already has (on the wire or queued) from a *different* peer | A second copy through another gateway |

A match is used up, so each recorded frame accounts for one echo. With these rules the fault puts
each frame on every wire once, and nothing loops, whatever order the packets arrive in
(`src/core/tests/network.rs`). Any `loop_suspect` sets the gateway's NodeStatus health to
WARNING. A false match needs two segments sending identical frames (ID, DLC and data) within
50 ms; DroneCAN's source node IDs and transfer IDs rule that out. The same peer repeating a frame
is never an echo.

## Wire protocol (ESP-NOW payload)

This is the contract between the Rust gateway firmware and the C++ client library. Both test
suites check the same golden vectors (`protocol/vectors/packets.json`, written by
`make_packets.py`, an encoder of this spec independent of both codes), so any
layout drift fails CI on one side. All multi-byte fields are little-endian.

Payloads stay within ESP-NOW v1's 250 bytes, so every ESP-IDF version and every peer can receive
them. ESP-NOW v2's 1470 bytes may come in a later version, negotiated in `HELLO`.

### Header (16 bytes, every packet)

| Offset | Field | Type | Notes |
|---|---|---|---|
| 0 | magic | `u8[2]` | `0xA5 0x43`. Not printable ASCII, so it never starts a WCB packet (whose first field is the network password, a C string). |
| 2 | version | `u8` | 1 |
| 3 | type | `u8` | 0 `FRAMES`, 1 `HELLO` |
| 4 | network_id | `u32` | Chosen at setup. A packet with another ID is dropped before anything else. |
| 8 | boot_id | `u16` | Random at each boot. A change resets the receiver's sequence tracking for that sender. |
| 10 | seq | `u16` | +1 per packet sent by this sender (all types), wraps. Receivers count gaps (lost) and drop repeats (duplicate). |
| 12 | time_us | `u32` | Sender's clock when the first frame in the packet was received (FRAMES), or when sent (HELLO). Lets a monitor line up frames and measure latency; never used to decide anything. |

### `FRAMES`

The header, then 1 to 18 frame records back to back, filling the rest of the payload. The receiver
reads records until the payload ends; a record that runs past the end makes the whole packet
invalid (counted, dropped).

| Offset | Field | Type | Notes |
|---|---|---|---|
| 0 | id | `u32` | Bits 0–28: CAN ID (11 or 29 bits). Bit 29: extended. Bit 30: RTR. Bit 31: 0, reserved. |
| 4 | dlc | `u8` | Bits 0–3: data length 0–8. Bits 4–7: 0, reserved. |
| 5 | data | `u8[dlc]` | No data bytes for RTR. |

A full record is 13 bytes, so 18 fit after the header (16 + 18 × 13 = 250).

### `HELLO`

Broadcast once a second by every peer, and once at boot. It tells the other peers who is online,
which they need for unicast delivery and link stats. A peer that hears a new peer, or one that
restarted (a new `boot_id`), answers at once with its own HELLO rather than at its next second,
so the link is up within a few milliseconds of a boot. A receiver ignores bytes after
`max_payload`, so a later minor revision can extend HELLO.

| Offset | Field | Type | Notes |
|---|---|---|---|
| 16 | role | `u8` | 0 gateway, 1 air node, 2 monitor (the same values as LinkStatus's `ROLE_*`) |
| 17 | node_id | `u8` | The sender's DroneCAN node ID, 0 for a monitor without one |
| 18 | uptime_s | `u32` | |
| 22 | sw_version | `u8[2]` | Major, minor |
| 24 | max_payload | `u16` | 250 for now (ESP-NOW v1) |

### Delivery

- **FRAMES go unicast to every online peer** (heard a `HELLO` in the last 3 s), so the radio's own
  acknowledge-and-retry applies. DroneCAN drops a whole multi-frame transfer if one frame is lost,
  and firmware updates through the air would suffer most from broadcast's lack of retries. With 2–4
  peers, sending once per peer costs little.
- **Monitors are peers too**: they get every packet, so a monitor sees the bus as each gateway saw
  it, with per-sender loss and duplicate counts.
- **Batching.** A gateway sends a FRAMES packet when the next frame won't fit, when the oldest
  queued frame is 1 ms old (configurable), or at once for a frame of DroneCAN priority 8 or more
  urgent (safety and events). The priority is CAN ID bits 24–28.
- **Air rate.** ESP-NOW's default rate is 1 Mbit/s 802.11b, where a 250-byte packet takes about
  2 ms of airtime. The firmware sets a faster rate per peer (to be chosen on the bench, see
  [Bench](#bench-checklist)). A full 1 Mbit/s CAN bus is about 7,000 frames/s, which is about 390
  full packets/s per peer; typical droid traffic is far lower. A firmware update read through the
  air is 38 frames per 256 bytes, with one read in flight, so it paces itself.
- **Overflow.** When the wire transmit queue is full, the frame with the highest CAN ID (least
  urgent) is dropped and counted. When the air queue is full, the same. Nothing blocks.

## Network setup and config

Set once per board over USB, from the console or the web installer (which drives the same console
over WebSerial). Changes are staged: `save` writes them to flash and `reboot` applies them.

| Setting | Default | Notes |
|---|---|---|
| `network_id` | none (the board doesn't use the air until set) | `u32`, hex. `set network_id new` picks a random one on the first board; copy it to the others. The web installer generates one per droid. |
| `peers` | empty | Up to 6 MACs (the LinkStatus cap). A packet from any other MAC is dropped. Not broadcast, multicast, zero or the board's own. |
| `channel` | 1 | 1–13. Must match every peer. Amidala's soft AP sets its channel (`wifichannel`, default 1, which WCB boards also use). |
| `node_id` | none (the node stays off the bus until set) | 40–49 (PunderCAN `node_ids`); the console refuses anything else |
| `bitrate` | 1000000 | 500000 also allowed, for buses that aren't PunderWorks. PunderCAN's TWAI timing, 80 % sample point. |
| `batch_us` | 1000 | 100–20000 |
| `phy_rate` | `1m` (ESP-NOW's own default) | `1m 2m 5.5m 11m` (802.11b) or `6m 12m 24m 54m` (802.11g), set per peer. The default changes once the bench picks one. |

The board is on the air only with a network ID and at least one peer. Until then it bridges
nothing, and the console and the log say so.

**Console.** Line-based text on the USB-C port, shared with the log: `help`, `show`, `mac`,
`set <key> <value>`, `peer add <mac>`, `peer rm <mac>`, `peer clear`, `defaults`, `save`, `reboot`,
`stats`. Line editing, parsing, validation and the `stats` report live in `wcan_core::console` and
are unit-tested; the firmware only moves bytes.

**Flash record.** 64 bytes, in two slots: the first two 4 KiB sectors of the `nvs` data partition
(at 0x9000, in espflash's default table and in the OTA table to come). Each save goes to the slot
not holding the newest record, with a sequence number one higher, so losing power mid-save keeps
the previous settings. A blank, damaged or out-of-range record is ignored.

| Offset | Field | Notes |
|---|---|---|
| 0 | magic | `"WCFG"` |
| 4 | layout | 1 |
| 5 | flags | bit 0: `network_id` set; bit 1: `node_id` set |
| 6 | channel | |
| 7 | node_id | |
| 8 | network_id | `u32` |
| 12 | seq | `u32`, wrapping; the newer slot is the one less than half the range ahead |
| 16 | bitrate | 0 = 1 Mbit/s, 1 = 500 kbit/s |
| 17 | phy_rate | index in the list above |
| 18 | peer count | 0–6 |
| 20 | batch_us | `u32` |
| 24 | peers | 6 × 6 bytes |
| 60 | CRC-32 | PunderCAN's `crc32` over bytes 0–59 |

The board has no LEDs or buttons, so its state is visible in three places: the USB console
(`stats`), NodeStatus health and mode, and LinkStatus over CAN.

### Firmware tasks

| Task | Does |
|---|---|
| `can::run` | Owns the TWAI. Receives into the gateway and transmits its frames one at a time (so its priority order holds). On bus-off it stops both, recovers and starts again. |
| `radio::receive` | ESP-NOW packets into the gateway. |
| `radio::transmit` | Sends what the gateway has due: HELLO broadcast, FRAMES unicast to each online peer; reports each acknowledgement. Sleeps until the gateway's next deadline or new frames. |
| `node::run` | Ticks the board's node: NodeStatus and LinkStatus when due (at least every 100 ms, so an off-the-air board also discards what its gateway would send), and carries out a firmware update's flash work. Frames reaching the node wake it, and it steps every 20 ms while an update runs. |
| `console::run` | The setup console. |

The tasks share a `Board` (`wcan_core::board`): the gateway and, when `node_id` is set, the node.
It sits behind a critical-section mutex; every lock is short and never awaits. esp-radio
needs a 64 KiB heap for its buffers; the forwarding logic itself never allocates.

## The gateway's DroneCAN node

`wcan_core::node`, from the shared crate. The board has a node only when `node_id` is set, and it
runs whether or not the board is on the air.

- It listens for 1.5 s after starting before it transmits. A NodeStatus from its own ID while it
  listens, or later with an uptime more than a second off its own, means another node has the ID:
  it stops transmitting until restarted, and `stats` says so.
- NodeStatus every second at priority 24: mode OPERATIONAL, the vendor-specific status code the
  number of online peers.
- GetNodeInfo answered with the name `com.punderworks.wirelesscan`, the PunderWorks app descriptor
  (placed in `.flash.appdesc.punderworks`, as on DPS, so GetNodeInfo and the image can't
  disagree), hardware version 1.0 and the eFuse MAC zero-padded as the unique ID.
- Health: OK; WARNING when a configured peer is offline (after a 5 s grace period from boot) or an
  echo was counted in the last 10 s; ERROR when CAN is bus-off.
- The node sees every frame the gateway takes from the wire and puts on it from the air, since
  TWAI doesn't show a controller its own transmissions. Its own frames go to both the wire and the
  air, like any frame from this bus.
- **`punderworks.wireless.LinkStatus`** (message 20700, priority 24, 1 Hz), in PunderCAN since
  v0.7.0. A configured peer not heard yet reports node 0, role 0 and `last_heard_ms` 65535.

  ```
  # punderworks.wireless.LinkStatus (20700)
  uint32 frames_to_air
  uint32 frames_from_air
  uint32 wire_tx_dropped        # frames from the air dropped because the wire transmit queue was full
  uint32 air_tx_failed          # ESP-NOW unicasts not acknowledged after the radio's retries
  uint16 loop_suspect           # frames from the wire matching one this gateway put on the wire
                                # from the air in the last 50 ms (another gateway on this wire)
  uint8 channel
  Peer[<=6] peers               # last field: tail array, no length prefix; nothing may follow it
  ```
  ```
  # punderworks.wireless.Peer (nested type, its own file, no ID)
  uint8 ROLE_GATEWAY = 0
  uint8 ROLE_AIR_NODE = 1
  uint8 ROLE_MONITOR = 2
  uint8 node_id                 # from its HELLO; 0 if none
  uint8 role                    # ROLE_*; values are permanent once shipped
  int8 rssi_dbm                 # last packet
  uint16 last_heard_ms          # saturates at 65535, which means "long ago", not a wrap
  uint32 packets_rx
  uint32 packets_lost           # sequence gaps
  uint32 packets_duplicate
  ```
  The fixed part is 19 bytes and each peer 17: about 70 bytes (11 frames) with three peers, and
  121 bytes (18 frames) at the cap of 6. The cap keeps it within what a receiver (libcanard on
  Amidala) holds while reassembling. On the board, the node's frames go into the gateway's wire
  queue (64 frames) and air queue (72), which count what they drop.
- Firmware updates over CAN as an updatee: see below.

### Firmware update

PunderCAN's flow (PunderCAN docs/design.md, "Firmware update"), from the shared crate's
`update` module, as on DroidPowerSense. `wcan_core::update::Updater` holds the crate's transfer and
confirmer for the node, and hands the firmware only flash work, one op at a time: erase, write a
chunk, activate, restart, confirm, roll back.

- **Start.** A file server (Amidala, or a PC on the bus) sends `BeginFirmwareUpdate` to the
  board's node ID. The node answers, then reads the image with `file.GetInfo` and `file.Read`
  into the OTA slot not running, checking it as it arrives: an ESP32-C3 image, its hash, and a
  PunderWorks app descriptor naming `com.punderworks.wirelesscan` and hardware 1.0. Refused while
  a new image is still unconfirmed, without the two-slot table, or if the bootloader was built
  without rollback (`build.rs` reads `bootloader/sdkconfig`).
- **No conditions of its own.** Forwarding goes on while the image downloads, and the restart
  costs the link about a second, so WirelessCAN passes the crate's `Conditions::READY`.
  NodeStatus shows mode SOFTWARE_UPDATE meanwhile, and WARNING for 10 s after a failure.
- **Through the air.** A board in the dome updates the same way: its requests and the server's
  answers cross like any frame, and the gateway hands the node the answers it puts on the wire.
  A 256-byte read is about 38 frames, three FRAMES packets.
- **Switch.** Once the image is checked, the firmware writes the update marker (slot and source
  node) to `nvs`'s third sector (0xB000), selects the new slot with OTA state New and restarts.
- **Confirm or roll back.** The new image boots as PendingVerify. It is kept once it has been
  online, transmitting without failures and hearing the source node's NodeStatus for 10 s without
  a break, and rolled back if that hasn't happened 60 s after boot. There are no board checks
  beyond the bus: an image that breaks the radio can't hear a server across the air, so it rolls
  back. A pending image on a board without a node (none could have started the update) is kept at
  once.
- **Flash.** Erases and writes suspend the cache, so on a busy bus the TWAI's receive FIFO may
  overflow during a sector erase (tens of milliseconds), as on DPS.

## Firmware layout

A Cargo workspace like DroidPowerSense's:

| Crate | Path | Contents |
|---|---|---|
| `wcan-core` | `src/core/` | All logic, `no_std`, no heap, host-tested: packet codec, batching, sequence tracking, peer table, forwarding queues, loop detection, config parsing and storage format, console commands, the node, LinkStatus assembly, the update's steps. Depends on PunderCAN's crate. |
| `wcan-firmware` | `src/firmware/` | Thin adapters only: TWAI, ESP-NOW, flash, USB console, the OTA glue. Embassy tasks wire them to the core. |

- Target `riscv32imc-unknown-none-elf` (the C3 has no atomic instructions: use
  `portable-atomic` or critical-section mutexes, never `core::sync::atomic` read-modify-write).
- 4 MB flash: the ESP-IDF bootloader with rollback (`bootloader/`, a C3 build of DPS's settings),
  two OTA slots of 0x1F0000, otadata, and `nvs` at 0x9000 holding the two settings slots and the
  update marker. `cargo flash` uses them through `espflash.toml` and erases otadata on every USB
  flash, so the image just written to `ota_0` is the one that starts.
- `cargo test` runs the core's host tests, including a simulated network of several gateways and
  monitors with lossy links. `cargo fw` builds the firmware, `cargo flash` flashes and monitors
  (aliases as in DPS).
- CI: fmt, clippy (host and firmware), `cargo test`, a coverage threshold, and the firmware
  build, each job in `CI Result`'s `needs`.

## Shared Rust DroneCAN crate

Agreed with the DPS and PunderCAN sessions on 2026-12-21; the details are settled in the PunderCAN
PR.

- **Where:** PunderCAN `rust/`, not exported to PlatformIO (`library.json` `export.include` stays
  as is). One tag versions both languages.
- **What moves from DPS** (about 3.7k lines, all no_std and allocation-free): bit reader and writer,
  float16, transfer CRC, frame ID and tail byte, transfer split and reassembly, bit timing, the
  payload traits, the protocol, file and power types, the `punderworks.*` types split by namespace,
  the app descriptor and scanner, the update marker, image check, confirmer and the updatee state
  machine. Chip ID, marker address and sector size become parameters, and DPS's load rule becomes
  a generic "may update now" input.
- **What stays in DPS:** its board mapping, param table, service list and idle rule. The crate gets
  a param-table trait.
- **Checks:** the crate's signature test (DPS's Rust port of pydronecan's) runs against
  PunderCAN's own `.uavcan` files, and the IDs against `docs/ids.md`, so a DSDL change not mirrored
  in Rust fails at once. The upstream `.uavcan` files come from the same pinned DSDL commit as
  `gen_dronecan.py` (one constant, or a check that the pins match), and `check_ids.py` is
  extended rather than given a sibling, so the register has one reader. A golden 80-byte app descriptor fixture is decoded by both the C and the
  Rust tests. Generating the Rust types from DSDL, like the C side, is preferred but may come
  after the first PR.
- **Adapters:** a flash/OTA trait so the esp-bootloader-esp-idf glue is shared between DPS (C5) and
  WirelessCAN (C3). CAN adapters stay per board: DPS uses the C5's CAN-FD controller in classic
  mode, WirelessCAN the C3's TWAI.

## Client library (C++)

[PunderWorks/WirelessCANClient](https://github.com/PunderWorks/WirelessCANClient), depending on
PunderCAN. Specified here because it shares the wire protocol.

- `EspNowBus`: a PunderCAN `CanBus` whose frames go over the air. With it, any ESP32 runs a full
  PunderCAN node with no CAN hardware.
- Gateway mode for Amidala: TWAI plus the air with the same forwarding rules (split horizon, loop
  detection), so Amidala's body bus joins the network.
- Monitor mode, for Amidala's CAN monitor and logs. A pull-style API: Amidala polls a ring of
  received frames from its loop rather than taking callbacks from the Wi-Fi task. Each entry has:
  - the receive time (µs) and the sender's `time_us`;
  - the gateway it came through (MAC and node ID, from its `HELLO`);
  - the raw ID, flags, DLC and data (Amidala decodes DroneCAN itself);
  - RSSI and the packet's sequence number.

  Per link: packets received, lost (sequence gaps), duplicates, packets rejected (bad magic,
  version, network ID or length) and WCB packets ignored.
- Reports the Wi-Fi MAC actually in use at runtime, for the peer lists. On Amidala that is
  WCBClient's MAC while WCB Client is on (WCBClient sets it from the WCB device ID) and the factory
  eFuse MAC otherwise.
- Coexists with a WCB stack (Amidala uses WCBClient 1.9.6) on the same radio and channel during
  the switch from WCB. Amidala runs `WIFI_AP_STA` with its own soft AP and never joins a router,
  so ESP-NOW rides the AP's channel.
- Amidala builds it only for the ESP32-S3 V2 and later (`AMIDALA_HAS_CAN`).

### Amidala's answers (2026-12-21)

- **Monitor first.** Amidala ships monitor mode, and the library supports `EspNowBus` too. Gateway
  mode stays possible in the library but is off by default: a body WirelessCAN board is the better
  gateway, since its radio isn't shared with Amidala's soft AP and WCB, and it never stalls.
  Amidala's loop can block for seconds during a Wi-Fi firmware upload, and a stalled gateway
  breaks traffic between the dome and the body. Whether Amidala ever enables gateway mode is
  Jessica's call.
- **Updates need nothing new on Amidala.** Its Network page stages any image carrying a PunderCAN
  app descriptor, and offers Update for nodes whose name and hardware match. It already names
  `com.punderworks.wirelesscan` "WirelessCAN". Amidala doesn't check the chip; the board's updatee
  does. Releases should publish the app image alone, like DroidCANBridge's `-app.bin`.
- **API** (non-blocking, no heap after `begin`):
  - `begin(const Config&)`, after `WiFi.softAP()` and `WCBClient.begin()`. The config holds
    enable, network ID, channel, peers, mode (monitor, node or gateway), and caller-provided ring
    storage (Amidala puts it in PSRAM).
  - `poll(nowMs)` from the loop: bounded work, safe at any rate, including after a stall of
    seconds.
  - `readMonitor(Entry*, max)` drains the ring. On overflow it drops the oldest and counts it, and
    it never blocks the Wi-Fi task. The ring is single-producer, single-consumer, with no locks in
    the callback.
  - Per-link stats, `macInUse()`, and `EspNowBus` for node mode.
  - Live setters (enable, network ID, peers), because Amidala applies settings without a reboot.
  - The logic half has no Arduino or ESP-IDF headers, so Amidala can test against it natively.
- **Settings live in Amidala** (`config.txt`: enable, mode, network ID, peers, and a key if one is
  added), set from its Network page and console. The library persists nothing.
- **MAC.** The library reports the MAC in use. Amidala shows it and warns if it has changed since
  the network was set up. A second library must never set the MAC: WCBClient already sets it from
  the WCB device ID.

### One ESP-NOW receive callback

ESP-NOW takes one receive callback per device, and whoever registers last silently gets every
packet. WCBClient 1.9.6 registers its own in `begin()` (`WCB_Client.cpp:168`) as a private static,
and it registers a send callback too. So coexisting with WCB needs one of:

- **(a)** WCBClient adds a public hook: a public `handleEspNow(info, data, len)`, or a `begin`
  option that doesn't register its callbacks. This library then registers the only callbacks,
  keeps packets with its magic, and passes the rest on. This is the cleanest option, but it needs a
  WCBClient release from its maintainer (Greg Hulette). Jessica to ask.
- **(b)** A small shared dispatcher that both libraries use. It also needs WCBClient to change.
- **(c)** Interim, receive only: with WCB on, monitor through a promiscuous Wi-Fi callback,
  filtering ESP-NOW action frames for our magic, and leave the ESP-NOW callbacks to WCBClient.
  It's heavier and can't send, but it doesn't touch WCBClient.

**Decided (Jessica, 2026-12-21): none of these for now.** A device on CAN doesn't run WCB, so the
client library registers the ESP-NOW callbacks itself. This also keeps Amidala on its factory MAC
(only WCBClient changes it), so its place in the boards' peer lists stays put. This replaces the
earlier aim of coexisting with WCB on the same radio.

## PRs

1. This document, and AGENTS.md updated for Rust.
2. PunderCAN: the `rust/` crate extracted from DPS, then DPS adopts it (DPS and PunderCAN sessions).
3. Skeleton: workspace, toolchain pin, CI, firmware that boots and logs on the USB console.
4. Core: codec and golden vectors, sequence tracking, peers, batching, forwarding, loop detection,
   with the simulated network test.
5. Adapters: TWAI, ESP-NOW, config storage and console. End-to-end bridging works here.
6. DroneCAN node and LinkStatus (after the PunderCAN DSDL PR).
7. Firmware update over CAN.
8. Client library, then Amidala's enable option (Amidala session).

## Open

- **A monitor must be a peer.** Boards send FRAMES as unicasts to their configured peers, so a
  monitor that isn't in their peer lists hears only HELLOs, unless it sniffs promiscuously
  (option (c)). Amidala suggested gating traffic by network ID, plus a key or MAC tag in the
  packet, rather than by sender MAC. Then a WCB device-ID change wouldn't break the network. That
  is a wire protocol change (version 2, new golden vectors), and needs Jessica's decision. Until
  then, Amidala's MAC goes in every board's peer list, and Amidala warns when its MAC changes.

### Bench checklist

Adds to the hardware checklist in PCB/README.md:

- TWAI at 1 Mbit/s against Amidala and a DPS; 11-bit and RTR frames forwarded.
- Latency, wire to wire through the air, at idle and under load.
- Full 1 Mbit/s bus load: dropped frames, at each candidate `phy_rate`. If the C3 drops frames, the
  ESP32-S3 is the hardware upgrade (PCB/README.md).
- NodeStatus and LinkStatus from each board on Amidala's monitor; GetNodeInfo answered from the
  body and through the air; a duplicate `node_id` stops the second board.
- Firmware update of a dome node through the air, and of a gateway itself.
- Loop detection with two gateways deliberately on one wire.
- Coexistence with a WCB network on the same channel.
- Range and RSSI through the dome with the board in its enclosure.
