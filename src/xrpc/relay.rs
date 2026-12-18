//! Relay discovery: which repos hold records of a collection
//! (`com.atproto.sync.listReposByCollection`), cached for an hour in memory
//! and across visits (IndexedDB `kv`, one entry per collection: a list can
//! hold many thousands of DIDs). An older list is still used when no relay
//! answers.
//!
//! A call reads [`MAX_WALK_PAGES`] pages at most. A collection with more
//! repos is walked over several calls: the cursor is kept, the next call
//! goes on from it, and meanwhile callers get the last complete list plus
//! what the walk has found.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::flight::{self, Flights};
use super::{XrpcError, now_ms, query};

/// Relays tried in order (the next one when a relay cannot help).
pub const RELAYS: [&str; 3] = [
	"https://relay1.us-east.bsky.network",
	"https://relay1.us-west.bsky.network",
	"https://bsky.network",
];
const MAX_LIMIT: u32 = 2000;
/// Pages one call reads at most (200 000 repos).
const MAX_WALK_PAGES: usize = 100;
const TTL_MS: i64 = 60 * 60 * 1000;

/// What is known of a collection's repos (kept in memory and IndexedDB).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Listing {
	/// When the walk behind `repos` started.
	at: i64,
	/// What callers get: the last complete walk's DIDs (sorted, unique), with
	/// those of a walk under way.
	repos: Vec<String>,
	/// A walk cut short, to go on with at the next call.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	walk: Option<Walk>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Walk {
	/// A cursor is only good on the relay that gave it.
	relay: String,
	cursor: String,
	/// What this walk has found so far (sorted, unique).
	found: Vec<String>,
	started: i64,
}

impl Listing {
	/// A complete list young enough to use as is.
	fn fresh(&self, now: i64, max_age: i64) -> bool {
		self.walk.is_none() && now - self.at < max_age
	}
}

/// `prev` after reading `chunk` on `relay`, going on with walk `from` (or
/// starting one); `next`: where the walk stopped (`None`: read through).
fn advance(
	prev: Option<&Listing>,
	relay: &str,
	from: Option<&Walk>,
	chunk: BTreeSet<String>,
	next: Option<String>,
	now: i64,
) -> Listing {
	let started = from.map_or(now, |w| w.started);
	let mut found: BTreeSet<String> =
		from.map(|w| w.found.iter().cloned().collect()).unwrap_or_default();
	found.extend(chunk);
	let Some(cursor) = next else {
		// Read through: exactly what the walk found.
		return Listing { at: started, repos: found.into_iter().collect(), walk: None };
	};
	// Under way: repos it has not reached yet may still be in the last list.
	let mut repos = found.clone();
	if let Some(p) = prev {
		repos.extend(p.repos.iter().cloned());
	}
	Listing {
		at: prev.map_or(started, |p| p.at),
		repos: repos.into_iter().collect(),
		walk: Some(Walk {
			relay: relay.to_string(),
			cursor,
			found: found.into_iter().collect(),
			started,
		}),
	}
}

fn store_key(collection: &str) -> String {
	format!("atpage.relay.repos.{collection}")
}

fn listing(collection: &str) -> Option<Listing> {
	LISTS.with(|m| m.borrow().get(collection).cloned())
}

async fn keep(collection: &str, l: &Listing) {
	LISTS.with(|m| m.borrow_mut().insert(collection.to_string(), l.clone()));
	crate::helper::cache_db::put(&store_key(collection), l).await;
}

thread_local! {
	static LISTS: RefCell<HashMap<String, Listing>> = RefCell::new(HashMap::new());
	static WALKS: Flights<String, Result<Vec<String>, XrpcError>> = RefCell::new(HashMap::new());
}

#[derive(Deserialize)]
struct ReposPage {
	#[serde(default)]
	repos: Vec<Repo>,
	#[serde(default)]
	cursor: Option<String>,
}

#[derive(Deserialize)]
struct Repo {
	did: String,
}

/// Up to [`MAX_WALK_PAGES`] pages from `from`: the DIDs, and the cursor to go
/// on from (`None`: read through).
async fn walk(
	relay: &str,
	collection: &str,
	from: Option<String>,
) -> Result<(BTreeSet<String>, Option<String>), XrpcError> {
	let mut out = BTreeSet::new();
	let mut cursor = from;
	for _ in 0..MAX_WALK_PAGES {
		let limit = MAX_LIMIT.to_string();
		let mut params = vec![("collection", collection), ("limit", limit.as_str())];
		if let Some(c) = &cursor {
			params.push(("cursor", c.as_str()));
		}
		let page: ReposPage =
			query(relay, "com.atproto.sync.listReposByCollection", &params).await?;
		let n = page.repos.len();
		out.extend(page.repos.into_iter().map(|r| r.did));
		match page.cursor {
			Some(c) if n > 0 && Some(&c) != cursor.as_ref() => cursor = Some(c),
			_ => return Ok((out, None)),
		}
	}
	Ok((out, cursor))
}

/// Every DID with records in `collection` (sorted, unique; see the module
/// docs for collections too big for one call); `refresh` re-reads a list
/// older than five minutes.
pub async fn repos_by_collection(
	collection: &str,
	refresh: bool,
) -> Result<Vec<String>, XrpcError> {
	let now = now_ms();
	let max_age = if refresh { 5 * 60 * 1000 } else { TTL_MS };
	if let Some(l) = listing(collection).filter(|l| l.fresh(now, max_age)) {
		return Ok(l.repos);
	}
	// One walk per collection at a time.
	let collection = collection.to_string();
	flight::join(&WALKS, collection.clone(), async move {
		let collection = collection.as_str();
		// Not in memory yet this visit: what an earlier visit saved.
		if listing(collection).is_none()
			&& let Some(l) = crate::helper::cache_db::get::<Listing>(&store_key(collection)).await
		{
			LISTS.with(|m| m.borrow_mut().insert(collection.to_string(), l));
		}
		let prev = listing(collection);
		if let Some(l) = prev.as_ref().filter(|l| l.fresh(now, max_age)) {
			return Ok(l.repos.clone());
		}
		let done = |l: &Listing| {
			if l.walk.is_some() {
				leptos::logging::warn!(
					"[atpage] {collection}: more than {} repos, the relay list goes on next time",
					l.repos.len()
				);
			}
		};
		// A walk under way goes on where it stopped (else it starts over).
		if let Some(w) = prev.as_ref().and_then(|l| l.walk.as_ref())
			&& let Ok((chunk, next)) = walk(&w.relay, collection, Some(w.cursor.clone())).await
		{
			let l = advance(prev.as_ref(), &w.relay, Some(w), chunk, next, now);
			keep(collection, &l).await;
			done(&l);
			return Ok(l.repos);
		}
		let mut last = None;
		for relay in RELAYS {
			match walk(relay, collection, None).await {
				Ok((chunk, next)) => {
					let l = advance(prev.as_ref(), relay, None, chunk, next, now);
					keep(collection, &l).await;
					done(&l);
					return Ok(l.repos);
				}
				Err(e) if e.is_transient() || e.status == 404 || e.status == 501 => last = Some(e),
				Err(e) => return Err(e),
			}
		}
		// Every relay failed: an old list beats none.
		if let Some(l) = prev {
			return Ok(l.repos);
		}
		Err(last.unwrap_or_else(|| XrpcError::local("NoRelay", "no relay answered")))
	})
	.await
}

#[cfg(test)]
mod tests {
	use super::*;

	fn set(xs: &[&str]) -> BTreeSet<String> {
		xs.iter().map(|s| s.to_string()).collect()
	}

	fn vec(xs: &[&str]) -> Vec<String> {
		xs.iter().map(|s| s.to_string()).collect()
	}

	#[test]
	fn a_walk_read_through_is_the_list() {
		let l = advance(None, "r", None, set(&["b", "a"]), None, 5);
		assert_eq!(l, Listing { at: 5, repos: vec(&["a", "b"]), walk: None });
		assert!(l.fresh(6, 10) && !l.fresh(15, 10));
	}

	#[test]
	fn a_walk_cut_short_goes_on_and_keeps_the_last_list() {
		let old = Listing { at: 1, repos: vec(&["a", "z"]), walk: None };
		// Cut short: the old list's repos stay until the walk reaches them.
		let l = advance(Some(&old), "r1", None, set(&["a", "b"]), Some("c1".into()), 100);
		assert_eq!(l.repos, vec(&["a", "b", "z"]));
		assert_eq!(l.at, 1);
		assert!(!l.fresh(100, i64::MAX), "a walk under way always goes on");
		let w = l.walk.clone().unwrap();
		assert_eq!((w.relay.as_str(), w.cursor.as_str(), w.started), ("r1", "c1", 100));
		assert_eq!(w.found, vec(&["a", "b"]));
		// Gone on with and read through: exactly what the walk found ("z" left).
		let done = advance(Some(&l), "r1", Some(&w), set(&["c"]), None, 200);
		assert_eq!(done, Listing { at: 100, repos: vec(&["a", "b", "c"]), walk: None });
	}

	#[test]
	fn listings_saved_before_walks_still_parse() {
		let l: Listing = serde_json::from_str(r#"{"at":3,"repos":["a"]}"#).unwrap();
		assert_eq!(l, Listing { at: 3, repos: vec(&["a"]), walk: None });
		assert!(!serde_json::to_string(&l).unwrap().contains("walk"));
	}
}
