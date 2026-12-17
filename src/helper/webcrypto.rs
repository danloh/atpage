//! WebCrypto for OAuth: random bytes, SHA-256 and ES256 (P-256) keys.
//!
//! DPoP keys are made non-extractable: the private key never leaves the
//! browser's crypto store. They are kept in IndexedDB (a `CryptoKeyPair` is
//! structured-cloneable), so a session survives reloads.

use js_sys::{Array, Object, Promise, Reflect, Uint8Array};
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
	CryptoKey, CryptoKeyPair, EcKeyGenParams, EcdsaParams, IdbDatabase, IdbTransaction,
	SubtleCrypto,
};

use super::idb;

pub type CryptoResult<T> = Result<T, String>;

fn js_err(v: JsValue) -> String {
	v.as_string()
		.or_else(|| Reflect::get(&v, &"message".into()).ok().and_then(|m| m.as_string()))
		.unwrap_or_else(|| "WebCrypto error".into())
}

fn crypto() -> CryptoResult<web_sys::Crypto> {
	web_sys::window().ok_or("no window")?.crypto().map_err(js_err)
}

fn subtle() -> CryptoResult<SubtleCrypto> {
	Ok(crypto()?.subtle())
}

async fn wait(p: Result<Promise, JsValue>) -> CryptoResult<JsValue> {
	JsFuture::from(p.map_err(js_err)?).await.map_err(js_err)
}

/// `n` bytes from the browser's CSPRNG.
pub fn random_bytes(n: usize) -> CryptoResult<Vec<u8>> {
	let mut buf = vec![0u8; n];
	crypto()?.get_random_values_with_u8_array(&mut buf).map_err(js_err)?;
	Ok(buf)
}

/// SHA-256 of `data`.
pub async fn sha256(data: &[u8]) -> CryptoResult<Vec<u8>> {
	let out = wait(subtle()?.digest_with_str_and_u8_array("SHA-256", data)).await?;
	Ok(Uint8Array::new(&out).to_vec())
}

/// A new non-extractable ES256 key pair.
pub async fn generate_es256() -> CryptoResult<CryptoKeyPair> {
	let params = EcKeyGenParams::new("ECDSA", "P-256");
	let usages = Array::of2(&"sign".into(), &"verify".into());
	let pair =
		wait(subtle()?.generate_key_with_object(params.unchecked_ref::<Object>(), false, &usages))
			.await?;
	Ok(pair.unchecked_into())
}

/// The public half as a JWK (`kty`, `crv`, `x`, `y` only).
pub async fn public_jwk(pair: &CryptoKeyPair) -> CryptoResult<Value> {
	let jwk = wait(subtle()?.export_key("jwk", &pair.get_public_key())).await?;
	let get = |k: &str| {
		Reflect::get(&jwk, &k.into()).ok().and_then(|v| v.as_string()).unwrap_or_default()
	};
	let (x, y) = (get("x"), get("y"));
	if x.is_empty() || y.is_empty() {
		return Err("could not export the public key".into());
	}
	Ok(json!({ "kty": "EC", "crv": "P-256", "x": x, "y": y }))
}

/// An ES256 signature of `data`, in JWS form (`r || s`, 64 bytes).
pub async fn sign_es256(key: &CryptoKey, data: &[u8]) -> CryptoResult<Vec<u8>> {
	let params = EcdsaParams::new_with_str("ECDSA", "SHA-256");
	let sig =
		wait(subtle()?.sign_with_object_and_u8_array(params.unchecked_ref::<Object>(), key, data))
			.await?;
	Ok(Uint8Array::new(&sig).to_vec())
}

// ---- Key store (IndexedDB) ----

const DB: &str = "atpage-oauth";
const STORE: &str = "keys";

fn upgrade(db: &IdbDatabase, _t: &IdbTransaction) {
	if !db.object_store_names().contains(STORE) {
		let _ = db.create_object_store(STORE);
	}
}

async fn db() -> CryptoResult<IdbDatabase> {
	idb::cached(DB, 1, upgrade).await
}

/// Saves a key pair under `id`.
pub async fn save_key(id: &str, pair: &CryptoKeyPair) -> CryptoResult<()> {
	let db = db().await?;
	let t = idb::transaction(&db, &[STORE], true)?;
	let store = t.object_store(STORE).map_err(js_err)?;
	store.put_with_key(pair, &JsValue::from_str(id)).map_err(js_err)?;
	idb::done(&t).await
}

/// The key pair saved under `id`, if any.
pub async fn load_key(id: &str) -> CryptoResult<Option<CryptoKeyPair>> {
	let db = db().await?;
	let t = idb::transaction(&db, &[STORE], false)?;
	let store = t.object_store(STORE).map_err(js_err)?;
	let v = idb::request(store.get(&JsValue::from_str(id)).map_err(js_err)?).await?;
	if v.is_undefined() || v.is_null() {
		return Ok(None);
	}
	Ok(Some(v.unchecked_into()))
}

/// Forgets the key pair saved under `id`.
pub async fn delete_key(id: &str) -> CryptoResult<()> {
	let db = db().await?;
	let t = idb::transaction(&db, &[STORE], true)?;
	let store = t.object_store(STORE).map_err(js_err)?;
	store.delete(&JsValue::from_str(id)).map_err(js_err)?;
	idb::done(&t).await
}
