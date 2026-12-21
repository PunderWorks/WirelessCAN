"""Writes packets.json, the golden packets for WirelessCAN's ESP-NOW protocol.

An encoder written from docs/firmware.md ("Wire protocol") alone, independent of the Rust and C++
code it checks. Run from the repo root:

    python3 protocol/vectors/make_packets.py > protocol/vectors/packets.json
"""
import json, struct, sys
MAGIC=b"\xA5\x43"
def header(kind, net, boot, seq, t): return MAGIC+bytes([1,kind])+struct.pack("<IHHI",net,boot,seq,t)
def rec(id_, ext=True, rtr=False, data=b"", dlc=None):
    raw=id_|(ext<<29)|(rtr<<30)
    d=len(data) if dlc is None else dlc
    return struct.pack("<I",raw)+bytes([d])+(b"" if rtr else data)
def hello(role,node,up,maj,minr,maxp): return bytes([role,node])+struct.pack("<I",up)+bytes([maj,minr])+struct.pack("<H",maxp)
H=dict(network_id=0x5EED0001, boot_id=0xBEEF, seq=0x1234, time_us=0x89ABCDEF)
def hd(kind): return header(kind,H["network_id"],H["boot_id"],H["seq"],H["time_us"])
def fj(id_,ext,rtr,dlc,data=b""): return dict(id=id_,extended=ext,remote=rtr,dlc=dlc,data=data.hex())
P=[]
f1=(0x18001234,True,False,8,bytes(range(1,9)))
f2=(0x7FF,False,False,0,b"")
f3=(0x123,False,True,4,b"")
f4=(0x1FFFFFFF,True,True,8,b"")
body=rec(f1[0],True,False,f1[4])+rec(f2[0],False)+rec(f3[0],False,True,dlc=4)+rec(f4[0],True,True,dlc=8)
P.append(dict(name="frames_mixed",description="An extended data frame, an empty standard frame, standard and extended remote frames.",
  hex=(hd(0)+body).hex(),header=dict(kind="frames",**H),frames=[fj(*f1),fj(*f2),fj(*f3),fj(*f4)]))
full=[(0x10000000+i,True,False,8,bytes([i]*8)) for i in range(18)]
P.append(dict(name="frames_full",description="18 extended frames with 8 bytes each: exactly 250 bytes.",
  hex=(hd(0)+b"".join(rec(f[0],True,False,f[4]) for f in full)).hex(),header=dict(kind="frames",**H),frames=[fj(*f) for f in full]))
P.append(dict(name="hello_gateway",description="A gateway's HELLO: node 40, up an hour, version 0.1, 250-byte payloads.",
  hex=(hd(1)+hello(0,40,3600,0,1,250)).hex(),header=dict(kind="hello",**H),
  hello=dict(role="gateway",node_id=40,uptime_s=3600,sw_version=[0,1],max_payload=250)))
P.append(dict(name="hello_monitor",description="A monitor without a node ID.",
  hex=(hd(1)+hello(2,0,5,1,2,250)).hex(),header=dict(kind="hello",**H),
  hello=dict(role="monitor",node_id=0,uptime_s=5,sw_version=[1,2],max_payload=250)))
good=hd(0)+rec(0x100,True,False,b"\x01\x02")
bad=lambda b: b.hex()
P+= [
 dict(name="wcb_packet",description="Not our magic: a WCB packet starts with its password.",hex=(b"R2D2pass"+bytes(8)).hex(),error="foreign"),
 dict(name="empty",description="No bytes.",hex="",error="foreign"),
 dict(name="short_header",description="15 bytes.",hex=good[:15].hex(),error="too_short"),
 dict(name="too_long",description="251 bytes.",hex=(good+bytes(251-len(good))).hex(),error="too_long"),
 dict(name="version_2",description="An unknown protocol version.",hex=(good[:2]+b"\x02"+good[3:]).hex(),error="unsupported_version"),
 dict(name="kind_9",description="An unknown packet kind.",hex=(good[:3]+b"\x09"+good[4:]).hex(),error="unknown_kind"),
 dict(name="no_frames",description="A FRAMES header alone.",hex=good[:16].hex(),error="no_frames"),
 dict(name="truncated_record",description="The last data byte is missing.",hex=good[:-1].hex(),error="truncated"),
 dict(name="reserved_id_bit",description="Bit 31 of the ID is set.",hex=(hd(0)+struct.pack("<I",0x100|1<<29|1<<31)+b"\x00").hex(),error="bad_record"),
 dict(name="dlc_9",description="A data length over 8.",hex=(hd(0)+struct.pack("<I",0x100|1<<29)+b"\x09"+bytes(9)).hex(),error="bad_record"),
 dict(name="standard_id_too_big",description="An 11-bit frame with ID 0x800.",hex=(hd(0)+struct.pack("<I",0x800)+b"\x00").hex(),error="bad_record"),
 dict(name="hello_short",description="A HELLO missing its last byte.",hex=(hd(1)+hello(0,40,1,0,1,250))[:-1].hex(),error="too_short"),
 dict(name="hello_role_3",description="An unknown role.",hex=(hd(1)+hello(3,40,1,0,1,250)).hex(),error="unknown_role"),
]
json.dump(dict(protocol_version=1,
  note="Golden packets for WirelessCAN's ESP-NOW protocol (docs/firmware.md, 'Wire protocol'). The Rust firmware and the C++ client library both decode every entry, and re-encode the valid ones byte for byte. Change only with the protocol.",
  packets=P), sys.stdout, indent=2)
print()
