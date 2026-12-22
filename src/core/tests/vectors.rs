//! The golden protocol vectors (protocol/vectors/packets.json), which the C++ client library
//! checks too: SipHash-2-4 matches the reference vectors, every packet decodes at the recorded
//! receiver as recorded, and the valid ones encode back byte for byte under their binding.

use serde::Deserialize;
use wcan_core::frame::Frame;
use wcan_core::protocol::{
    Announce, Body, DecodeError, Header, Hello, Key, Kind, MAX_PAYLOAD, Receiver, Role, VERSION,
    binding, decode, encode_announce, encode_frames, encode_hello,
};
use wcan_core::siphash::siphash24;

#[derive(Deserialize)]
struct File {
    protocol_version: u8,
    receiver: JsonReceiver,
    siphash: JsonSipHash,
    packets: Vec<Packet>,
}

#[derive(Deserialize)]
struct JsonReceiver {
    network_id: u32,
    boot_id: u32,
    key: String,
}

#[derive(Deserialize)]
struct JsonSipHash {
    key: String,
    vectors: Vec<SipVector>,
}

#[derive(Deserialize)]
struct SipVector {
    message: String,
    tag: String,
}

#[derive(Deserialize)]
struct Packet {
    name: String,
    hex: String,
    binding: Option<u32>,
    header: Option<JsonHeader>,
    frames: Option<Vec<JsonFrame>>,
    hello: Option<JsonHello>,
    announce: Option<JsonAnnounce>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct JsonHeader {
    kind: String,
    network_id: u32,
    boot_id: u32,
    seq: u32,
    time_us: u32,
}

#[derive(Deserialize)]
struct JsonFrame {
    id: u32,
    extended: bool,
    remote: bool,
    dlc: u8,
    data: String,
}

#[derive(Deserialize)]
struct JsonHello {
    role: String,
    node_id: u8,
    uptime_s: u32,
    sw_version: (u8, u8),
    max_payload: u16,
}

#[derive(Deserialize)]
struct JsonAnnounce {
    role: String,
    node_id: u8,
}

fn load() -> File {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/packets.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn key(s: &str) -> Key {
    unhex(s).try_into().unwrap()
}

fn error_name(e: DecodeError) -> &'static str {
    match e {
        DecodeError::Foreign => "foreign",
        DecodeError::TooShort => "too_short",
        DecodeError::TooLong => "too_long",
        DecodeError::UnsupportedVersion(_) => "unsupported_version",
        DecodeError::UnknownKind(_) => "unknown_kind",
        DecodeError::OtherNetwork => "other_network",
        DecodeError::BadTag => "bad_tag",
        DecodeError::NoFrames => "no_frames",
        DecodeError::Truncated => "truncated",
        DecodeError::BadRecord => "bad_record",
        DecodeError::UnknownRole(_) => "unknown_role",
    }
}

fn header(h: &JsonHeader) -> Header {
    Header {
        kind: match h.kind.as_str() {
            "frames" => Kind::Frames,
            "hello" => Kind::Hello,
            "announce" => Kind::Announce,
            k => panic!("unknown kind {k}"),
        },
        network_id: h.network_id,
        boot_id: h.boot_id,
        seq: h.seq,
        time_us: h.time_us,
    }
}

fn frame(f: &JsonFrame) -> Frame {
    if f.remote {
        Frame::remote(f.id, f.extended, f.dlc).unwrap()
    } else {
        let data = unhex(&f.data);
        assert_eq!(data.len(), f.dlc as usize);
        Frame::data(f.id, f.extended, &data).unwrap()
    }
}

fn role(r: &str) -> Role {
    match r {
        "gateway" => Role::Gateway,
        "air_node" => Role::AirNode,
        "monitor" => Role::Monitor,
        r => panic!("unknown role {r}"),
    }
}

fn hello(h: &JsonHello) -> Hello {
    Hello {
        role: role(&h.role),
        node_id: h.node_id,
        uptime_s: h.uptime_s,
        sw_version: h.sw_version,
        max_payload: h.max_payload,
    }
}

#[test]
fn siphash_matches_the_reference_vectors() {
    let file = load();
    let key = key(&file.siphash.key);
    assert_eq!(file.siphash.vectors.len(), 64);
    for (i, v) in file.siphash.vectors.iter().enumerate() {
        let msg = unhex(&v.message);
        assert_eq!(msg.len(), i);
        assert_eq!(siphash24(&key, &msg).to_vec(), unhex(&v.tag), "length {i}");
    }
}

#[test]
fn golden_packets() {
    let file = load();
    assert_eq!(file.protocol_version, VERSION);
    assert!(file.packets.len() > 20);
    let key = key(&file.receiver.key);
    let me = Receiver {
        network_id: file.receiver.network_id,
        key: &key,
        boot_id: file.receiver.boot_id,
    };
    for p in &file.packets {
        let bytes = unhex(&p.hex);
        let decoded = decode(&bytes, &me);
        if let Some(err) = &p.error {
            let got = decoded.err().map(error_name);
            assert_eq!(got, Some(err.as_str()), "{}", p.name);
            continue;
        }
        let (h, body) = decoded.unwrap_or_else(|e| panic!("{}: {e:?}", p.name));
        let want = header(p.header.as_ref().expect("valid packets have a header"));
        assert_eq!(h, want, "{}", p.name);
        let bound = p.binding.expect("valid packets have a binding");
        assert_eq!(bound, binding(h.kind, me.boot_id), "{}", p.name);
        let mut out = [0; MAX_PAYLOAD];
        let len = match body {
            Body::Frames(got) => {
                let want: Vec<Frame> = p.frames.as_ref().unwrap().iter().map(frame).collect();
                assert_eq!(got.collect::<Vec<_>>(), want, "{}", p.name);
                encode_frames(&h, &want, &key, bound, &mut out)
            }
            Body::Hello(got) => {
                let want = hello(p.hello.as_ref().unwrap());
                assert_eq!(got, want, "{}", p.name);
                encode_hello(&h, &want, &key, bound, &mut out)
            }
            Body::Announce(got) => {
                let a = p.announce.as_ref().unwrap();
                let want = Announce {
                    role: role(&a.role),
                    node_id: a.node_id,
                };
                assert_eq!(got, want, "{}", p.name);
                encode_announce(&h, &want, &key, &mut out)
            }
        };
        assert_eq!(&out[..len], &bytes[..], "{} re-encodes", p.name);
    }
}
