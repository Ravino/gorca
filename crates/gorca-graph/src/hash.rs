// SPDX-License-Identifier: GPL-3.0-or-later
//! Keyed hashing primitives for GV-1/GV-2/GV-5.
//!
//! Name, description, stable-path and export hashes use SipHash-2-4 under a 128-bit key with a
//! domain string. `AppStableId` uses a fixed unkeyed domain hash so it survives restarts.

/// 128-bit key material.
pub type Key = [u8; 16];

/// Streaming SipHash-2-4 (the reference algorithm, Aumasson and Bernstein).
#[derive(Clone, Debug)]
struct Sip24 {
    v: [u64; 4],
    tail: [u8; 8],
    ntail: usize,
    len: u64,
}

#[inline]
fn word(b: &[u8]) -> u64 {
    let mut w = [0u8; 8];
    let n = b.len().min(8);
    w[..n].copy_from_slice(&b[..n]);
    u64::from_le_bytes(w)
}

#[inline]
fn round(v: &mut [u64; 4]) {
    v[0] = v[0].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(13) ^ v[0];
    v[0] = v[0].rotate_left(32);
    v[2] = v[2].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(16) ^ v[2];
    v[0] = v[0].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(21) ^ v[0];
    v[2] = v[2].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(17) ^ v[2];
    v[2] = v[2].rotate_left(32);
}

impl Sip24 {
    fn new(key: &Key, domain: &[u8]) -> Self {
        let (k0, k1) = (word(&key[..8]), word(&key[8..]));
        let mut s = Self {
            v: [
                k0 ^ 0x736f_6d65_7073_6575,
                k1 ^ 0x646f_7261_6e64_6f6d,
                k0 ^ 0x6c79_6765_6e65_7261,
                k1 ^ 0x7465_6462_7974_6573,
            ],
            tail: [0; 8],
            ntail: 0,
            len: 0,
        };
        s.write(domain);
        s.write(&[0xff]);
        s
    }

    #[inline]
    fn compress(&mut self, m: u64) {
        self.v[3] ^= m;
        round(&mut self.v);
        round(&mut self.v);
        self.v[0] ^= m;
    }

    fn write(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        if self.ntail > 0 {
            let need = 8 - self.ntail;
            if data.len() < need {
                self.tail[self.ntail..self.ntail + data.len()].copy_from_slice(data);
                self.ntail += data.len();
                return;
            }
            self.tail[self.ntail..].copy_from_slice(&data[..need]);
            let m = u64::from_le_bytes(self.tail);
            self.compress(m);
            self.ntail = 0;
            data = &data[need..];
        }
        while data.len() >= 8 {
            let (chunk, rest) = data.split_at(8);
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(chunk);
            self.compress(u64::from_le_bytes(bytes));
            data = rest;
        }
        if !data.is_empty() {
            self.tail[..data.len()].copy_from_slice(data);
            self.ntail = data.len();
        }
    }

    fn finish(mut self) -> u64 {
        let mut last = [0u8; 8];
        last[..self.ntail].copy_from_slice(&self.tail[..self.ntail]);
        last[7] = (self.len & 0xff) as u8;
        let m = u64::from_le_bytes(last);
        self.compress(m);
        self.v[2] ^= 0xff;
        for _ in 0..4 {
            round(&mut self.v);
        }
        self.v[0] ^ self.v[1] ^ self.v[2] ^ self.v[3]
    }
}

/// One-shot keyed hash with domain separation.
pub fn hash64(key: &Key, domain: &[u8], data: &[u8]) -> u64 {
    let mut s = Sip24::new(key, domain);
    s.write(data);
    s.finish()
}

/// Two keyed SipHash-2-4 values in one pass over `data` (same domain and length, two keys):
/// exact output equals `hash64(key_a, domain, data)` and `hash64(key_b, domain, data)`. The
/// two independent states interleave their rounds, which nearly halves the latency of the
/// name-hash pair the snapshot builder computes per node (persistent stable-path step hash and
/// per-run export hash).
pub fn hash64_pair(key_a: &Key, key_b: &Key, domain: &[u8], data: &[u8]) -> (u64, u64) {
    let mut pair = SipPair::new(key_a, key_b, domain);
    pair.write(data);
    pair.finish()
}

struct SipPair {
    va: [u64; 4],
    vb: [u64; 4],
    tail: [u8; 8],
    ntail: usize,
    len: u64,
}

impl SipPair {
    fn new(key_a: &Key, key_b: &Key, domain: &[u8]) -> Self {
        let (a0, a1) = (word(&key_a[..8]), word(&key_a[8..]));
        let (b0, b1) = (word(&key_b[..8]), word(&key_b[8..]));
        let mut s = Self {
            va: [
                a0 ^ 0x736f_6d65_7073_6575,
                a1 ^ 0x646f_7261_6e64_6f6d,
                a0 ^ 0x6c79_6765_6e65_7261,
                a1 ^ 0x7465_6462_7974_6573,
            ],
            vb: [
                b0 ^ 0x736f_6d65_7073_6575,
                b1 ^ 0x646f_7261_6e64_6f6d,
                b0 ^ 0x6c79_6765_6e65_7261,
                b1 ^ 0x7465_6462_7974_6573,
            ],
            tail: [0; 8],
            ntail: 0,
            len: 0,
        };
        s.write(domain);
        s.write(&[0xff]);
        s
    }

    #[inline]
    fn compress(&mut self, m: u64) {
        self.va[3] ^= m;
        round(&mut self.va);
        round(&mut self.va);
        self.va[0] ^= m;
        self.vb[3] ^= m;
        round(&mut self.vb);
        round(&mut self.vb);
        self.vb[0] ^= m;
    }

    fn write(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        if self.ntail > 0 {
            let need = 8 - self.ntail;
            if data.len() < need {
                self.tail[self.ntail..self.ntail + data.len()].copy_from_slice(data);
                self.ntail += data.len();
                return;
            }
            self.tail[self.ntail..].copy_from_slice(&data[..need]);
            let m = u64::from_le_bytes(self.tail);
            self.compress(m);
            self.ntail = 0;
            data = &data[need..];
        }
        while data.len() >= 8 {
            let (chunk, rest) = data.split_at(8);
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(chunk);
            self.compress(u64::from_le_bytes(bytes));
            data = rest;
        }
        if !data.is_empty() {
            self.tail[..data.len()].copy_from_slice(data);
            self.ntail = data.len();
        }
    }

    fn finish(mut self) -> (u64, u64) {
        let mut last = [0u8; 8];
        last[..self.ntail].copy_from_slice(&self.tail[..self.ntail]);
        last[7] = (self.len & 0xff) as u8;
        let m = u64::from_le_bytes(last);
        self.compress(m);
        self.va[2] ^= 0xff;
        self.vb[2] ^= 0xff;
        for _ in 0..4 {
            round(&mut self.va);
            round(&mut self.vb);
        }
        (
            self.va[0] ^ self.va[1] ^ self.va[2] ^ self.va[3],
            self.vb[0] ^ self.vb[1] ^ self.vb[2] ^ self.vb[3],
        )
    }
}

/// Incremental keyed hash for the feature and path records (no allocation).
#[derive(Debug)]
pub struct Keyed {
    s: Sip24,
}

impl Keyed {
    pub fn new(key: &Key, domain: &[u8]) -> Self {
        Self {
            s: Sip24::new(key, domain),
        }
    }

    pub fn write(&mut self, data: &[u8]) {
        self.s.write(data);
    }

    pub fn write_u8(&mut self, v: u8) {
        self.s.write(&[v]);
    }

    pub fn write_u16(&mut self, v: u16) {
        self.s.write(&v.to_le_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.s.write(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.s.write(&v.to_le_bytes());
    }

    pub fn finish(self) -> u64 {
        self.s.finish()
    }
}

/// Deterministic unkeyed hash for an identity that must survive restarts (not for user text).
pub fn stable_tagged(version: u8, tag: &[u8], data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let eat = |h: &mut u64, b: u8| {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    };
    eat(&mut h, version);
    for &b in tag {
        eat(&mut h, b);
    }
    eat(&mut h, 0);
    for &b in data {
        eat(&mut h, b);
    }
    h
}

pub(crate) fn hex_key(key: &Key) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(32);
    for b in key {
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub(crate) fn parse_key_hex(s: &str) -> Option<Key> {
    let s = s.trim();
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, byte) in b.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sip24_matches_the_reference_vectors() {
        fn raw(key: &Key, data: &[u8]) -> u64 {
            let k0 = word(&key[..8]);
            let k1 = word(&key[8..]);
            let mut s = Sip24 {
                v: [
                    k0 ^ 0x736f_6d65_7073_6575,
                    k1 ^ 0x646f_7261_6e64_6f6d,
                    k0 ^ 0x6c79_6765_6e65_7261,
                    k1 ^ 0x7465_6462_7974_6573,
                ],
                tail: [0; 8],
                ntail: 0,
                len: 0,
            };
            s.write(data);
            s.finish()
        }
        let key: Key = std::array::from_fn(|i| u8::try_from(i).unwrap_or(0));
        let input: Vec<u8> = (0u8..15).collect();
        let vectors = [
            (0usize, 0x726f_db47_dd0e_0e31u64),
            (1, 0x74f8_39c5_93dc_67fd),
            (8, 0x93f5_f579_9a93_2462),
            (15, 0xa129_ca61_49be_45e5),
        ];
        for (n, want) in vectors {
            assert_eq!(raw(&key, &input[..n]), want, "vector {n}");
        }
    }

    #[test]
    fn keyed_hashes_are_stable_and_key_dependent() {
        let k1: Key = [1; 16];
        let k2: Key = [2; 16];
        assert_eq!(
            hash64(&k1, b"name", b"Close"),
            hash64(&k1, b"name", b"Close")
        );
        assert_ne!(
            hash64(&k1, b"name", b"Close"),
            hash64(&k2, b"name", b"Close")
        );
        assert_ne!(
            hash64(&k1, b"name", b"Close"),
            hash64(&k1, b"desc", b"Close")
        );
        let mut a = Keyed::new(&k1, b"x");
        a.write_u16(1);
        a.write_u32(2);
        a.write_u64(3);
        let mut b = Keyed::new(&k1, b"x");
        b.write_u16(1);
        b.write_u32(2);
        b.write_u64(3);
        assert_eq!(a.finish(), b.finish());
    }

    #[test]
    fn paired_hash_equals_two_single_hashes() {
        let ka: Key = [1; 16];
        let kb: Key = [9; 16];
        for data in [
            &b""[..],
            b"a",
            b"abcdefgh",
            b"node-123-45",
            b"a longer description for node 42",
        ] {
            for domain in [&b"name"[..], b"desc", b"appclass"] {
                let (a, b) = hash64_pair(&ka, &kb, domain, data);
                assert_eq!(a, hash64(&ka, domain, data));
                assert_eq!(b, hash64(&kb, domain, data));
            }
        }
    }

    #[test]
    fn key_hex_round_trips() {
        let k: Key = std::array::from_fn(|i| u8::try_from(i).unwrap_or(0).wrapping_mul(17));
        assert_eq!(parse_key_hex(&hex_key(&k)), Some(k));
        assert_eq!(parse_key_hex("zz"), None);
    }
}
