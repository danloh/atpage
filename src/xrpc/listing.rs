//! Whole collections of a repo, listed newest first and shared for a minute:
//! pages read the `pageItem` and `pageReview` collections of their owner and
//! editors in full, and many pages share the same people (the Updates tab
//! loads up to 50 pages). Concurrent reads of one collection share one
//! listing. A write by the account drops its listings ([`forget`]), so its
//! own changes show at once.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use super::flight::{self, Flights};
use super::{XrpcError, identity, now_ms, repo};

/// How long a listing is reused.
const TTL_MS: i64 = 60 * 1000;
/// Listings kept at most.
const MAX_KEPT: usize = 500;

/// The records, and whether the listing stopped at its page cap.
pub type Listing = Rc<(Vec<repo::Record>, bool)>;

type Key = (String, String);

thread_local! {
	static LISTINGS: RefCell<HashMap<Key, (Listing, i64)>> = RefCell::new(HashMap::new());
	static FLIGHTS: Flights<Key, Result<Listing, XrpcError>> = RefCell::new(HashMap::new());
	/// Bumped by [`forget`]: a listing started before a write is not kept.
	static EPOCH: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

fn epoch(did: &str) -> u64 {
	EPOCH.with(|e| e.borrow().get(did).copied().unwrap_or(0))
}

/// `did`'s `collection`, at most `max_pages` pages of 100 (see the module docs).
pub async fn list_collection(
	did: &str,
	collection: &str,
	max_pages: usize,
) -> Result<Listing, XrpcError> {
	let key = (did.to_string(), collection.to_string());
	let now = now_ms();
	if let Some((l, at)) = LISTINGS.with(|m| m.borrow().get(&key).cloned())
		&& now - at < TTL_MS
	{
		return Ok(l);
	}
	let (d, c) = key.clone();
	flight::join(&FLIGHTS, key.clone(), async move {
		let started = epoch(&d);
		let l: Listing = Rc::new(read(&d, &c, max_pages).await?);
		if epoch(&d) == started {
			LISTINGS.with(|m| {
				let mut m = m.borrow_mut();
				m.insert(key, (l.clone(), now_ms()));
				flight::prune(&mut m, MAX_KEPT, TTL_MS, now_ms(), |(_, at)| *at);
			});
		}
		Ok(l)
	})
	.await
}

/// Drops `did`'s listings (after the account wrote to its repo).
pub fn forget(did: &str) {
	LISTINGS.with(|m| m.borrow_mut().retain(|(d, _), _| d != did));
	FLIGHTS.with(|f| f.borrow_mut().retain(|(d, _), _| d != did));
	EPOCH.with(|e| *e.borrow_mut().entry(did.to_string()).or_default() += 1);
}

async fn read(
	did: &str,
	collection: &str,
	max_pages: usize,
) -> Result<(Vec<repo::Record>, bool), XrpcError> {
	let mut pds = identity::pds_for(did).await?;
	let mut moved = false;
	let mut out = Vec::new();
	let mut cursor: Option<String> = None;
	let mut seen = BTreeSet::new();
	for _ in 0..max_pages {
		let page =
			match repo::list_records(&pds, did, collection, 100, cursor.as_deref(), false).await {
				Ok(p) => p,
				// The account may have moved since its DID was cached.
				Err(e) if !moved && !e.is_transient() => {
					identity::forget(did);
					let fresh = identity::pds_for(did).await?;
					if fresh == pds {
						return Err(e);
					}
					moved = true;
					pds = fresh;
					repo::list_records(&pds, did, collection, 100, cursor.as_deref(), false).await?
				}
				Err(e) => return Err(e),
			};
		out.extend(page.records);
		match page.cursor {
			Some(c) if seen.insert(c.clone()) => cursor = Some(c),
			_ => return Ok((out, false)),
		}
	}
	Ok((out, true))
}
