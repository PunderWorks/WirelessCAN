//! The golden protocol vectors (protocol/vectors/packets.json), which the C++ client library
//! checks too: every packet decodes as recorded, and the valid ones encode back byte for byte.

use serde::Deserialize;
use wcan_core::frame::Frame;
use wcan_core::protocol::{
    Body, DecodeError, Header, Hello, Kind, MAX_PAYLOAD, Role, VERSION, decode, encode_frames,
    encode_hello,
};

#[derive(Deserialize)]
struct File {
    protocol_version: u8,
    packets: Vec<Packet>,
}

#[derive(Deserialize)]
struct Packet {
    name: String,
    hex: String,
    header: Option<JsonHeader>,
    frames: Option<Vec<JsonFrame>>,
    hello: Option<JsonHello>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct JsonHeader {
    kind: String,
    network_id: u32,
    boot_id: u16,
    seq: u16,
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

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn error_name(e: DecodeError) -> &'static str {
    match e {
        DecodeError::Foreign => "foreign",
        DecodeError::TooShort => "too_short",
        DecodeError::TooLong => "too_long",
        DecodeError::UnsupportedVersion(_) => "unsupported_version",
        DecodeError::UnknownKind(_) => "unknown_kind",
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

fn hello(h: &JsonHello) -> Hello {
    Hello {
        role: match h.role.as_str() {
            "gateway" => Role::Gateway,
            "air_node" => Role::AirNode,
            "monitor" => Role::Monitor,
            r => panic!("unknown role {r}"),
        },
        node_id: h.node_id,
        uptime_s: h.uptime_s,
        sw_version: h.sw_version,
        max_payload: h.max_payload,
    }
}

#[test]
fn golden_packets() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/packets.json"
    );
    let file: File = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(file.protocol_version, VERSION);
    assert!(file.packets.len() > 10);
    for p in &file.packets {
        let bytes = unhex(&p.hex);
        let decoded = decode(&bytes);
        if let Some(err) = &p.error {
            let got = decoded.err().map(error_name);
            assert_eq!(got, Some(err.as_str()), "{}", p.name);
            continue;
        }
        let (h, body) = decoded.unwrap_or_else(|e| panic!("{}: {e:?}", p.name));
        let want = header(p.header.as_ref().expect("valid packets have a header"));
        assert_eq!(h, want, "{}", p.name);
        let mut out = [0; MAX_PAYLOAD];
        let len = match body {
            Body::Frames(got) => {
                let want: Vec<Frame> = p.frames.as_ref().unwrap().iter().map(frame).collect();
                assert_eq!(got.collect::<Vec<_>>(), want, "{}", p.name);
                encode_frames(&h, &want, &mut out)
            }
            Body::Hello(got) => {
                let want = hello(p.hello.as_ref().unwrap());
                assert_eq!(got, want, "{}", p.name);
                encode_hello(&h, &want, &mut out)
            }
        };
        assert_eq!(&out[..len], &bytes[..], "{} re-encodes", p.name);
    }
}
