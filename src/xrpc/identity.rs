//! Identity: handle → DID and DID → PDS, for `did:plc` and `did:web`.
//!
//! DID documents are cached for 24 h, in memory and in localStorage (so a
//! new visit does not resolve every account again); handles in memory. A PDS
//! that answers as if the account moved can be re-resolved with [`forget`].

use std::cell::RefCell;
use std::collections::HashMap;

use serde::Deserialize;

use super::flight::{self, Flights};
use super::{APPVIEW, PLC, XrpcError, client, now_ms, query, send};
use crate::core::lexicon::is_did;

const TTL_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Clone, serde::Serialize, Deserialize)]
struct Cached {
	pds: String,
	handle: Option<String>,
	at_ms: i64,
}

/// localStorage key of the saved DID documents, and how many are kept.
const STORE_KEY: &str = "atpage.identity.dids";
const STORE_MAX: usize = 3000;

thread_local! {
	static DIDS: RefCell<HashMap<String, Cached>> = RefCell::new(load_saved());
	static SAVING: RefCell<Option<gloo::timers::callback::Timeout>> = const { RefCell::new(None) };
	static HANDLES: RefCell<HashMap<String, (String, i64)>> = RefCell::new(HashMap::new());
	static RESOLVING: Flights<String, Result<Cached, XrpcError>> = RefCell::new(HashMap::new());
	static HANDLE_LOOKUPS: Flights<String, Result<String, XrpcError>> = RefCell::new(HashMap::new());
}

/// DID documents and handles kept in memory at most.
const MEMORY_MAX: usize = 5_000;

#[derive(Deserialize)]
struct DidDoc {
	#[serde(default, rename = "alsoKnownAs")]
	also_known_as: Vec<String>,
	#[serde(default)]
	service: Vec<DidService>,
}

#[derive(Deserialize)]
struct DidService {
	#[serde(default)]
	id: String,
	#[serde(default, rename = "type")]
	kind: String,
	#[serde(default, rename = "serviceEndpoint")]
	endpoint: serde_json::Value,
}

/// URL of a DID's document, or `None` for unsupported methods.
pub fn did_doc_url(did: &str) -> Option<String> {
	if did.starts_with("did:plc:") {
		return Some(format!("{PLC}/{did}"));
	}
	let host = did.strip_prefix("did:web:")?;
	if host.is_empty() || host.contains(':') {
		// did:web with a path is not used for atproto accounts.
		return None;
	}
	let host = host.replace("%3A", ":").replace("%3a", ":");
	Some(format!("https://{host}/.well-known/did.json"))
}

/// The atproto PDS endpoint named by a DID document.
fn pds_of(doc: &DidDoc) -> Option<String> {
	doc.service
		.iter()
		.find(|s| s.id.ends_with("#atproto_pds") || s.kind == "AtprotoPersonalDataServer")
		.and_then(|s| s.endpoint.as_str())
		.filter(|e| crate::helper::utils::https_or_loopback(e))
		.map(|e| e.trim_end_matches('/').to_string())
}

fn handle_of(doc: &DidDoc) -> Option<String> {
	doc.also_known_as.iter().find_map(|a| a.strip_prefix("at://").map(str::to_string))
}

async fn resolve(did: &str) -> Result<Cached, XrpcError> {
	let url = did_doc_url(did)
		.ok_or_else(|| XrpcError::local("UnsupportedDid", format!("cannot resolve {did}")))?;
	let doc: DidDoc = send(client().get(url)).await?;
	cached_of(did, &doc)
}

fn cached_of(did: &str, doc: &DidDoc) -> Result<Cached, XrpcError> {
	let pds =
		pds_of(doc).ok_or_else(|| XrpcError::local("NoPds", format!("{did} names no PDS")))?;
	Ok(Cached { pds, handle: handle_of(doc), at_ms: now_ms() })
}

/// Caches a DID document fetched elsewhere (index.html's prefetch).
pub fn remember_doc(did: &str, doc_json: &str) {
	let Ok(doc) = serde_json::from_str::<DidDoc>(doc_json) else { return };
	let Ok(c) = cached_of(did, &doc) else { return };
	DIDS.with(|m| {
		let mut m = m.borrow_mut();
		m.insert(did.to_string(), c);
		flight::prune(&mut m, MEMORY_MAX, TTL_MS, now_ms(), |c| c.at_ms);
	});
	save_soon();
}

fn load_saved() -> HashMap<String, Cached> {
	use gloo::storage::{LocalStorage, Storage};
	if !cfg!(target_arch = "wasm32") {
		return HashMap::new();
	}
	let now = now_ms();
	let mut m: HashMap<String, Cached> = LocalStorage::get(STORE_KEY).unwrap_or_default();
	m.retain(|_, c| now - c.at_ms < TTL_MS);
	m
}

/// Saves the cache within a second (the newest [`STORE_MAX`] entries).
fn save_soon() {
	if !cfg!(target_arch = "wasm32") || SAVING.with(|s| s.borrow().is_some()) {
		return;
	}
	let t = gloo::timers::callback::Timeout::new(1_000, || {
		use gloo::storage::{LocalStorage, Storage};
		SAVING.with(|s| *s.borrow_mut() = None);
		let now = now_ms();
		let mut list: Vec<(String, Cached)> = DIDS.with(|m| {
			m.borrow()
				.iter()
				.filter(|(_, c)| now - c.at_ms < TTL_MS)
				.map(|(k, v)| (k.clone(), v.clone()))
				.collect()
		});
		list.sort_by_key(|(_, c)| std::cmp::Reverse(c.at_ms));
		list.truncate(STORE_MAX);
		let map: HashMap<String, Cached> = list.into_iter().collect();
		let _ = LocalStorage::set(STORE_KEY, &map);
	});
	SAVING.with(|s| *s.borrow_mut() = Some(t));
}

async fn cached(did: &str) -> Result<Cached, XrpcError> {
	let now = now_ms();
	if let Some(c) = DIDS.with(|m| m.borrow().get(did).cloned())
		&& now - c.at_ms < TTL_MS
	{
		return Ok(c);
	}
	let key = did.to_string();
	flight::join(&RESOLVING, key.clone(), async move {
		let c = resolve(&key).await?;
		DIDS.with(|m| {
			let mut m = m.borrow_mut();
			m.insert(key, c.clone());
			flight::prune(&mut m, MEMORY_MAX, TTL_MS, now_ms(), |c| c.at_ms);
		});
		save_soon();
		Ok(c)
	})
	.await
}

/// The PDS hosting `did`'s repo (`https://…`, no trailing slash).
pub async fn pds_for(did: &str) -> Result<String, XrpcError> {
	Ok(cached(did).await?.pds)
}

/// The handle a DID document claims (not verified against the handle's DNS).
pub async fn handle_for(did: &str) -> Option<String> {
	cached(did).await.ok().and_then(|c| c.handle)
}

/// Drops the cached document, so the next call resolves it again.
pub fn forget(did: &str) {
	DIDS.with(|m| m.borrow_mut().remove(did));
	save_soon();
}

#[derive(Deserialize)]
struct HandleRes {
	did: String,
}

/// Resolves a handle (without `@`) to its DID through the AppView.
pub async fn resolve_handle(handle: &str) -> Result<String, XrpcError> {
	let handle = handle.trim().trim_start_matches('@').to_lowercase();
	let now = now_ms();
	if let Some((did, at)) = HANDLES.with(|m| m.borrow().get(&handle).cloned())
		&& now - at < TTL_MS
	{
		return Ok(did);
	}
	flight::join(&HANDLE_LOOKUPS, handle.clone(), async move {
		let res: HandleRes =
			query(APPVIEW, "com.atproto.identity.resolveHandle", &[("handle", handle.as_str())])
				.await?;
		if !is_did(&res.did) {
			return Err(XrpcError::decode(format!("not a DID: {}", res.did)));
		}
		HANDLES.with(|m| {
			let mut m = m.borrow_mut();
			m.insert(handle, (res.did.clone(), now));
			flight::prune(&mut m, MEMORY_MAX, TTL_MS, now_ms(), |(_, at)| *at);
		});
		Ok(res.did)
	})
	.await
}

/// A DID as is, or a handle resolved to its DID.
pub async fn resolve_actor(actor: &str) -> Result<String, XrpcError> {
	let actor = actor.trim();
	if is_did(actor) { Ok(actor.to_string()) } else { resolve_handle(actor).await }
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn did_doc_urls() {
		assert_eq!(
			did_doc_url("did:plc:abc").as_deref(),
			Some("https://plc.directory/did:plc:abc")
		);
		assert_eq!(
			did_doc_url("did:web:example.com").as_deref(),
			Some("https://example.com/.well-known/did.json")
		);
		assert_eq!(
			did_doc_url("did:web:localhost%3A3000").as_deref(),
			Some("https://localhost:3000/.well-known/did.json")
		);
		assert_eq!(did_doc_url("did:key:z6Mk"), None);
	}

	#[test]
	fn pds_from_doc() {
		let doc: DidDoc = serde_json::from_value(serde_json::json!({
			"alsoKnownAs": ["at://alice.example"],
			"service": [{
				"id": "#atproto_pds",
				"type": "AtprotoPersonalDataServer",
				"serviceEndpoint": "https://pds.example/"
			}]
		}))
		.unwrap();
		assert_eq!(pds_of(&doc).as_deref(), Some("https://pds.example"));
		assert_eq!(handle_of(&doc).as_deref(), Some("alice.example"));
	}
}
