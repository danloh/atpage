//! Since when the live channel has kept each source current in the record
//! cache (atpage-app's `coverage.ts`, same rules and JSON). Pure.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::xrpc::jetstream::{LiveOptions, MAX_WANTED_COLLECTIONS};

/// A subscription change counts from this long after it was made.
pub const COVERAGE_MARGIN_MS: i64 = 2_000;
/// How far back Jetstream replays (its event history).
pub const REPLAY_HORIZON_MS: i64 = 12 * 60 * 60 * 1000;
/// After a restart: replayed on the channel's own connection, and backfilled
/// from this far back on a second one.
pub const RECENT_REPLAY_MS: i64 = 60 * 60 * 1000;
pub const DEEP_REPLAY_MS: i64 = 23 * 30 * 60 * 1000;

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
	pub v: u32,
	/// The stream's last gap: nothing is covered from before it.
	pub reset_ms: i64,
	/// Every DID since then (no DID filter); absent while it streams a DID list.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub all_ms: Option<i64>,
	/// Wanted collections (NSIDs or `prefix.*`) → since when.
	#[serde(default)]
	pub collections: BTreeMap<String, i64>,
	/// Wanted DIDs → since when.
	#[serde(default)]
	pub dids: BTreeMap<String, i64>,
}

impl Default for Coverage {
	fn default() -> Self {
		Coverage {
			v: VERSION,
			reset_ms: 0,
			all_ms: None,
			collections: BTreeMap::new(),
			dids: BTreeMap::new(),
		}
	}
}

fn wanted_collections(o: &LiveOptions) -> impl Iterator<Item = &String> {
	o.wanted_collections.iter().take(MAX_WANTED_COLLECTIONS)
}

/// Every wanted DID, past Jetstream's DID limit too: the channel then streams
/// the collections whole and keeps only these DIDs' commits.
fn wanted_dids(o: &LiveOptions) -> impl Iterator<Item = &String> {
	o.wanted_dids.iter()
}

/// Whether a stream resuming from `cursor_us` misses nothing.
pub fn replayable(cursor_us: Option<i64>, now_ms: i64) -> bool {
	cursor_us.is_some_and(|c| now_ms - c / 1000 <= REPLAY_HORIZON_MS)
}

impl Coverage {
	/// A stored coverage (another version or unreadable: none).
	pub fn parse(v: Option<&str>) -> Coverage {
		v.and_then(|s| serde_json::from_str::<Coverage>(s).ok())
			.filter(|c| c.v == VERSION)
			.unwrap_or_default()
	}

	pub fn to_json(&self) -> String {
		serde_json::to_string(self).unwrap_or_default()
	}

	/// The channel now streams `o`.
	pub fn subscribe(&self, o: &LiveOptions, now_ms: i64) -> Coverage {
		let start = now_ms + COVERAGE_MARGIN_MS;
		let collections = wanted_collections(o)
			.map(|n| (n.clone(), *self.collections.get(n).unwrap_or(&start)))
			.collect();
		if o.wanted_dids.is_empty() {
			return Coverage {
				collections,
				all_ms: Some(self.all_ms.unwrap_or(start)),
				..self.clone()
			};
		}
		let dids = wanted_dids(o)
			.map(|d| (d.clone(), self.dids.get(d).copied().or(self.all_ms).unwrap_or(start)))
			.collect();
		Coverage { collections, dids, all_ms: None, ..self.clone() }
	}

	/// The channel starts over, replaying from `from_ms`.
	pub fn restart(&self, o: &LiveOptions, from_ms: i64) -> Coverage {
		let collections = wanted_collections(o).map(|n| (n.clone(), from_ms)).collect();
		if o.wanted_dids.is_empty() {
			return Coverage {
				v: self.v,
				reset_ms: from_ms,
				all_ms: Some(from_ms),
				collections,
				dids: BTreeMap::new(),
			};
		}
		Coverage {
			v: self.v,
			reset_ms: from_ms,
			all_ms: None,
			collections,
			dids: wanted_dids(o).map(|d| (d.clone(), from_ms)).collect(),
		}
	}

	/// A backfill of `[back_ms, from_ms)` after a restart at `from_ms` went through.
	pub fn backfilled(&self, from_ms: i64, back_ms: i64) -> Coverage {
		if self.reset_ms != from_ms {
			return self.clone();
		}
		let mv = |m: &BTreeMap<String, i64>| {
			m.iter().map(|(k, t)| (k.clone(), if *t == from_ms { back_ms } else { *t })).collect()
		};
		Coverage {
			v: self.v,
			reset_ms: back_ms,
			all_ms: self.all_ms.map(|a| if a == from_ms { back_ms } else { a }),
			collections: mv(&self.collections),
			dids: mv(&self.dids),
		}
	}

	/// The stream may have missed events: nothing before now is covered.
	pub fn reset(&self, now_ms: i64) -> Coverage {
		Coverage { reset_ms: self.reset_ms.max(now_ms + COVERAGE_MARGIN_MS), ..self.clone() }
	}

	/// Since when `did`'s `collection` is current in the cache; `None` when not streamed.
	pub fn covered_since(&self, did: &str, collection: &str) -> Option<i64> {
		let coll = self.collections.get(collection).copied().or_else(|| {
			self.collections
				.iter()
				.filter(|(k, _)| k.strip_suffix('*').is_some_and(|p| collection.starts_with(p)))
				.map(|(_, t)| *t)
				.min()
		})?;
		let d = self.dids.get(did).copied().or(self.all_ms)?;
		Some(self.reset_ms.max(coll).max(d))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn opts(cols: &[&str], dids: &[&str]) -> LiveOptions {
		LiveOptions {
			wanted_collections: cols.iter().map(|s| s.to_string()).collect(),
			wanted_dids: dids.iter().map(|s| s.to_string()).collect(),
		}
	}

	#[test]
	fn subscribe_keeps_old_starts_and_adds_new() {
		let c = Coverage::default().restart(&opts(&["a.b"], &["did:x"]), 1_000);
		assert_eq!(c.covered_since("did:x", "a.b"), Some(1_000));
		assert_eq!(c.covered_since("did:y", "a.b"), None);
		let c = c.subscribe(&opts(&["a.b", "c.d"], &["did:x", "did:y"]), 5_000);
		assert_eq!(c.covered_since("did:x", "a.b"), Some(1_000));
		assert_eq!(c.covered_since("did:y", "a.b"), Some(7_000));
		assert_eq!(c.covered_since("did:x", "c.d"), Some(7_000));
		// Every DID: those known keep their time.
		let all = c.subscribe(&opts(&["a.b"], &[]), 9_000);
		assert_eq!(all.covered_since("did:z", "a.b"), Some(11_000));
		assert_eq!(all.all_ms, Some(11_000));
	}

	#[test]
	fn every_wanted_did_is_kept_past_the_stream_limit() {
		use crate::xrpc::jetstream::MAX_WANTED_DIDS;
		let mut dids: Vec<String> = (0..MAX_WANTED_DIDS).map(|i| format!("did:plc:{i}")).collect();
		let o = |d: &[String]| LiveOptions {
			wanted_collections: vec!["a.b".into()],
			wanted_dids: d.to_vec(),
		};
		let c = Coverage::default().restart(&o(&dids), 1_000);
		dids.push("did:plc:new".into());
		let c = c.subscribe(&o(&dids), 5_000);
		// A follow added past the limit counts from its subscription, not before.
		assert_eq!(c.all_ms, None);
		assert_eq!(c.covered_since("did:plc:0", "a.b"), Some(1_000));
		assert_eq!(c.covered_since("did:plc:new", "a.b"), Some(7_000));
		assert_eq!(c.covered_since("did:plc:stranger", "a.b"), None);
	}

	#[test]
	fn backfill_moves_restart_times_back() {
		let c = Coverage::default().restart(&opts(&["a.b"], &["did:x"]), 10_000);
		let c = c.subscribe(&opts(&["a.b"], &["did:x", "did:y"]), 20_000);
		let b = c.backfilled(10_000, 1_000);
		assert_eq!(b.covered_since("did:x", "a.b"), Some(1_000));
		assert_eq!(b.covered_since("did:y", "a.b"), Some(22_000));
		// Another restart since: unchanged.
		assert_eq!(c.backfilled(9_999, 1_000), c);
		assert_eq!(b.reset(50_000).covered_since("did:x", "a.b"), Some(52_000));
	}

	#[test]
	fn json_round_trip_and_wildcards() {
		let c = Coverage::default().restart(&opts(&["pub.leaflet.*"], &[]), 3);
		assert_eq!(c.covered_since("did:q", "pub.leaflet.document"), Some(3));
		assert_eq!(c.covered_since("did:q", "pub.other"), None);
		let j = c.to_json();
		assert!(j.contains("\"resetMs\":3") && j.contains("\"allMs\":3"));
		assert_eq!(Coverage::parse(Some(&j)), c);
		assert_eq!(Coverage::parse(Some("{\"v\":9}")), Coverage::default());
		assert!(replayable(Some(1_000_000), 1_000));
		assert!(!replayable(None, 1_000));
		assert!(!replayable(Some(0), REPLAY_HORIZON_MS + 1));
	}
}
