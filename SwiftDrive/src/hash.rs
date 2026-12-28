//! QuickXorHash, the content hash OneDrive reports for every file.
//!
//! Byte `i` is XORed in at bit `11*i mod 160`, so the pattern repeats every 160
//! bytes. XORing whole 160-byte blocks first and spreading the bits once at the
//! end lets the compiler use SIMD, and lets parts be hashed in any order.

#[derive(Clone)]
pub struct QuickXor {
    acc: [u8; 160],
    len: u64,
}

impl Default for QuickXor {
    fn default() -> Self {
        QuickXor { acc: [0; 160], len: 0 }
    }
}

impl QuickXor {
    /// Add `data`, which starts at `offset` in the file.
    pub fn update_at(&mut self, offset: u64, data: &[u8]) {
        self.len += data.len() as u64;
        let start = (offset % 160) as usize;
        let (head, rest) = data.split_at(data.len().min((160 - start) % 160));
        for (a, b) in self.acc[start..].iter_mut().zip(head) {
            *a ^= b;
        }
        let mut blocks = rest.chunks_exact(160);
        for c in &mut blocks {
            for (a, b) in self.acc.iter_mut().zip(c) {
                *a ^= b;
            }
        }
        for (a, b) in self.acc.iter_mut().zip(blocks.remainder()) {
            *a ^= b;
        }
    }
    pub fn update(&mut self, data: &[u8]) {
        self.update_at(self.len, data)
    }
    /// Combine with the hash of another part of the same file.
    pub fn merge(&mut self, o: &QuickXor) {
        for (a, b) in self.acc.iter_mut().zip(&o.acc) {
            *a ^= b;
        }
        self.len += o.len;
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn finish(&self) -> [u8; 20] {
        let mut out = [0u8; 20];
        for (i, &b) in self.acc.iter().enumerate() {
            let bit = i * 11 % 160;
            let v = (b as u16) << (bit % 8);
            out[bit / 8] ^= v as u8;
            out[(bit / 8 + 1) % 20] ^= (v >> 8) as u8;
        }
        for (o, l) in out[12..].iter_mut().zip(self.len.to_le_bytes()) {
            *o ^= l;
        }
        out
    }
}

pub fn of(data: &[u8]) -> [u8; 20] {
    let mut h = QuickXor::default();
    h.update(data);
    h.finish()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64(d: &[u8]) -> String {
    let mut s = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut n, mut bits) = (Vec::new(), 0u32, 0);
    for c in s.trim_end_matches('=').bytes() {
        n = n << 6 | B64.iter().position(|&b| b == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vectors() {
        assert_eq!(b64(&of(b"")), "AAAAAAAAAAAAAAAAAAAAAAAAAAA=");
        assert_eq!(b64(&of(&unb64("Sg==").unwrap())), "SgAAAAAAAAAAAAAAAQAAAAAAAAA=");
        assert_eq!(b64(&of(&unb64("tbQ=").unwrap())), "taAFAAAAAAAAAAAAAgAAAAAAAAA=");
    }
    /// The definition, one bit position at a time.
    fn slow(d: &[u8]) -> [u8; 20] {
        let mut o = [0u8; 20];
        for (i, b) in d.iter().enumerate() {
            for k in 0..8 {
                let p = (i * 11 + k) % 160;
                o[p / 8] ^= (b >> k & 1) << (p % 8);
            }
        }
        for (a, b) in o[12..].iter_mut().zip((d.len() as u64).to_le_bytes()) {
            *a ^= b;
        }
        o
    }
    #[test]
    fn matches_definition_and_merges() {
        let d: Vec<u8> = (0..5000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        for n in [1, 7, 159, 160, 161, 319, 1000, 5000] {
            assert_eq!(of(&d[..n]), slow(&d[..n]), "{n}");
        }
        let (mut a, mut b, mut c) = (QuickXor::default(), QuickXor::default(), QuickXor::default());
        c.update_at(3001, &d[3001..]);
        b.update_at(77, &d[77..3001]);
        a.update_at(0, &d[..77]);
        c.merge(&a);
        c.merge(&b);
        assert_eq!(c.finish(), of(&d));
        assert_eq!(unb64(&b64(&d[..100])).unwrap(), &d[..100]);
    }
}
