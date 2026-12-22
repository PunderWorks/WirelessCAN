//! The ESP-NOW wire protocol, version 2 (docs/firmware.md, "Wire protocol"). This is the contract
//! with the C++ client library: `protocol/vectors/packets.json` holds golden packets both sides
//! test against. All multi-byte fields are little-endian.
//!
//! Every packet ends with an 8-byte tag: SipHash-2-4 under the network key, over a 4-byte binding
//! and the packet before the tag. The binding is the receiver's boot ID for packets sent to one
//! peer (FRAMES, HELLO) and 0 for the broadcast ANNOUNCE ([`binding`]).

use crate::frame::Frame;
use crate::siphash::SipHasher;

/// The first two bytes of every packet. `0xA5` isn't printable ASCII, so it never starts a WCB
/// packet, whose first field is the network password.
pub const MAGIC: [u8; 2] = [0xA5, 0x43];
pub const VERSION: u8 = 2;
pub const HEADER_LEN: usize = 20;
pub const TAG_LEN: usize = 8;
/// The shortest packet: a header and a tag.
pub const MIN_LEN: usize = HEADER_LEN + TAG_LEN;
/// ESP-NOW v1's payload limit, which every peer can receive.
pub const MAX_PAYLOAD: usize = 250;
/// Room for frame records between the header and the tag.
pub const FRAMES_ROOM: usize = MAX_PAYLOAD - HEADER_LEN - TAG_LEN;
/// A record with 8 data bytes.
pub const MAX_RECORD_LEN: usize = 13;
/// The most full records in one packet.
pub const MAX_FRAMES: usize = FRAMES_ROOM / MAX_RECORD_LEN;
pub const HELLO_LEN: usize = HEADER_LEN + 10 + TAG_LEN;
pub const ANNOUNCE_LEN: usize = HEADER_LEN + 2 + TAG_LEN;

/// The network's shared secret.
pub type Key = [u8; 16];

const ID_MASK: u32 = 0x1FFF_FFFF;
const ID_EXTENDED: u32 = 1 << 29;
const ID_REMOTE: u32 = 1 << 30;
const ID_RESERVED: u32 = 1 << 31;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Frames = 0,
    Hello = 1,
    Announce = 2,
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
    /// Random and nonzero at each boot of the sender.
    pub boot_id: u32,
    /// For a HELLO or FRAMES, +1 per packet the sender sends this receiver, starting above every
    /// number it has sent anyone when it adds the receiver to its table. An ANNOUNCE has its own
    /// count, which receivers don't track.
    pub seq: u32,
    /// The sender's clock (µs, wrapping) when the packet's first frame arrived, or when it was
    /// sent. For monitors; never used to decide anything.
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
pub struct Announce {
    pub role: Role,
    pub node_id: u8,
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
    /// Another network's packet.
    OtherNetwork,
    /// The tag doesn't verify: the wrong key, a changed byte, or bound to someone else.
    BadTag,
    /// A FRAMES packet with no records.
    NoFrames,
    /// A record runs past the tag.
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
    Announce(Announce),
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

/// Who is decoding: a packet is for this network, under this key, and a unicast one is bound to
/// this boot.
#[derive(Clone, Copy, Debug)]
pub struct Receiver<'a> {
    pub network_id: u32,
    pub key: &'a Key,
    pub boot_id: u32,
}

/// What a packet of `kind` sent to a peer whose boot ID is `peer_boot` is bound to.
pub fn binding(kind: Kind, peer_boot: u32) -> u32 {
    match kind {
        Kind::Announce => 0,
        Kind::Frames | Kind::Hello => peer_boot,
    }
}

/// Decodes and authenticates one ESP-NOW payload, checking in the order docs/firmware.md gives:
/// magic, length, version, kind, network ID, the kind's fixed length, the tag, then the body.
pub fn decode<'a>(buf: &'a [u8], me: &Receiver) -> Result<(Header, Body<'a>), DecodeError> {
    if buf.len() < 2 || buf[..2] != MAGIC {
        return Err(DecodeError::Foreign);
    }
    if buf.len() < MIN_LEN {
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
        2 => Kind::Announce,
        k => return Err(DecodeError::UnknownKind(k)),
    };
    let header = Header {
        kind,
        network_id: u32_at(buf, 4),
        boot_id: u32_at(buf, 8),
        seq: u32_at(buf, 12),
        time_us: u32_at(buf, 16),
    };
    if header.network_id != me.network_id {
        return Err(DecodeError::OtherNetwork);
    }
    let min = match kind {
        Kind::Frames => MIN_LEN,
        Kind::Hello => HELLO_LEN,
        Kind::Announce => ANNOUNCE_LEN,
    };
    if buf.len() < min {
        return Err(DecodeError::TooShort);
    }
    let (packet, got) = buf.split_at(buf.len() - TAG_LEN);
    if !same(&tag(me.key, binding(kind, me.boot_id), packet), got) {
        return Err(DecodeError::BadTag);
    }
    let rest = &packet[HEADER_LEN..];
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
        Kind::Hello => Body::Hello(Hello {
            role: role(rest[0])?,
            node_id: rest[1],
            uptime_s: u32_at(rest, 2),
            sw_version: (rest[6], rest[7]),
            max_payload: u16_at(rest, 8),
        }),
        Kind::Announce => Body::Announce(Announce {
            role: role(rest[0])?,
            node_id: rest[1],
        }),
    };
    Ok((header, body))
}

fn role(v: u8) -> Result<Role, DecodeError> {
    Role::from_u8(v).ok_or(DecodeError::UnknownRole(v))
}

/// The tag of `packet` (everything before the tag) bound to `binding`.
pub fn tag(key: &Key, binding: u32, packet: &[u8]) -> [u8; TAG_LEN] {
    let mut h = SipHasher::new(key);
    h.write(&binding.to_le_bytes());
    h.write(packet);
    h.finish()
}

/// Writes the tag into the last [`TAG_LEN`] bytes of `packet`, bound to `binding`. A FRAMES
/// packet is sealed again for each peer it goes to.
pub fn seal(packet: &mut [u8], key: &Key, binding: u32) {
    let at = packet.len() - TAG_LEN;
    let t = tag(key, binding, &packet[..at]);
    packet[at..].copy_from_slice(&t);
}

/// Compares tags without stopping at the first difference.
fn same(a: &[u8; TAG_LEN], b: &[u8]) -> bool {
    a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// The bytes a frame takes in a FRAMES packet.
pub fn record_len(frame: &Frame) -> usize {
    5 + frame.payload().len()
}

/// Writes a FRAMES packet, the header (its kind set to FRAMES) and `frames`, which must fit (at
/// most [`FRAMES_ROOM`] bytes of records, at least one frame), and seals it for `binding`.
/// Returns the length, tag included.
pub fn encode_frames(
    header: &Header,
    frames: &[Frame],
    key: &Key,
    binding: u32,
    out: &mut [u8; MAX_PAYLOAD],
) -> usize {
    assert!(!frames.is_empty(), "a FRAMES packet needs a frame");
    let mut at = write_header(header, Kind::Frames, out);
    for f in frames {
        let len = record_len(f);
        assert!(
            at + len + TAG_LEN <= MAX_PAYLOAD,
            "frames don't fit one packet"
        );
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
    let len = at + TAG_LEN;
    seal(&mut out[..len], key, binding);
    len
}

/// Writes a HELLO packet (the header's kind set to HELLO), sealed for `binding`: the peer's boot
/// ID. Returns the length.
pub fn encode_hello(
    header: &Header,
    hello: &Hello,
    key: &Key,
    binding: u32,
    out: &mut [u8; MAX_PAYLOAD],
) -> usize {
    let at = write_header(header, Kind::Hello, out);
    out[at] = hello.role as u8;
    out[at + 1] = hello.node_id;
    out[at + 2..at + 6].copy_from_slice(&hello.uptime_s.to_le_bytes());
    out[at + 6] = hello.sw_version.0;
    out[at + 7] = hello.sw_version.1;
    out[at + 8..at + 10].copy_from_slice(&hello.max_payload.to_le_bytes());
    seal(&mut out[..HELLO_LEN], key, binding);
    HELLO_LEN
}

/// Writes an ANNOUNCE packet (the header's kind set to ANNOUNCE), sealed for 0. Returns the
/// length.
pub fn encode_announce(
    header: &Header,
    announce: &Announce,
    key: &Key,
    out: &mut [u8; MAX_PAYLOAD],
) -> usize {
    let at = write_header(header, Kind::Announce, out);
    out[at] = announce.role as u8;
    out[at + 1] = announce.node_id;
    seal(&mut out[..ANNOUNCE_LEN], key, 0);
    ANNOUNCE_LEN
}

fn write_header(h: &Header, kind: Kind, out: &mut [u8; MAX_PAYLOAD]) -> usize {
    out[..2].copy_from_slice(&MAGIC);
    out[2] = VERSION;
    out[3] = kind as u8;
    out[4..8].copy_from_slice(&h.network_id.to_le_bytes());
    out[8..12].copy_from_slice(&h.boot_id.to_le_bytes());
    out[12..16].copy_from_slice(&h.seq.to_le_bytes());
    out[16..20].copy_from_slice(&h.time_us.to_le_bytes());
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

    const KEY: Key = [7; 16];
    const NET: u32 = 0x1234_5678;
    const ME: u32 = 0x0B00_7ED0;

    fn me() -> Receiver<'static> {
        Receiver {
            network_id: NET,
            key: &KEY,
            boot_id: ME,
        }
    }

    fn header() -> Header {
        Header {
            kind: Kind::Frames,
            network_id: NET,
            boot_id: 0xBEEF_0001,
            seq: 7,
            time_us: 1000,
        }
    }

    fn ext(id: u32, data: &[u8]) -> Frame {
        Frame::data(id, true, data).unwrap()
    }

    fn encoded(frames: &[Frame]) -> ([u8; MAX_PAYLOAD], usize) {
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_frames(&header(), frames, &KEY, ME, &mut buf);
        (buf, len)
    }

    #[test]
    fn frames_round_trip() {
        let frames = [
            ext(0x1000_0001, &[1, 2, 3, 4, 5, 6, 7, 8]),
            Frame::data(0x7FF, false, &[]).unwrap(),
            Frame::remote(0x100, false, 3).unwrap(),
            Frame::remote(0x1FFF_FFFF, true, 8).unwrap(),
        ];
        let (buf, len) = encoded(&frames);
        assert_eq!(len, HEADER_LEN + 13 + 5 + 5 + 5 + TAG_LEN);
        let (h, body) = decode(&buf[..len], &me()).unwrap();
        assert_eq!(h, header());
        let Body::Frames(got) = body else {
            panic!("not frames")
        };
        assert!(got.eq(frames));
    }

    #[test]
    fn seventeen_full_frames_fill_a_packet() {
        assert_eq!(MAX_FRAMES, 17);
        let (buf, len) = encoded(&[ext(1, &[0xAA; 8]); 17]);
        assert_eq!(len, 249);
        let Body::Frames(got) = decode(&buf[..len], &me()).unwrap().1 else {
            panic!()
        };
        assert_eq!(got.count(), 17);
    }

    #[test]
    #[should_panic(expected = "don't fit")]
    fn refuses_to_overfill() {
        encoded(&[ext(1, &[0; 8]); 18]);
    }

    #[test]
    #[should_panic(expected = "needs a frame")]
    fn refuses_an_empty_frames_packet() {
        encoded(&[]);
    }

    #[test]
    fn a_packet_verifies_only_where_it_is_bound() {
        let (mut buf, len) = encoded(&[ext(1, &[1, 2])]);
        let other_boot = Receiver {
            boot_id: ME + 1,
            ..me()
        };
        assert_eq!(
            decode(&buf[..len], &other_boot).unwrap_err(),
            DecodeError::BadTag
        );
        let other_key = Receiver {
            key: &[8; 16],
            ..me()
        };
        assert_eq!(
            decode(&buf[..len], &other_key).unwrap_err(),
            DecodeError::BadTag
        );
        // Sealed again for the other boot, it verifies there and not here.
        seal(&mut buf[..len], &KEY, ME + 1);
        assert!(decode(&buf[..len], &other_boot).is_ok());
        assert_eq!(decode(&buf[..len], &me()).unwrap_err(), DecodeError::BadTag);
    }

    #[test]
    fn hello_and_announce_round_trip() {
        let hello = Hello {
            role: Role::Monitor,
            node_id: 42,
            uptime_s: 3600,
            sw_version: (1, 2),
            max_payload: 250,
        };
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_hello(&header(), &hello, &KEY, ME, &mut buf);
        assert_eq!(len, HELLO_LEN);
        let (h, body) = decode(&buf[..len], &me()).unwrap();
        assert_eq!(h.kind, Kind::Hello);
        let Body::Hello(got) = body else { panic!() };
        assert_eq!(got, hello);

        let announce = Announce {
            role: Role::Gateway,
            node_id: 41,
        };
        let len = encode_announce(&header(), &announce, &KEY, &mut buf);
        assert_eq!(len, ANNOUNCE_LEN);
        // Bound to 0, it verifies at any boot.
        for boot in [ME, 1, u32::MAX] {
            let r = Receiver {
                boot_id: boot,
                ..me()
            };
            let (h, body) = decode(&buf[..len], &r).unwrap();
            assert_eq!(h.kind, Kind::Announce);
            let Body::Announce(got) = body else { panic!() };
            assert_eq!(got, announce);
        }
    }

    #[test]
    fn rejects_bad_packets() {
        use DecodeError::*;
        let (good, len) = encoded(&[ext(1, &[1, 2])]);
        let d = |b: &[u8]| decode(b, &me()).unwrap_err();
        let resealed = |mut b: [u8; MAX_PAYLOAD], n: usize| {
            seal(&mut b[..n], &KEY, ME);
            b
        };
        assert_eq!(d(&[]), Foreign);
        assert_eq!(d(b"password"), Foreign);
        assert_eq!(d(&good[..MIN_LEN - 1]), TooShort);
        let mut long = [0u8; 251];
        long[..2].copy_from_slice(&MAGIC);
        assert_eq!(d(&long), TooLong);

        let mut b = good;
        b[2] = 1;
        assert_eq!(d(&b[..len]), UnsupportedVersion(1));
        let mut b = good;
        b[3] = 9;
        assert_eq!(d(&b[..len]), UnknownKind(9));
        let mut b = good;
        b[4] ^= 1;
        assert_eq!(d(&resealed(b, len)[..len]), OtherNetwork);
        let mut b = good;
        b[HEADER_LEN + 5] ^= 1;
        assert_eq!(d(&b[..len]), BadTag);

        // Body errors only show once the tag verifies.
        let mut nothing = [0; MAX_PAYLOAD];
        nothing[..HEADER_LEN].copy_from_slice(&good[..HEADER_LEN]);
        assert_eq!(d(&resealed(nothing, MIN_LEN)[..MIN_LEN]), NoFrames);
        let mut b = good;
        b.copy_within(len - TAG_LEN..len, len - TAG_LEN - 1);
        assert_eq!(d(&resealed(b, len - 1)[..len - 1]), Truncated);
        for (at, bits) in [(3, 0x80), (4, 0x10)] {
            let mut b = good;
            b[HEADER_LEN + at] |= bits; // a reserved ID or DLC bit
            assert_eq!(d(&resealed(b, len)[..len]), BadRecord);
        }
        let mut b = good;
        b[HEADER_LEN + 4] = 9; // DLC over 8
        assert_eq!(d(&resealed(b, len)[..len]), BadRecord);
        let mut b = good;
        b[HEADER_LEN + 3] &= !0x20; // a standard frame...
        b[HEADER_LEN + 1] = 0x08; // ...with ID 0x801, over 11 bits
        assert_eq!(d(&resealed(b, len)[..len]), BadRecord);
        let (rtr, rlen) = encoded(&[Frame::remote(1, false, 2).unwrap()]);
        let mut b = rtr;
        b[HEADER_LEN + 4] = 9;
        assert_eq!(d(&resealed(b, rlen)[..rlen]), BadRecord);
    }

    #[test]
    fn rejects_bad_hellos_and_announces() {
        let hello = Hello {
            role: Role::Gateway,
            node_id: 40,
            uptime_s: 1,
            sw_version: (0, 1),
            max_payload: 250,
        };
        let mut buf = [0; MAX_PAYLOAD];
        let len = encode_hello(&header(), &hello, &KEY, ME, &mut buf);
        let mut short = buf;
        short.copy_within(len - TAG_LEN..len, len - TAG_LEN - 1);
        seal(&mut short[..len - 1], &KEY, ME);
        assert_eq!(
            decode(&short[..len - 1], &me()).unwrap_err(),
            DecodeError::TooShort
        );
        buf[HEADER_LEN] = 3;
        seal(&mut buf[..len], &KEY, ME);
        assert_eq!(
            decode(&buf[..len], &me()).unwrap_err(),
            DecodeError::UnknownRole(3)
        );

        let a = Announce {
            role: Role::Gateway,
            node_id: 1,
        };
        let len = encode_announce(&header(), &a, &KEY, &mut buf);
        buf[HEADER_LEN] = 7;
        seal(&mut buf[..len], &KEY, 0);
        assert_eq!(
            decode(&buf[..len], &me()).unwrap_err(),
            DecodeError::UnknownRole(7)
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
        let len = encode_hello(&header(), &hello, &KEY, ME, &mut buf);
        // Four more bytes before the tag.
        buf.copy_within(len - TAG_LEN..len, len - TAG_LEN + 4);
        let longer = len + 4;
        seal(&mut buf[..longer], &KEY, ME);
        let Body::Hello(got) = decode(&buf[..longer], &me()).unwrap().1 else {
            panic!()
        };
        assert_eq!(got, hello);
        assert_eq!(binding(Kind::Hello, 5), 5);
        assert_eq!(binding(Kind::Announce, 5), 0);
    }
}
