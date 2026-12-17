//! Follows and profiles through the public AppView; profiles cached in memory.
//!
//! Follow lists live in [`super::follows`] (kept across visits).

use std::cell::RefCell;
use std::collections::HashMap;

use futures::future::{FutureExt, LocalBoxFuture, Shared};
use serde::Deserialize;

use super::flight;
use super::{APPVIEW, now_ms, pool, query};
use crate::resources::auth::ProfileRes;

const PROFILE_TTL_MS: i64 = 30 * 60 * 1000;
/// Profiles kept in memory at most.
const PROFILES_MAX: usize = 5_000;

type Batch = Shared<LocalBoxFuture<'static, ()>>;

thread_local! {
	static PROFILES: RefCell<HashMap<String, (ProfileRes, i64)>> = RefCell::new(HashMap::new());
	/// The batch reading each DID right now (a second caller waits for it).
	static PENDING: RefCell<HashMap<String, Batch>> = RefCell::new(HashMap::new());
}

pub use super::follows::{cached_follows, follows};

#[derive(Deserialize)]
struct ProfilesOut {
	#[serde(default)]
	profiles: Vec<ProfileRes>,
}

/// Reads one batch into the cache.
fn read_batch(batch: Vec<String>) -> Batch {
	async move {
		let params: Vec<(&str, &str)> = batch.iter().map(|d| ("actors", d.as_str())).collect();
		let got = query::<ProfilesOut, _>(APPVIEW, "app.bsky.actor.getProfiles", &params).await;
		let now = now_ms();
		PROFILES.with(|m| {
			let mut m = m.borrow_mut();
			for p in got.into_iter().flat_map(|r| r.profiles) {
				m.insert(p.did.clone(), (p, now));
			}
			flight::prune(&mut m, PROFILES_MAX, PROFILE_TTL_MS, now, |(_, at)| *at);
		});
		PENDING.with(|p| p.borrow_mut().retain(|d, _| !batch.contains(d)));
	}
	.boxed_local()
	.shared()
}

/// Profiles by DID (batches of 25, cached 30 minutes; a DID being read
/// already is not read twice). Accounts the AppView does not return
/// (deleted, taken down) are missing from the map.
pub async fn profiles(dids: &[String]) -> HashMap<String, ProfileRes> {
	let now = now_ms();
	let fresh = |d: &String| {
		PROFILES.with(|m| {
			m.borrow().get(d).filter(|(_, at)| now - at < PROFILE_TTL_MS).map(|(p, _)| p.clone())
		})
	};
	let mut waits: Vec<Batch> = Vec::new();
	let mut missing: Vec<String> = Vec::new();
	for d in dids {
		if fresh(d).is_some() || missing.contains(d) {
			continue;
		}
		match PENDING.with(|p| p.borrow().get(d).cloned()) {
			Some(b) => {
				if !waits.iter().any(|w| w.ptr_eq(&b)) {
					waits.push(b);
				}
			}
			None => missing.push(d.clone()),
		}
	}
	for chunk in missing.chunks(25) {
		let b = read_batch(chunk.to_vec());
		PENDING.with(|p| {
			let mut p = p.borrow_mut();
			for d in chunk {
				p.insert(d.clone(), b.clone());
			}
		});
		waits.push(b);
	}
	pool(waits, 4, |b| b).await;
	let mut out = HashMap::new();
	for d in dids {
		// Fresh as of the call (what was just read is newer): an account
		// the AppView stopped returning drops out.
		if let Some(p) = fresh(d) {
			out.insert(d.clone(), p);
		}
	}
	out
}
