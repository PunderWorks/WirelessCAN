//! SipHash-2-4 (Aumasson and Bernstein, "SipHash: a fast short-input PRF", 2012): the keyed MAC
//! that authenticates every packet (docs/firmware.md, "Authentication"). A 128-bit key and a
//! 64-bit result, written little-endian.

/// A message fed in pieces: the tag covers the binding and then the packet, without copying them
/// into one buffer.
pub struct SipHasher {
    v: [u64; 4],
    /// Bytes of the current word not yet absorbed.
    tail: u64,
    ntail: usize,
    len: usize,
}

impl SipHasher {
    pub fn new(key: &[u8; 16]) -> Self {
        let k0 = u64::from_le_bytes(key[..8].try_into().unwrap());
        let k1 = u64::from_le_bytes(key[8..].try_into().unwrap());
        Self {
            v: [
                k0 ^ 0x736F_6D65_7073_6575,
                k1 ^ 0x646F_7261_6E64_6F6D,
                k0 ^ 0x6C79_6765_6E65_7261,
                k1 ^ 0x7465_6462_7974_6573,
            ],
            tail: 0,
            ntail: 0,
            len: 0,
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.tail |= (b as u64) << (8 * self.ntail);
            self.ntail += 1;
            if self.ntail == 8 {
                self.absorb(self.tail);
                self.tail = 0;
                self.ntail = 0;
            }
        }
        self.len += bytes.len();
    }

    pub fn finish(mut self) -> [u8; 8] {
        let last = self.tail | ((self.len as u64 & 0xFF) << 56);
        self.absorb(last);
        self.v[2] ^= 0xFF;
        for _ in 0..4 {
            self.round();
        }
        (self.v[0] ^ self.v[1] ^ self.v[2] ^ self.v[3]).to_le_bytes()
    }

    fn absorb(&mut self, m: u64) {
        self.v[3] ^= m;
        self.round();
        self.round();
        self.v[0] ^= m;
    }

    fn round(&mut self) {
        let [v0, v1, v2, v3] = &mut self.v;
        *v0 = v0.wrapping_add(*v1);
        *v1 = v1.rotate_left(13) ^ *v0;
        *v0 = v0.rotate_left(32);
        *v2 = v2.wrapping_add(*v3);
        *v3 = v3.rotate_left(16) ^ *v2;
        *v0 = v0.wrapping_add(*v3);
        *v3 = v3.rotate_left(21) ^ *v0;
        *v2 = v2.wrapping_add(*v1);
        *v1 = v1.rotate_left(17) ^ *v2;
        *v2 = v2.rotate_left(32);
    }
}

/// SipHash-2-4 of `msg` under `key`.
pub fn siphash24(key: &[u8; 16], msg: &[u8]) -> [u8; 8] {
    let mut h = SipHasher::new(key);
    h.write(msg);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    fn msg(n: u8) -> Vec<u8> {
        (0..n).collect()
    }

    #[test]
    fn matches_the_paper() {
        // The reference outputs for the message 00 01 .. (n-1) under the key 00 01 .. 0f
        // (appendix A and the reference implementation's vectors.h). The golden vectors carry
        // all 64; tests/vectors.rs checks them.
        assert_eq!(siphash24(&KEY, &[]), 0x726F_DB47_DD0E_0E31u64.to_le_bytes());
        assert_eq!(
            siphash24(&KEY, &msg(1)),
            0x74F8_39C5_93DC_67FDu64.to_le_bytes()
        );
        assert_eq!(
            siphash24(&KEY, &msg(15)),
            0xA129_CA61_49BE_45E5u64.to_le_bytes()
        );
    }

    #[test]
    fn pieces_hash_like_the_whole() {
        let m = msg(40);
        for split in [0, 3, 8, 13, 40] {
            let mut h = SipHasher::new(&KEY);
            h.write(&m[..split]);
            h.write(&m[split..]);
            assert_eq!(h.finish(), siphash24(&KEY, &m), "split at {split}");
        }
    }
}
