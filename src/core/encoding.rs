//! RFC 4648 encodings core needs: lowercase hex, base32 (CIDs), base64
//! (`$bytes`) and base64url (signatures and keys).
//!
//! Hand-written instead of the `data-encoding` crate to keep the WASM build
//! small: every alphabet goes through one bit-packing encoder and one decoder.
//! Decoding is strict, exactly as `data-encoding`'s constants decode (checked
//! against them in the tests): no whitespace, no padding unless named, and the
//! unused trailing bits of the last symbol must be zero, so every byte string
//! has one accepted spelling per alphabet (and case, where noted).

const HEX: &[u8; 16] = b"0123456789abcdef";
const BASE32_LOWER: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Lowercase hex.
pub fn hex_encode(bytes: &[u8]) -> String {
    encode(bytes, 4, HEX)
}

/// Hex in either case; `None` on an odd length or any other character.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    decode(s.as_bytes(), 4, |c| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    })
}

/// Unpadded base32 (RFC 4648 §6), lowercase: the multibase `b` body of a CID.
pub fn base32_encode_lower(bytes: &[u8]) -> String {
    encode(bytes, 5, BASE32_LOWER)
}

/// Unpadded base32 (RFC 4648 §6) in either case.
pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    decode(s.as_bytes(), 5, |c| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a'),
        b'2'..=b'7' => Some(c - b'2' + 26),
        _ => None,
    })
}

/// Unpadded base64 (RFC 4648 §4).
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    decode(s.as_bytes(), 6, base64_value)
}

/// Padded base64 (RFC 4648 §4): blocks of four symbols, each of which may end
/// in `=` padding, so concatenated padded strings decode too.
pub fn base64_decode_padded(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    for block in b.chunks(4) {
        let len = 4 - block.iter().rev().take_while(|c| **c == b'=').count();
        if len == 0 {
            return None;
        }
        out.extend(decode(&block[..len], 6, base64_value)?);
    }
    Some(out)
}

/// Unpadded base64url (RFC 4648 §5).
pub fn base64url_encode(bytes: &[u8]) -> String {
    encode(bytes, 6, BASE64URL)
}

/// Unpadded base64url (RFC 4648 §5); `None` on any other input.
pub fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    decode(s.as_bytes(), 6, |c| match c {
        b'-' => Some(62),
        b'_' => Some(63),
        b'+' | b'/' => None,
        _ => base64_value(c),
    })
}

fn base64_value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Packs `bytes` most significant bit first into `bits`-wide symbols of
/// `alphabet`, without padding.
fn encode(bytes: &[u8], bits: u32, alphabet: &[u8]) -> String {
    let mask = (1u32 << bits) - 1;
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(bits as usize));
    let (mut acc, mut held) = (0u32, 0u32);
    for &b in bytes {
        acc = (acc << 8) | u32::from(b);
        held += 8;
        while held >= bits {
            held -= bits;
            out.push(char::from(alphabet[((acc >> held) & mask) as usize]));
        }
        acc &= (1 << held) - 1;
    }
    if held > 0 {
        out.push(char::from(
            alphabet[((acc << (bits - held)) & mask) as usize],
        ));
    }
    out
}

/// Unpacks `bits`-wide symbols (valued by `value`) into bytes. `None` on an
/// unknown symbol, a length no byte string encodes to, or non-zero unused
/// trailing bits.
fn decode(input: &[u8], bits: u32, value: fn(u8) -> Option<u8>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * bits as usize / 8);
    let (mut acc, mut held) = (0u32, 0u32);
    for &c in input {
        acc = (acc << bits) | u32::from(value(c)?);
        held += bits;
        if held >= 8 {
            held -= 8;
            out.push((acc >> held) as u8);
            acc &= (1 << held) - 1;
        }
    }
    // A whole symbol left over means a truncated input; partial bits must be 0.
    if held >= bits || acc != 0 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_encoding::{
        BASE32_NOPAD, BASE64, BASE64URL_NOPAD, BASE64_NOPAD, HEXLOWER, HEXLOWER_PERMISSIVE,
    };

    /// Deterministic pseudo-random numbers (no `rand` dependency).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next() as u8).collect()
        }
        /// A string of `n` characters drawn from `pool`.
        fn string(&mut self, pool: &[u8], n: usize) -> String {
            (0..n)
                .map(|_| char::from(pool[self.next() as usize % pool.len()]))
                .collect()
        }
    }

    #[test]
    fn encoders_match_data_encoding() {
        let mut r = Lcg(1);
        for n in 0..100 {
            for _ in 0..5 {
                let b = r.bytes(n);
                assert_eq!(hex_encode(&b), HEXLOWER.encode(&b));
                assert_eq!(
                    base32_encode_lower(&b),
                    BASE32_NOPAD.encode(&b).to_ascii_lowercase()
                );
                // Round trips through our own decoders.
                assert_eq!(hex_decode(&hex_encode(&b)).unwrap(), b);
                assert_eq!(base32_decode(&base32_encode_lower(&b)).unwrap(), b);
                assert_eq!(base64_decode(&BASE64_NOPAD.encode(&b)).unwrap(), b);
                assert_eq!(base64_decode_padded(&BASE64.encode(&b)).unwrap(), b);
                assert_eq!(base64url_decode(&BASE64URL_NOPAD.encode(&b)).unwrap(), b);
            }
        }
    }

    /// Arbitrary strings, mostly from each alphabet plus near misses, so both
    /// accepted and rejected inputs are compared.
    #[test]
    fn decoders_match_data_encoding() {
        let mut r = Lcg(2);
        let hex = b"0123456789abcdefABCDEFg ";
        let b32 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567abcxyz018=";
        let b64 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=-_ ";
        for n in 0..40 {
            for _ in 0..300 {
                let s = r.string(hex, n);
                assert_eq!(
                    hex_decode(&s),
                    HEXLOWER_PERMISSIVE.decode(s.as_bytes()).ok(),
                    "{s:?}"
                );

                let s = r.string(b32, n);
                let want = BASE32_NOPAD.decode(s.to_ascii_uppercase().as_bytes()).ok();
                assert_eq!(base32_decode(&s), want, "{s:?}");

                let s = r.string(b64, n);
                assert_eq!(
                    base64_decode(&s),
                    BASE64_NOPAD.decode(s.as_bytes()).ok(),
                    "{s:?}"
                );
                assert_eq!(
                    base64_decode_padded(&s),
                    BASE64.decode(s.as_bytes()).ok(),
                    "{s:?}"
                );
                assert_eq!(
                    base64url_decode(&s),
                    BASE64URL_NOPAD.decode(s.as_bytes()).ok(),
                    "{s:?}"
                );
            }
        }
        // Valid encodings with every trailing symbol: only the canonical ones decode.
        for n in 1..12 {
            let b = r.bytes(n);
            let canonical = BASE64.encode(&b);
            let body = canonical.trim_end_matches('=');
            for c in b64.iter().take(64) {
                let mut s = body[..body.len() - 1].to_string();
                s.push(char::from(*c));
                assert_eq!(
                    base64_decode(&s),
                    BASE64_NOPAD.decode(s.as_bytes()).ok(),
                    "{s:?}"
                );
                let padded = format!("{s}{}", &canonical[body.len()..]);
                assert_eq!(
                    base64_decode_padded(&padded),
                    BASE64.decode(padded.as_bytes()).ok(),
                    "{padded:?}"
                );
            }
        }
    }

    #[test]
    fn padded_base64_accepts_concatenation() {
        assert_eq!(base64_decode_padded("QQ==QkM=").unwrap(), b"ABC");
        assert_eq!(BASE64.decode(b"QQ==QkM=").unwrap(), b"ABC");
        assert!(base64_decode_padded("====").is_none());
        assert!(base64_decode_padded("Q===").is_none());
        assert!(base64_decode_padded("Q=Q=").is_none());
    }
}
