//! Deterministic record keys for automation writes, a port of atpage-app's
//! `engine/rkey.ts`. A record an automation creates gets a TID derived from
//! the source and the step, so a second device (or a replay) writing the
//! same source hits the same key and fails instead of duplicating.

const S32: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";

/// FNV-1a, 32 bits, over UTF-8.
pub fn fnv1a(s: &str) -> u32 {
	let mut h: u32 = 0x811c_9dc5;
	for b in s.bytes() {
		h ^= u32::from(b);
		h = h.wrapping_mul(0x0100_0193);
	}
	h
}

/// A TID from a timestamp in microseconds and a clock id (0–1023).
pub fn tid_from(micros: u64, clock_id: u32) -> String {
	let mut v = (micros << 10) | u64::from(clock_id & 1023);
	let mut out = [0u8; 13];
	for slot in out.iter_mut().rev() {
		*slot = S32[(v & 31) as usize];
		v >>= 5;
	}
	String::from_utf8_lossy(&out).into_owned()
}

/// The record key a step writes for a source (same inputs, same key).
/// `step` carries loop indices inside forEach (`collect[2]`).
pub fn deterministic_rkey(automation: &str, source: &str, step: &str, source_time_us: i64) -> String {
	let key = format!("{automation}\u{0}{source}\u{0}{step}");
	let a = fnv1a(&key);
	let b = fnv1a(&format!("{key}\u{1}"));
	let ms = source_time_us.max(0).div_euclid(1000) as u64;
	tid_from(ms * 1000 + u64::from(a % 1000), b % 1024)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::core::lexicon::is_tid;

	#[test]
	fn keys() {
		assert_eq!(fnv1a(""), 0x811c_9dc5);
		assert_eq!(fnv1a("a"), 0xe40c_292c);
		let k = deterministic_rkey("3abc", "at://x@cid", "save", 1_764_547_200_000_000);
		assert!(is_tid(&k), "{k}");
		assert_eq!(k, deterministic_rkey("3abc", "at://x@cid", "save", 1_764_547_200_000_000));
		assert_ne!(k, deterministic_rkey("3abc", "at://x@cid", "save[1]", 1_764_547_200_000_000));
	}
}
