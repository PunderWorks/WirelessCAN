"""Writes packets.json, the golden packets for WirelessCAN's ESP-NOW protocol, version 2.

An encoder written from docs/firmware.md ("Wire protocol") alone, independent of the Rust and C++
code it checks, with its own SipHash-2-4 checked against the reference outputs from the SipHash
paper. Run from the repo root:

    python3 protocol/vectors/make_packets.py > protocol/vectors/packets.json

Every packet is decoded as the receiver in `receiver`: its network ID, its key and its boot ID
(the binding a unicast packet must carry).
"""
import json
import struct
import sys

# --- SipHash-2-4 ---------------------------------------------------------------------------------

M64 = (1 << 64) - 1


def rotl(x, b):
    return ((x << b) | (x >> (64 - b))) & M64


def siphash24(key, msg):
    k0, k1 = struct.unpack("<QQ", key)
    v0 = k0 ^ 0x736F6D6570736575
    v1 = k1 ^ 0x646F72616E646F6D
    v2 = k0 ^ 0x6C7967656E657261
    v3 = k1 ^ 0x7465646279746573

    def rnd():
        nonlocal v0, v1, v2, v3
        v0 = (v0 + v1) & M64; v1 = rotl(v1, 13); v1 ^= v0; v0 = rotl(v0, 32)
        v2 = (v2 + v3) & M64; v3 = rotl(v3, 16); v3 ^= v2
        v0 = (v0 + v3) & M64; v3 = rotl(v3, 21); v3 ^= v0
        v2 = (v2 + v1) & M64; v1 = rotl(v1, 17); v1 ^= v2; v2 = rotl(v2, 32)

    full = len(msg) // 8 * 8
    for i in range(0, full, 8):
        (m,) = struct.unpack("<Q", msg[i:i + 8])
        v3 ^= m
        rnd(); rnd()
        v0 ^= m
    tail = msg[full:] + bytes(7 - (len(msg) - full))
    (m,) = struct.unpack("<Q", tail + bytes([len(msg) & 0xFF]))
    v3 ^= m
    rnd(); rnd()
    v0 ^= m
    v2 ^= 0xFF
    rnd(); rnd(); rnd(); rnd()
    return struct.pack("<Q", v0 ^ v1 ^ v2 ^ v3)


PAPER_KEY = bytes(range(16))
# Reference outputs (SipHash paper, appendix A, and the reference implementation's vectors.h):
# the message 00 01 .. (n-1) under the key 00 01 .. 0f.
assert siphash24(PAPER_KEY, b"").hex() == "310e0edd47db6f72"
assert siphash24(PAPER_KEY, bytes(range(1))).hex() == "fd67dc93c539f874"
assert siphash24(PAPER_KEY, bytes(range(15))).hex() == "e545be4961ca29a1"  # 0xa129ca6149be45e5

# --- Packets -------------------------------------------------------------------------------------

MAGIC = b"\xA5\x43"
VERSION = 2
FRAMES, HELLO, ANNOUNCE = 0, 1, 2
TAG_LEN = 8

KEY = bytes.fromhex("0f1e2d3c4b5a69788796a5b4c3d2e1f0")
RECEIVER = dict(network_id=0x5EED0001, boot_id=0x0B007ED0, key=KEY.hex())
SENDER = dict(boot_id=0xBEEF1234, seq=0x00012345, time_us=0x89ABCDEF)


def header(kind, net=RECEIVER["network_id"], boot=SENDER["boot_id"], seq=SENDER["seq"],
           t=SENDER["time_us"], version=VERSION):
    return MAGIC + bytes([version, kind]) + struct.pack("<IIII", net, boot, seq, t)


def seal(packet, binding, key=KEY):
    return packet + siphash24(key, struct.pack("<I", binding) + packet)


def rec(id_, ext=True, rtr=False, data=b"", dlc=None):
    raw = id_ | (ext << 29) | (rtr << 30)
    d = len(data) if dlc is None else dlc
    return struct.pack("<I", raw) + bytes([d]) + (b"" if rtr else data)


def hello(role, node, up, maj, minr, maxp):
    return bytes([role, node]) + struct.pack("<I", up) + bytes([maj, minr]) + struct.pack("<H", maxp)


def announce(role, node):
    return bytes([role, node])


def hjson(kind):
    return dict(kind=kind, network_id=RECEIVER["network_id"], **SENDER)


def fj(id_, ext, rtr, dlc, data=b""):
    return dict(id=id_, extended=ext, remote=rtr, dlc=dlc, data=data.hex())


ME = RECEIVER["boot_id"]
P = []

f1 = (0x18001234, True, False, 8, bytes(range(1, 9)))
f2 = (0x7FF, False, False, 0, b"")
f3 = (0x123, False, True, 4, b"")
f4 = (0x1FFFFFFF, True, True, 8, b"")
body = rec(f1[0], True, False, f1[4]) + rec(f2[0], False) + rec(f3[0], False, True, dlc=4) \
    + rec(f4[0], True, True, dlc=8)
P.append(dict(name="frames_mixed",
              description="An extended data frame, an empty standard frame, standard and extended remote frames.",
              hex=seal(header(FRAMES) + body, ME).hex(), binding=ME, header=hjson("frames"),
              frames=[fj(*f1), fj(*f2), fj(*f3), fj(*f4)]))

full = [(0x10000000 + i, True, False, 8, bytes([i] * 8)) for i in range(17)]
full_packet = seal(header(FRAMES) + b"".join(rec(f[0], True, False, f[4]) for f in full), ME)
assert len(full_packet) == 249
P.append(dict(name="frames_full", description="17 extended frames with 8 bytes each: 249 bytes.",
              hex=full_packet.hex(), binding=ME, header=hjson("frames"), frames=[fj(*f) for f in full]))

P.append(dict(name="hello_gateway",
              description="A gateway's HELLO: node 40, up an hour, version 0.2, 250-byte payloads.",
              hex=seal(header(HELLO) + hello(0, 40, 3600, 0, 2, 250), ME).hex(), binding=ME,
              header=hjson("hello"),
              hello=dict(role="gateway", node_id=40, uptime_s=3600, sw_version=[0, 2], max_payload=250)))

P.append(dict(name="hello_monitor", description="A monitor without a node ID.",
              hex=seal(header(HELLO) + hello(2, 0, 5, 1, 2, 250), ME).hex(), binding=ME,
              header=hjson("hello"),
              hello=dict(role="monitor", node_id=0, uptime_s=5, sw_version=[1, 2], max_payload=250)))

P.append(dict(name="announce_gateway", description="A gateway's ANNOUNCE, bound to 0 (broadcast).",
              hex=seal(header(ANNOUNCE) + announce(0, 41), 0).hex(), binding=0,
              header=hjson("announce"), announce=dict(role="gateway", node_id=41)))

P.append(dict(name="announce_air_node", description="An air node's ANNOUNCE.",
              hex=seal(header(ANNOUNCE) + announce(1, 45), 0).hex(), binding=0,
              header=hjson("announce"), announce=dict(role="air_node", node_id=45)))

# A valid packet, then copies of it broken one way each.
good = seal(header(FRAMES) + rec(0x100, True, False, b"\x01\x02"), ME)
unsealed = good[:-TAG_LEN]


def err(name, description, packet, error):
    P.append(dict(name=name, description=description, hex=packet.hex(), error=error))


err("wcb_packet", "Not our magic: a WCB packet starts with its password.", b"R2D2pass" + bytes(30), "foreign")
err("empty", "No bytes.", b"", "foreign")
err("short_header", "19 bytes.", good[:19], "too_short")
err("too_long", "251 bytes.", good + bytes(251 - len(good)), "too_long")
err("version_1", "Protocol version 1, which never shipped.",
    seal(header(FRAMES, version=1) + rec(0x100, True, False, b"\x01\x02"), ME), "unsupported_version")
err("kind_9", "An unknown packet kind.", seal(good[:3] + b"\x09" + unsealed[4:], ME), "unknown_kind")
err("other_network", "Another droid's network ID, with a tag valid under its own (same) key.",
    seal(header(FRAMES, net=0x5EED0002) + rec(0x100, True, False, b"\x01\x02"), ME), "other_network")
err("no_room_for_tag", "A header and a 7-byte tag: shorter than any packet.", good[:20] + bytes(7), "too_short")
err("bad_tag_flipped", "One data byte changed after sealing.", good[:-TAG_LEN - 1] + b"\x03" + good[-TAG_LEN:], "bad_tag")
err("bad_tag_key", "Sealed with another key.", seal(unsealed, ME, key=bytes(16)), "bad_tag")
err("bad_tag_binding", "Sealed for another boot of the receiver: a replay into a later boot.",
    seal(unsealed, ME + 1), "bad_tag")
err("bad_tag_broadcast_frames", "FRAMES bound to 0, as if broadcast: FRAMES are bound to the receiver.",
    seal(unsealed, 0), "bad_tag")
err("bad_tag_bound_announce", "An ANNOUNCE bound to the receiver: ANNOUNCE is bound to 0.",
    seal(header(ANNOUNCE) + announce(0, 41), ME), "bad_tag")
err("no_frames", "A FRAMES header and tag alone.", seal(header(FRAMES), ME), "no_frames")
err("truncated_record", "The last data byte is missing.", seal(unsealed[:-1], ME), "truncated")
err("reserved_id_bit", "Bit 31 of the ID is set.",
    seal(header(FRAMES) + struct.pack("<I", 0x100 | 1 << 29 | 1 << 31) + b"\x00", ME), "bad_record")
err("dlc_9", "A data length over 8.",
    seal(header(FRAMES) + struct.pack("<I", 0x100 | 1 << 29) + b"\x09" + bytes(9), ME), "bad_record")
err("standard_id_too_big", "An 11-bit frame with ID 0x800.",
    seal(header(FRAMES) + struct.pack("<I", 0x800) + b"\x00", ME), "bad_record")
err("hello_short", "A HELLO missing its last byte.",
    seal(header(HELLO) + hello(0, 40, 1, 0, 2, 250)[:-1], ME), "too_short")
err("hello_role_3", "An unknown role.", seal(header(HELLO) + hello(3, 40, 1, 0, 2, 250), ME), "unknown_role")
err("announce_short", "An ANNOUNCE without its node ID.", seal(header(ANNOUNCE) + bytes([0]), 0), "too_short")

SIPHASH = [dict(message=bytes(range(n)).hex(), tag=siphash24(PAPER_KEY, bytes(range(n))).hex())
           for n in range(64)]

json.dump(dict(
    protocol_version=VERSION,
    note="Golden packets for WirelessCAN's ESP-NOW protocol (docs/firmware.md, 'Wire protocol'). "
         "The Rust firmware and the C++ client library both decode every entry as `receiver`, and "
         "re-encode the valid ones byte for byte, sealing with `binding`. `siphash` is SipHash-2-4 "
         "under the key 000102..0f, as in the SipHash paper. Change only with the protocol.",
    receiver=RECEIVER,
    siphash=dict(key=PAPER_KEY.hex(), vectors=SIPHASH),
    packets=P), sys.stdout, indent=2)
print()
