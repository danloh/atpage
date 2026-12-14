//! Follows and profiles through the public AppView; profiles cached in memory.
//!
//! Follow lists live in [`super::follows`] (kept across visits).

use std::cell::RefCell;
use std::collections::HashMap;

use serde::Deserialize;

use super::{APPVIEW, now_ms, pool, query};
use crate::resources::auth::ProfileRes;

const PROFILE_TTL_MS: i64 = 30 * 60 * 1000;

thread_local! {
	static PROFILES: RefCell<HashMap<String, (ProfileRes, i64)>> = RefCell::new(HashMap::new());
}

pub use super::follows::{cached_follows, follows};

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
