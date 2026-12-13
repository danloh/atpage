//! Sort keys: record times, TID timestamps and AT-URI parts.

use serde_json::Value;

use crate::core::lexicon::is_tid;
use crate::core::time::parse_datetime_ms;

/// Sort key; greater = newer (time first, then URI).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Key {
    pub ms: i64,
    pub uri: String,
}

/// Creation time encoded in a TID record key (epoch ms), if `rkey` is a TID.
pub fn tid_timestamp_ms(rkey: &str) -> Option<i64> {
    const ALPHABET: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";
    if !is_tid(rkey) {
        return None;
    }
    let mut v: u128 = 0;
    for c in rkey.bytes() {
        let digit = ALPHABET.iter().position(|a| *a == c)?;
        v = (v << 5) | digit as u128;
    }
    // A TID is a 64-bit integer with the top bit clear: 53 bits of
    // microseconds, then 10 bits of clock id.
    if v >= 1 << 63 {
        return None;
    }
    i64::try_from((v >> 10) / 1000).ok()
}

/// A `listRecords` cursor above every TID up to `now_ms` + 1 day (cursors
/// are exclusive upper bounds on the record key; this one is itself a valid
/// TID with the maximum clock id, which no real record has). Starting a
/// `tidKeys` source there skips keys that sort above current TIDs — other
/// apps' slugs and hashes — without fetching them.
///
/// `now_ms` is rounded up to the hour, so feed reads within the same hour
/// (other app filters, the next visit) start at the same cursor and share
/// the data layers' recent-page memo.
pub fn tid_upper_bound(now_ms: i64) -> String {
    const HOUR_MS: i64 = 3_600_000;
    let hour = now_ms
        .saturating_add(HOUR_MS - 1)
        .div_euclid(HOUR_MS)
        .saturating_mul(HOUR_MS);
    tid_cursor_at(hour.saturating_add(86_400_000))
}

/// A `listRecords` cursor just above every TID whose time is at or before
/// `ms`: the last microsecond of `ms` (`ms * 1000 + 999`) with the maximum
/// clock id. Cursors are exclusive upper bounds on the record key, so listing
/// from it starts at the newest record made at or before `ms` without skipping
/// records in the remaining 999 µs of that millisecond.
pub fn tid_cursor_at(ms: i64) -> String {
    const ALPHABET: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";
    let us = u64::try_from(ms)
        .unwrap_or(0)
        .saturating_mul(1000)
        .saturating_add(999);
    let v = ((us & ((1 << 53) - 1)) << 10) | 0x3ff;
    (0..13)
        .rev()
        .map(|i| char::from(ALPHABET[((v >> (5 * i)) & 31) as usize]))
        .collect()
}

/// `(did, collection, rkey)` of `at://did/collection/rkey`.
pub(crate) fn split_uri(uri: &str) -> Option<(&str, &str, &str)> {
    let rest = uri.strip_prefix("at://")?;
    let mut parts = rest.split('/');
    let (did, collection, rkey) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || !did.starts_with("did:")
        || collection.is_empty()
        || rkey.is_empty()
    {
        return None;
    }
    Some((did, collection, rkey))
}

/// Sort time of a record: `time` if it parses, else the TID in `uri`'s record
/// key; capped at `now_ms`.
pub(crate) fn sort_ms(time: Option<&str>, uri: &str, now_ms: i64) -> Option<i64> {
    time.and_then(parse_datetime_ms)
        .or_else(|| split_uri(uri).and_then(|(_, _, rkey)| tid_timestamp_ms(rkey)))
        .map(|ms| ms.min(now_ms))
}

/// Reads a dotted field path (`"postRef.uri"`) from a record value; object
/// keys only, no array indexing. Mirrors `getField` in `@atpage/app-directory`.
pub fn get_field<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(value, |cur, key| cur.as_object()?.get(key))
}
