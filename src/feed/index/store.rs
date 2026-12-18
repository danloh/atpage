//! The Feed's record index, in memory: records of the shown collections with
//! their sort keys under each collection's rule, and how far down each
//! source is known (segments). atpage-app's `store.ts` (AtFeed part) with the
//! same rules; kept in IndexedDB by [`super::persist`], which writes what
//! [`Index::take_changes`] reports. Pure.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::feed::{CollectionRule, RawRecord, SortKey, record_key};

/// An unchanged record re-seen after this long has its `indexed_at` moved forward.
const SEEN_REFRESH_MS: i64 = 60 * 60 * 1000;
pub const STALE_SEGMENT_MS: i64 = 14 * 24 * 60 * 60 * 1000;
pub const STALE_RECORD_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Records kept at most (browser storage quotas are tight).
pub const MAX_CACHED_RECORDS: usize = 20_000;

/// How far down a source is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
	/// When its head (newest page) was read.
	pub head_at: i64,
	/// The oldest key read; `None` = nothing.
	pub floor: Option<SortKey>,
	/// Where the next `listRecords` page starts.
	pub next: Option<String>,
	/// Read through: nothing below `floor`.
	pub done: bool,
	pub pages: u32,
}

/// A cached record. `sort_rule`: the rule fingerprint its key was computed
/// under (`""` = not keyed yet); `sort_ms` absent = no key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
	pub uri: String,
	pub cid: String,
	pub value: Value,
	pub did: String,
	pub collection: String,
	pub indexed_at: i64,
	#[serde(default)]
	pub sort_rule: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sort_ms: Option<i64>,
}

impl Row {
	fn raw(&self) -> RawRecord {
		RawRecord { uri: self.uri.clone(), cid: self.cid.clone(), value: self.value.clone() }
	}
}

/// A record the index offers a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
	pub did: String,
	pub key: SortKey,
	pub record: RawRecord,
}

/// What its sort keys depend on.
pub fn fingerprint(rule: &CollectionRule) -> String {
	format!("{}|{}", rule.time.field.as_deref().unwrap_or(""), u8::from(rule.tid_keys))
}

/// Whether `uri` is `at://{did}/{collection}/{rkey}`.
pub fn in_repo(uri: &str, did: &str, collection: &str) -> bool {
	let prefix = format!("at://{did}/{collection}/");
	uri.strip_prefix(&prefix).is_some_and(|rkey| !rkey.is_empty() && !rkey.contains('/'))
}

fn did_of(uri: &str) -> &str {
	uri.strip_prefix("at://").and_then(|r| r.split('/').next()).unwrap_or("")
}

/// One collection's part of the index.
#[derive(Debug, Default)]
pub struct Coll {
	/// Read from IndexedDB already (or nothing to read).
	pub loaded: bool,
	/// The rule its keys were computed under (persisted as its fingerprint).
	fingerprint: Option<String>,
	rule: Option<CollectionRule>,
	rows: BTreeMap<String, Row>,
	/// Keys of the keyed rows: (ms, uri).
	keys: BTreeSet<(i64, String)>,
	segments: BTreeMap<String, Segment>,
}

/// Changes not yet written to IndexedDB.
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
	pub rows: Vec<Row>,
	pub removed: Vec<String>,
	/// (collection, did, segment)
	pub segments: Vec<(String, String, Segment)>,
	/// (collection, did)
	pub removed_segments: Vec<(String, String)>,
	/// (collection, fingerprint)
	pub rules: Vec<(String, String)>,
}

impl Changes {
	pub fn is_empty(&self) -> bool {
		self.rows.is_empty()
			&& self.removed.is_empty()
			&& self.segments.is_empty()
			&& self.removed_segments.is_empty()
			&& self.rules.is_empty()
	}
}

#[derive(Debug, Default)]
pub struct Index {
	colls: HashMap<String, Coll>,
	dirty_rows: BTreeSet<String>,
	removed: BTreeSet<String>,
	dirty_segments: BTreeSet<(String, String)>,
	removed_segments: BTreeSet<(String, String)>,
	dirty_rules: BTreeSet<String>,
}

impl Index {
	pub fn is_loaded(&self, nsid: &str) -> bool {
		self.colls.get(nsid).is_some_and(|c| c.loaded)
	}

	/// Fills a collection read from IndexedDB (what was changed meanwhile wins).
	pub fn load(
		&mut self,
		nsid: &str,
		fingerprint: Option<String>,
		rows: Vec<Row>,
		segments: Vec<(String, Segment)>,
	) {
		let c = self.colls.entry(nsid.to_string()).or_default();
		if c.loaded {
			return;
		}
		c.loaded = true;
		if c.fingerprint.is_none() {
			c.fingerprint = fingerprint;
		}
		for r in rows {
			if r.collection != nsid
				|| !in_repo(&r.uri, &r.did, &r.collection)
				|| c.rows.contains_key(&r.uri)
				|| self.removed.contains(&r.uri)
			{
				continue;
			}
			if let Some(ms) = r.sort_ms.filter(|_| Some(&r.sort_rule) == c.fingerprint.as_ref()) {
				c.keys.insert((ms, r.uri.clone()));
			}
			c.rows.insert(r.uri.clone(), r);
		}
		for (did, s) in segments {
			c.segments.entry(did).or_insert(s);
		}
	}

	/// Keys the collection's records under `rule`: all of them, dropping
	/// every segment, when the rule changed; else those not keyed yet.
	pub fn set_rule(&mut self, rule: &CollectionRule) {
		let fp = fingerprint(rule);
		let nsid = rule.nsid.clone();
		let c = self.colls.entry(nsid.clone()).or_default();
		c.rule = Some(rule.clone());
		if c.fingerprint.as_ref() != Some(&fp) {
			for did in c.segments.keys() {
				self.removed_segments.insert((nsid.clone(), did.clone()));
				self.dirty_segments.remove(&(nsid.clone(), did.clone()));
			}
			c.segments.clear();
			c.fingerprint = Some(fp.clone());
			self.dirty_rules.insert(nsid.clone());
		}
		let mut keys = BTreeSet::new();
		for r in c.rows.values_mut() {
			if r.sort_rule != fp {
				r.sort_rule = fp.clone();
				r.sort_ms = record_key(rule, &r.raw()).map(|k| k.ms);
				self.dirty_rows.insert(r.uri.clone());
			}
			if let Some(ms) = r.sort_ms {
				keys.insert((ms, r.uri.clone()));
			}
		}
		c.keys = keys;
	}

	/// Upserts records of one repo/collection, returning each one's key (in
	/// order; `None` also for a record not in that repo/collection, which is
	/// skipped). Unchanged records keep their row, only noted as seen.
	pub fn put_records(
		&mut self,
		did: &str,
		nsid: &str,
		records: &[RawRecord],
		now: i64,
	) -> Vec<Option<SortKey>> {
		let c = self.colls.entry(nsid.to_string()).or_default();
		let mut out = Vec::with_capacity(records.len());
		for rec in records {
			if !in_repo(&rec.uri, did, nsid) {
				out.push(None);
				continue;
			}
			let key = c.rule.as_ref().and_then(|r| record_key(r, rec));
			if let Some(existing) = c.rows.get_mut(&rec.uri)
				&& existing.cid == rec.cid
				&& Some(&existing.sort_rule) == c.fingerprint.as_ref()
			{
				if now - existing.indexed_at >= SEEN_REFRESH_MS || now < existing.indexed_at {
					existing.indexed_at = now;
					self.dirty_rows.insert(rec.uri.clone());
				}
				out.push(existing.sort_ms.map(|ms| SortKey { ms, uri: rec.uri.clone() }));
				continue;
			}
			if let Some(old) = c.rows.get(&rec.uri).and_then(|r| r.sort_ms) {
				c.keys.remove(&(old, rec.uri.clone()));
			}
			let keyed = c.rule.is_some();
			let row = Row {
				uri: rec.uri.clone(),
				cid: rec.cid.clone(),
				value: rec.value.clone(),
				did: did.to_string(),
				collection: nsid.to_string(),
				indexed_at: now,
				sort_rule: if keyed {
					c.fingerprint.clone().unwrap_or_default()
				} else {
					String::new()
				},
				sort_ms: key.as_ref().map(|k| k.ms),
			};
			if let Some(k) = &key {
				c.keys.insert((k.ms, k.uri.clone()));
			}
			c.rows.insert(rec.uri.clone(), row);
			self.removed.remove(&rec.uri);
			self.dirty_rows.insert(rec.uri.clone());
			out.push(key);
		}
		out
	}

	pub fn delete(&mut self, uri: &str) {
		let Some((did, nsid)) = uri.strip_prefix("at://").and_then(|r| {
			let mut p = r.split('/');
			Some((p.next()?, p.next()?))
		}) else {
			return;
		};
		let _ = did;
		if let Some(c) = self.colls.get_mut(nsid)
			&& let Some(r) = c.rows.remove(uri)
			&& let Some(ms) = r.sort_ms
		{
			c.keys.remove(&(ms, uri.to_string()));
		}
		self.dirty_rows.remove(uri);
		self.removed.insert(uri.to_string());
	}

	/// Records gone for good (evicted): dropped with their sources' segments,
	/// so the index never trusts a range with holes.
	pub fn forget(&mut self, uris: &[String]) {
		for u in uris {
			let did = did_of(u).to_string();
			let nsid =
				u.strip_prefix("at://").and_then(|r| r.split('/').nth(1)).unwrap_or("").to_string();
			self.delete(u);
			if let Some(c) = self.colls.get_mut(&nsid) {
				c.segments.remove(&did);
			}
			self.dirty_segments.remove(&(nsid.clone(), did.clone()));
			self.removed_segments.insert((nsid, did));
		}
	}

	/// After a `listRecords` page covering record keys from `lower`
	/// (inclusive; `None` = the first key) up to `upper` (exclusive; `None` =
	/// past the last), drops the cached records in that range it did not return.
	pub fn reconcile_page(
		&mut self,
		did: &str,
		nsid: &str,
		lower: Option<&str>,
		upper: Option<&str>,
		returned: &[String],
	) {
		let prefix = format!("at://{did}/{nsid}/");
		let from = format!("{prefix}{}", lower.unwrap_or(""));
		let to = match upper {
			Some(u) => format!("{prefix}{u}"),
			None => format!("at://{did}/{nsid}0"),
		};
		if from >= to {
			return;
		}
		let Some(c) = self.colls.get(nsid) else { return };
		let gone: Vec<String> = c
			.rows
			.range(from..to)
			.map(|(u, _)| u.clone())
			.filter(|u| !returned.contains(u))
			.collect();
		for u in gone {
			self.delete(&u);
		}
	}

	pub fn segments(&self, nsid: &str) -> BTreeMap<String, Segment> {
		self.colls.get(nsid).map(|c| c.segments.clone()).unwrap_or_default()
	}

	pub fn put_segment(&mut self, did: &str, nsid: &str, seg: Segment) {
		let c = self.colls.entry(nsid.to_string()).or_default();
		if c.segments.get(did) == Some(&seg) {
			return;
		}
		c.segments.insert(did.to_string(), seg);
		let k = (nsid.to_string(), did.to_string());
		self.removed_segments.remove(&k);
		self.dirty_segments.insert(k);
	}

	/// The newest key of each repo in the collection.
	pub fn newest(&self, nsid: &str) -> HashMap<String, i64> {
		let mut out = HashMap::new();
		if let Some(c) = self.colls.get(nsid) {
			for (ms, uri) in c.keys.iter().rev() {
				out.entry(did_of(uri).to_string()).or_insert(*ms);
			}
		}
		out
	}

	/// Up to `limit` keyed records of the collection, newest first by key
	/// capped at `now`, below `after` (capped), that `accept(did, raw key)`
	/// takes; `true` when more exist. `only_did`: one source's records only.
	pub fn candidates(
		&self,
		nsid: &str,
		after: Option<&SortKey>,
		now: i64,
		limit: usize,
		accept: impl Fn(&str, &SortKey) -> bool,
		only_did: Option<&str>,
	) -> (Vec<Candidate>, bool) {
		let Some(c) = self.colls.get(nsid) else { return (Vec::new(), false) };
		let capped = |k: &SortKey| SortKey { ms: k.ms.min(now), uri: k.uri.clone() };
		let below = |k: &SortKey| after.is_none_or(|a| capped(k) < *a);
		let mut picked: Vec<(String, SortKey)> = Vec::new();
		let consider = |ms: i64, uri: &String, picked: &mut Vec<(String, SortKey)>| {
			let did = did_of(uri);
			if only_did.is_some_and(|d| d != did) {
				return false;
			}
			let key = SortKey { ms, uri: uri.clone() };
			if below(&key) && accept(did, &key) {
				picked.push((did.to_string(), key));
				return true;
			}
			false
		};
		// Records dated in the future count as now.
		if after.is_none_or(|a| a.ms >= now) {
			for (ms, uri) in c.keys.range((now.saturating_add(1), String::new())..) {
				consider(*ms, uri, &mut picked);
			}
		}
		let top = after.map_or(now, |a| a.ms.min(now));
		let mut taken = 0;
		for (ms, uri) in c.keys.range(..(top.saturating_add(1), String::new())).rev() {
			if consider(*ms, uri, &mut picked) {
				taken += 1;
				if taken > limit {
					break;
				}
			}
		}
		picked.sort_by_key(|p| std::cmp::Reverse(capped(&p.1)));
		let more = picked.len() > limit;
		picked.truncate(limit);
		let out = picked
			.into_iter()
			.filter_map(|(did, key)| {
				let r = c.rows.get(&key.uri)?;
				Some(Candidate { did, key, record: r.raw() })
			})
			.collect();
		(out, more)
	}

	/// What changed since the last call (to be written to IndexedDB).
	pub fn take_changes(&mut self) -> Changes {
		let mut out = Changes::default();
		for u in std::mem::take(&mut self.dirty_rows) {
			let nsid = u.strip_prefix("at://").and_then(|r| r.split('/').nth(1)).unwrap_or("");
			if let Some(r) = self.colls.get(nsid).and_then(|c| c.rows.get(&u)) {
				out.rows.push(r.clone());
			}
		}
		out.removed = std::mem::take(&mut self.removed).into_iter().collect();
		for (nsid, did) in std::mem::take(&mut self.dirty_segments) {
			if let Some(s) = self.colls.get(&nsid).and_then(|c| c.segments.get(&did)) {
				out.segments.push((nsid, did, s.clone()));
			}
		}
		out.removed_segments = std::mem::take(&mut self.removed_segments).into_iter().collect();
		for nsid in std::mem::take(&mut self.dirty_rules) {
			if let Some(fp) = self.colls.get(&nsid).and_then(|c| c.fingerprint.clone()) {
				out.rules.push((nsid, fp));
			}
		}
		out
	}

	/// Records held in memory.
	pub fn len(&self) -> usize {
		self.colls.values().map(|c| c.rows.len()).sum()
	}

	pub fn is_empty(&self) -> bool {
		self.len() == 0
	}
}

/// The records to evict: not seen for [`STALE_RECORD_MS`], then the least
/// recently seen beyond [`MAX_CACHED_RECORDS`]. `rows`: (uri, indexed_at).
pub fn plan_eviction(rows: &[(String, i64)], now: i64) -> Vec<String> {
	let cutoff = now - STALE_RECORD_MS;
	let mut evict: Vec<String> = Vec::new();
	let mut kept: Vec<&(String, i64)> = Vec::new();
	for r in rows {
		if r.1 < cutoff { evict.push(r.0.clone()) } else { kept.push(r) }
	}
	let excess = kept.len().saturating_sub(MAX_CACHED_RECORDS);
	if excess > 0 {
		kept.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
		evict.extend(kept.iter().take(excess).map(|r| r.0.clone()));
	}
	evict
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::core::feed::TimeRule;
	use serde_json::json;

	pub(crate) fn rule(nsid: &str) -> CollectionRule {
		CollectionRule {
			nsid: nsid.into(),
			time: TimeRule { field: Some("createdAt".into()) },
			visibility: Vec::new(),
			announcement: None,
			tid_keys: false,
			unordered_keys: false,
		}
	}

	pub(crate) fn rec(did: &str, nsid: &str, rkey: &str, at: &str) -> RawRecord {
		RawRecord {
			uri: format!("at://{did}/{nsid}/{rkey}"),
			cid: format!("c{rkey}"),
			value: json!({"createdAt": at}),
		}
	}

	#[test]
	fn keys_candidates_and_rule_changes() {
		let mut ix = Index::default();
		ix.set_rule(&rule("a.b"));
		let keys = ix.put_records(
			"did:x",
			"a.b",
			&[
				rec("did:x", "a.b", "1", "2026-01-01T00:00:00Z"),
				rec("did:x", "a.b", "2", "2026-01-03T00:00:00Z"),
				rec("did:y", "a.b", "3", "2026-01-02T00:00:00Z"),
			],
			10,
		);
		assert!(keys[0].is_some() && keys[1].is_some() && keys[2].is_none());
		ix.put_records("did:y", "a.b", &[rec("did:y", "a.b", "3", "2026-01-02T00:00:00Z")], 10);
		let now = crate::core::time::parse_datetime_ms("2026-06-01T00:00:00Z").unwrap();
		let (c, more) = ix.candidates("a.b", None, now, 2, |_, _| true, None);
		assert_eq!(
			c.iter().map(|c| c.record.uri.as_str()).collect::<Vec<_>>(),
			["at://did:x/a.b/2", "at://did:y/a.b/3"]
		);
		assert!(more);
		let (c, _) = ix.candidates("a.b", Some(&c[1].key), now, 5, |d, _| d == "did:x", None);
		assert_eq!(c.len(), 1);
		let (c, _) = ix.candidates("a.b", None, now, 5, |_, _| true, Some("did:y"));
		assert_eq!(c.len(), 1);
		assert_eq!(ix.newest("a.b")["did:x"], keys[1].as_ref().unwrap().ms);

		ix.put_segment(
			"did:x",
			"a.b",
			Segment { head_at: 1, floor: None, next: None, done: true, pages: 1 },
		);
		// A new rule drops segments and rekeys.
		let mut r2 = rule("a.b");
		r2.time.field = None;
		r2.tid_keys = true;
		ix.set_rule(&r2);
		assert!(ix.segments("a.b").is_empty());
		let (c, _) = ix.candidates("a.b", None, now, 5, |_, _| true, None);
		assert!(c.is_empty(), "rkeys 1..3 are not TIDs");
		let ch = ix.take_changes();
		assert_eq!(ch.rules, vec![("a.b".to_string(), "|1".to_string())]);
		assert_eq!(ch.removed_segments, vec![("a.b".to_string(), "did:x".to_string())]);
		assert!(ix.take_changes().is_empty());
	}

	#[test]
	fn reconcile_drops_what_a_page_did_not_return() {
		let mut ix = Index::default();
		ix.set_rule(&rule("a.b"));
		let rs: Vec<RawRecord> = ["a", "b", "c", "d"]
			.iter()
			.map(|k| rec("did:x", "a.b", k, "2026-01-01T00:00:00Z"))
			.collect();
		ix.put_records("did:x", "a.b", &rs, 0);
		// A page from cursor "d" (exclusive) down to "b" returned only "c" and "b".
		ix.reconcile_page(
			"did:x",
			"a.b",
			Some("b"),
			Some("d"),
			&[rs[2].uri.clone(), rs[1].uri.clone()],
		);
		let (c, _) = ix.candidates("a.b", None, i64::MAX, 10, |_, _| true, None);
		let left: BTreeSet<&str> = c.iter().map(|c| c.record.uri.as_str()).collect();
		assert_eq!(
			left,
			BTreeSet::from([
				"at://did:x/a.b/a",
				"at://did:x/a.b/b",
				"at://did:x/a.b/c",
				"at://did:x/a.b/d"
			])
		);
		// The last page (no cursor) from "b" down: "a" is gone.
		ix.reconcile_page("did:x", "a.b", None, Some("b"), &[]);
		let (c, _) = ix.candidates("a.b", None, i64::MAX, 10, |_, _| true, None);
		assert_eq!(c.len(), 3);
		assert!(ix.take_changes().removed.contains(&"at://did:x/a.b/a".to_string()));
	}

	#[test]
	fn unchanged_records_keep_rows_and_load_merges() {
		let mut ix = Index::default();
		ix.set_rule(&rule("a.b"));
		let r = rec("did:x", "a.b", "1", "2026-01-01T00:00:00Z");
		ix.put_records("did:x", "a.b", std::slice::from_ref(&r), 0);
		ix.take_changes();
		ix.put_records("did:x", "a.b", std::slice::from_ref(&r), 10);
		assert!(ix.take_changes().rows.is_empty(), "seen again too soon to note");
		ix.put_records("did:x", "a.b", std::slice::from_ref(&r), SEEN_REFRESH_MS + 1);
		assert_eq!(ix.take_changes().rows.len(), 1);

		let stored = Row {
			uri: "at://did:z/a.b/9".into(),
			cid: "c".into(),
			value: json!({"createdAt": "2026-01-05T00:00:00Z"}),
			did: "did:z".into(),
			collection: "a.b".into(),
			indexed_at: 0,
			sort_rule: fingerprint(&rule("a.b")),
			sort_ms: Some(5),
		};
		ix.load("a.b", Some(fingerprint(&rule("a.b"))), vec![stored], vec![]);
		assert!(ix.is_loaded("a.b"));
		assert_eq!(ix.newest("a.b")["did:z"], 5);
	}

	#[test]
	fn eviction_plan() {
		let now = STALE_RECORD_MS * 2;
		let rows = vec![("old".to_string(), 0), ("new".to_string(), now)];
		assert_eq!(plan_eviction(&rows, now), vec!["old"]);
		let many: Vec<(String, i64)> =
			(0..MAX_CACHED_RECORDS + 2).map(|i| (format!("u{i:06}"), now - i as i64)).collect();
		let e = plan_eviction(&many, now);
		assert_eq!(e.len(), 2);
		assert!(e.contains(&format!("u{:06}", MAX_CACHED_RECORDS + 1)));
	}
}
