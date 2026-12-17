//! One page of the Feed: the I/O around `core::feed`, using its stateless
//! API: plan → fetch one
//! `listRecords` page per source → `page` → fetch what it still needs, a few
//! rounds, then return. `listRecords` pages are memoized for five minutes, so
//! "Load more" and filter changes reuse what was read.
//!
//! Which repos hold the shown collections: for up to [`DESCRIBE_MAX`]
//! accounts each repo is asked (`describeRepo`); past that, the relays list
//! the repos per collection, which takes a few seconds for big collections.
//! The result is saved per viewer and reused on the next visit.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use super::card::{CardView, RefMap, card_view, needs_publications};
use super::catalog::CollectionSpec;
use super::directory::Directory;
use super::refs::ref_uris;
use crate::core::feed::{
	FeedItem, FetchedPage, PageInput, PlanInput, RawRecord, SourceInput, SourceRef, page, page_plan,
};
use crate::core::lexicon::is_tid;
use crate::xrpc::flight::{self, Flights};
use crate::xrpc::{XrpcError, graph, identity, now_ms, pool, relay, repo};

/// Records per `listRecords` call.
const PAGE_SIZE: u32 = 10;
/// Records per call for `unorderedKeys` collections.
const UNORDERED_PAGE_SIZE: u32 = 20;
/// Rounds of reads after the heads before a (possibly short) page is returned.
const MAX_ROUNDS: usize = 4;
const CONCURRENCY: usize = 24;
/// Deadline for one source's `listRecords` call (DID resolution excluded): a
/// slow PDS ends its source early instead of holding the page.
const SOURCE_TIMEOUT_MS: u32 = 4_000;
const MEMO_TTL_MS: i64 = 5 * 60 * 1000;
/// Items per Feed page.
pub const FEED_PAGE_SIZE: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
	/// The viewer and the accounts they follow.
	Following,
	/// The viewer's own records.
	Mine,
}

#[derive(Debug, Clone)]
pub struct FeedRequest {
	pub viewer: String,
	pub scope: Scope,
	pub collections: Vec<CollectionSpec>,
	pub cursor: Option<String>,
	/// Re-read follows, relay lists and the newest pages.
	pub refresh: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FeedPage {
	pub items: Vec<FeedItem>,
	/// `None` = end of the feed.
	pub cursor: Option<String>,
	/// Sources that could not be read (left out of this page).
	pub failed: usize,
	/// Accounts the feed reads from.
	pub sources: usize,
}

type MemoKey = (String, String, Option<String>, u32);

thread_local! {
	static MEMO: RefCell<HashMap<MemoKey, (FetchedPage, i64)>> = RefCell::new(HashMap::new());
}

/// One `listRecords` page of a source, memoized.
async fn fetch(
	did: &str,
	collection: &str,
	cursor: Option<String>,
	limit: u32,
	fresh: bool,
) -> Result<FetchedPage, XrpcError> {
	let key: MemoKey = (did.to_string(), collection.to_string(), cursor.clone(), limit);
	let now = now_ms();
	if !fresh
		&& let Some((p, at)) = MEMO.with(|m| m.borrow().get(&key).cloned())
		&& now - at < MEMO_TTL_MS
	{
		return Ok(p);
	}
	let pds = identity::pds_for(did).await?;
	let read = Box::pin(repo::list_records(&pds, did, collection, limit, cursor.as_deref(), false));
	let timer = gloo::timers::future::TimeoutFuture::new(SOURCE_TIMEOUT_MS);
	let out = match futures::future::select(read, timer).await {
		futures::future::Either::Left((out, _)) => out?,
		futures::future::Either::Right(_) => {
			// 408: transient, like any other timeout.
			let message = format!("{pds} did not answer within {} s", SOURCE_TIMEOUT_MS / 1000);
			return Err(XrpcError { status: 408, error: "Timeout".into(), message });
		}
	};
	let page = FetchedPage {
		cursor: cursor.clone(),
		next: out.cursor,
		records: out
			.records
			.into_iter()
			.map(|r| RawRecord { uri: r.uri, cid: r.cid, value: r.value })
			.collect(),
	};
	MEMO.with(|m| {
		let mut m = m.borrow_mut();
		m.insert(key, (page.clone(), now));
		flight::prune(&mut m, 5_000, MEMO_TTL_MS, now, |(_, at)| *at);
	});
	Ok(page)
}

/// Up to this many accounts (viewer and follows), sources are found by asking
/// each repo for its collections; past it, from the relays' lists.
const DESCRIBE_MAX: usize = 100;
/// A saved source list younger than this is used as is; older, it is used and
/// recomputed in the background.
const SOURCES_FRESH_MS: i64 = 15 * 60 * 1000;
/// A saved source list older than this is not used.
const SOURCES_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The sources of the Following feed, saved per viewer (IndexedDB: a long
/// follow list can outgrow localStorage).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SavedSources {
	at: i64,
	/// The collections looked up (sorted).
	nsids: Vec<String>,
	sources: Vec<(String, String)>,
	accounts: usize,
}

fn sources_key(viewer: &str) -> String {
	format!("atpage.feed.sources.{viewer}")
}

async fn load_sources(viewer: &str) -> Option<SavedSources> {
	crate::helper::cache_db::get(&sources_key(viewer)).await
}

async fn save_sources(viewer: &str, saved: &SavedSources) {
	crate::helper::cache_db::put(&sources_key(viewer), saved).await;
	// Earlier versions kept it in localStorage.
	use gloo::storage::{LocalStorage, Storage};
	LocalStorage::delete(sources_key(viewer));
}

/// (viewer ∪ follows) ∩ repos holding each collection, looked up now.
async fn lookup_sources(
	viewer: &str,
	nsids: &[String],
	refresh: bool,
) -> Result<(Vec<(String, String)>, usize), XrpcError> {
	let mut authors: BTreeSet<String> =
		graph::follows(viewer, refresh).await?.into_iter().collect();
	authors.insert(viewer.to_string());
	let mut out = Vec::new();
	let mut accounts = BTreeSet::new();
	if authors.len() <= DESCRIBE_MAX {
		// Few accounts: ask each repo which collections it holds.
		let list: Vec<String> = authors.into_iter().collect();
		let held = pool(list.clone(), CONCURRENCY, |did| async move {
			let pds = identity::pds_for(&did).await?;
			repo::collections_of(&pds, &did).await
		})
		.await;
		for (did, cols) in list.iter().zip(held) {
			match cols {
				Ok(cols) => {
					for n in nsids.iter().filter(|n| cols.contains(n)) {
						accounts.insert(did.clone());
						out.push((did.clone(), n.clone()));
					}
				}
				// Unreadable: at least the viewer's own records.
				Err(_) if did == viewer => {
					out.extend(nsids.iter().map(|n| (did.clone(), n.clone())))
				}
				Err(_) => {}
			}
		}
		return Ok((out, accounts.len()));
	}
	let lists =
		pool(nsids.to_vec(), 4, |n| async move { relay::repos_by_collection(&n, refresh).await })
			.await;
	for (n, list) in nsids.iter().zip(lists) {
		match list {
			Ok(repos) => {
				for did in repos.iter().filter(|d| authors.contains(*d)) {
					accounts.insert(did.clone());
					out.push((did.clone(), n.clone()));
				}
			}
			// Without the relay list, at least the viewer's own records.
			Err(_) => out.push((viewer.to_string(), n.clone())),
		}
	}
	Ok((out, accounts.len()))
}

thread_local! {
	/// Viewers whose source list is being recomputed in the background.
	static REFRESHING: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

/// Looks the sources up and saves them.
async fn refresh_sources(
	viewer: &str,
	nsids: &[String],
	refresh: bool,
) -> Result<(Vec<(String, String)>, usize), XrpcError> {
	let (sources, accounts) = lookup_sources(viewer, nsids, refresh).await?;
	save_sources(
		viewer,
		&SavedSources { at: now_ms(), nsids: nsids.to_vec(), sources: sources.clone(), accounts },
	)
	.await;
	Ok((sources, accounts))
}

/// The feed's sources: the viewer's repo only for `Mine`; for `Following`,
/// the saved list when it covers the collections (recomputed in the
/// background once it is a few minutes old), else looked up now.
async fn sources(
	req: &FeedRequest,
	nsids: &[String],
) -> Result<(Vec<SourceRef>, usize), XrpcError> {
	if req.scope == Scope::Mine {
		let refs = nsids
			.iter()
			.map(|n| SourceRef { did: req.viewer.clone(), collection: n.clone() })
			.collect();
		return Ok((refs, 1));
	}
	let mut wanted = nsids.to_vec();
	wanted.sort();
	wanted.dedup();
	let now = now_ms();
	let saved = load_sources(&req.viewer).await.filter(|s| {
		!req.refresh
			&& now - s.at < SOURCES_MAX_AGE_MS
			&& wanted.iter().all(|n| s.nsids.contains(n))
	});
	let (list, accounts) = match saved {
		Some(s) => {
			if now - s.at >= SOURCES_FRESH_MS
				&& REFRESHING.with(|r| r.borrow_mut().insert(req.viewer.clone()))
			{
				let (viewer, all) = (req.viewer.clone(), s.nsids.clone());
				leptos::task::spawn_local(async move {
					let _ = refresh_sources(&viewer, &all, false).await;
					REFRESHING.with(|r| r.borrow_mut().remove(&viewer));
				});
			}
			let list: Vec<(String, String)> =
				s.sources.into_iter().filter(|(_, n)| wanted.contains(n)).collect();
			let accounts = if wanted.len() == s.nsids.len() {
				s.accounts
			} else {
				list.iter().map(|(d, _)| d.as_str()).collect::<BTreeSet<_>>().len()
			};
			(list, accounts)
		}
		None => refresh_sources(&req.viewer, &wanted, req.refresh).await?,
	};
	Ok((
		list.into_iter().map(|(did, collection)| SourceRef { did, collection }).collect(),
		accounts,
	))
}

/// Builds one Feed page (see the module docs).
pub async fn feed_page(req: &FeedRequest) -> Result<FeedPage, XrpcError> {
	let rules: Vec<_> = req.collections.iter().map(CollectionSpec::rule).collect();
	let mut nsids: Vec<String> = rules.iter().map(|r| r.nsid.clone()).collect();
	crate::helper::utils::dedup_stable(&mut nsids);
	if nsids.is_empty() {
		return Ok(FeedPage::default());
	}
	let unordered: BTreeSet<&str> =
		rules.iter().filter(|r| r.unordered_keys).map(|r| r.nsid.as_str()).collect();
	let limit_for = |c: &str| if unordered.contains(c) { UNORDERED_PAGE_SIZE } else { PAGE_SIZE };
	let now = now_ms();
	let bad = |e: crate::core::feed::Error| XrpcError::local("InvalidInput", e.0);

	let (refs, accounts) = sources(req, &nsids).await?;
	let plan = page_plan(&PlanInput {
		cursor: req.cursor.clone(),
		sources: refs,
		collections: rules.clone(),
		now_ms: Some(now),
	})
	.map_err(bad)?;

	// Heads: one page per source that is not done.
	let jobs: Vec<(String, String, Option<String>)> = plan
		.iter()
		.filter(|s| !s.done)
		.map(|s| (s.did.clone(), s.collection.clone(), s.start.clone()))
		.collect();
	let fresh = req.refresh && req.cursor.is_none();
	let heads = pool(jobs.clone(), CONCURRENCY, |(did, col, start)| {
		let limit = limit_for(&col);
		async move { fetch(&did, &col, start, limit, fresh).await }
	})
	.await;
	let mut failed = 0usize;
	let mut errors = Vec::new();
	let mut pages: BTreeMap<(String, String), Vec<FetchedPage>> = BTreeMap::new();
	for s in &plan {
		pages.insert((s.did.clone(), s.collection.clone()), Vec::new());
	}
	for ((did, col, _), res) in jobs.iter().zip(heads) {
		match res {
			Ok(p) => pages.entry((did.clone(), col.clone())).or_default().push(p),
			// An unreadable repo counts as exhausted (no pages).
			Err(e) => {
				failed += 1;
				errors.push(e);
			}
		}
	}
	if !jobs.is_empty() && failed == jobs.len() && errors.iter().any(XrpcError::is_transient) {
		return Err(errors.swap_remove(0));
	}

	let mut round = 0;
	loop {
		let input = PageInput {
			collections: rules.clone(),
			now_ms: now,
			cursor: req.cursor.clone(),
			limit: FEED_PAGE_SIZE,
			sources: pages
				.iter()
				.map(|((did, col), p)| SourceInput {
					did: did.clone(),
					collection: col.clone(),
					pages: p.clone(),
				})
				.collect(),
		};
		let out = page(&input).map_err(bad)?;
		if out.needs.is_empty() || round >= MAX_ROUNDS {
			return Ok(FeedPage {
				items: dedupe_documents(out.items),
				cursor: out.cursor,
				failed,
				sources: accounts,
			});
		}
		round += 1;
		let needs: Vec<_> =
			out.needs.into_iter().map(|n| (n.did, n.collection, n.cursor)).collect();
		let more = pool(needs.clone(), CONCURRENCY, |(did, col, cursor)| {
			let limit = limit_for(&col);
			async move { fetch(&did, &col, Some(cursor), limit, false).await }
		})
		.await;
		for ((did, col, cursor), res) in needs.into_iter().zip(more) {
			let list = pages.entry((did, col)).or_default();
			match res {
				Ok(p) => list.push(p),
				// A later failure only ends that source early: an empty last page.
				Err(_) => {
					failed += 1;
					list.push(FetchedPage {
						cursor: Some(cursor),
						next: None,
						records: Vec::new(),
					});
				}
			}
		}
	}
}

/// One document per repo + TID key (Leaflet writes the same document to two
/// collections under one key); keeps the first occurrence.
pub fn dedupe_documents(items: Vec<FeedItem>) -> Vec<FeedItem> {
	let mut seen = BTreeSet::new();
	items
		.into_iter()
		.filter(|i| !is_tid(&i.rkey) || seen.insert(format!("{}/{}", i.did, i.rkey)))
		.collect()
}

// ---- Referenced records and publications (for cards) ----

const RECORDS_TTL_MS: i64 = 30 * 60 * 1000;
const PUBS_TTL_MS: i64 = 60 * 60 * 1000;
/// Records and publication lists kept in memory at most.
const CARDS_CACHE_MAX: usize = 5_000;

type Read = Result<repo::Record, XrpcError>;

thread_local! {
	static RECORDS: RefCell<HashMap<String, (Option<Value>, i64)>> = RefCell::new(HashMap::new());
	static RECORD_READS: Flights<String, Read> = RefCell::new(HashMap::new());
	static PUBS: RefCell<HashMap<String, (Publications, i64)>> = RefCell::new(HashMap::new());
	static PUB_READS: Flights<String, Publications> = RefCell::new(HashMap::new());
}

/// Records by AT-URI (cached 30 minutes; `None` when they cannot be read).
pub async fn records_by_uri(uris: Vec<String>) -> HashMap<String, Option<Value>> {
	let now = now_ms();
	let mut out = HashMap::new();
	let mut missing = Vec::new();
	RECORDS.with(|m| {
		let m = m.borrow();
		for u in uris {
			match m.get(&u) {
				Some((v, at)) if now - at < RECORDS_TTL_MS => {
					out.insert(u, v.clone());
				}
				_ if !missing.contains(&u) => missing.push(u),
				_ => {}
			}
		}
	});
	let read = pool(missing.clone(), 8, |u| {
		let key = u.clone();
		flight::join(&RECORD_READS, key, async move { repo::get_record_by_uri(&u).await })
	})
	.await;
	RECORDS.with(|m| {
		let mut m = m.borrow_mut();
		flight::prune(&mut m, CARDS_CACHE_MAX, RECORDS_TTL_MS, now, |(_, at)| *at);
		for (u, r) in missing.into_iter().zip(read) {
			let v = match r {
				Ok(rec) if rec.uri == u => Some(rec.value),
				Ok(_) => None,
				Err(e) if e.is_transient() => continue,
				Err(_) => None,
			};
			m.insert(u.clone(), (v.clone(), now));
			out.insert(u, v);
		}
	});
	out
}

type Publications = HashMap<String, Value>;

/// An author's `site.standard.publication` records (`uri → value`).
pub async fn publications(did: &str) -> HashMap<String, Value> {
	let now = now_ms();
	if let Some((p, at)) = PUBS.with(|m| m.borrow().get(did).cloned())
		&& now - at < PUBS_TTL_MS
	{
		return p;
	}
	let did = did.to_string();
	flight::join(&PUB_READS, did.clone(), async move {
		let Ok(pds) = identity::pds_for(&did).await else { return HashMap::new() };
		let Ok(list) =
			repo::list_records(&pds, &did, "site.standard.publication", 100, None, false).await
		else {
			return HashMap::new();
		};
		let map: Publications = list.records.into_iter().map(|r| (r.uri, r.value)).collect();
		PUBS.with(|m| {
			let mut m = m.borrow_mut();
			m.insert(did, (map.clone(), now));
			flight::prune(&mut m, CARDS_CACHE_MAX, PUBS_TTL_MS, now, |(_, at)| *at);
		});
		map
	})
	.await
}

/// Cards for Feed items: reads the records they reference and their authors'
/// publications, then drops records whose app filters (on references too)
/// reject them. `apps`: the app ids being shown.
pub async fn cards_for(
	dir: &Directory,
	apps: &BTreeSet<String>,
	items: Vec<FeedItem>,
) -> Vec<CardView> {
	let mut uris: Vec<String> = Vec::new();
	let mut pub_dids: BTreeSet<String> = BTreeSet::new();
	for i in &items {
		for app in dir.apps.iter().filter(|a| apps.contains(&a.id)) {
			for spec in app.collections.iter().filter(|c| c.nsid == i.collection) {
				for u in ref_uris(spec, &i.value, &i.did) {
					if !uris.contains(&u) {
						uris.push(u);
					}
				}
				if needs_publications(i, Some(spec)) {
					pub_dids.insert(i.did.clone());
				}
			}
		}
	}
	let refs = if uris.is_empty() { HashMap::new() } else { records_by_uri(uris).await };
	let dids: Vec<String> = pub_dids.into_iter().collect();
	let pubs_list = pool(dids.clone(), 6, |d| async move { publications(&d).await }).await;
	let pubs: HashMap<String, HashMap<String, Value>> = dids.into_iter().zip(pubs_list).collect();
	let lookup = RefMap(&refs);
	let empty = HashMap::new();
	items
		.iter()
		.filter_map(|i| {
			let (app, spec) = dir.app_for_record(
				&i.collection,
				&i.value,
				Some(apps),
				Some(&i.rkey),
				Some((&i.did, &lookup)),
			)?;
			Some(card_view(i, Some(app), Some(spec), &lookup, pubs.get(&i.did).unwrap_or(&empty)))
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	fn item(did: &str, col: &str, rkey: &str) -> FeedItem {
		FeedItem {
			uri: format!("at://{did}/{col}/{rkey}"),
			cid: "c".into(),
			did: did.into(),
			collection: col.into(),
			rkey: rkey.into(),
			sort_at: "2026-01-01T00:00:00.000Z".into(),
			announcement: None,
			value: json!({}),
		}
	}

	#[test]
	fn dedupes_documents_by_tid_key() {
		let items = vec![
			item("did:plc:a", "site.standard.document", "3l2aaaaaaaaaa"),
			item("did:plc:a", "pub.leaflet.document", "3l2aaaaaaaaaa"),
			item("did:plc:a", "x.y.z", "slug"),
			item("did:plc:a", "x.y.w", "slug"),
		];
		assert_eq!(dedupe_documents(items).len(), 3);
	}
}
