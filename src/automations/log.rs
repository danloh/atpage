//! The local run log: each run's
//! steps, with what they sent (secrets masked) or would have sent, kept on
//! this device for 30 days. A failure repeating the newest entry of its
//! automation (same version, trigger and error) is counted on that entry.
//!
//! Kept in IndexedDB (`atpage-automations`, store `runs`), at most [`LOG_MAX_RUNS`] runs; in memory where IndexedDB is
//! missing. Logs of the earlier localStorage version are moved in once.

use serde::{Deserialize, Serialize};

use super::engine::run::{RunStatus, StepLog};

pub const LOG_MAX_RUNS: usize = 1000;
pub const LOG_MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLogEntry {
	pub id: String,
	pub did: String,
	pub automation: String,
	pub automation_name: String,
	pub automation_cid: String,
	/// `event`, `schedule`, `manual` or `test`.
	pub trigger: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub source_uri: Option<String>,
	pub at: i64,
	pub status: RunStatus,
	pub dry_run: bool,
	pub steps: Vec<StepLog>,
	pub wrote: Vec<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error: Option<String>,
	/// Failures folded into this entry (absent = 1).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub count: Option<u32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub first_at: Option<i64>,
}

/// Whether `next` repeats the failure `prev` records.
pub fn same_failure(prev: &RunLogEntry, next: &RunLogEntry) -> bool {
	prev.status == RunStatus::Failed
		&& next.status == RunStatus::Failed
		&& prev.did == next.did
		&& prev.automation == next.automation
		&& prev.automation_cid == next.automation_cid
		&& prev.trigger == next.trigger
		&& prev.dry_run == next.dry_run
		&& prev.error == next.error
}

/// Adds `entry` to `list` (newest first), folding a repeated failure and
/// dropping entries past the age and count limits.
pub fn add_entry(list: &mut Vec<RunLogEntry>, entry: RunLogEntry) {
	let now = entry.at;
	if let Some(prev) = list.iter_mut().find(|e| e.automation == entry.automation)
		&& same_failure(prev, &entry)
	{
		prev.count = Some(prev.count.unwrap_or(1) + 1);
		prev.first_at.get_or_insert(prev.at);
		prev.at = entry.at;
		prev.steps = entry.steps;
		prev.id = entry.id;
		list.sort_by_key(|e| std::cmp::Reverse(e.at));
	} else {
		list.insert(0, entry);
	}
	list.retain(|e| now - e.at <= LOG_MAX_AGE_MS);
	list.truncate(LOG_MAX_RUNS);
}

pub use store::{add, clear, list};

thread_local! {
	static REVISION: std::cell::OnceCell<leptos::prelude::RwSignal<u64>> =
		const { std::cell::OnceCell::new() };
}

/// Bumped when runs are added or cleared: screens showing the log reload on
/// this, not on every runner change.
pub fn revision() -> leptos::prelude::RwSignal<u64> {
	use leptos::prelude::*;
	REVISION.with(|v| {
		*v.get_or_init(|| {
			// Lives for the whole app, not for the view that asked first.
			let caller = Owner::current();
			let owner = Owner::new_root(None);
			let s = owner.with(|| RwSignal::new(0));
			std::mem::forget(owner);
			if let Some(c) = caller {
				c.set();
			}
			s
		})
	})
}

fn bump() {
	use leptos::prelude::Update;
	revision().update(|v| *v += 1);
}

mod store {
	use std::cell::{Cell, RefCell};
	use std::rc::Rc;

	use wasm_bindgen::{JsCast, JsValue};
	use web_sys::{
		IdbCursorDirection, IdbCursorWithValue, IdbDatabase, IdbKeyRange, IdbObjectStoreParameters,
		IdbTransaction,
	};

	use super::*;
	use crate::helper::idb::{self, IdbResult};

	const DB_NAME: &str = "atpage-automations";
	const DB_VERSION: u32 = 2;
	const STORE: &str = "runs";
	const IDX_DID_AT: &str = "by_did_at";
	const IDX_DID_AUTO_AT: &str = "by_did_auto_at";
	const IDX_AT: &str = "by_at";

	thread_local! {
		/// Where IndexedDB is missing.
		static MEMORY: RefCell<Vec<RunLogEntry>> = const { RefCell::new(Vec::new()) };
		static ADDS: Cell<u32> = const { Cell::new(0) };
		static MIGRATED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
	}

	fn upgrade(db: &IdbDatabase, t: &IdbTransaction) {
		let store = if db.object_store_names().contains(STORE) {
			t.object_store(STORE).ok()
		} else {
			let p = IdbObjectStoreParameters::new();
			p.set_key_path_opt_str(Some("id"));
			db.create_object_store_with_optional_parameters(STORE, &p).ok()
		};
		let Some(s) = store else { return };
		let names = s.index_names();
		let seq = |parts: &[&str]| {
			let a = js_sys::Array::new();
			for p in parts {
				a.push(&JsValue::from_str(p));
			}
			JsValue::from(a)
		};
		if !names.contains(IDX_DID_AT) {
			let _ = s.create_index_with_str_sequence(IDX_DID_AT, &seq(&["did", "at"]));
		}
		if !names.contains(IDX_DID_AUTO_AT) {
			let _ = s.create_index_with_str_sequence(
				IDX_DID_AUTO_AT,
				&seq(&["did", "automation", "at"]),
			);
		}
		if !names.contains(IDX_AT) {
			let _ = s.create_index_with_str(IDX_AT, "at");
		}
	}

	async fn db() -> IdbResult<IdbDatabase> {
		idb::cached(DB_NAME, DB_VERSION, upgrade).await
	}

	fn js_err(e: JsValue) -> String {
		format!("{e:?}")
	}

	fn inf(neg: bool) -> JsValue {
		JsValue::from_f64(if neg { f64::NEG_INFINITY } else { f64::INFINITY })
	}

	async fn idb_list(
		did: &str,
		automation: Option<&str>,
		limit: usize,
	) -> IdbResult<Vec<RunLogEntry>> {
		let db = db().await?;
		let t = idb::transaction(&db, &[STORE], false)?;
		let s = t.object_store(STORE).map_err(js_err)?;
		let d = JsValue::from_str(did);
		let (index, range) = match automation {
			Some(a) => {
				let a = JsValue::from_str(a);
				(
					IDX_DID_AUTO_AT,
					IdbKeyRange::bound(
						&idb::key(&[d.clone(), a.clone(), inf(true)]),
						&idb::key(&[d, a, inf(false)]),
					),
				)
			}
			None => (
				IDX_DID_AT,
				IdbKeyRange::bound(&idb::key(&[d.clone(), inf(true)]), &idb::key(&[d, inf(false)])),
			),
		};
		let range = range.map_err(js_err)?;
		let req = s
			.index(index)
			.map_err(js_err)?
			.open_cursor_with_range_and_direction(&range, IdbCursorDirection::Prev)
			.map_err(js_err)?;
		let out = Rc::new(RefCell::new(Vec::new()));
		let o2 = out.clone();
		idb::walk(req, move |c| {
			let c: &IdbCursorWithValue = c.unchecked_ref();
			if let Ok(v) = c.value()
				&& let Ok(e) = idb::from_js::<RunLogEntry>(&v)
			{
				o2.borrow_mut().push(e);
			}
			o2.borrow().len() < limit
		})
		.await?;
		Ok(out.take())
	}

	async fn idb_put(entries: &[RunLogEntry]) -> IdbResult<()> {
		let db = db().await?;
		let t = idb::transaction(&db, &[STORE], true)?;
		let s = t.object_store(STORE).map_err(js_err)?;
		for e in entries {
			s.put(&idb::to_js(e)?).map_err(js_err)?;
		}
		idb::done(&t).await
	}

	/// Deletes the entries past the count and age limits.
	async fn idb_prune(now: i64) -> IdbResult<()> {
		let db = db().await?;
		let t = idb::transaction(&db, &[STORE], true)?;
		let s = t.object_store(STORE).map_err(js_err)?;
		let req = s
			.index(IDX_AT)
			.map_err(js_err)?
			.open_key_cursor_with_range_and_direction(&JsValue::NULL, IdbCursorDirection::Prev)
			.map_err(js_err)?;
		let cutoff = now - LOG_MAX_AGE_MS;
		let mut kept = 0usize;
		let s2 = s.clone();
		let walked = idb::walk(req, move |c| {
			let at = c.key().ok().and_then(|k| k.as_f64()).unwrap_or(0.0) as i64;
			if kept >= LOG_MAX_RUNS || at < cutoff {
				if let Ok(k) = c.primary_key() {
					let _ = s2.delete(&k);
				}
			} else {
				kept += 1;
			}
			true
		});
		let (a, b) = futures::join!(walked, idb::done(&t));
		a.and(b)
	}

	async fn idb_clear(did: &str) -> IdbResult<()> {
		let db = db().await?;
		let t = idb::transaction(&db, &[STORE], true)?;
		let s = t.object_store(STORE).map_err(js_err)?;
		let d = JsValue::from_str(did);
		let range =
			IdbKeyRange::bound(&idb::key(&[d.clone(), inf(true)]), &idb::key(&[d, inf(false)]))
				.map_err(js_err)?;
		let req = s
			.index(IDX_DID_AT)
			.map_err(js_err)?
			.open_key_cursor_with_range(&range)
			.map_err(js_err)?;
		let s2 = s.clone();
		let walked = idb::walk(req, move |c| {
			if let Ok(k) = c.primary_key() {
				let _ = s2.delete(&k);
			}
			true
		});
		let (a, b) = futures::join!(walked, idb::done(&t));
		a.and(b)
	}

	fn old_key(did: &str) -> String {
		format!("atpage.automations.log.{did}")
	}

	/// Moves a localStorage log (earlier versions) into IndexedDB, once.
	async fn migrate(did: &str) {
		use gloo::storage::{LocalStorage, Storage};
		if MIGRATED.with(|m| m.borrow().iter().any(|d| d == did)) {
			return;
		}
		MIGRATED.with(|m| m.borrow_mut().push(did.to_string()));
		if let Ok(old) = LocalStorage::get::<Vec<RunLogEntry>>(old_key(did))
			&& idb_put(&old).await.is_ok()
		{
			LocalStorage::delete(old_key(did));
		}
	}

	fn warn(what: &str, e: &str) {
		leptos::logging::warn!("[atpage] automation log {what}: {e}");
	}

	/// The newest runs of `did` (of one automation), newest first.
	pub async fn list(did: &str, automation: Option<&str>, limit: usize) -> Vec<RunLogEntry> {
		migrate(did).await;
		match idb_list(did, automation, limit).await {
			Ok(l) => l,
			Err(e) => {
				warn("not read", &e);
				MEMORY.with(|m| {
					m.borrow()
						.iter()
						.filter(|x| x.did == did && automation.is_none_or(|a| x.automation == a))
						.take(limit)
						.cloned()
						.collect()
				})
			}
		}
	}

	/// Adds a run, folding a repeat of the automation's newest failure into it.
	pub async fn add(mut entry: RunLogEntry) {
		if entry.status == RunStatus::Failed
			&& let Some(last) =
				list(&entry.did, Some(&entry.automation), 1).await.into_iter().next()
			&& same_failure(&last, &entry)
		{
			entry.count = Some(last.count.unwrap_or(1) + 1);
			entry.first_at = Some(last.first_at.unwrap_or(last.at));
			entry.id = last.id;
		}
		let now = entry.at;
		match idb_put(std::slice::from_ref(&entry)).await {
			Ok(()) => {
				let n = ADDS.with(|a| {
					a.set(a.get() + 1);
					a.get()
				});
				if n % 50 == 1
					&& let Err(e) = idb_prune(now).await
				{
					warn("not pruned", &e);
				}
			}
			Err(e) => {
				warn("not saved", &e);
				MEMORY.with(|m| add_entry(&mut m.borrow_mut(), entry));
			}
		}
		super::bump();
	}

	pub async fn clear(did: &str) {
		if let Err(e) = idb_clear(did).await {
			warn("not cleared", &e);
		}
		MEMORY.with(|m| m.borrow_mut().retain(|x| x.did != did));
		super::bump();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn e(at: i64, status: RunStatus, error: Option<&str>) -> RunLogEntry {
		RunLogEntry {
			id: at.to_string(),
			did: "d".into(),
			automation: "a".into(),
			automation_name: "A".into(),
			automation_cid: "c".into(),
			trigger: "event".into(),
			source_uri: None,
			at,
			status,
			dry_run: false,
			steps: vec![],
			wrote: vec![],
			error: error.map(str::to_string),
			count: None,
			first_at: None,
		}
	}

	#[test]
	fn folding() {
		let mut l = Vec::new();
		add_entry(&mut l, e(1, RunStatus::Failed, Some("x")));
		add_entry(&mut l, e(2, RunStatus::Failed, Some("x")));
		assert_eq!(l.len(), 1);
		assert_eq!(l[0].count, Some(2));
		assert_eq!(l[0].first_at, Some(1));
		add_entry(&mut l, e(3, RunStatus::Failed, Some("y")));
		add_entry(&mut l, e(4, RunStatus::Ok, None));
		assert_eq!(l.len(), 3);
		add_entry(&mut l, e(LOG_MAX_AGE_MS + 10, RunStatus::Ok, None));
		assert_eq!(l.len(), 1);
	}
}
