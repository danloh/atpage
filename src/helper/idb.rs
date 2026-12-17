//! A small IndexedDB helper over `web-sys`: open with an upgrade callback,
//! await requests and transactions, walk cursors. Values cross as JSON
//! (`serde_json` ⇄ `JSON.parse`/`JSON.stringify`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::oneshot;
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{
	IdbCursor, IdbDatabase, IdbOpenDbRequest, IdbRequest, IdbTransaction, IdbTransactionMode,
};

pub type IdbResult<T> = Result<T, String>;

fn js_err(v: JsValue) -> String {
	v.as_string()
		.or_else(|| js_sys::Reflect::get(&v, &"message".into()).ok().and_then(|m| m.as_string()))
		.unwrap_or_else(|| "IndexedDB error".into())
}

pub fn to_js<T: Serialize>(v: &T) -> IdbResult<JsValue> {
	let text = serde_json::to_string(v).map_err(|e| e.to_string())?;
	js_sys::JSON::parse(&text).map_err(js_err)
}

pub fn from_js<T: DeserializeOwned>(v: &JsValue) -> IdbResult<T> {
	let text: String = js_sys::JSON::stringify(v).map_err(js_err)?.into();
	serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// How long an open waits for another tab to let go of an older version.
const BLOCKED_OPEN_MS: u32 = 10_000;

/// Opens `name` at `version`; `upgrade` creates stores and indexes.
pub async fn open(
	name: &str,
	version: u32,
	upgrade: fn(&IdbDatabase, &IdbTransaction),
) -> IdbResult<IdbDatabase> {
	let factory = web_sys::window()
		.ok_or("no window")?
		.indexed_db()
		.map_err(js_err)?
		.ok_or("IndexedDB is not available")?;
	let req: IdbOpenDbRequest = factory.open_with_u32(name, version).map_err(js_err)?;
	let (tx, rx) = oneshot::channel::<IdbResult<IdbDatabase>>();
	let tx = Rc::new(RefCell::new(Some(tx)));
	let send = {
		let tx = tx.clone();
		move |r: IdbResult<IdbDatabase>| {
			if let Some(t) = tx.borrow_mut().take() {
				let _ = t.send(r);
			}
		}
	};

	let r2 = req.clone();
	let on_upgrade = Closure::<dyn FnMut()>::new(move || {
		if let (Ok(db), Some(t)) = (r2.result(), r2.transaction()) {
			upgrade(db.unchecked_ref(), &t);
		}
	});
	let r3 = req.clone();
	let s1 = send.clone();
	let on_success = Closure::<dyn FnMut()>::new(move || {
		match r3.result() {
			Ok(db) => {
				let db: IdbDatabase = db.unchecked_into();
				// Let a newer version (another tab) upgrade; a closed
				// connection leaves the cache, so the next use reopens.
				let d2 = db.clone();
				let on_change = Closure::<dyn FnMut()>::new(move || {
					d2.close();
					forget_cached(&d2);
				});
				db.set_onversionchange(Some(on_change.as_ref().unchecked_ref()));
				on_change.forget();
				let d3 = db.clone();
				let on_close = Closure::<dyn FnMut()>::new(move || forget_cached(&d3));
				db.set_onclose(Some(on_close.as_ref().unchecked_ref()));
				on_close.forget();
				s1(Ok(db));
			}
			Err(e) => s1(Err(js_err(e))),
		}
	});
	let r4 = req.clone();
	let s2 = send.clone();
	let on_error = Closure::<dyn FnMut()>::new(move || {
		s2(Err(r4
			.error()
			.ok()
			.flatten()
			.map(|e| e.message())
			.unwrap_or_else(|| "IndexedDB open failed".into())));
	});
	let s3 = send.clone();
	let on_blocked = Closure::<dyn FnMut()>::new(move || {
		let s = s3.clone();
		gloo::timers::callback::Timeout::new(BLOCKED_OPEN_MS, move || {
			s(Err("IndexedDB open blocked by another tab".into()))
		})
		.forget();
	});
	req.set_onupgradeneeded(Some(on_upgrade.as_ref().unchecked_ref()));
	req.set_onsuccess(Some(on_success.as_ref().unchecked_ref()));
	req.set_onerror(Some(on_error.as_ref().unchecked_ref()));
	req.set_onblocked(Some(on_blocked.as_ref().unchecked_ref()));
	let out = rx.await.unwrap_or_else(|_| Err("IndexedDB open dropped".into()));
	req.set_onupgradeneeded(None);
	req.set_onsuccess(None);
	req.set_onerror(None);
	req.set_onblocked(None);
	out
}

thread_local! {
	/// Open connections by database name.
	static CACHED: RefCell<HashMap<String, IdbDatabase>> = RefCell::new(HashMap::new());
}

fn forget_cached(db: &IdbDatabase) {
	CACHED.with(|c| c.borrow_mut().retain(|_, d| d != db));
}

/// One shared connection to `name` (see [`open`]), reopened after the
/// browser or a newer version in another tab closed it.
pub async fn cached(
	name: &str,
	version: u32,
	upgrade: fn(&IdbDatabase, &IdbTransaction),
) -> IdbResult<IdbDatabase> {
	if let Some(d) = CACHED.with(|c| c.borrow().get(name).cloned()) {
		return Ok(d);
	}
	let d = open(name, version, upgrade).await?;
	// Opened twice at once: keep the first, close this one.
	if let Some(first) = CACHED.with(|c| c.borrow().get(name).cloned()) {
		d.close();
		return Ok(first);
	}
	CACHED.with(|c| c.borrow_mut().insert(name.to_string(), d.clone()));
	Ok(d)
}

/// The result of a request.
pub async fn request(req: IdbRequest) -> IdbResult<JsValue> {
	let (tx, rx) = oneshot::channel::<IdbResult<JsValue>>();
	let tx = Rc::new(RefCell::new(Some(tx)));
	let (t1, t2) = (tx.clone(), tx);
	let (r1, r2) = (req.clone(), req.clone());
	let ok = Closure::<dyn FnMut()>::new(move || {
		if let Some(t) = t1.borrow_mut().take() {
			let _ = t.send(r1.result().map_err(js_err));
		}
	});
	let err = Closure::<dyn FnMut()>::new(move || {
		if let Some(t) = t2.borrow_mut().take() {
			let _ = t.send(Err(r2
				.error()
				.ok()
				.flatten()
				.map(|e| e.message())
				.unwrap_or_else(|| "IndexedDB request failed".into())));
		}
	});
	req.set_onsuccess(Some(ok.as_ref().unchecked_ref()));
	req.set_onerror(Some(err.as_ref().unchecked_ref()));
	let out = rx.await.unwrap_or_else(|_| Err("IndexedDB request dropped".into()));
	req.set_onsuccess(None);
	req.set_onerror(None);
	out
}

/// Waits for a transaction to commit.
pub async fn done(t: &IdbTransaction) -> IdbResult<()> {
	let (tx, rx) = oneshot::channel::<IdbResult<()>>();
	let tx = Rc::new(RefCell::new(Some(tx)));
	let send = move |r: IdbResult<()>| {
		if let Some(t) = tx.borrow_mut().take() {
			let _ = t.send(r);
		}
	};
	let (s1, s2) = (send.clone(), send);
	let ok = Closure::<dyn FnMut()>::new(move || s1(Ok(())));
	let t2 = t.clone();
	let fail = Closure::<dyn FnMut()>::new(move || {
		s2(Err(t2
			.error()
			.map(|e| e.message())
			.unwrap_or_else(|| "IndexedDB transaction failed".into())))
	});
	t.set_oncomplete(Some(ok.as_ref().unchecked_ref()));
	t.set_onerror(Some(fail.as_ref().unchecked_ref()));
	t.set_onabort(Some(fail.as_ref().unchecked_ref()));
	let out = rx.await.unwrap_or_else(|_| Err("IndexedDB transaction dropped".into()));
	t.set_oncomplete(None);
	t.set_onerror(None);
	t.set_onabort(None);
	out
}

pub fn transaction(db: &IdbDatabase, stores: &[&str], write: bool) -> IdbResult<IdbTransaction> {
	let mode = if write { IdbTransactionMode::Readwrite } else { IdbTransactionMode::Readonly };
	let names = js_sys::Array::new();
	for s in stores {
		names.push(&JsValue::from_str(s));
	}
	db.transaction_with_str_sequence_and_mode(&names, mode).map_err(js_err)
}

/// Walks a cursor request: `step` gets each cursor and says whether to go on.
pub async fn walk(
	req: IdbRequest,
	mut step: impl FnMut(&IdbCursor) -> bool + 'static,
) -> IdbResult<()> {
	let (tx, rx) = oneshot::channel::<IdbResult<()>>();
	let tx = Rc::new(RefCell::new(Some(tx)));
	let (t1, t2) = (tx.clone(), tx);
	let (r1, r2) = (req.clone(), req.clone());
	let ok = Closure::<dyn FnMut()>::new(move || {
		let cursor = r1.result().ok().filter(|c| !c.is_null() && !c.is_undefined());
		let go_on = match &cursor {
			Some(c) => step(c.unchecked_ref()),
			None => false,
		};
		if go_on && let Some(c) = &cursor {
			let c: &IdbCursor = c.unchecked_ref();
			if c.continue_().is_ok() {
				return;
			}
		}
		if let Some(t) = t1.borrow_mut().take() {
			let _ = t.send(Ok(()));
		}
	});
	let err = Closure::<dyn FnMut()>::new(move || {
		if let Some(t) = t2.borrow_mut().take() {
			let _ = t.send(Err(r2
				.error()
				.ok()
				.flatten()
				.map(|e| e.message())
				.unwrap_or_else(|| "IndexedDB cursor failed".into())));
		}
	});
	req.set_onsuccess(Some(ok.as_ref().unchecked_ref()));
	req.set_onerror(Some(err.as_ref().unchecked_ref()));
	let out = rx.await.unwrap_or_else(|_| Err("IndexedDB cursor dropped".into()));
	req.set_onsuccess(None);
	req.set_onerror(None);
	out
}

/// `[a, b, …]` as a JS array key.
pub fn key(parts: &[JsValue]) -> JsValue {
	let a = js_sys::Array::new();
	for p in parts {
		a.push(p);
	}
	a.into()
}
