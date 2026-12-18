//! One Feed page from the record index (atpage-app's `atfeed.ts`, same steps).
//!
//! A page asks the index for the newest cached records below its cursor,
//! passes them with each source's floor to core (`index_page`), and reads
//! from a PDS only the sources core names. A source's segment says how far
//! down it is known: stored ones are trusted for [`SEGMENT_TTL_MS`] after
//! their head was read, or for as long as the live channel has kept the
//! source current; a source the channel covers needs no head read at all
//! (a virtual segment from its coverage).
//!
//! However many sources there are, one call reads a bounded number of
//! `listRecords` pages ([`FOREGROUND_READS`], [`BACKGROUND_READS`]):
//!
//! - heads: at most [`SAMPLE`] unknown sources ([`BACKGROUND_HEADS`] in the
//!   background), the likeliest to have something new, with a few picks
//!   reserved per collection ([`sample_order`]); the page is then `partial`,
//!   and the Feed reads the rest in the background, in chunks, and offers the
//!   full first page;
//! - further down: the sources blocking the page with the highest floors
//!   first. When the budget runs out the page ends early, still in order (an
//!   item is shown only once no unread source could hold a newer one), and
//!   the next page goes on from there.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::coverage::Coverage;
use super::persist;
use super::store::Segment;
use crate::core::feed::{
	CollectionRule, IndexPageInput, KnownSource, RawRecord, SortKey, SourceRef,
	UNORDERED_MAX_PAGES, cursor_after, head_start, index_page, tid_cursor_at,
};
use crate::feed::gather::{
	FEED_PAGE_SIZE, FeedPage, FeedRequest, Scope, dedupe_documents, read_source, sources,
};
use crate::xrpc::{XrpcError, now_ms, pool};

/// A stored segment is trusted this long after its head was read.
pub const SEGMENT_TTL_MS: i64 = 5 * 60 * 1000;
/// Unknown sources whose heads a page reads at most...
pub const SAMPLE: usize = 40;
/// ...and a background fill call.
pub const BACKGROUND_HEADS: usize = 100;
/// `listRecords` reads one page reads at most (heads included)...
pub const FOREGROUND_READS: usize = 80;
/// ...and one background fill call.
pub const BACKGROUND_READS: usize = 150;
/// Picks per collection at the front of the sample order, so a small app's
/// accounts are read even when a big one's are more active.
const SAMPLE_SHARE: usize = 2;
/// Records per `listRecords` call (and for `unorderedKeys` collections).
const PAGE_SIZE: u32 = 10;
const UNORDERED_PAGE_SIZE: u32 = 20;
/// Rounds of reads after the heads before a (possibly short) page is returned.
const MAX_ROUNDS: usize = 4;
const CONCURRENCY: usize = 24;
const BACKGROUND_CONCURRENCY: usize = 6;
const MAX_CANDIDATES: usize = 4096;
/// A page that would read more sources than this further down while the
/// channel's backfill runs waits for it (at most [`BACKFILL_WAIT_MS`]).
const DEFER_READS_ABOVE: usize = 200;
const BACKFILL_WAIT_MS: u32 = 90_000;

type SrcKey = (String, String);

fn src_key(r: &SourceRef) -> SrcKey {
	(r.collection.clone(), r.did.clone())
}

// ---- Pure ----

pub fn exhausted(seg: &Segment, rule: &CollectionRule) -> bool {
	seg.done || (rule.unordered_keys && seg.pages as usize >= UNORDERED_MAX_PAGES)
}

/// How far down the segment knows its source (an `unorderedKeys` one not
/// read through knows nothing for sure).
pub fn known_floor(seg: &Segment, rule: &CollectionRule) -> Option<SortKey> {
	if rule.unordered_keys && !exhausted(seg, rule) { None } else { seg.floor.clone() }
}

/// `seg` extended by a `listRecords` page read from `cursor` (a new segment
/// when `None`: a head read). `keys`: one per record the page returned.
pub fn extend_segment(
	seg: Option<Segment>,
	cursor: Option<&str>,
	keys: &[Option<SortKey>],
	page_cursor: Option<&str>,
	now: i64,
) -> Segment {
	let mut out =
		seg.unwrap_or(Segment { head_at: now, floor: None, next: None, done: false, pages: 0 });
	if cursor.is_none() {
		out.head_at = now;
	}
	for k in keys.iter().flatten() {
		if out.floor.as_ref().is_none_or(|f| k < f) {
			out.floor = Some(k.clone());
		}
	}
	out.done = page_cursor.is_none() || keys.is_empty() || page_cursor == cursor;
	out.next = if out.done { None } else { page_cursor.map(str::to_string) };
	out.pages += 1;
	out
}

/// A segment from coverage alone: a source the channel has streamed since
/// `since` is known down to then.
pub fn virtual_segment(rule: &CollectionRule, since: i64) -> Option<Segment> {
	(!rule.unordered_keys).then(|| Segment {
		head_at: since,
		floor: Some(SortKey { ms: since, uri: String::new() }),
		next: Some(tid_cursor_at(since)),
		done: false,
		pages: 1,
	})
}

/// Which flags of the request decide what a segment is worth.
#[derive(Debug, Clone, Copy)]
pub struct Trust {
	pub cache_only: bool,
	pub refresh: bool,
	pub now: i64,
}

/// The segment to page with: the stored one while trusted, or a virtual one
/// from the channel's coverage, whichever knows further down.
pub fn choose_segment(
	prev: Option<&Segment>,
	since: Option<i64>,
	rule: &CollectionRule,
	t: Trust,
) -> Option<Segment> {
	let usable = |seg: &Segment| {
		if t.cache_only {
			return true;
		}
		if t.refresh {
			return false;
		}
		let covered = seg.pages > 0 && since.is_some_and(|s| seg.head_at >= s);
		covered || (seg.head_at <= t.now && t.now - seg.head_at < SEGMENT_TTL_MS)
	};
	let kept = prev.filter(|s| usable(s)).cloned();
	let virt = since.filter(|s| !t.refresh && *s <= t.now).and_then(|s| virtual_segment(rule, s));
	match (kept, virt) {
		(Some(k), Some(v)) => {
			let deeper = (k.done && k.pages > 0)
				|| k.floor.as_ref().is_some_and(|f| v.floor.as_ref().is_some_and(|vf| f <= vf));
			Some(if deeper { k } else { v })
		}
		(k, v) => k.or(v),
	}
}

/// FNV-1a of a DID: spreads the sampled sources over the follow list.
pub fn did_spread(did: &str) -> u32 {
	let mut h: u32 = 0x811c_9dc5;
	for b in did.bytes() {
		h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
	}
	h
}

/// The order in which unknown sources' heads are sampled: the viewer's own,
/// then the first [`SAMPLE_SHARE`] of each collection (round by round),
/// then the rest; each by the newest record seen of them, then spread by
/// [`did_spread`].
pub fn sample_order(
	viewer: &str,
	newest: &HashMap<SrcKey, i64>,
	refs: &[SourceRef],
) -> Vec<SourceRef> {
	let mut out = refs.to_vec();
	out.sort_by(|a, b| {
		let own = |r: &SourceRef| u8::from(r.did != viewer);
		let (na, nb) = (newest.get(&src_key(a)), newest.get(&src_key(b)));
		let recent = match (na, nb) {
			(Some(x), Some(y)) => y.cmp(x),
			(Some(_), None) => std::cmp::Ordering::Less,
			(None, Some(_)) => std::cmp::Ordering::Greater,
			(None, None) => std::cmp::Ordering::Equal,
		};
		own(a)
			.cmp(&own(b))
			.then(recent)
			.then(did_spread(&a.did).cmp(&did_spread(&b.did)))
			.then(a.did.cmp(&b.did))
			.then(a.collection.cmp(&b.collection))
	});
	// Each source's rank within its collection (the viewer's own aside).
	let mut seen: HashMap<String, usize> = HashMap::new();
	let ranks: Vec<usize> = out
		.iter()
		.map(|r| {
			if r.did == viewer {
				return 0;
			}
			let n = seen.entry(r.collection.clone()).or_default();
			*n += 1;
			*n
		})
		.collect();
	let mut ranked: Vec<(usize, SourceRef)> = ranks.into_iter().zip(out).collect();
	// Stable: within a group, the order above.
	ranked.sort_by_key(|(rank, _)| if *rank <= SAMPLE_SHARE { *rank } else { SAMPLE_SHARE + 1 });
	ranked.into_iter().map(|(_, r)| r).collect()
}

/// Sources to read further down, those blocking the page highest first,
/// at most `budget`.
fn pick_reads(
	mut jobs: Vec<(SourceRef, Segment)>,
	rules: &BTreeMap<String, CollectionRule>,
	budget: usize,
) -> Vec<(SourceRef, Segment)> {
	// Nothing known (`None`) blocks everything: first.
	let rank = |(r, s): &(SourceRef, Segment)| {
		known_floor(s, &rules[&r.collection]).map_or((1, None), |f| (0, Some(f)))
	};
	jobs.sort_by_key(|j| std::cmp::Reverse(rank(j)));
	jobs.truncate(budget);
	jobs
}

// ---- I/O ----

/// Reads one `listRecords` page of `r` from `cursor` into the index, drops
/// cached records of its key range it did not return, and returns `seg`
/// extended by it.
async fn read_page(
	r: &SourceRef,
	rule: &CollectionRule,
	seg: Option<Segment>,
	cursor: Option<String>,
	now: i64,
) -> Result<Segment, XrpcError> {
	let limit = if rule.unordered_keys { UNORDERED_PAGE_SIZE } else { PAGE_SIZE };
	let (records, next) = read_source(&r.did, &r.collection, cursor.clone(), limit).await?;
	let returned: Vec<String> = records.iter().map(|x| x.uri.clone()).collect();
	let lower = match (&next, records.last()) {
		(Some(_), Some(last)) => last.uri.rsplit('/').next().map(str::to_string),
		_ => None,
	};
	let keys = persist::with(|ix| {
		let keys = ix.put_records(&r.did, &r.collection, &records, now);
		ix.reconcile_page(&r.did, &r.collection, lower.as_deref(), cursor.as_deref(), &returned);
		keys
	});
	Ok(extend_segment(seg, cursor.as_deref(), &keys, next.as_deref(), now))
}

/// Segments of `refs` to page with (chosen virtual ones are stored).
fn known_segments(
	rules: &BTreeMap<String, CollectionRule>,
	refs: &[SourceRef],
	coverage: Option<&Coverage>,
	t: Trust,
) -> BTreeMap<SrcKey, (SourceRef, Segment)> {
	let mut out = BTreeMap::new();
	persist::with(|ix| {
		for (nsid, rule) in rules {
			let stored = ix.segments(nsid);
			for r in refs.iter().filter(|r| &r.collection == nsid) {
				let prev = stored.get(&r.did);
				let since =
					coverage.filter(|_| !t.refresh).and_then(|c| c.covered_since(&r.did, nsid));
				let Some(seg) = choose_segment(prev, since, rule, t) else { continue };
				if !t.cache_only && prev != Some(&seg) {
					ix.put_segment(&r.did, nsid, seg.clone());
				}
				out.insert(src_key(r), (r.clone(), seg));
			}
		}
	});
	out
}

/// One Feed page (see the module docs).
pub async fn feed_page(req: &FeedRequest) -> Result<FeedPage, XrpcError> {
	let mut rules: BTreeMap<String, CollectionRule> = BTreeMap::new();
	for s in &req.collections {
		let r = s.rule();
		rules.entry(r.nsid.clone()).or_insert(r);
	}
	if rules.is_empty() {
		return Ok(FeedPage::default());
	}
	let collections: Vec<CollectionRule> = rules.values().cloned().collect();
	let nsids: Vec<String> = rules.keys().cloned().collect();
	let now = now_ms();
	let bad = |e: crate::core::feed::Error| XrpcError::local("InvalidInput", e.0);
	let input = |sources: Vec<KnownSource>, cutoff: Option<SortKey>| IndexPageInput {
		collections: collections.clone(),
		now_ms: now,
		cursor: req.cursor.clone(),
		limit: FEED_PAGE_SIZE,
		sources,
		cutoff,
	};
	// The cursor and rules, before any network traffic.
	index_page(&input(Vec::new(), None)).map_err(bad)?;
	let after = cursor_after(req.cursor.as_deref()).map_err(bad)?;

	persist::ensure_loaded(&nsids).await;
	let key_all = || persist::with(|ix| collections.iter().for_each(|r| ix.set_rule(r)));
	key_all();

	let (refs, accounts) = sources(req, &nsids).await?;
	let following = req.scope == Scope::Following;
	let coverage =
		if following && !req.cache_only { super::channel::fresh(&nsids).await } else { None };
	let trust = Trust { cache_only: req.cache_only, refresh: req.refresh, now };
	let mut segs = known_segments(&rules, &refs, coverage.as_ref(), trust);
	let mut failed: BTreeSet<SrcKey> = BTreeSet::new();
	let mut failures = 0usize;

	// `listRecords` reads left for this call.
	let mut budget = if req.background { BACKGROUND_READS } else { FOREGROUND_READS };
	// Heads of the sources not known (or no longer trusted); past the cap,
	// only the likeliest to have something new.
	let mut partial = false;
	if !req.cache_only {
		let mut heads: Vec<SourceRef> =
			refs.iter().filter(|r| !segs.contains_key(&src_key(r))).cloned().collect();
		let cap = req
			.sample
			.unwrap_or(if req.background { BACKGROUND_HEADS } else { SAMPLE })
			.min(budget);
		if heads.len() > cap {
			let newest: HashMap<SrcKey, i64> = persist::with(|ix| {
				nsids
					.iter()
					.flat_map(|n| {
						ix.newest(n)
							.into_iter()
							.map(move |(did, ms)| ((n.clone(), did), ms.min(now)))
					})
					.collect()
			});
			heads = sample_order(&req.viewer, &newest, &heads);
			heads.truncate(cap);
			partial = true;
		}
		budget -= heads.len();
		let conc = if req.background { BACKGROUND_CONCURRENCY } else { CONCURRENCY };
		let results = pool(heads.clone(), conc, |r| {
			let rule = rules[&r.collection].clone();
			async move {
				let start = head_start(&rule, now);
				read_page(&r, &rule, None, start, now).await
			}
		})
		.await;
		let errors: Vec<&XrpcError> = results.iter().filter_map(|x| x.as_ref().err()).collect();
		// Nothing known and nothing readable: an error, not an empty feed.
		if segs.is_empty()
			&& !heads.is_empty()
			&& errors.len() == heads.len()
			&& let Some(e) = errors.iter().find(|e| e.is_transient())
		{
			return Err((*e).clone());
		}
		// An unreadable repo shows nothing until its segment's lifetime has
		// passed (or a refresh). When every read failed, a transient failure
		// may be the network: the source is only left out of this page.
		let any_read = errors.len() < heads.len();
		persist::with(|ix| {
			for (r, res) in heads.iter().zip(results) {
				let seg = match res {
					Ok(seg) => seg,
					Err(e) => {
						failures += 1;
						let seg =
							Segment { head_at: now, floor: None, next: None, done: true, pages: 0 };
						if !(any_read || !e.is_transient()) {
							segs.insert(src_key(r), (r.clone(), seg));
							continue;
						}
						seg
					}
				};
				ix.put_segment(&r.did, &r.collection, seg.clone());
				segs.insert(src_key(r), (r.clone(), seg));
			}
		});
	}

	let only = (req.scope == Scope::Mine).then_some(req.viewer.as_str());
	let mut want = (FEED_PAGE_SIZE as usize * 2).max(16);
	let mut waited = false;
	let mut round = 0usize;
	loop {
		// The index: the newest known records below the cursor.
		let mut cands: Vec<(String, super::store::Candidate)> = Vec::new();
		let mut more = false;
		persist::with(|ix| {
			for (nsid, rule) in &rules {
				let floors: HashMap<&str, SortKey> = segs
					.values()
					.filter(|(r, _)| &r.collection == nsid)
					.filter_map(|(r, seg)| known_floor(seg, rule).map(|f| (r.did.as_str(), f)))
					.collect();
				let (found, m) = ix.candidates(
					nsid,
					after.as_ref(),
					now,
					want,
					|did, key| floors.get(did).is_some_and(|f| key >= f),
					only,
				);
				more |= m;
				cands.extend(found.into_iter().map(|c| (nsid.clone(), c)));
			}
		});
		let capped = |k: &SortKey| SortKey { ms: k.ms.min(now), uri: k.uri.clone() };
		cands.sort_by_key(|c| std::cmp::Reverse(capped(&c.1.key)));
		if cands.len() > want {
			more = true;
			cands.truncate(want);
		}
		let cutoff = cands.last().filter(|_| more).map(|c| capped(&c.1.key));
		let mut by_src: HashMap<SrcKey, Vec<RawRecord>> = HashMap::new();
		for (nsid, c) in cands {
			by_src.entry((nsid, c.did)).or_default().push(c.record);
		}
		let mut sources_in: Vec<KnownSource> = Vec::new();
		for (k, (r, seg)) in &segs {
			let rule = &rules[&r.collection];
			let records = by_src.remove(k).unwrap_or_default();
			let floor = known_floor(seg, rule);
			let ex = exhausted(seg, rule) || failed.contains(k);
			// A source with nothing to show whose floor lies at or below the
			// cutoff (or that is read through) cannot change the page.
			let blocks = !ex
				&& (cutoff.is_none()
					|| floor.as_ref().is_none_or(|f| f.ms > now || Some(f) > cutoff.as_ref()));
			if !records.is_empty() || blocks {
				sources_in.push(KnownSource {
					did: r.did.clone(),
					collection: r.collection.clone(),
					records,
					floor,
					exhausted: ex,
				});
			}
		}
		// Sources left out of a sample may hold anything: the feed does not
		// end with the ones passed.
		let cut = cutoff.or_else(|| partial.then(|| SortKey { ms: i64::MIN, uri: String::new() }));
		let out = index_page(&input(sources_in, cut)).map_err(bad)?;
		if out.more && want < MAX_CANDIDATES {
			want = (want * 4).min(MAX_CANDIDATES);
			continue;
		}
		// Many sources to read further down while the channel's backfill brings
		// exactly those records into the cache: wait for it, then start over
		// from the coverage it leaves.
		if coverage.is_some()
			&& !waited
			&& !req.cache_only
			&& out.needs.len() > DEFER_READS_ABOVE
			&& super::channel::backfilling()
		{
			waited = true;
			super::channel::wait_backfill(BACKFILL_WAIT_MS).await;
			key_all();
			let cov = super::channel::coverage();
			segs.extend(known_segments(&rules, &refs, cov.as_ref(), trust));
			continue;
		}
		// Out of reads: the page ends where it is (in order), the next goes on.
		if out.needs.is_empty() || round > MAX_ROUNDS || req.cache_only || budget == 0 {
			persist::schedule_flush();
			return Ok(FeedPage {
				items: dedupe_documents(out.items),
				cursor: out.cursor,
				failed: failures,
				sources: accounts,
				partial,
			});
		}
		round += 1;
		// A segment not read through goes on from its `next` cursor.
		let jobs: Vec<(SourceRef, Segment)> = out
			.needs
			.iter()
			.filter_map(|r| segs.get(&src_key(r)).filter(|(_, s)| !s.done).cloned())
			.collect();
		let jobs = pick_reads(jobs, &rules, budget);
		budget -= jobs.len();
		let conc = if req.background { BACKGROUND_CONCURRENCY } else { CONCURRENCY };
		let results = pool(jobs.clone(), conc, |(r, seg)| {
			let rule = rules[&r.collection].clone();
			async move {
				let next = seg.next.clone();
				read_page(&r, &rule, Some(seg), next, now).await
			}
		})
		.await;
		persist::with(|ix| {
			for ((r, _), res) in jobs.iter().zip(results) {
				match res {
					Ok(seg) => {
						ix.put_segment(&r.did, &r.collection, seg.clone());
						segs.insert(src_key(r), (r.clone(), seg));
					}
					// Later failures only end those sources early.
					Err(_) => {
						failures += 1;
						failed.insert(src_key(r));
					}
				}
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::core::feed::TimeRule;

	fn rule(unordered: bool) -> CollectionRule {
		CollectionRule {
			nsid: "a.b".into(),
			time: TimeRule::default(),
			visibility: Vec::new(),
			announcement: None,
			tid_keys: false,
			unordered_keys: unordered,
		}
	}

	fn key(ms: i64) -> SortKey {
		SortKey { ms, uri: format!("at://did:x/a.b/{ms}") }
	}

	#[test]
	fn segments_extend_and_end() {
		let s = extend_segment(None, None, &[Some(key(5)), Some(key(3))], Some("c1"), 100);
		assert_eq!(s.floor, Some(key(3)));
		assert_eq!((s.done, s.next.as_deref(), s.pages, s.head_at), (false, Some("c1"), 1, 100));
		let s = extend_segment(Some(s), Some("c1"), &[Some(key(1))], None, 200);
		assert_eq!((s.done, s.next, s.pages, s.head_at), (true, None, 2, 100));
		assert_eq!(s.floor, Some(key(1)));
		// The same cursor again: read through.
		let s = extend_segment(None, Some("x"), &[Some(key(1))], Some("x"), 0);
		assert!(s.done);
	}

	#[test]
	fn trusted_or_virtual_segments() {
		let r = rule(false);
		let t = Trust { cache_only: false, refresh: false, now: 1_000_000 };
		let fresh =
			Segment { head_at: 999_000, floor: Some(key(10)), next: None, done: false, pages: 1 };
		let old = Segment { head_at: 1, ..fresh.clone() };
		assert_eq!(choose_segment(Some(&fresh), None, &r, t), Some(fresh.clone()));
		assert_eq!(choose_segment(Some(&old), None, &r, t), None);
		// Covered since before its head: still trusted, unless coverage knows deeper.
		let old_done = Segment { done: true, ..old.clone() };
		assert_eq!(choose_segment(Some(&old_done), Some(0), &r, t), Some(old_done));
		assert_eq!(choose_segment(Some(&old), Some(0), &r, t).unwrap().floor.unwrap().ms, 0);
		// Coverage alone gives a virtual segment, unless the stored one knows deeper.
		let v = choose_segment(None, Some(500), &r, t).unwrap();
		assert_eq!(v.floor, Some(SortKey { ms: 500, uri: String::new() }));
		assert_eq!(choose_segment(Some(&fresh), Some(500), &r, t), Some(fresh.clone()));
		assert_eq!(choose_segment(Some(&fresh), Some(5), &r, t).unwrap().floor.unwrap().ms, 5);
		// Refresh trusts nothing; cache-only trusts everything.
		assert_eq!(choose_segment(Some(&fresh), Some(5), &r, Trust { refresh: true, ..t }), None);
		assert!(choose_segment(Some(&old), None, &r, Trust { cache_only: true, ..t }).is_some());
		assert_eq!(virtual_segment(&rule(true), 5), None);
		// Unordered keys: nothing known until read through.
		let u = rule(true);
		assert_eq!(known_floor(&fresh, &u), None);
		let through = Segment { pages: UNORDERED_MAX_PAGES as u32, ..fresh.clone() };
		assert_eq!(known_floor(&through, &u), Some(key(10)));
	}

	#[test]
	fn sample_prefers_viewer_then_recent() {
		let sr = |d: &str| SourceRef { did: d.into(), collection: "a.b".into() };
		let refs = vec![sr("did:c"), sr("did:b"), sr("did:me"), sr("did:a")];
		let newest = HashMap::from([
			(("a.b".to_string(), "did:a".to_string()), 5),
			(("a.b".to_string(), "did:b".to_string()), 9),
		]);
		let o = sample_order("did:me", &newest, &refs);
		let dids: Vec<&str> = o.iter().map(|r| r.did.as_str()).collect();
		assert_eq!(&dids[..3], ["did:me", "did:b", "did:a"]);
		assert_eq!(&dids[3..], ["did:c"]);
		assert_eq!(did_spread(""), 0x811c_9dc5);
		assert_eq!(did_spread("a"), 0xe40c_292c);
	}

	#[test]
	fn sample_reserves_picks_per_collection() {
		let sr = |d: &str, c: &str| SourceRef { did: d.into(), collection: c.into() };
		// "big" is the more active collection: by recency alone it would fill the sample.
		let mut refs = vec![sr("did:s1", "small"), sr("did:s2", "small"), sr("did:s3", "small")];
		let mut newest = HashMap::new();
		for i in 0..6 {
			let d = format!("did:b{i}");
			newest.insert(("big".to_string(), d.clone()), 100 - i);
			refs.push(sr(&d, "big"));
		}
		for (i, d) in ["did:s1", "did:s2", "did:s3"].iter().enumerate() {
			newest.insert(("small".to_string(), d.to_string()), 10 - i as i64);
		}
		let o = sample_order("did:me", &newest, &refs);
		let dids: Vec<&str> = o.iter().map(|r| r.did.as_str()).collect();
		// Round 1: each collection's first; round 2: their second; then by recency.
		assert_eq!(&dids[..4], ["did:b0", "did:s1", "did:b1", "did:s2"]);
		assert_eq!(&dids[4..], ["did:b2", "did:b3", "did:b4", "did:b5", "did:s3"]);
	}

	#[test]
	fn reads_go_to_the_highest_floors_first() {
		let rules = BTreeMap::from([("a.b".to_string(), rule(false))]);
		let job = |d: &str, floor: Option<i64>| {
			let seg =
				Segment { head_at: 0, floor: floor.map(key), next: None, done: false, pages: 1 };
			(SourceRef { did: d.into(), collection: "a.b".into() }, seg)
		};
		let jobs = vec![job("did:low", Some(5)), job("did:none", None), job("did:high", Some(50))];
		let picked = pick_reads(jobs, &rules, 2);
		let dids: Vec<&str> = picked.iter().map(|(r, _)| r.did.as_str()).collect();
		assert_eq!(dids, ["did:none", "did:high"]);
	}
}
