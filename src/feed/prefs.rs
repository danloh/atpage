//! Feed settings: which apps the Feed shows and in what order, stored in the
//! user's repo as `app.atpage.feedPrefs/self` (shared with atpage.app), with
//! a per-device copy for a fast start:
//!
//! - nothing is written until the user changes a setting (the record is
//!   public and the defaults need no record);
//! - writes swap on the CID read; on a conflict the newer `updatedAt` wins;
//! - app ids this client does not know are kept when the record is rewritten.

use gloo::storage::{LocalStorage, Storage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::directory::{Directory, FeedPrefs};
use crate::core::lexicon::nsid::FEED_PREFS;
use crate::resources::auth::AuthData;
use crate::xrpc::{XrpcError, identity, repo};

pub const FEED_PREFS_RKEY: &str = "self";

/// What this device knows of the record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cached {
	pub record: Option<Value>,
	pub cid: Option<String>,
	/// A local edit not written yet.
	pub dirty: bool,
}

fn storage_key(did: &str) -> String {
	format!("feed.prefs.v1.{did}")
}

pub fn load_local(did: &str) -> Cached {
	LocalStorage::get(storage_key(did)).unwrap_or_default()
}

fn save_local(did: &str, c: &Cached) {
	let _ = LocalStorage::set(storage_key(did), c);
}

fn updated_ms(record: Option<&Value>) -> i64 {
	record
		.and_then(|r| r.get("updatedAt"))
		.and_then(Value::as_str)
		.and_then(crate::core::time::parse_datetime_ms)
		.unwrap_or(i64::MIN)
}

fn strings(v: Option<&Value>) -> Vec<String> {
	v.and_then(Value::as_array)
		.map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
		.unwrap_or_default()
}

/// A usable record body, else `None`.
fn as_record(v: Option<&Value>) -> Option<Value> {
	let v = v?;
	(v.get("enabledApps").is_some_and(Value::is_array)
		&& v.get("updatedAt").is_some_and(Value::is_string))
	.then(|| v.clone())
}

/// Reads any account's settings record (public; this device's copy untouched).
pub async fn read_public(did: &str) -> Result<Option<Value>, XrpcError> {
	let pds = identity::pds_for(did).await?;
	match repo::get_record(&pds, did, FEED_PREFS, FEED_PREFS_RKEY).await {
		Ok(r) => Ok(as_record(Some(&r.value))),
		Err(e) if e.is_not_found() || e.error == "InvalidRequest" => Ok(None),
		Err(e) => Err(e),
	}
}

/// Reads the record from the repo and reconciles it with this device's copy.
/// A newer local edit is written; otherwise the repo's record is adopted.
pub async fn sync(auth: Option<&AuthData>, did: &str) -> Result<Cached, XrpcError> {
	let local = load_local(did);
	let pds = identity::pds_for(did).await?;
	let remote = match repo::get_record(&pds, did, FEED_PREFS, FEED_PREFS_RKEY).await {
		Ok(r) => Some(r),
		Err(e) if e.is_not_found() || e.error == "InvalidRequest" => None,
		Err(e) => return Err(e),
	};
	let theirs = remote.as_ref().and_then(|r| as_record(Some(&r.value)));
	let cid = remote.as_ref().map(|r| r.cid.clone());
	if local.dirty
		&& let (Some(auth), Some(mine)) = (auth, local.record.as_ref())
		&& updated_ms(Some(mine)) > updated_ms(theirs.as_ref())
	{
		let out = repo::put_record(auth, FEED_PREFS, FEED_PREFS_RKEY, mine, cid.as_deref()).await?;
		let c = Cached { record: Some(mine.clone()), cid: Some(out.cid), dirty: false };
		save_local(did, &c);
		return Ok(c);
	}
	let c = Cached { record: theirs, cid, dirty: false };
	save_local(did, &c);
	Ok(c)
}

/// The record body for `next` (unknown ids of `previous` kept).
pub fn record_for(
	dir: &Directory,
	next: &FeedPrefs,
	previous: Option<&Value>,
	did: &str,
	now_iso: &str,
) -> Value {
	let enabled = dir.keep_unknown(
		&next.enabled_apps,
		&strings(previous.and_then(|p| p.get("enabledApps"))),
		did,
	);
	let order = dir.keep_unknown(&next.order, &strings(previous.and_then(|p| p.get("order"))), did);
	json!({
		"$type": FEED_PREFS,
		"enabledApps": enabled,
		"order": order,
		"updatedAt": now_iso,
	})
}

/// Writes a change: applied locally at once (as dirty), then to the repo.
pub async fn update(
	auth: &AuthData,
	dir: &Directory,
	next: &FeedPrefs,
) -> Result<Cached, XrpcError> {
	let did = auth.did.clone();
	let mut cached = load_local(&did);
	let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
	let record = record_for(dir, next, cached.record.as_ref(), &did, &now);
	cached = Cached { record: Some(record.clone()), cid: cached.cid, dirty: true };
	save_local(&did, &cached);
	let first =
		repo::put_record(auth, FEED_PREFS, FEED_PREFS_RKEY, &record, cached.cid.as_deref()).await;
	let out = match first {
		Ok(o) => o,
		Err(e) if e.error == "InvalidSwap" => {
			// Someone else wrote meanwhile: the newer edit wins.
			let pds = identity::pds_for(&did).await?;
			let current = repo::get_record(&pds, &did, FEED_PREFS, FEED_PREFS_RKEY).await.ok();
			let theirs = current.as_ref().and_then(|r| as_record(Some(&r.value)));
			if updated_ms(theirs.as_ref()) > updated_ms(Some(&record)) {
				let c = Cached { record: theirs, cid: current.map(|r| r.cid), dirty: false };
				save_local(&did, &c);
				return Ok(c);
			}
			repo::put_record(
				auth,
				FEED_PREFS,
				FEED_PREFS_RKEY,
				&record,
				current.as_ref().map(|r| r.cid.as_str()),
			)
			.await?
		}
		Err(e) => return Err(e),
	};
	let c = Cached { record: Some(record), cid: Some(out.cid), dirty: false };
	save_local(&did, &c);
	Ok(c)
}
