//! Per-device automation state, per account: whether this device runs the account's automations,
//! the last schedule slot run, the newest notification handled, device
//! disables (rate caps), rate and usage windows, handled sources (dedupe),
//! failed attempts, self-write markers, the retry queue, and device secrets
//! (bound to the hosts they may be sent to; never written to the repo).
//!
//! Kept in IndexedDB (`atpage-automations-state`: stores `meta` and
//! `secrets`, one row per account), moved in once from the localStorage keys
//! of earlier versions (`atpage.automations.device.<did>`,
//! `atpage.automations.secrets.<did>`); in localStorage where IndexedDB is
//! missing. Secrets are plain text there: anything able to run code in this
//! site can read them, like the session itself.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::engine::limits::MAX_CATCH_UP_MS;
use super::engine::run::SecretLookup;
use super::engine::types::SourceEvent;

/// Handled source keys remembered per automation.
pub const SEEN_MAX: usize = 500;
/// Sources with failed attempts remembered per automation.
pub const FAILED_MAX: usize = 100;
/// Self-write markers kept (at most).
pub const WROTE_MAX: usize = 2000;
/// How long a self-write marker is kept: past the catch-up window.
pub const WROTE_KEEP_MS: i64 = MAX_CATCH_UP_MS + 60 * 60 * 1000;
/// Retry items kept.
pub const RETRY_MAX: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disabled {
	pub reason: String,
	pub at: i64,
	pub cid: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRetry {
	pub automation: String,
	pub key: String,
	pub time_us: i64,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub event: Option<SourceEvent>,
	pub next_at: i64,
	pub attempts: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceState {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run_here: Option<bool>,
	#[serde(default)]
	pub last_slot: BTreeMap<String, i64>,
	#[serde(default)]
	pub disabled: BTreeMap<String, Disabled>,
	#[serde(default)]
	pub rate: BTreeMap<String, Vec<i64>>,
	/// automation → kind → hour bucket → count.
	#[serde(default)]
	pub usage: BTreeMap<String, BTreeMap<String, BTreeMap<String, usize>>>,
	#[serde(default)]
	pub seen: BTreeMap<String, Vec<String>>,
	#[serde(default)]
	pub failed: BTreeMap<String, Vec<(String, u32)>>,
	/// `uri@create`, `uri@<cid>`, `uri@delete` with when they were written.
	#[serde(default)]
	pub wrote: Vec<(String, i64)>,
	#[serde(default)]
	pub retries: Vec<PendingRetry>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub notified_at: Option<i64>,
}

impl DeviceState {
	pub fn disabled_for(&self, uri: &str, cid: &str) -> Option<&Disabled> {
		self.disabled.get(uri).filter(|d| d.cid == cid)
	}

	pub fn enable(&mut self, uri: &str) {
		self.disabled.remove(uri);
		self.rate.remove(uri);
		self.usage.remove(uri);
	}

	/// Forgets what is kept for automations not in `uris`.
	pub fn prune(&mut self, uris: &[String]) {
		let keep = |u: &String| uris.contains(u);
		self.last_slot.retain(|u, _| keep(u));
		self.disabled.retain(|u, _| keep(u));
		self.rate.retain(|u, _| keep(u));
		self.usage.retain(|u, _| keep(u));
		self.seen.retain(|u, _| keep(u));
		self.failed.retain(|u, _| keep(u));
		self.retries.retain(|r| keep(&r.automation));
	}

	pub fn seen(&self, uri: &str, key: &str) -> bool {
		self.seen.get(uri).is_some_and(|l| l.iter().any(|k| k == key))
	}

	pub fn mark_seen(&mut self, uri: &str, key: &str) {
		let list = self.seen.entry(uri.to_string()).or_default();
		list.retain(|k| k != key);
		list.push(key.to_string());
		if list.len() > SEEN_MAX {
			list.drain(..list.len() - SEEN_MAX);
		}
		self.clear_failure(uri, key);
		self.remove_retry(uri, key);
	}

	/// Counts a failed attempt; `set` raises the count to at least that.
	pub fn add_failure(&mut self, uri: &str, key: &str, set: Option<u32>) -> u32 {
		let list = self.failed.entry(uri.to_string()).or_default();
		let prev = list.iter().find(|(k, _)| k == key).map_or(0, |(_, n)| *n);
		let count = match set {
			Some(n) => prev.max(n),
			None => prev + 1,
		};
		list.retain(|(k, _)| k != key);
		list.push((key.to_string(), count));
		if list.len() > FAILED_MAX {
			list.drain(..list.len() - FAILED_MAX);
		}
		count
	}

	pub fn failure_count(&self, uri: &str, key: &str) -> u32 {
		self.failed.get(uri).and_then(|l| l.iter().find(|(k, _)| k == key)).map_or(0, |(_, n)| *n)
	}

	pub fn clear_failure(&mut self, uri: &str, key: &str) {
		if let Some(l) = self.failed.get_mut(uri) {
			l.retain(|(k, _)| k != key);
		}
	}

	/// Notes a write of a run, so its stream event never starts another run.
	pub fn mark_own_write(&mut self, uri: &str, cid: Option<&str>, op: &str, now_ms: i64) {
		let keys: Vec<String> = match (op, cid) {
			("delete", _) => vec![format!("{uri}@delete")],
			("create", Some(c)) => vec![format!("{uri}@create"), format!("{uri}@{c}")],
			("create", None) => vec![format!("{uri}@create")],
			(_, Some(c)) => vec![format!("{uri}@{c}")],
			_ => vec![],
		};
		if keys.is_empty() {
			return;
		}
		self.wrote.retain(|(k, at)| !keys.contains(k) && now_ms - at <= WROTE_KEEP_MS);
		self.wrote.extend(keys.into_iter().map(|k| (k, now_ms)));
		if self.wrote.len() > WROTE_MAX {
			self.wrote.drain(..self.wrote.len() - WROTE_MAX);
		}
	}

	pub fn was_own_write(&self, uri: &str, cid: Option<&str>, op: &str) -> bool {
		let has = |k: String| self.wrote.iter().any(|(m, _)| *m == k);
		match op {
			"delete" => has(format!("{uri}@delete")),
			"create" => {
				has(format!("{uri}@create")) || cid.is_some_and(|c| has(format!("{uri}@{c}")))
			}
			_ => cid.is_some_and(|c| has(format!("{uri}@{c}"))),
		}
	}

	pub fn schedule_retry(&mut self, item: PendingRetry, now_ms: i64) {
		let cutoff = (now_ms - MAX_CATCH_UP_MS) * 1000;
		self.retries.retain(|r| {
			r.time_us >= cutoff && !(r.automation == item.automation && r.key == item.key)
		});
		if item.time_us >= cutoff {
			self.retries.push(item);
		}
		if self.retries.len() > RETRY_MAX {
			self.retries.drain(..self.retries.len() - RETRY_MAX);
		}
	}

	pub fn due_retries(&mut self, now_ms: i64) -> Vec<PendingRetry> {
		let cutoff = (now_ms - MAX_CATCH_UP_MS) * 1000;
		self.retries.retain(|r| r.time_us >= cutoff);
		self.retries.iter().filter(|r| r.next_at <= now_ms).cloned().collect()
	}

	pub fn next_retry_at(&self, now_ms: i64, skip: impl Fn(&PendingRetry) -> bool) -> Option<i64> {
		let cutoff = (now_ms - MAX_CATCH_UP_MS) * 1000;
		self.retries.iter().filter(|r| r.time_us >= cutoff && !skip(r)).map(|r| r.next_at).min()
	}

	pub fn remove_retry(&mut self, automation: &str, key: &str) {
		self.retries.retain(|r| !(r.automation == automation && r.key == key));
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretEntry {
	pub value: String,
	#[serde(default)]
	pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secrets(pub BTreeMap<String, SecretEntry>);

fn norm_host(h: &str) -> String {
	h.trim().to_lowercase()
}

impl Secrets {
	pub fn for_host(&self, name: &str, host: &str) -> SecretLookup {
		match self.0.get(name) {
			None => SecretLookup::Missing,
			Some(e) if e.allowed_hosts.contains(&norm_host(host)) => {
				SecretLookup::Found(e.value.clone())
			}
			Some(_) => SecretLookup::HostDenied,
		}
	}

	/// Sets a value (`None` deletes it), adding `hosts` to where it may go.
	pub fn set(&mut self, name: &str, value: Option<String>, hosts: &[String]) {
		match value {
			None => {
				self.0.remove(name);
			}
			Some(value) => {
				let mut allowed =
					self.0.get(name).map(|e| e.allowed_hosts.clone()).unwrap_or_default();
				allowed.extend(hosts.iter().map(|h| norm_host(h)).filter(|h| !h.is_empty()));
				allowed.sort();
				allowed.dedup();
				self.0.insert(name.to_string(), SecretEntry { value, allowed_hosts: allowed });
			}
		}
	}

	pub fn allow_host(&mut self, name: &str, host: &str) {
		if let Some(e) = self.0.get_mut(name) {
			let h = norm_host(host);
			if !h.is_empty() && !e.allowed_hosts.contains(&h) {
				e.allowed_hosts.push(h);
				e.allowed_hosts.sort();
			}
		}
	}

	pub fn revoke_host(&mut self, name: &str, host: &str) {
		if let Some(e) = self.0.get_mut(name) {
			let h = norm_host(host);
			e.allowed_hosts.retain(|x| *x != h);
		}
	}
}

pub fn state_key(did: &str) -> String {
	format!("atpage.automations.device.{did}")
}

pub fn secrets_key(did: &str) -> String {
	format!("atpage.automations.secrets.{did}")
}

/// Where this device keeps its CORS proxy (one for every account).
pub const CORS_PROXY_KEY: &str = "atpage.automations.corsProxy";

/// A CORS proxy as typed: an https URL, with `{url}` where the target goes
/// (percent-encoded) or else the target appended as is.
pub fn check_cors_proxy(typed: &str) -> Result<Option<String>, String> {
	let t = typed.trim();
	if t.is_empty() {
		return Ok(None);
	}
	let u = url::Url::parse(&t.replace("{url}", "x")).map_err(|_| {
		"The proxy must be a full URL, like https://proxy.example/?url={url}".to_string()
	})?;
	if u.scheme() != "https" || u.host_str().is_none() {
		return Err("The proxy must be an https URL.".into());
	}
	Ok(Some(t.to_string()))
}

/// The URL to request `target` through `proxy`.
pub fn proxied_url(proxy: &str, target: &str) -> String {
	if proxy.contains("{url}") {
		let enc: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
		proxy.replace("{url}", &enc)
	} else {
		format!("{proxy}{target}")
	}
}

pub mod store {
	//! Loading and saving, debounced.

	use std::cell::RefCell;
	use std::rc::Rc;

	use gloo::storage::{LocalStorage, Storage};
	use gloo::timers::callback::Timeout;
	use leptos::task::spawn_local;
	use wasm_bindgen::JsValue;
	use web_sys::{IdbDatabase, IdbObjectStoreParameters, IdbTransaction};

	use super::*;
	use crate::helper::idb::{self, IdbResult};

	const DB_NAME: &str = "atpage-automations-state";
	const DB_VERSION: u32 = 1;
	const META: &str = "meta";
	const SECRETS: &str = "secrets";

	pub struct Store {
		pub did: String,
		pub state: DeviceState,
		pub secrets: Secrets,
		/// Read from storage (nothing is saved before, so defaults never
		/// overwrite what is stored).
		pub loaded: bool,
		saving: Option<Timeout>,
	}

	pub type Shared = Rc<RefCell<Store>>;

	fn upgrade(db: &IdbDatabase, _t: &IdbTransaction) {
		for name in [META, SECRETS] {
			if !db.object_store_names().contains(name) {
				let p = IdbObjectStoreParameters::new();
				p.set_key_path_opt_str(Some("did"));
				let _ = db.create_object_store_with_optional_parameters(name, &p);
			}
		}
	}

	async fn db() -> IdbResult<IdbDatabase> {
		idb::cached(DB_NAME, DB_VERSION, upgrade).await
	}

	#[derive(Serialize, Deserialize)]
	struct Row<T> {
		did: String,
		value: T,
	}

	async fn get<T: serde::de::DeserializeOwned>(store: &str, did: &str) -> IdbResult<Option<T>> {
		let db = db().await?;
		let t = idb::transaction(&db, &[store], false)?;
		let req = t
			.object_store(store)
			.map_err(|e| format!("{e:?}"))?
			.get(&JsValue::from_str(did))
			.map_err(|e| format!("{e:?}"))?;
		let v = idb::request(req).await?;
		if v.is_undefined() || v.is_null() {
			return Ok(None);
		}
		Ok(Some(idb::from_js::<Row<T>>(&v)?.value))
	}

	async fn put<T: Serialize>(store: &str, did: &str, value: &T) -> IdbResult<()> {
		let row = idb::to_js(&Row { did: did.to_string(), value })?;
		let db = db().await?;
		let t = idb::transaction(&db, &[store], true)?;
		t.object_store(store)
			.map_err(|e| format!("{e:?}"))?
			.put(&row)
			.map_err(|e| format!("{e:?}"))?;
		idb::done(&t).await
	}

	/// An empty store for `did`; fill it with [`load`] before use.
	pub fn empty(did: &str) -> Shared {
		Rc::new(RefCell::new(Store {
			did: did.to_string(),
			state: DeviceState::default(),
			secrets: Secrets::default(),
			loaded: false,
			saving: None,
		}))
	}

	/// Reads the account's state and secrets (moving localStorage ones in).
	pub async fn load(s: &Shared) {
		let did = s.borrow().did.clone();
		let (state, secrets) =
			match (get::<DeviceState>(META, &did).await, get::<Secrets>(SECRETS, &did).await) {
				(Ok(state), Ok(secrets)) => {
					let old_state = LocalStorage::get::<DeviceState>(state_key(&did)).ok();
					let old_secrets = LocalStorage::get::<Secrets>(secrets_key(&did)).ok();
					let state = match (state, old_state) {
						(Some(st), _) => st,
						(None, Some(old)) => {
							if put(META, &did, &old).await.is_ok() {
								LocalStorage::delete(state_key(&did));
							}
							old
						}
						(None, None) => DeviceState::default(),
					};
					let secrets = match (secrets, old_secrets) {
						(Some(sec), _) => sec,
						(None, Some(old)) => {
							if put(SECRETS, &did, &old).await.is_ok() {
								LocalStorage::delete(secrets_key(&did));
							}
							old
						}
						(None, None) => Secrets::default(),
					};
					(state, secrets)
				}
				(Err(e), _) | (_, Err(e)) => {
					leptos::logging::warn!(
						"[atpage] automation state: IndexedDB unavailable ({e}); using localStorage"
					);
					(
						LocalStorage::get::<DeviceState>(state_key(&did)).unwrap_or_default(),
						LocalStorage::get::<Secrets>(secrets_key(&did)).unwrap_or_default(),
					)
				}
			};
		let mut st = s.borrow_mut();
		st.state = state;
		st.secrets = secrets;
		st.loaded = true;
	}

	fn write_state(did: String, state: DeviceState) {
		spawn_local(async move {
			if let Err(e) = put(META, &did, &state).await {
				leptos::logging::warn!("[atpage] automation state not saved in IndexedDB: {e}");
				let _ = LocalStorage::set(state_key(&did), &state);
			}
		});
	}

	/// Saves the state within half a second.
	pub fn save_soon(s: &Shared) {
		if s.borrow().saving.is_some() || !s.borrow().loaded {
			return;
		}
		let me = s.clone();
		let t = Timeout::new(500, move || {
			let mut st = me.borrow_mut();
			st.saving = None;
			write_state(st.did.clone(), st.state.clone());
		});
		s.borrow_mut().saving = Some(t);
	}

	pub fn save_now(s: &Shared) {
		let mut st = s.borrow_mut();
		if !st.loaded {
			return;
		}
		st.saving = None;
		write_state(st.did.clone(), st.state.clone());
	}

	/// This device's CORS proxy for fetch and webhook steps, if one is set.
	pub fn cors_proxy() -> Option<String> {
		LocalStorage::get::<String>(CORS_PROXY_KEY).ok().filter(|p| !p.trim().is_empty())
	}

	/// Sets (or, with an empty string, clears) the CORS proxy.
	pub fn set_cors_proxy(typed: &str) -> Result<Option<String>, String> {
		let p = check_cors_proxy(typed)?;
		match &p {
			Some(p) => LocalStorage::set(CORS_PROXY_KEY, p).map_err(|e| e.to_string())?,
			None => LocalStorage::delete(CORS_PROXY_KEY),
		}
		Ok(p)
	}

	pub fn save_secrets(s: &Shared) {
		let st = s.borrow();
		if !st.loaded {
			return;
		}
		let (did, secrets) = (st.did.clone(), st.secrets.clone());
		spawn_local(async move {
			if let Err(e) = put(SECRETS, &did, &secrets).await {
				leptos::logging::warn!("[atpage] automation secrets not saved in IndexedDB: {e}");
				let _ = LocalStorage::set(secrets_key(&did), &secrets);
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn cors_proxy() {
		assert_eq!(check_cors_proxy(" "), Ok(None));
		assert!(check_cors_proxy("http://p.example/").is_err());
		assert!(check_cors_proxy("p.example").is_err());
		let p = check_cors_proxy("https://p.example/?url={url}").unwrap().unwrap();
		assert_eq!(
			proxied_url(&p, "https://a.b/c?d=1"),
			"https://p.example/?url=https%3A%2F%2Fa.b%2Fc%3Fd%3D1"
		);
		assert_eq!(
			proxied_url("https://p.example/", "https://a.b/c"),
			"https://p.example/https://a.b/c"
		);
	}

	#[test]
	fn seen_failures_writes() {
		let mut s = DeviceState::default();
		assert_eq!(s.add_failure("a", "k", None), 1);
		assert_eq!(s.add_failure("a", "k", Some(3)), 3);
		s.mark_seen("a", "k");
		assert!(s.seen("a", "k"));
		assert_eq!(s.failure_count("a", "k"), 0);
		s.mark_own_write("at://x/c/1", Some("cid1"), "create", 1000);
		assert!(s.was_own_write("at://x/c/1", None, "create"));
		assert!(s.was_own_write("at://x/c/1", Some("cid1"), "update"));
		assert!(!s.was_own_write("at://x/c/1", Some("cid2"), "update"));
		s.prune(&[]);
		assert!(!s.seen("a", "k"));
	}

	#[test]
	fn retries() {
		let now = 10 * 3_600_000;
		let mut s = DeviceState::default();
		let r = |key: &str, next_at| PendingRetry {
			automation: "a".into(),
			key: key.into(),
			time_us: now * 1000,
			event: None,
			next_at,
			attempts: 1,
		};
		s.schedule_retry(r("k1", now + 15_000), now);
		s.schedule_retry(r("k2", now - 1), now);
		assert_eq!(s.due_retries(now).len(), 1);
		assert_eq!(s.next_retry_at(now, |x| x.key == "k2"), Some(now + 15_000));
		s.remove_retry("a", "k2");
		assert_eq!(s.retries.len(), 1);
	}

	#[test]
	fn secrets_bound_to_hosts() {
		let mut s = Secrets::default();
		s.set("T", Some("v".into()), &["Hook.Example".into()]);
		assert_eq!(s.for_host("T", "hook.example"), SecretLookup::Found("v".into()));
		assert_eq!(s.for_host("T", "evil.example"), SecretLookup::HostDenied);
		assert_eq!(s.for_host("X", "hook.example"), SecretLookup::Missing);
		s.allow_host("T", "evil.example");
		assert_eq!(s.for_host("T", "evil.example"), SecretLookup::Found("v".into()));
	}
}
