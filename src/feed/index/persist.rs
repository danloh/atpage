//! The record index kept across visits: each collection is read from
//! IndexedDB the first time a page needs it, and changes are written back a
//! moment later in one transaction. Once a session (and every half hour
//! while open), long-unseen records and records beyond the cap are evicted,
//! with their sources' segments. Outside the browser (tests) nothing is kept.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::store::{Changes, Index, Row, Segment};
use crate::xrpc::flight::{self, Flights};
use crate::xrpc::now_ms;

const FLUSH_DELAY_MS: u32 = 1_000;
const MAINTAIN_EVERY_MS: i64 = 30 * 60 * 1000;

thread_local! {
	static INDEX: RefCell<Index> = RefCell::new(Index::default());
	static LOADS: Flights<String, ()> = RefCell::new(HashMap::new());
	static FLUSH_PENDING: Cell<bool> = const { Cell::new(false) };
	static MAINTAINED_AT: Cell<i64> = const { Cell::new(0) };
}

/// Runs `f` on the index (never across an `await`).
pub fn with<R>(f: impl FnOnce(&mut Index) -> R) -> R {
	INDEX.with(|ix| f(&mut ix.borrow_mut()))
}

fn rule_key(nsid: &str) -> String {
	format!("atfeed-rule:{nsid}")
}

fn segment_key(nsid: &str, did: &str) -> String {
	format!("{nsid}\n{did}")
}

#[derive(Serialize, Deserialize)]
struct SegmentRow {
	key: String,
	did: String,
	collection: String,
	#[serde(flatten)]
	seg: Segment,
}

/// Reads the collections not in memory yet.
pub async fn ensure_loaded(nsids: &[String]) {
	let todo: Vec<String> = nsids.iter().filter(|n| !with(|ix| ix.is_loaded(n))).cloned().collect();
	futures::future::join_all(todo.into_iter().map(|n| {
		flight::join(&LOADS, n.clone(), async move {
			let (fp, rows, segs) = read(&n).await.unwrap_or_else(|e| {
				leptos::logging::warn!("[atpage] Feed index {n} not read: {e}");
				(None, Vec::new(), Vec::new())
			});
			with(|ix| ix.load(&n, fp, rows, segs));
		})
	}))
	.await;
	maintain_now_and_then();
}

#[cfg(target_arch = "wasm32")]
async fn read(nsid: &str) -> Result<(Option<String>, Vec<Row>, Vec<(String, Segment)>), String> {
	use crate::helper::cache_db::{BY_COLLECTION, KV, RECORDS, SEGMENTS, db};
	use crate::helper::idb;
	use wasm_bindgen::JsValue;
	let e = |v: JsValue| format!("{v:?}");
	let db = db().await?;
	let t = idb::transaction(&db, &[RECORDS, SEGMENTS, KV], false)?;
	let key = JsValue::from_str(nsid);
	let rows = t
		.object_store(RECORDS)
		.map_err(e)?
		.index(BY_COLLECTION)
		.map_err(e)?
		.get_all_with_key(&key)
		.map_err(e)?;
	let segs = t
		.object_store(SEGMENTS)
		.map_err(e)?
		.index(BY_COLLECTION)
		.map_err(e)?
		.get_all_with_key(&key)
		.map_err(e)?;
	let fp = t.object_store(KV).map_err(e)?.get(&JsValue::from_str(&rule_key(nsid))).map_err(e)?;
	let rows: Vec<Row> = idb::from_js(&idb::request(rows).await?).unwrap_or_default();
	let segs: Vec<SegmentRow> = idb::from_js(&idb::request(segs).await?).unwrap_or_default();
	let fp = idb::request(fp).await?;
	let fp: Option<String> =
		if fp.is_undefined() || fp.is_null() { None } else { idb::from_js(&fp).ok() };
	Ok((fp, rows, segs.into_iter().map(|s| (s.did, s.seg)).collect()))
}

#[cfg(not(target_arch = "wasm32"))]
async fn read(_: &str) -> Result<(Option<String>, Vec<Row>, Vec<(String, Segment)>), String> {
	Ok((None, Vec::new(), Vec::new()))
}

/// Writes the index's changes soon (several changes in one transaction).
pub fn schedule_flush() {
	if !cfg!(target_arch = "wasm32") || FLUSH_PENDING.with(|f| f.replace(true)) {
		return;
	}
	gloo::timers::callback::Timeout::new(FLUSH_DELAY_MS, || {
		FLUSH_PENDING.with(|f| f.set(false));
		leptos::task::spawn_local(flush());
	})
	.forget();
}

/// Writes the index's changes now.
pub async fn flush() {
	let changes = with(Index::take_changes);
	if changes.is_empty() {
		return;
	}
	if let Err(e) = write(&changes).await {
		leptos::logging::warn!("[atpage] Feed index not saved: {e}");
	}
}

#[cfg(target_arch = "wasm32")]
async fn write(c: &Changes) -> Result<(), String> {
	use crate::helper::cache_db::{KV, RECORDS, SEGMENTS, db};
	use crate::helper::idb;
	use wasm_bindgen::JsValue;
	let e = |v: JsValue| format!("{v:?}");
	let db = db().await?;
	let t = idb::transaction(&db, &[RECORDS, SEGMENTS, KV], true)?;
	let records = t.object_store(RECORDS).map_err(e)?;
	for r in &c.rows {
		records.put(&idb::to_js(r)?).map_err(e)?;
	}
	for u in &c.removed {
		records.delete(&JsValue::from_str(u)).map_err(e)?;
	}
	let segments = t.object_store(SEGMENTS).map_err(e)?;
	for (nsid, did, seg) in &c.segments {
		let row = SegmentRow {
			key: segment_key(nsid, did),
			did: did.clone(),
			collection: nsid.clone(),
			seg: seg.clone(),
		};
		segments.put(&idb::to_js(&row)?).map_err(e)?;
	}
	for (nsid, did) in &c.removed_segments {
		segments.delete(&JsValue::from_str(&segment_key(nsid, did))).map_err(e)?;
	}
	let kv = t.object_store(KV).map_err(e)?;
	for (nsid, fp) in &c.rules {
		kv.put_with_key(&idb::to_js(fp)?, &JsValue::from_str(&rule_key(nsid))).map_err(e)?;
	}
	idb::done(&t).await
}

#[cfg(not(target_arch = "wasm32"))]
async fn write(_: &Changes) -> Result<(), String> {
	Ok(())
}

/// Evicts what [`plan_eviction`] says, at most every [`MAINTAIN_EVERY_MS`].
fn maintain_now_and_then() {
	let now = now_ms();
	if !cfg!(target_arch = "wasm32") || now - MAINTAINED_AT.with(Cell::get) < MAINTAIN_EVERY_MS {
		return;
	}
	MAINTAINED_AT.with(|m| m.set(now));
	leptos::task::spawn_local(async move {
		if let Err(e) = maintain(now).await {
			leptos::logging::warn!("[atpage] Feed index upkeep failed: {e}");
		}
	});
}

#[cfg(target_arch = "wasm32")]
async fn maintain(now: i64) -> Result<(), String> {
	use std::rc::Rc;

	use super::store::{STALE_SEGMENT_MS, plan_eviction};
	use crate::helper::cache_db::{RECORDS, SEGMENTS, db};
	use crate::helper::idb;
	use wasm_bindgen::{JsCast, JsValue};
	use web_sys::IdbCursorWithValue;
	let e = |v: JsValue| format!("{v:?}");
	let field = |v: &JsValue, k: &str| js_sys::Reflect::get(v, &JsValue::from_str(k)).ok();
	let db = db().await?;

	// Stale segments.
	let t = idb::transaction(&db, &[SEGMENTS], true)?;
	let req = t.object_store(SEGMENTS).map_err(e)?.open_cursor().map_err(e)?;
	idb::walk(req, move |c| {
		let c: &IdbCursorWithValue = c.unchecked_ref();
		let head = c.value().ok().and_then(|v| field(&v, "headAt")).and_then(|h| h.as_f64());
		if head.is_none_or(|h| (h as i64) < now - STALE_SEGMENT_MS) {
			let _ = c.delete();
		}
		true
	})
	.await?;
	idb::done(&t).await?;

	// Records: when each was last seen.
	let seen: Rc<RefCell<Vec<(String, i64)>>> = Rc::new(RefCell::new(Vec::new()));
	let t = idb::transaction(&db, &[RECORDS], false)?;
	let req = t.object_store(RECORDS).map_err(e)?.open_cursor().map_err(e)?;
	let s2 = seen.clone();
	idb::walk(req, move |c| {
		let c: &IdbCursorWithValue = c.unchecked_ref();
		if let Ok(v) = c.value() {
			let uri = field(&v, "uri").and_then(|u| u.as_string());
			let at = field(&v, "indexedAt").and_then(|a| a.as_f64()).unwrap_or(0.0) as i64;
			if let Some(u) = uri {
				s2.borrow_mut().push((u, at));
			}
		}
		true
	})
	.await?;
	let evict = plan_eviction(&seen.borrow(), now);
	if evict.is_empty() {
		return Ok(());
	}
	with(|ix| ix.forget(&evict));
	flush().await;
	Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
async fn maintain(_: i64) -> Result<(), String> {
	Ok(())
}
