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
| One isolated network per droid | Set up once over the USB console or web installer: a network ID and a 128-bit key, the same on every member. Members find each other; there are no MAC lists. Every packet is authenticated with the key (wire protocol v2, decided 2026-12-21), so nobody nearby can inject or replay frames. Frames aren't encrypted: they are droid commands, not secrets. |
| Static node IDs, block 40–49 | Set per board in config. The block is clear of Amidala (10), DPS (60–62) and the bridge block (70–99), and goes into PunderCAN's `punder_can/node_ids.h` so every board checks the same numbers. |
| Replaces the WCB link | A device never runs WCB and WirelessCAN at once, for now (decided 2026-12-21). On Amidala, turning one on turns the other off. While WirelessCAN is on, WCBClient isn't started, so the client library owns the ESP-NOW callbacks. WCB packets on the channel are still ignored, and WCB ignores ours. |
| Amidala is the body gateway | Decided 2026-12-21: no WirelessCAN board in the body. Amidala bridges its body bus to the air with the client library's gateway mode, which must keep forwarding while Amidala's loop is busy ([Client library](#client-library-c)). |
| Separate client library | A C++ PunderCAN `CanBus` adapter over ESP-NOW, plus a monitor mode. Amidala adopts it behind an enable option. Any ESP32 without CAN ports can then be a node. |
| Classic CAN 2.0, 1 Mbit/s, 80 % sample point | PunderCAN's bit timing. 29-bit frames are the norm; 11-bit and RTR frames are forwarded too. |

## Roles

| Role | Who | Wire | Air |
|---|---|---|---|
| **Gateway** | WirelessCAN board; Amidala with both TWAI and the air enabled | Yes | Yes |
| **Air node** | An ESP32 running the client library in node mode | No | Yes |
| **Monitor** | The client library in monitor mode (Amidala's logger) | Optional | Receive only |

Every role is a *peer*: a member of the network, holding its network ID and key. Peers find each
other on the air ([Discovery](#discovery)). A gateway is an air node that also has a wire.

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
`make_packets.py`, an encoder of this spec independent of both codes), so any layout drift fails
CI on one side. All multi-byte fields are little-endian.

This is version 2. Version 1, which accepted packets by sender MAC from a configured peer list,
never shipped and isn't supported.

Payloads stay within ESP-NOW v1's 250 bytes, so every ESP-IDF version and every peer can receive
them. ESP-NOW v2's 1470 bytes may come in a later version, negotiated in `HELLO`.

### Authentication

Every packet ends with an 8-byte tag: SipHash-2-4, keyed with the network's 128-bit key, over a
4-byte *binding* followed by the packet up to the tag. The tag is the 64-bit result,
little-endian.

- **The binding** is the receiver's `boot_id` for packets sent to one peer (`HELLO`, `FRAMES`),
  and 0 for the broadcast `ANNOUNCE`. A packet sent to a peer verifies only at that peer, and only
  until it restarts. A recording can't be replayed into a later boot, and within one boot the
  sequence rules below reject repeats.
- **Order of checks:** magic, length, version, network ID, the kind's fixed length, then the tag.
  Nothing about the sender (peer table, sequence state, online time) changes until the tag
  verifies. A packet that fails is counted as rejected and dropped.
- **Why SipHash-2-4:** a keyed MAC designed for short messages, with a 128-bit key and a 64-bit
  tag (a forgery succeeds with odds of 2⁻⁶⁴ per try). It is a few dozen lines in Rust, C++ and
  Python with published test vectors, needs no hardware, and costs tens of microseconds per
  full packet on the C3. That matters because `FRAMES` are tagged once per receiver.
- **The key** is random, made at setup (`set key new`, or by the web installer), and copied to
  every member of the droid's network. Anyone holding it is a member. Changing it means setting
  the new one everywhere.

### Header (20 bytes, every packet)

| Offset | Field | Type | Notes |
|---|---|---|---|
| 0 | magic | `u8[2]` | `0xA5 0x43`. Not printable ASCII, so it never starts a WCB packet (whose first field is the network password, a C string). |
| 2 | version | `u8` | 2 |
| 3 | kind | `u8` | 0 `FRAMES`, 1 `HELLO`, 2 `ANNOUNCE` |
| 4 | network_id | `u32` | Chosen at setup. A packet with another ID is dropped before its tag is checked: it is another droid's, or noise. |
| 8 | boot_id | `u32` | Random and nonzero at each boot. Peers bind the packets they send this sender to it. |
| 12 | seq | `u32` | Unicasts (`HELLO`, `FRAMES`) count per receiver: +1 per packet sent to that peer, so a receiver sees every number and a gap is a loss. A peer added to the sender's table starts above every number already sent to anyone, so a peer dropped and found again never sees the numbers go back. `ANNOUNCE` has its own count, which receivers don't track. 32 bits don't wrap in practice (years at full load), so sequence tracking never resets within a boot. |
| 16 | time_us | `u32` | The sender's clock when the first frame in the packet was received (`FRAMES`), or when sent. Lets a monitor line up frames and measure latency; never used to decide anything. |

Then the kind's body, then the 8-byte tag.

### `FRAMES`

The header, then 1 to 17 frame records back to back, then the tag. The receiver reads records up
to the tag; a record that runs past it makes the whole packet invalid (counted, dropped).

| Offset | Field | Type | Notes |
|---|---|---|---|
| 0 | id | `u32` | Bits 0–28: CAN ID (11 or 29 bits). Bit 29: extended. Bit 30: RTR. Bit 31: 0, reserved. |
| 4 | dlc | `u8` | Bits 0–3: data length 0–8. Bits 4–7: 0, reserved. |
| 5 | data | `u8[dlc]` | No data bytes for RTR. |

A full record is 13 bytes, so 17 fit (20 + 17 × 13 + 8 = 249).

### `HELLO`

Sent to each known peer once a second, bound to that peer's `boot_id`. A verified `HELLO` makes
its sender *online* for 3 s, which is what unicast delivery and link stats go by. A receiver
ignores bytes between `max_payload` and the tag, so a later minor revision can extend it.

| Offset | Field | Type | Notes |
|---|---|---|---|
| 20 | role | `u8` | 0 gateway, 1 air node, 2 monitor (the same values as LinkStatus's `ROLE_*`) |
| 21 | node_id | `u8` | The sender's DroneCAN node ID, 0 for a monitor without one |
| 22 | uptime_s | `u32` | |
| 26 | sw_version | `u8[2]` | Major, minor |
| 28 | max_payload | `u16` | 250 for now (ESP-NOW v1) |

38 bytes with the tag.

### `ANNOUNCE`

Broadcast once a second and once at boot, bound to 0. It says "a member is at this MAC, with this
`boot_id`", which is all another peer needs to send it a `HELLO`. A receiver ignores bytes between
`node_id` and the tag.

| Offset | Field | Type | Notes |
|---|---|---|---|
| 20 | role | `u8` | As in `HELLO` |
| 21 | node_id | `u8` | As in `HELLO` |

30 bytes with the tag.

### Discovery

- A verified `ANNOUNCE` from a MAC not in the peer table adds it, if there's room. A verified
  `ANNOUNCE` from a known peer updates the `boot_id` its packets are bound to; the latest one wins.
- On a new peer, or a known peer announcing a new `boot_id`, a peer answers at once with a `HELLO`
  rather than at its next second. The other side, which then has a `HELLO` from a new member,
  answers the same way, so the link is up within a few milliseconds of a boot.
- **Sequence rules.** Per peer, the receiver keeps the sender's current `boot_id` and its last
  accepted `seq` of a `HELLO` or `FRAMES`. A packet from the current boot must be ahead of the
  last (repeats and older packets are duplicates, gaps are counted as lost). A `HELLO` or `FRAMES` with a new `boot_id`
  starts tracking that boot, and the previous one is *retired*. A packet from a retired boot (the
  last 4 per peer are kept) is rejected, which stops a recording made earlier in this receiver's
  boot from being replayed after the sender restarts. An `ANNOUNCE` from a retired boot is
  ignored too.
- A verified `HELLO` or `FRAMES` from a MAC not in the table adds it too (a peer that dropped
  this board from a full table and found it again).
- **The table** holds 6 peers (LinkStatus's cap). When it is full, a new member replaces the peer
  that has been offline longest (since its last `HELLO`, or since it was added if it sent none),
  if that is more than 30 s; otherwise it is ignored and counted (`peers_full`). The firmware registers each peer's MAC with ESP-NOW for unicast and removes it
  when replaced.
- A replayed `ANNOUNCE` can at most point a peer at a stale `boot_id` until the genuine sender's
  next `ANNOUNCE`, a second later, or take a free table slot. It can't make a peer online or get a
  frame accepted.

### Delivery

- **FRAMES go unicast to every online peer**, each tagged for that peer, so the radio's own
  acknowledge-and-retry applies. DroneCAN drops a whole multi-frame transfer if one frame is lost,
  and firmware updates through the air would suffer most from broadcast's lack of retries. With 2–4
  peers, sending once per peer costs little.
- **Monitors are peers too**: they announce and send `HELLO`, so they get every packet, and a
  monitor sees the bus as each gateway saw it, with per-sender loss and duplicate counts. A
  monitor sends no `FRAMES`.
- **Batching.** A gateway sends a FRAMES packet when the next frame won't fit, when the oldest
  queued frame is 1 ms old (configurable), or at once for a frame of DroneCAN priority 8 or more
  urgent (safety and events). The priority is CAN ID bits 24–28.
- **Air rate.** ESP-NOW's default rate is 1 Mbit/s 802.11b, where a 250-byte packet takes about
  2 ms of airtime. The firmware sets a faster rate per peer (to be chosen on the bench, see
  [Bench](#bench-checklist)). A full 1 Mbit/s CAN bus is about 7,000 frames/s, which is about 410
  full packets/s per peer; typical droid traffic is far lower. A firmware update read through the
  air is 38 frames per 256 bytes, with one read in flight, so it paces itself.
- **Overflow.** When the wire transmit queue is full, the frame with the highest CAN ID (least
  urgent) is dropped and counted. When the air queue is full, the same. Nothing blocks.

## Network setup and config

Set once per board over USB, from the console or the web installer (which drives the same console
over WebSerial). Changes are staged: `save` writes them to flash and `reboot` applies them.

| Setting | Default | Notes |
|---|---|---|
| `network_id` | none (the board doesn't use the air until set) | `u32`, 1–8 hex digits with or without `0x`, not 0 (clients use 0 for unset). `set network_id new` picks a random one on the first board; copy it to the others. The web installer generates one per droid. |
| `key` | none (the board doesn't use the air until set) | 128 bits, 32 hex digits in either case, not all zero (clients use that for unset). `set key new` makes a random one on the first board; copy it to the others with `set key <hex>`. `show` says only whether it is set; `key` prints it. The web installer generates one per droid with the network ID. |
| `channel` | 1 | 1–13. Must match every peer. Amidala's soft AP sets its channel (`wifichannel`, default 1, which WCB boards also use). |
| `node_id` | none (the node stays off the bus until set) | 40–49 (PunderCAN `node_ids`); the console refuses anything else |
| `bitrate` | 1000000 | 500000 also allowed, for buses that aren't PunderWorks. PunderCAN's TWAI timing, 80 % sample point. |
| `batch_us` | 1000 | 100–20000 |
| `phy_rate` | `1m` (ESP-NOW's own default) | `1m 2m 5.5m 11m` (802.11b) or `6m 12m 24m 54m` (802.11g), set per peer. The default changes once the bench picks one. |

The board is on the air only with a network ID and a key. Until then it bridges nothing, and the
console and the log say so.

**Console.** Line-based text on the USB-C port, shared with the log: `help`, `show`, `mac`,
`set <setting> <value>`, `key`, `defaults`, `save`, `reboot`, `stats`. Line editing, parsing, validation and the `stats` report live in `wcan_core::console` and
are unit-tested; the firmware only moves bytes.

**Flash record.** 64 bytes, in two slots: the first two 4 KiB sectors of the `nvs` data partition
(at 0x9000, in espflash's default table and in the OTA table to come). Each save goes to the slot
not holding the newest record, with a sequence number one higher, so losing power mid-save keeps
the previous settings. A blank, damaged or out-of-range record (a zero network ID or key included) is ignored.

| Offset | Field | Notes |
|---|---|---|
| 0 | magic | `"WCFG"` |
| 4 | layout | 2 (layout 1, with a peer list, never shipped and reads as no record) |
| 5 | flags | bit 0: `network_id` set; bit 1: `node_id` set; bit 2: `key` set |
| 6 | channel | |
| 7 | node_id | |
| 8 | network_id | `u32` |
| 12 | seq | `u32`, wrapping; the newer slot is the one less than half the range ahead |
| 16 | bitrate | 0 = 1 Mbit/s, 1 = 500 kbit/s |
| 17 | phy_rate | index in the list above |
| 18 | reserved | 0 |
| 20 | batch_us | `u32` |
| 24 | key | 16 bytes |
| 40 | reserved | 0 |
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

- It is PunderCAN's node core (`dronecan::node_core::Node`, since v0.11.0), with the board's
  health, LinkStatus and update requests added in `wcan_core::node`. Like every PunderCAN node, it
  keeps a table of the nodes it hears and asks each GetNodeInfo once (after a delay set by its own
  ID, so boards don't ask at once). The update's `file.GetInfo` and `file.Read` go as one-try
  calls; the update times out and retries on its own.
- It listens for 1.5 s after starting before it transmits. A NodeStatus from its own ID while it
  listens, or later with an uptime more than a second off its own, means another node has the ID:
  it stops transmitting until restarted, and `stats` says so.
- NodeStatus every second at priority 24: mode OPERATIONAL, the vendor-specific status code the
  number of online peers.
- GetNodeInfo answered with the name `com.punderworks.wirelesscan`, the PunderWorks app descriptor
  (placed in `.flash.appdesc.punderworks`, as on DPS, so GetNodeInfo and the image can't
  disagree), hardware version 1.0 and the eFuse MAC zero-padded as the unique ID.
- Health: OK; WARNING when a known peer other than a monitor (monitors come and go) is offline
  (after a 5 s grace period from boot) or an
  echo was counted in the last 10 s; ERROR when CAN is bus-off.
- The node sees every frame the gateway takes from the wire and puts on it from the air, since
  TWAI doesn't show a controller its own transmissions. Its own frames go to both the wire and the
  air, like any frame from this bus.
- **`punderworks.wireless.LinkStatus`** (message 20700, priority 24, 1 Hz), in PunderCAN since
  v0.7.0. A peer's node and role come from its `ANNOUNCE` or `HELLO`.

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
- Reports the Wi-Fi MAC in use, for display. With discovery, nothing is configured by MAC.
- A device never runs WCB and WirelessCAN at once (for now), so while WirelessCAN is on, the
  library registers the ESP-NOW receive and send callbacks itself. Amidala runs `WIFI_AP_STA` with its own soft AP and never joins a router, so
  ESP-NOW rides the AP's channel.
- **Gateway mode on Amidala must not depend on its loop.** Amidala is the body gateway, and its
  loop can block for seconds (a Wi-Fi firmware upload, for one). A stalled gateway stops all
  traffic between the body and the dome, safety stops included. So forwarding runs in its own
  FreeRTOS task: TWAI receive, the air queue and batching, the wire queue, discovery and
  `HELLO`s. It shares nothing with the loop but lock-free rings (the monitor ring, and frames
  from Amidala's own node). Amidala's own node's frames go to the air through the gateway too,
  since TWAI doesn't hear its own frames ([Forwarding rules](#forwarding-rules), rule 4).
- Amidala builds it only for the ESP32-S3 V2 and later (`AMIDALA_HAS_CAN`).

### Amidala's answers (2026-12-21)

- **Gateway, monitor and node.** Amidala suggested monitor only, with a body WirelessCAN board as
  the gateway. Jessica decided Amidala is the body gateway, so gateway mode is needed from the
  start, in its own task (above). The monitor ring and `EspNowBus` are in the library too.
- **Updates need nothing new on Amidala.** Its Network page stages any image carrying a PunderCAN
  app descriptor, and offers Update for nodes whose name and hardware match. It already names
  `com.punderworks.wirelesscan` "WirelessCAN". Amidala doesn't check the chip; the board's updatee
  does. Releases should publish the app image alone, like DroidCANBridge's `-app.bin`.
- **API** (non-blocking, no heap after `begin`):
  - `begin(const Config&)`, after `WiFi.softAP()`. The config holds enable, network ID, key,
    channel, mode (monitor, node or gateway), and caller-provided ring storage (Amidala puts it in
    PSRAM).
  - `poll(nowMs)` from the loop: bounded work, safe at any rate, including after a stall of
    seconds.
  - `readMonitor(Entry*, max)` drains the ring. On overflow it drops the oldest and counts it, and
    it never blocks the Wi-Fi task. The ring is single-producer, single-consumer, with no locks in
    the callback.
  - Per-link stats, `macInUse()`, and `EspNowBus` for node mode.
  - Live setters (enable, network ID, key), because Amidala applies settings without a reboot.
  - The logic half has no Arduino or ESP-IDF headers, so Amidala can test against it natively.
- **Settings live in Amidala** (`config.txt`: enable, mode, network ID, key), set from its Network
  page and console. The key is write-only there and left out of config backups. The library
  persists nothing.
- **MAC.** The library reports the MAC in use, and never sets it. With discovery, a MAC change
  needs no reconfiguration anywhere.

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

**Decided (Jessica, 2026-12-21): none of these, for now.** A device never runs WCB and WirelessCAN
at once: on Amidala, turning one on turns the other off. So while WirelessCAN is on, the client
library registers the ESP-NOW callbacks itself. Running both at once would need one of the options
above.

## PRs

1. This document, and AGENTS.md updated for Rust.
2. PunderCAN: the `rust/` crate extracted from DPS, then DPS adopts it (DPS and PunderCAN sessions).
3. Skeleton: workspace, toolchain pin, CI, firmware that boots and logs on the USB console.
4. Core: codec and golden vectors, sequence tracking, peers, batching, forwarding, loop detection,
   with the simulated network test.
5. Adapters: TWAI, ESP-NOW, config storage and console. End-to-end bridging works here.
6. DroneCAN node and LinkStatus (after the PunderCAN DSDL PR).
7. Firmware update over CAN.
8. Client library (WirelessCANClient), then Amidala's enable option and gateway (Amidala session).
9. Wire protocol v2: the key, authentication and discovery, in the firmware and golden vectors;
   the client library follows.

## Open

- The bench must check that tagging every unicast costs the C3 little at full load (SipHash per
  receiver), and how quickly peers find each other after a power-up.
- The boot ID and `set key new` need true random numbers. The firmware runs the C3's ADC entropy
  source until the radio starts (the radio is a source itself, and the two don't share the SAR
  ADC). If the radio fails to start, `set key new` refuses and asks for a key in hex.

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
