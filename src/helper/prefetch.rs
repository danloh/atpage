//! Answers index.html fetched for a `/:handle` page while the wasm was
//! still downloading (`window.__atpagePrefetch`): the profile, then the DID
//! document and the page record. Each is taken once, for the actor in the
//! URL it was started for; anything missing or failed is `None`, and the
//! caller asks again itself.

use js_sys::{Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

const KEY: &str = "__atpagePrefetch";

/// An HTTP answer as the script saw it.
pub struct Answer {
	pub status: u16,
	pub text: String,
}

/// What the script read for the page record.
pub struct Page {
	pub did: String,
	/// The DID document's JSON; `None` when the PDS came from the cache.
	pub doc: Option<String>,
	pub record: Answer,
}

fn get(obj: &JsValue, key: &str) -> Option<JsValue> {
	Reflect::get(obj, &JsValue::from_str(key)).ok().filter(|v| !v.is_undefined() && !v.is_null())
}

/// Takes `part` (`profile` or `page`). The profile is asked for first
/// (`AtPage` before `AtView`): for another actor the whole prefetch is stale
/// and dropped; the page answer is checked by its DID.
fn take(part: &str, actor: Option<&str>) -> Option<Promise> {
	let window = web_sys::window()?;
	let pre = get(&window, KEY)?;
	if let Some(actor) = actor
		&& get(&pre, "actor")
			.and_then(|a| a.as_string())
			.is_none_or(|a| !a.eq_ignore_ascii_case(actor.trim()))
	{
		let _ = Reflect::delete_property(
			window.unchecked_ref::<js_sys::Object>(),
			&JsValue::from_str(KEY),
		);
		return None;
	}
	let promise = get(&pre, part)?;
	let _ =
		Reflect::delete_property(pre.unchecked_ref::<js_sys::Object>(), &JsValue::from_str(part));
	promise.dyn_into::<Promise>().ok()
}

fn answer(v: &JsValue) -> Option<Answer> {
	Some(Answer { status: get(v, "status")?.as_f64()? as u16, text: get(v, "text")?.as_string()? })
}

/// The `getProfile` answer for `actor` (handle or DID).
pub async fn profile(actor: &str) -> Option<Answer> {
	let v = JsFuture::from(take("profile", Some(actor))?).await.ok()?;
	answer(&v)
}

/// The page record of `did`.
pub async fn page(did: &str) -> Option<Page> {
	let v = JsFuture::from(take("page", None)?).await.ok()?;
	let page = Page {
		did: get(&v, "did")?.as_string()?,
		doc: get(&v, "doc").and_then(|d| d.as_string()),
		record: answer(&v)?,
	};
	(page.did == did).then_some(page)
}
