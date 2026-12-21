//! The ESP-NOW wire protocol, version 1 (docs/firmware.md, "Wire protocol"). This is the contract
//! with the C++ client library: `protocol/vectors/packets.json` holds golden packets both sides
//! test against. All multi-byte fields are little-endian.

use crate::frame::Frame;

/// The first two bytes of every packet. `0xA5` isn't printable ASCII, so it never starts a WCB
/// packet, whose first field is the network password.
pub const MAGIC: [u8; 2] = [0xA5, 0x43];
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 16;
/// ESP-NOW v1's payload limit, which every peer can receive.
pub const MAX_PAYLOAD: usize = 250;
/// Room for frame records after the header.
pub const FRAMES_ROOM: usize = MAX_PAYLOAD - HEADER_LEN;
/// A record with 8 data bytes.
pub const MAX_RECORD_LEN: usize = 13;
pub const HELLO_LEN: usize = HEADER_LEN + 10;

const ID_MASK: u32 = 0x1FFF_FFFF;
const ID_EXTENDED: u32 = 1 << 29;
const ID_REMOTE: u32 = 1 << 30;
const ID_RESERVED: u32 = 1 << 31;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Frames = 0,
    Hello = 1,
}

/// What a peer is. The values equal `punderworks.wireless.Peer`'s `ROLE_*` constants.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Gateway = 0,
    AirNode = 1,
    Monitor = 2,
}

impl Role {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Gateway),
            1 => Some(Self::AirNode),
            2 => Some(Self::Monitor),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub kind: Kind,
    pub network_id: u32,
    /// Random at each boot of the sender.
    pub boot_id: u16,
    /// +1 per packet the sender sends, of any kind; wraps.
    pub seq: u16,
    /// The sender's clock (µs, wrapping) when the packet's first frame arrived, or when a HELLO
    /// was sent. For monitors; never used to decide anything.
    pub time_us: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hello {
    pub role: Role,
    /// The sender's DroneCAN node ID; 0 if it has none.
    pub node_id: u8,
    pub uptime_s: u32,
    pub sw_version: (u8, u8),
    /// The largest payload the sender accepts.
    pub max_payload: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DecodeError {
    /// Not our magic: a WCB packet or some other ESP-NOW traffic.
    Foreign,
    /// Shorter than its kind's fixed part.
    TooShort,
    /// Longer than ESP-NOW v1 allows.
    TooLong,
    UnsupportedVersion(u8),
    UnknownKind(u8),
    /// A FRAMES packet with no records.
    NoFrames,
    /// A record runs past the end of the packet.
    Truncated,
    /// A record sets a reserved bit, has an 11-bit ID over 0x7FF, or a DLC over 8.
    BadRecord,
    UnknownRole(u8),
}

/// A decoded packet. The frames are checked when decoding, so iterating them can't fail.
#[derive(Clone, Copy, Debug)]
pub enum Body<'a> {
    Frames(Frames<'a>),
    Hello(Hello),
}

/// The frame records of a checked FRAMES packet.
#[derive(Clone, Copy, Debug)]
pub struct Frames<'a> {
    records: &'a [u8],
}

impl Iterator for Frames<'_> {
    type Item = Frame;

    fn next(&mut self) -> Option<Frame> {
        let (frame, len) = parse_record(self.records).ok()??;
        self.records = &self.records[len..];
        Some(frame)
    }
}

/// Decodes one ESP-NOW payload. The caller then checks the network ID and the sender.
pub fn decode(buf: &[u8]) -> Result<(Header, Body<'_>), DecodeError> {
    if buf.len() < 2 || buf[..2] != MAGIC {
        return Err(DecodeError::Foreign);
    }
    if buf.len() < HEADER_LEN {
        return Err(DecodeError::TooShort);
    }
    if buf.len() > MAX_PAYLOAD {
        return Err(DecodeError::TooLong);
    }
    if buf[2] != VERSION {
        return Err(DecodeError::UnsupportedVersion(buf[2]));
    }
    let kind = match buf[3] {
        0 => Kind::Frames,
        1 => Kind::Hello,
        k => return Err(DecodeError::UnknownKind(k)),
    };
    let header = Header {
        kind,
        network_id: u32_at(buf, 4),
        boot_id: u16_at(buf, 8),
        seq: u16_at(buf, 10),
        time_us: u32_at(buf, 12),
    };
    let rest = &buf[HEADER_LEN..];
    let body = match kind {
        Kind::Frames => {
            if rest.is_empty() {
                return Err(DecodeError::NoFrames);
            }
            let mut check = rest;
            while !check.is_empty() {
                let (_, len) = parse_record(check)?.ok_or(DecodeError::Truncated)?;
                check = &check[len..];
            }
            Body::Frames(Frames { records: rest })
        }
        Kind::Hello => {
            if buf.len() < HELLO_LEN {
                return Err(DecodeError::TooShort);
            }
            Body::Hello(Hello {
                role: Role::from_u8(rest[0]).ok_or(DecodeError::UnknownRole(rest[0]))?,
                node_id: rest[1],
                uptime_s: u32_at(rest, 2),
                sw_version: (rest[6], rest[7]),
                max_payload: u16_at(rest, 8),
            })
        }
    };
    Ok((header, body))
}

/// The bytes a frame takes in a FRAMES packet.
pub fn record_len(frame: &Frame) -> usize {
    5 + frame.payload().len()
}

/// Writes a FRAMES packet: the header (its kind is set to FRAMES) and `frames`, which must fit
/// (at most [`FRAMES_ROOM`] bytes of records, at least one frame). Returns the length.
pub fn encode_frames(header: &Header, frames: &[Frame], out: &mut [u8; MAX_PAYLOAD]) -> usize {
    assert!(!frames.is_empty(), "a FRAMES packet needs a frame");
    let header = Header {
        kind: Kind::Frames,
        ..*header
    };
    let mut at = write_header(&header, out);
    for f in frames {
        let len = record_len(f);
        assert!(at + len <= MAX_PAYLOAD, "frames don't fit one packet");
        let mut id = f.id();
        if f.is_extended() {
            id |= ID_EXTENDED;
        }
        if f.is_remote() {
            id |= ID_REMOTE;
        }
        out[at..at + 4].copy_from_slice(&id.to_le_bytes());
        out[at + 4] = f.dlc();
        out[at + 5..at + len].copy_from_slice(f.payload());
        at += len;
    }
    at
}

/// Writes a HELLO packet (the header's kind is set to HELLO). Returns the length.
pub fn encode_hello(header: &Header, hello: &Hello, out: &mut [u8; MAX_PAYLOAD]) -> usize {
    let header = Header {
        kind: Kind::Hello,
        ..*header
    };
    let at = write_header(&header, out);
    out[at] = hello.role as u8;
    out[at + 1] = hello.node_id;
    out[at + 2..at + 6].copy_from_slice(&hello.uptime_s.to_le_bytes());
    out[at + 6] = hello.sw_version.0;
    out[at + 7] = hello.sw_version.1;
    out[at + 8..at + 10].copy_from_slice(&hello.max_payload.to_le_bytes());
    HELLO_LEN
}

fn write_header(h: &Header, out: &mut [u8; MAX_PAYLOAD]) -> usize {
    out[..2].copy_from_slice(&MAGIC);
    out[2] = VERSION;
    out[3] = h.kind as u8;
    out[4..8].copy_from_slice(&h.network_id.to_le_bytes());
    out[8..10].copy_from_slice(&h.boot_id.to_le_bytes());
    out[10..12].copy_from_slice(&h.seq.to_le_bytes());
    out[12..16].copy_from_slice(&h.time_us.to_le_bytes());
    HEADER_LEN
}

/// The record at the start of `buf`: `Ok(None)` if it runs past the end.
fn parse_record(buf: &[u8]) -> Result<Option<(Frame, usize)>, DecodeError> {
    if buf.len() < 5 {
        return Ok(None);
    }
    let raw = u32_at(buf, 0);
    let dlc = buf[4];
    if raw & ID_RESERVED != 0 || dlc & 0xF0 != 0 {
        return Err(DecodeError::BadRecord);
    }
    let id = raw & ID_MASK;
    let extended = raw & ID_EXTENDED != 0;
    let frame = if raw & ID_REMOTE != 0 {
        Frame::remote(id, extended, dlc).ok_or(DecodeError::BadRecord)?
    } else {
        let len = 5 + dlc as usize;
        if dlc > 8 {
            return Err(DecodeError::BadRecord);
        }
        if buf.len() < len {
            return Ok(None);
        }
        Frame::data(id, extended, &buf[5..len]).ok_or(DecodeError::BadRecord)?
    };
    Ok(Some((frame, record_len(&frame))))
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Header {
        Header {
            kind: Kind::Frames,
            network_id: 0x1234_5678,
            boot_id: 0xBEEF,
            seq: 7,
            time_us: 1000,
        }
    }

    fn ext(id: u32, data: &[u8]) -> Frame {
        Frame::data(id, true, data).unwrap()
    }

    #[test]
    fn frames_round_trip() {
        let frames = [
            ext(0x1000_0001, &[1, 2, 3, 4, 5, 6, 7, 8]),
            Frame::data(0x7FF, false, &[]).unwrap(),
            Frame::remote(0x100, false, 3).unwrap(),
            Frame::remote(0x1FFF_FFFF, true, 8).unwrap(),
        ];
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_frames(&header(), &frames, &mut buf);
        assert_eq!(len, HEADER_LEN + 13 + 5 + 5 + 5);
        let (h, body) = decode(&buf[..len]).unwrap();
        assert_eq!(h, header());
        let Body::Frames(got) = body else {
            panic!("not frames")
        };
        assert!(got.eq(frames));
    }

    #[test]
    fn eighteen_full_frames_fill_a_packet() {
        let frames = [ext(1, &[0xAA; 8]); 18];
        let mut buf = [0; MAX_PAYLOAD];
        assert_eq!(encode_frames(&header(), &frames, &mut buf), MAX_PAYLOAD);
        let Body::Frames(got) = decode(&buf).unwrap().1 else {
            panic!()
        };
        assert_eq!(got.count(), 18);
    }

    #[test]
    #[should_panic(expected = "don't fit")]
    fn refuses_to_overfill() {
        encode_frames(&header(), &[ext(1, &[0; 8]); 19], &mut [0; MAX_PAYLOAD]);
    }

    #[test]
    #[should_panic(expected = "needs a frame")]
    fn refuses_an_empty_frames_packet() {
        encode_frames(&header(), &[], &mut [0; MAX_PAYLOAD]);
    }

    #[test]
    fn hello_round_trips() {
        let hello = Hello {
            role: Role::Monitor,
            node_id: 42,
            uptime_s: 3600,
            sw_version: (1, 2),
            max_payload: 250,
        };
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_hello(&header(), &hello, &mut buf);
        assert_eq!(len, HELLO_LEN);
        let (h, body) = decode(&buf[..len]).unwrap();
        assert_eq!(h.kind, Kind::Hello);
        let Body::Hello(got) = body else { panic!() };
        assert_eq!(got, hello);
    }

    fn encoded(frames: &[Frame]) -> ([u8; MAX_PAYLOAD], usize) {
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_frames(&header(), frames, &mut buf);
        (buf, len)
    }

    #[test]
    fn rejects_bad_packets() {
        use DecodeError::*;
        let (good, len) = encoded(&[ext(1, &[1, 2])]);
        assert_eq!(decode(&[]).unwrap_err(), Foreign);
        assert_eq!(decode(b"password").unwrap_err(), Foreign);
        assert_eq!(decode(&good[..HEADER_LEN - 1]).unwrap_err(), TooShort);
        assert_eq!(decode(&[0xA5; 251]).unwrap_err(), Foreign);
        let mut long = [0u8; 251];
        long[..2].copy_from_slice(&MAGIC);
        assert_eq!(decode(&long).unwrap_err(), TooLong);
        assert_eq!(decode(&good[..HEADER_LEN]).unwrap_err(), NoFrames);
        assert_eq!(decode(&good[..len - 1]).unwrap_err(), Truncated);
        assert_eq!(decode(&good[..HEADER_LEN + 3]).unwrap_err(), Truncated);

        let mut b = good;
        b[2] = 2;
        assert_eq!(decode(&b[..len]).unwrap_err(), UnsupportedVersion(2));
        let mut b = good;
        b[3] = 9;
        assert_eq!(decode(&b[..len]).unwrap_err(), UnknownKind(9));
        let mut b = good;
        b[HEADER_LEN + 3] |= 0x80; // reserved ID bit
        assert_eq!(decode(&b[..len]).unwrap_err(), BadRecord);
        let mut b = good;
        b[HEADER_LEN + 4] |= 0x10; // reserved DLC bits
        assert_eq!(decode(&b[..len]).unwrap_err(), BadRecord);
        let mut b = good;
        b[HEADER_LEN + 4] = 9; // DLC over 8
        assert_eq!(decode(&b[..len]).unwrap_err(), BadRecord);
        let mut b = good;
        b[HEADER_LEN + 3] &= !0x20; // make it a standard frame...
        b[HEADER_LEN + 1] = 0x08; // ...with ID 0x801, over 11 bits
        assert_eq!(decode(&b[..len]).unwrap_err(), BadRecord);
        let (rtr, rlen) = encoded(&[Frame::remote(1, false, 2).unwrap()]);
        let mut b = rtr;
        b[HEADER_LEN + 4] = 9;
        assert_eq!(decode(&b[..rlen]).unwrap_err(), BadRecord);
    }

    #[test]
    fn rejects_bad_hellos() {
        let hello = Hello {
            role: Role::Gateway,
            node_id: 40,
            uptime_s: 1,
            sw_version: (0, 1),
            max_payload: 250,
        };
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_hello(&header(), &hello, &mut buf);
        assert_eq!(decode(&buf[..len - 1]).unwrap_err(), DecodeError::TooShort);
        buf[HEADER_LEN] = 3;
        assert_eq!(
            decode(&buf[..len]).unwrap_err(),
            DecodeError::UnknownRole(3)
        );
    }

    #[test]
    fn a_longer_hello_from_a_later_minor_revision_still_decodes() {
        let hello = Hello {
            role: Role::AirNode,
            node_id: 0,
            uptime_s: 0,
            sw_version: (0, 1),
            max_payload: 250,
        };
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_hello(&header(), &hello, &mut buf);
        let Body::Hello(got) = decode(&buf[..len + 4]).unwrap().1 else {
            panic!()
        };
        assert_eq!(got, hello);
    }
}
