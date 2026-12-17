//! The IndexedDB database of caches kept across visits (`atpage-cache`):
//! follow lists (store `follows`, see `xrpc::follows`), values too large
//! for localStorage (store `kv`, JSON by key), and the Feed's record index
//! (stores `records` and `atfeedSegments`, see `feed::index::persist`).

use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsValue;
use web_sys::{IdbDatabase, IdbObjectStoreParameters, IdbTransaction};

use super::idb::{self, IdbResult};

const DB_NAME: &str = "atpage-cache";
/// 2: adds `kv`; 3: adds `records` and `atfeedSegments`.
const DB_VERSION: u32 = 3;
pub const FOLLOWS: &str = "follows";
pub const KV: &str = "kv";
pub const RECORDS: &str = "records";
pub const SEGMENTS: &str = "atfeedSegments";
/// Index of `records` and `atfeedSegments` on `collection`.
pub const BY_COLLECTION: &str = "byCollection";

fn upgrade(db: &IdbDatabase, _t: &IdbTransaction) {
	let names = db.object_store_names();
	if !names.contains(FOLLOWS) {
		let p = IdbObjectStoreParameters::new();
		p.set_key_path_opt_str(Some("actor"));
		let _ = db.create_object_store_with_optional_parameters(FOLLOWS, &p);
	}
	if !names.contains(KV) {
		let _ = db.create_object_store(KV);
	}
	for (name, key) in [(RECORDS, "uri"), (SEGMENTS, "key")] {
		if !names.contains(name) {
			let p = IdbObjectStoreParameters::new();
			p.set_key_path_opt_str(Some(key));
			if let Ok(store) = db.create_object_store_with_optional_parameters(name, &p) {
				let _ = store.create_index_with_str(BY_COLLECTION, "collection");
			}
		}
	}
}

pub async fn db() -> IdbResult<IdbDatabase> {
	idb::cached(DB_NAME, DB_VERSION, upgrade).await
}

async fn try_get<T: DeserializeOwned>(key: &str) -> IdbResult<Option<T>> {
	let db = db().await?;
	let t = idb::transaction(&db, &[KV], false)?;
	let req = t
		.object_store(KV)
		.map_err(|e| format!("{e:?}"))?
		.get(&JsValue::from_str(key))
		.map_err(|e| format!("{e:?}"))?;
	let v = idb::request(req).await?;
	if v.is_undefined() || v.is_null() {
		return Ok(None);
	}
	idb::from_js(&v).map(Some)
}

async fn try_put<T: Serialize>(key: &str, value: &T) -> IdbResult<()> {
	let v = idb::to_js(value)?;
	let db = db().await?;
	let t = idb::transaction(&db, &[KV], true)?;
	t.object_store(KV)
		.map_err(|e| format!("{e:?}"))?
		.put_with_key(&v, &JsValue::from_str(key))
		.map_err(|e| format!("{e:?}"))?;
	idb::done(&t).await
}

/// The value saved under `key` (`None` when missing or unreadable).
pub async fn get<T: DeserializeOwned>(key: &str) -> Option<T> {
	if !cfg!(target_arch = "wasm32") {
		return None;
	}
	try_get(key).await.unwrap_or_else(|e| {
		leptos::logging::warn!("[atpage] cache {key} not read: {e}");
		None
	})
}

/// Saves `value` under `key` (a failure is only logged).
pub async fn put<T: Serialize>(key: &str, value: &T) {
	if !cfg!(target_arch = "wasm32") {
		return;
	}
	if let Err(e) = try_put(key, value).await {
		leptos::logging::warn!("[atpage] cache {key} not saved: {e}");
	}
}
