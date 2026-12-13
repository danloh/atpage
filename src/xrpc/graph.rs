//! Follows and profiles through the public AppView, cached in memory.
//!
//! Follow lists: the cached list at any age is used; a refresh re-reads it
//! in full when it is older than an hour (24 h otherwise), like atpage-app's
//! follows cache.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use serde::Deserialize;

use super::{APPVIEW, XrpcError, now_ms, pool, query};
use crate::resources::auth::ProfileRes;

const FULL_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
const REFRESH_MAX_AGE_MS: i64 = 60 * 60 * 1000;
const PROFILE_TTL_MS: i64 = 30 * 60 * 1000;
/// Pages of 100 read at most (100 000 follows).
const MAX_FOLLOW_PAGES: usize = 1000;

thread_local! {
	static FOLLOWS: RefCell<HashMap<String, (Vec<String>, i64)>> = RefCell::new(HashMap::new());
	static PROFILES: RefCell<HashMap<String, (ProfileRes, i64)>> = RefCell::new(HashMap::new());
}

#[derive(Deserialize)]
struct FollowsPage {
	#[serde(default)]
	follows: Vec<Actor>,
	#[serde(default)]
	cursor: Option<String>,
}

#[derive(Deserialize)]
struct Actor {
	did: String,
}

/// Every DID `actor` follows (sorted, unique), read in full.
pub async fn all_follows(actor: &str) -> Result<Vec<String>, XrpcError> {
	let mut out = BTreeSet::new();
	let mut cursor: Option<String> = None;
	for _ in 0..MAX_FOLLOW_PAGES {
		let mut params = vec![("actor", actor.to_string()), ("limit", "100".to_string())];
		if let Some(c) = &cursor {
			params.push(("cursor", c.clone()));
		}
		let page: FollowsPage = query(APPVIEW, "app.bsky.graph.getFollows", &params).await?;
		let n = page.follows.len();
		out.extend(page.follows.into_iter().map(|a| a.did));
		match page.cursor {
			Some(c) if n > 0 && Some(&c) != cursor.as_ref() => cursor = Some(c),
			_ => break,
		}
	}
	Ok(out.into_iter().collect())
}

/// The follow list (cached); `refresh` re-reads a list older than an hour.
pub async fn follows(actor: &str, refresh: bool) -> Result<Vec<String>, XrpcError> {
	let max_age = if refresh { REFRESH_MAX_AGE_MS } else { FULL_MAX_AGE_MS };
	let now = now_ms();
	if let Some((list, at)) = FOLLOWS.with(|m| m.borrow().get(actor).cloned())
		&& now - at < max_age
	{
		return Ok(list);
	}
	let list = all_follows(actor).await?;
	FOLLOWS.with(|m| m.borrow_mut().insert(actor.to_string(), (list.clone(), now)));
	Ok(list)
}

/// The cached follow list, without reading.
pub fn cached_follows(actor: &str) -> Option<Vec<String>> {
	FOLLOWS.with(|m| m.borrow().get(actor).map(|(l, _)| l.clone()))
}

#[derive(Deserialize)]
struct ProfilesOut {
	#[serde(default)]
	profiles: Vec<ProfileRes>,
}

/// Profiles by DID (batches of 25, cached 30 minutes). Accounts the AppView
/// does not return (deleted, taken down) are missing from the map.
pub async fn profiles(dids: &[String]) -> HashMap<String, ProfileRes> {
	let now = now_ms();
	let mut out = HashMap::new();
	let mut missing: Vec<String> = Vec::new();
	PROFILES.with(|m| {
		let m = m.borrow();
		for d in dids {
			match m.get(d) {
				Some((p, at)) if now - at < PROFILE_TTL_MS => {
					out.insert(d.clone(), p.clone());
				}
				_ if !missing.contains(d) => missing.push(d.clone()),
				_ => {}
			}
		}
	});
	let batches: Vec<Vec<String>> = missing.chunks(25).map(<[String]>::to_vec).collect();
	let results = pool(batches, 4, |batch| async move {
		let params: Vec<(&str, &str)> = batch.iter().map(|d| ("actors", d.as_str())).collect();
		query::<ProfilesOut, _>(APPVIEW, "app.bsky.actor.getProfiles", &params).await
	})
	.await;
	PROFILES.with(|m| {
		let mut m = m.borrow_mut();
		for p in results.into_iter().flatten().flat_map(|r| r.profiles) {
			m.insert(p.did.clone(), (p.clone(), now));
			out.insert(p.did.clone(), p);
		}
	});
	out
}
