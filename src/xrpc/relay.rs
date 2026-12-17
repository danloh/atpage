//! Relay discovery: which repos hold records of a collection
//! (`com.atproto.sync.listReposByCollection`), cached in memory for an hour.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use serde::Deserialize;

use super::flight::{self, Flights};
use super::{XrpcError, now_ms, query};

/// Relays tried in order (the next one when a relay cannot help).
pub const RELAYS: [&str; 3] = [
	"https://relay1.us-east.bsky.network",
	"https://relay1.us-west.bsky.network",
	"https://bsky.network",
];
const MAX_LIMIT: u32 = 2000;
/// Pages a walk reads at most.
const MAX_WALK_PAGES: usize = 100;
const TTL_MS: i64 = 60 * 60 * 1000;

thread_local! {
	static LISTS: RefCell<HashMap<String, (Vec<String>, i64)>> = RefCell::new(HashMap::new());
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

async fn walk(relay: &str, collection: &str) -> Result<Vec<String>, XrpcError> {
	let mut out = BTreeSet::new();
	let mut cursor: Option<String> = None;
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
			_ => break,
		}
	}
	Ok(out.into_iter().collect())
}

/// Every DID with records in `collection` (sorted, unique); `refresh`
/// re-reads a list older than five minutes.
pub async fn repos_by_collection(
	collection: &str,
	refresh: bool,
) -> Result<Vec<String>, XrpcError> {
	let now = now_ms();
	let max_age = if refresh { 5 * 60 * 1000 } else { TTL_MS };
	if let Some((list, at)) = LISTS.with(|m| m.borrow().get(collection).cloned())
		&& now - at < max_age
	{
		return Ok(list);
	}
	// One walk per collection at a time (a walk reads up to 100 pages).
	let collection = collection.to_string();
	flight::join(&WALKS, collection.clone(), async move {
		let collection = collection.as_str();
		let mut last = None;
		for relay in RELAYS {
			match walk(relay, collection).await {
				Ok(list) => {
					LISTS.with(|m| {
						m.borrow_mut().insert(collection.to_string(), (list.clone(), now))
					});
					return Ok(list);
				}
				Err(e) if e.is_transient() || e.status == 404 || e.status == 501 => last = Some(e),
				Err(e) => return Err(e),
			}
		}
		// Every relay failed: an old list beats none.
		if let Some((list, _)) = LISTS.with(|m| m.borrow().get(collection).cloned()) {
			return Ok(list);
		}
		Err(last.unwrap_or_else(|| XrpcError::local("NoRelay", "no relay answered")))
	})
	.await
}
