//! Follow lists, kept across visits (IndexedDB `atpage-cache`, store
//! `follows`). Callers get the cached list at any age; it is kept current in
//! the background: the newest pages (new follows come first) within minutes,
//! a full re-read (which also drops unfollowed accounts) daily. Only a
//! first-ever read waits.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::{APPVIEW, XrpcError, now_ms, query};

/// A list older than this is read again in full.
pub const FULL_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// After a user refresh, a list older than this is read again in full.
pub const REFRESH_FULL_MAX_AGE_MS: i64 = 60 * 60 * 1000;
/// The newest follows are looked for when the last look is older than this.
pub const HEAD_MAX_AGE_MS: i64 = 5 * 60 * 1000;
/// Pages a head read reads at most before a full re-read is needed.
pub const HEAD_MAX_PAGES: usize = 3;
/// Pages of 100 a full read reads at most (100 000 follows).
const MAX_FULL_PAGES: usize = 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cached {
	/// Sorted, unique.
	pub dids: Vec<String>,
	/// When the list was read in full.
	pub fetched_at: i64,
	/// When the newest follows were last looked for.
	pub head_at: i64,
}

/// What a follow list reads and stores.
#[allow(async_fn_in_trait)]
pub trait FollowsIo {
	/// One `getFollows` page, newest first.
	async fn page(
		&self,
		actor: &str,
		cursor: Option<&str>,
	) -> Result<(Vec<String>, Option<String>), XrpcError>;
	async fn cached(&self, actor: &str) -> Option<Cached>;
	async fn put(&self, actor: &str, c: &Cached);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
	Nothing,
	Head,
	Full,
}

/// What a cached list needs; `refresh`: after a user refresh.
pub fn due(cached: Option<&Cached>, now: i64, refresh: bool) -> Due {
	let age = |at: i64| if at > now { i64::MAX } else { now - at };
	let full_max = if refresh { REFRESH_FULL_MAX_AGE_MS } else { FULL_MAX_AGE_MS };
	match cached {
		None => Due::Full,
		Some(c) if age(c.fetched_at) >= full_max => Due::Full,
		Some(c) if age(c.head_at) >= HEAD_MAX_AGE_MS => Due::Head,
		Some(_) => Due::Nothing,
	}
}

/// Reads the whole list and stores it.
pub async fn full(io: &impl FollowsIo, actor: &str, now: i64) -> Result<Vec<String>, XrpcError> {
	let mut out = BTreeSet::new();
	let mut cursor: Option<String> = None;
	for _ in 0..MAX_FULL_PAGES {
		let (dids, next) = io.page(actor, cursor.as_deref()).await?;
		let n = dids.len();
		out.extend(dids);
		match next {
			Some(c) if n > 0 && Some(&c) != cursor.as_ref() => cursor = Some(c),
			_ => break,
		}
	}
	let dids: Vec<String> = out.into_iter().collect();
	io.put(actor, &Cached { dids: dids.clone(), fetched_at: now, head_at: now }).await;
	Ok(dids)
}

/// Adds the newest follows: reads pages until one holds an account the list
/// already has, or the list ends. `false` when [`HEAD_MAX_PAGES`] were not
/// enough (a full re-read is needed).
pub async fn head(io: &impl FollowsIo, actor: &str, now: i64) -> Result<bool, XrpcError> {
	let Some(mut c) = io.cached(actor).await else {
		full(io, actor, now).await?;
		return Ok(true);
	};
	let known: BTreeSet<String> = c.dids.iter().cloned().collect();
	let mut found = BTreeSet::new();
	let mut cursor: Option<String> = None;
	for _ in 0..HEAD_MAX_PAGES {
		let (dids, next) = io.page(actor, cursor.as_deref()).await?;
		let mut reached = false;
		for d in dids {
			if known.contains(&d) {
				reached = true;
			} else {
				found.insert(d);
			}
		}
		let next = next.filter(|n| Some(n) != cursor.as_ref());
		if reached || next.is_none() {
			let mut all: BTreeSet<String> = known;
			all.extend(found);
			c.dids = all.into_iter().collect();
			c.head_at = now;
			io.put(actor, &c).await;
			return Ok(true);
		}
		cursor = next;
	}
	Ok(false)
}

/// The list: the cached one at any age (read and waited for only when none
/// is cached); `refresh`: look for new follows first (re-read it all when
/// older than [`REFRESH_FULL_MAX_AGE_MS`], dropping unfollowed accounts),
/// the cache on failure.
pub async fn follows_for(
	io: &impl FollowsIo,
	actor: &str,
	refresh: bool,
	now: i64,
) -> Result<Vec<String>, XrpcError> {
	if refresh {
		let cached = io.cached(actor).await;
		let looked = if due(cached.as_ref(), now, true) == Due::Full {
			full(io, actor, now).await.map(|_| ())
		} else {
			match head(io, actor, now).await {
				Ok(true) => Ok(()),
				Ok(false) => full(io, actor, now).await.map(|_| ()),
				Err(e) => Err(e),
			}
		};
		if let Err(e) = looked {
			return io.cached(actor).await.map(|c| c.dids).ok_or(e);
		}
	}
	match io.cached(actor).await {
		Some(c) => Ok(c.dids),
		None => full(io, actor, now).await,
	}
}

/// Brings a cached list up to date as [`due`] says; failures keep the old list.
pub async fn keep_current(io: &impl FollowsIo, actor: &str, now: i64) {
	let c = io.cached(actor).await;
	match due(c.as_ref(), now, false) {
		Due::Nothing => {}
		Due::Head => {
			if !head(io, actor, now).await.unwrap_or(true) {
				let _ = full(io, actor, now).await;
			}
		}
		Due::Full => {
			let _ = full(io, actor, now).await;
		}
	}
}

// ---- In the browser: AppView reads, memory + IndexedDB ----

thread_local! {
	static MEMORY: RefCell<HashMap<String, Cached>> = RefCell::new(HashMap::new());
	static UPDATING: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

#[derive(Deserialize)]
struct FollowsPage {
	#[serde(default)]
	follows: Vec<Actor>,
	#[serde(default)]
	cursor: Option<String>,
}

#[derive(Deserialize)]
struct Actor {
	did: String,
}

pub struct WebFollows;

impl FollowsIo for WebFollows {
	async fn page(
		&self,
		actor: &str,
		cursor: Option<&str>,
	) -> Result<(Vec<String>, Option<String>), XrpcError> {
		let mut params = vec![("actor", actor), ("limit", "100")];
		if let Some(c) = cursor {
			params.push(("cursor", c));
		}
		let p: FollowsPage = query(APPVIEW, "app.bsky.graph.getFollows", &params).await?;
		Ok((p.follows.into_iter().map(|a| a.did).collect(), p.cursor))
	}

	async fn cached(&self, actor: &str) -> Option<Cached> {
		if let Some(c) = MEMORY.with(|m| m.borrow().get(actor).cloned()) {
			return Some(c);
		}
		let c = store::get(actor).await?;
		MEMORY.with(|m| m.borrow_mut().insert(actor.to_string(), c.clone()));
		Some(c)
	}

	async fn put(&self, actor: &str, c: &Cached) {
		MEMORY.with(|m| m.borrow_mut().insert(actor.to_string(), c.clone()));
		store::put(actor, c).await;
	}
}

/// The follow list (see the module docs); afterwards brought up to date in
/// the background.
pub async fn follows(actor: &str, refresh: bool) -> Result<Vec<String>, XrpcError> {
	let list = follows_for(&WebFollows, actor, refresh, now_ms()).await?;
	if UPDATING.with(|u| u.borrow_mut().insert(actor.to_string())) {
		let actor = actor.to_string();
		leptos::task::spawn_local(async move {
			keep_current(&WebFollows, &actor, now_ms()).await;
			UPDATING.with(|u| u.borrow_mut().remove(&actor));
		});
	}
	Ok(list)
}

/// The list in memory, without reading.
pub fn cached_follows(actor: &str) -> Option<Vec<String>> {
	MEMORY.with(|m| m.borrow().get(actor).map(|c| c.dids.clone()))
}

mod store {
	use wasm_bindgen::JsValue;
	use web_sys::{IdbDatabase, IdbObjectStoreParameters, IdbTransaction};

	use super::Cached;
	use crate::helper::idb::{self, IdbResult};

	const DB_NAME: &str = "atpage-cache";
	const DB_VERSION: u32 = 1;
	const FOLLOWS: &str = "follows";

	fn upgrade(db: &IdbDatabase, _t: &IdbTransaction) {
		if !db.object_store_names().contains(FOLLOWS) {
			let p = IdbObjectStoreParameters::new();
			p.set_key_path_opt_str(Some("actor"));
			let _ = db.create_object_store_with_optional_parameters(FOLLOWS, &p);
		}
	}

	async fn db() -> IdbResult<IdbDatabase> {
		idb::cached(DB_NAME, DB_VERSION, upgrade).await
	}

	#[derive(serde::Serialize, serde::Deserialize)]
	struct Row {
		actor: String,
		list: Cached,
	}

	async fn try_get(actor: &str) -> IdbResult<Option<Cached>> {
		let db = db().await?;
		let t = idb::transaction(&db, &[FOLLOWS], false)?;
		let req = t
			.object_store(FOLLOWS)
			.map_err(|e| format!("{e:?}"))?
			.get(&JsValue::from_str(actor))
			.map_err(|e| format!("{e:?}"))?;
		let v = idb::request(req).await?;
		if v.is_undefined() || v.is_null() {
			return Ok(None);
		}
		Ok(Some(idb::from_js::<Row>(&v)?.list))
	}

	async fn try_put(actor: &str, c: &Cached) -> IdbResult<()> {
		let row = idb::to_js(&Row { actor: actor.to_string(), list: c.clone() })?;
		let db = db().await?;
		let t = idb::transaction(&db, &[FOLLOWS], true)?;
		t.object_store(FOLLOWS)
			.map_err(|e| format!("{e:?}"))?
			.put(&row)
			.map_err(|e| format!("{e:?}"))?;
		idb::done(&t).await
	}

	pub async fn get(actor: &str) -> Option<Cached> {
		if !cfg!(target_arch = "wasm32") {
			return None;
		}
		try_get(actor).await.unwrap_or_else(|e| {
			leptos::logging::warn!("[atpage] follows cache not read: {e}");
			None
		})
	}

	pub async fn put(actor: &str, c: &Cached) {
		if !cfg!(target_arch = "wasm32") {
			return;
		}
		if let Err(e) = try_put(actor, c).await {
			leptos::logging::warn!("[atpage] follows cache not saved: {e}");
		}
	}
}

#[cfg(test)]
mod tests {
	use std::cell::RefCell;

	use futures::executor::block_on;

	use super::*;

	/// A follow list newest first, pages of `per`.
	struct Mock {
		newest_first: Vec<String>,
		per: usize,
		stored: RefCell<Option<Cached>>,
		reads: RefCell<usize>,
	}

	impl Mock {
		fn new(n: usize, per: usize) -> Self {
			Mock {
				newest_first: (0..n).rev().map(|i| format!("did:plc:{i:04}")).collect(),
				per,
				stored: RefCell::new(None),
				reads: RefCell::new(0),
			}
		}
	}

	impl FollowsIo for Mock {
		async fn page(
			&self,
			_: &str,
			cursor: Option<&str>,
		) -> Result<(Vec<String>, Option<String>), XrpcError> {
			*self.reads.borrow_mut() += 1;
			let start: usize = cursor.map_or(0, |c| c.parse().unwrap());
			let end = (start + self.per).min(self.newest_first.len());
			let next = (end < self.newest_first.len()).then(|| end.to_string());
			Ok((self.newest_first[start..end].to_vec(), next))
		}
		async fn cached(&self, _: &str) -> Option<Cached> {
			self.stored.borrow().clone()
		}
		async fn put(&self, _: &str, c: &Cached) {
			*self.stored.borrow_mut() = Some(c.clone());
		}
	}

	const NOW: i64 = 1_800_000_000_000;

	#[test]
	fn first_read_is_full_then_cached() {
		let io = Mock::new(250, 100);
		assert_eq!(block_on(follows_for(&io, "me", false, NOW)).unwrap().len(), 250);
		assert_eq!(*io.reads.borrow(), 3);
		assert_eq!(
			block_on(follows_for(&io, "me", false, NOW + FULL_MAX_AGE_MS * 3)).unwrap().len(),
			250
		);
		assert_eq!(*io.reads.borrow(), 3, "a cached list of any age is used");
	}

	#[test]
	fn head_adds_new_follows_from_the_first_page() {
		let io = Mock::new(250, 100);
		block_on(full(&io, "me", NOW)).unwrap();
		io.stored
			.borrow_mut()
			.as_mut()
			.unwrap()
			.dids
			.retain(|d| d != "did:plc:0249" && d != "did:plc:0248");
		*io.reads.borrow_mut() = 0;
		assert_eq!(block_on(head(&io, "me", NOW + 1)), Ok(true));
		assert_eq!(*io.reads.borrow(), 1);
		let c = io.stored.borrow().clone().unwrap();
		assert_eq!(c.dids.len(), 250);
		assert_eq!((c.fetched_at, c.head_at), (NOW, NOW + 1));
	}

	#[test]
	fn head_gives_up_after_its_pages() {
		let io = Mock::new(500, 100);
		block_on(full(&io, "me", NOW)).unwrap();
		io.stored.borrow_mut().as_mut().unwrap().dids.truncate(10);
		// The 10 kept are the oldest; the newest 490 are new: more than 3 pages.
		assert_eq!(block_on(head(&io, "me", NOW)), Ok(false));
	}

	#[test]
	fn refresh_rereads_an_hour_old_list_in_full() {
		let io = Mock::new(250, 100);
		block_on(full(&io, "me", NOW)).unwrap();
		// Unfollowed since: a head read would keep them.
		io.stored.borrow_mut().as_mut().unwrap().dids.push("did:plc:gone".into());
		*io.reads.borrow_mut() = 0;
		let list = block_on(follows_for(&io, "me", true, NOW + 1)).unwrap();
		assert_eq!((list.len(), *io.reads.borrow()), (251, 1), "fresh: head only");
		let list = block_on(follows_for(&io, "me", true, NOW + REFRESH_FULL_MAX_AGE_MS)).unwrap();
		assert_eq!(list.len(), 250);
		assert!(!list.contains(&"did:plc:gone".to_string()));
	}

	#[test]
	fn due_ages() {
		let c = Cached { dids: vec![], fetched_at: NOW, head_at: NOW };
		assert_eq!(due(None, NOW, false), Due::Full);
		assert_eq!(due(Some(&c), NOW + 1, false), Due::Nothing);
		assert_eq!(due(Some(&c), NOW + HEAD_MAX_AGE_MS, false), Due::Head);
		assert_eq!(due(Some(&c), NOW + REFRESH_FULL_MAX_AGE_MS, true), Due::Full);
		assert_eq!(due(Some(&c), NOW + REFRESH_FULL_MAX_AGE_MS, false), Due::Head);
		assert_eq!(due(Some(&c), NOW + FULL_MAX_AGE_MS, false), Due::Full);
	}
}
