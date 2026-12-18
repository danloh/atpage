//! Moderation of other apps' records (Feed cards, the records they reference,
//! topic page entries). Two checks:
//!
//! - Bluesky's moderation service labels: `!hide` and `!takedown` on a
//!   record, or on its author's account, hide it for everyone. The labeler
//!   is asked directly (`com.atproto.label.queryLabels` at mod.bsky.app,
//!   public): the AppView never sees these records, so nothing else would
//!   carry its labels. Labels are read by exact URI or DID, in batches,
//!   cached ten minutes; a failed lookup falls back to stale labels, else to
//!   none (pages do not wait on it).
//! - The signed-in viewer's own choices: authors they mute or block, or who
//!   block them (`viewer` of `app.bsky.actor.getProfiles`, through their PDS).
//!
//! Other labels (adult content and the like) are warnings the card shows
//! (`card::self_labels`, `card::post_labels`), not reasons to leave it out.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::thread::LocalKey;

use futures::future::{Either, FutureExt, LocalBoxFuture, Shared, join_all, select};
use serde::Deserialize;
use serde_json::Value;

use crate::core::time::parse_datetime_ms;
use crate::resources::auth::current_session;
use crate::xrpc::{self, now_ms, split_at_uri};

/// Bluesky's moderation service.
pub const LABELER_URL: &str = "https://mod.bsky.app";
pub const LABELER_DID: &str = "did:plc:ar7c4by46qjdydhdevvrndac";
/// Label values that hide a record or an account for everyone.
pub const HIDING_LABELS: [&str; 2] = ["!hide", "!takedown"];
/// URIs per request, and the longest query string sent.
const LABEL_BATCH: usize = 50;
const LABEL_URL_MAX: usize = 4_000;
/// Labels per response page, and pages read per batch at most.
const LABEL_LIMIT: usize = 250;
const LABEL_PAGES: usize = 4;
const LABEL_TIMEOUT_MS: u32 = 8_000;
const TTL_MS: i64 = 10 * 60 * 1000;
const CACHE_MAX: usize = 5_000;
/// Profiles per `getProfiles` request.
const PROFILE_BATCH: usize = 25;

// ---- Pure ----

/// An exact AT-URI (no wildcards or `.`/`..` keys) or a DID: what
/// `queryLabels` is asked about.
pub fn is_label_subject(s: &str) -> bool {
	let ok_did = |d: &str| {
		let mut p = d.splitn(3, ':');
		p.next() == Some("did")
			&& p.next().is_some_and(|m| {
				!m.is_empty() && m.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
			})
			&& p.next().is_some_and(|id| {
				!id.is_empty()
					&& id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:%-".contains(&b))
			})
	};
	let Some(rest) = s.strip_prefix("at://") else { return ok_did(s) };
	let parts: Vec<&str> = rest.split('/').collect();
	let [did, col, rkey] = parts.as_slice() else { return false };
	ok_did(did)
		&& !col.is_empty()
		&& col.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
		&& !rkey.is_empty()
		&& *rkey != "."
		&& *rkey != ".."
		&& rkey.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:~-".contains(&b))
}

/// Labels from `src` in effect at `now`, as values by subject: for each
/// `(uri, cid, val)` the newest (by `cts`) wins, a negation removes it and an
/// expired one no longer applies.
pub fn active_labels(labels: &[Value], now: i64, src: &str) -> HashMap<String, Vec<String>> {
	let s = |l: &Value, k: &str| l.get(k).and_then(Value::as_str).map(str::to_string);
	let mut newest: HashMap<(String, String, String), (i64, String, &Value)> = HashMap::new();
	for l in labels {
		let (Some(lsrc), Some(uri), Some(val), Some(cts)) =
			(s(l, "src"), s(l, "uri"), s(l, "val"), s(l, "cts"))
		else {
			continue;
		};
		if lsrc != src {
			continue;
		}
		let ms = parse_datetime_ms(&cts).unwrap_or(i64::MIN);
		let key = (uri, s(l, "cid").unwrap_or_default(), val);
		let newer =
			newest.get(&key).is_none_or(|(pms, pcts, _)| ms > *pms || (ms == *pms && cts >= *pcts));
		if newer {
			newest.insert(key, (ms, cts, l));
		}
	}
	let mut out: HashMap<String, Vec<String>> = HashMap::new();
	for ((uri, _, val), (_, _, l)) in newest {
		let neg = l.get("neg").and_then(Value::as_bool) == Some(true);
		let expired = s(l, "exp").and_then(|e| parse_datetime_ms(&e)).is_some_and(|e| e <= now);
		if neg || expired {
			continue;
		}
		let list = out.entry(uri).or_default();
		if !list.contains(&val) {
			list.push(val);
		}
	}
	out
}

/// Whether these label values hide the subject for everyone.
pub fn forces_hide(vals: &[String]) -> bool {
	vals.iter().any(|v| HIDING_LABELS.contains(&v.as_str()))
}

/// Subjects split into requests: at most [`LABEL_BATCH`] each, and a query
/// string under [`LABEL_URL_MAX`].
pub fn label_batches(subjects: &[String]) -> Vec<Vec<String>> {
	let mut out = Vec::new();
	let mut cur: Vec<String> = Vec::new();
	let mut len = 0;
	for u in subjects {
		// `&uriPatterns=` plus the encoded subject (estimated generously).
		let add = 13 + u.len() * 3;
		if !cur.is_empty() && (cur.len() >= LABEL_BATCH || len + add > LABEL_URL_MAX) {
			out.push(std::mem::take(&mut cur));
			len = 0;
		}
		cur.push(u.clone());
		len += add;
	}
	if !cur.is_empty() {
		out.push(cur);
	}
	out
}

/// Whether a profile view's `viewer` state hides its account from the viewer.
pub fn viewer_hides(profile: &Value) -> bool {
	let Some(v) = profile.get("viewer") else { return false };
	v.get("muted").and_then(Value::as_bool) == Some(true)
		|| v.get("blockedBy").and_then(Value::as_bool) == Some(true)
		|| v.get("blocking").and_then(Value::as_str).is_some()
		|| v.get("blockingByList").is_some_and(|b| !b.is_null())
		|| v.get("mutedByList").is_some_and(|b| !b.is_null())
}

/// Whether a Bluesky post view is hidden: Bluesky's moderation hides it or
/// its author (the AppView attaches those labels), or the viewer hides its
/// author (`muted`: from [`viewer_hidden`]; the public AppView has no viewer state).
pub fn post_hidden(post: &Value, muted: &HashSet<String>) -> bool {
	let hiding = |labels: Option<&Value>| {
		let list: Vec<Value> = labels.and_then(Value::as_array).cloned().unwrap_or_default();
		active_labels(&list, now_ms(), LABELER_DID).values().any(|v| forces_hide(v))
	};
	let author = post.get("author");
	hiding(post.get("labels"))
		|| hiding(author.and_then(|a| a.get("labels")))
		|| author
			.and_then(|a| a.get("did"))
			.and_then(Value::as_str)
			.is_some_and(|d| muted.contains(d))
}

// ---- Cached lookups ----

type Batch = Shared<LocalBoxFuture<'static, ()>>;

/// Values by key with their time, and the batch reading each key right now.
struct Cache<V> {
	map: HashMap<String, (V, i64)>,
	pending: HashMap<String, Batch>,
}

impl<V> Cache<V> {
	fn new() -> Self {
		Cache { map: HashMap::new(), pending: HashMap::new() }
	}
}

type Store<V> = &'static LocalKey<RefCell<Cache<V>>>;

/// Values for `keys`: fresh cached ones, else read in batches (`split`) by
/// `read` (`None`: the read failed, and stale values, if any, stand). A key
/// being read already is not read twice. Keys a read leaves out get
/// `V::default()`; keys never read are missing from the result.
async fn lookup<V, F>(
	store: Store<V>,
	keys: &[String],
	split: fn(&[String]) -> Vec<Vec<String>>,
	read: F,
) -> HashMap<String, V>
where
	V: Clone + Default + 'static,
	F: Fn(Vec<String>) -> LocalBoxFuture<'static, Option<HashMap<String, V>>>,
{
	let now = now_ms();
	let mut waits: Vec<Batch> = Vec::new();
	let mut todo: Vec<String> = Vec::new();
	store.with(|c| {
		let c = c.borrow();
		for k in keys {
			if c.map.get(k).is_some_and(|(_, at)| now - at < TTL_MS) || todo.contains(k) {
				continue;
			}
			match c.pending.get(k) {
				Some(b) if !waits.iter().any(|w| w.ptr_eq(b)) => waits.push(b.clone()),
				Some(_) => {}
				None => todo.push(k.clone()),
			}
		}
	});
	for b in split(&todo) {
		let fut = read(b.clone());
		let keys = b.clone();
		let batch: Batch = async move {
			let got = fut.await;
			let at = now_ms();
			store.with(|c| {
				let mut c = c.borrow_mut();
				if let Some(mut got) = got {
					for k in &keys {
						let v = got.remove(k).unwrap_or_default();
						c.map.insert(k.clone(), (v, at));
					}
					xrpc::flight::prune(&mut c.map, CACHE_MAX, TTL_MS, at, |(_, t)| *t);
				}
				c.pending.retain(|k, _| !keys.contains(k));
			});
		}
		.boxed_local()
		.shared();
		store.with(|c| {
			let mut c = c.borrow_mut();
			for k in b {
				c.pending.insert(k, batch.clone());
			}
		});
		waits.push(batch);
	}
	join_all(waits).await;
	store.with(|c| {
		let c = c.borrow();
		keys.iter().filter_map(|k| c.map.get(k).map(|(v, _)| (k.clone(), v.clone()))).collect()
	})
}

thread_local! {
	static LABELS: RefCell<Cache<Vec<String>>> = RefCell::new(Cache::new());
	/// Keyed `"<viewer> <did>"`: whether the viewer hides that account.
	static VIEWER: RefCell<Cache<bool>> = RefCell::new(Cache::new());
}

#[derive(Deserialize)]
struct LabelsOut {
	#[serde(default)]
	labels: Vec<Value>,
	cursor: Option<String>,
}

/// One batch's labels from the labeler (`None` when it fails or is slow).
async fn query_labels(batch: Vec<String>) -> Option<HashMap<String, Vec<String>>> {
	let mut raw: Vec<Value> = Vec::new();
	let mut cursor: Option<String> = None;
	for i in 0..LABEL_PAGES {
		let limit = LABEL_LIMIT.to_string();
		let mut params: Vec<(&str, &str)> =
			vec![("sources", LABELER_DID), ("limit", limit.as_str())];
		params.extend(batch.iter().map(|u| ("uriPatterns", u.as_str())));
		if let Some(c) = cursor.as_deref() {
			params.push(("cursor", c));
		}
		let req = Box::pin(xrpc::query::<LabelsOut, _>(
			LABELER_URL,
			"com.atproto.label.queryLabels",
			&params,
		));
		let timer = gloo::timers::future::TimeoutFuture::new(LABEL_TIMEOUT_MS);
		let page = match select(req, timer).await {
			Either::Left((Ok(p), _)) => p,
			Either::Left((Err(e), _)) => {
				leptos::logging::warn!("[atpage] Bluesky label lookup failed: {e}");
				return None;
			}
			Either::Right(_) => {
				leptos::logging::warn!("[atpage] Bluesky label lookup timed out");
				return None;
			}
		};
		let n = page.labels.len();
		raw.extend(page.labels);
		let next = page.cursor.filter(|c| !c.is_empty());
		if next.is_none() || next == cursor || n < LABEL_LIMIT {
			break;
		}
		// More labels than read: an incomplete answer is not cached.
		if i == LABEL_PAGES - 1 {
			return None;
		}
		cursor = next;
	}
	Some(active_labels(&raw, now_ms(), LABELER_DID))
}

/// Bluesky's labels on records (exact AT-URIs) and accounts (DIDs); subjects
/// without any are left out. Never fails.
pub async fn labels(subjects: &[String]) -> HashMap<String, Vec<String>> {
	let mut keys: Vec<String> = subjects.iter().filter(|s| is_label_subject(s)).cloned().collect();
	crate::helper::utils::dedup_stable(&mut keys);
	lookup(&LABELS, &keys, label_batches, |b| query_labels(b).boxed_local())
		.await
		.into_iter()
		.filter(|(_, v)| !v.is_empty())
		.collect()
}

#[derive(Deserialize)]
struct ProfilesOut {
	#[serde(default)]
	profiles: Vec<Value>,
}

/// The accounts among `dids` the signed-in viewer mutes, blocks or is blocked
/// by (none when signed out, or when that cannot be read).
pub async fn viewer_hidden(dids: &[String]) -> HashSet<String> {
	let auth = current_session();
	if auth.did.is_empty() {
		return HashSet::new();
	}
	let viewer = auth.did.clone();
	let mut keys: Vec<String> = dids
		.iter()
		.filter(|d| d.starts_with("did:") && **d != viewer)
		.map(|d| format!("{viewer} {d}"))
		.collect();
	crate::helper::utils::dedup_stable(&mut keys);
	let split: fn(&[String]) -> Vec<Vec<String>> =
		|k| k.chunks(PROFILE_BATCH).map(<[String]>::to_vec).collect();
	let got = lookup(&VIEWER, &keys, split, move |b| {
		let auth = auth.clone();
		async move {
			let actors: Vec<String> =
				b.iter().filter_map(|k| k.split_once(' ').map(|(_, d)| d.to_string())).collect();
			let params: Vec<(&str, &str)> = actors.iter().map(|d| ("actors", d.as_str())).collect();
			let out: ProfilesOut =
				xrpc::auth_query(&auth, "app.bsky.actor.getProfiles", &params).await.ok()?;
			let viewer = auth.did.clone();
			Some(
				out.profiles
					.iter()
					.filter_map(|p| {
						let did = p.get("did")?.as_str()?;
						Some((format!("{viewer} {did}"), viewer_hides(p)))
					})
					.collect(),
			)
		}
		.boxed_local()
	})
	.await;
	got.into_iter()
		.filter(|(_, h)| *h)
		.filter_map(|(k, _)| k.split_once(' ').map(|(_, d)| d.to_string()))
		.collect()
}

/// The records among `uris` the viewer must not see: labelled `!hide` or
/// `!takedown`, or by an account so labelled or hidden by the viewer.
pub async fn hidden_records(uris: &[String]) -> HashSet<String> {
	let mut dids: Vec<String> =
		uris.iter().filter_map(|u| split_at_uri(u).map(|(d, _, _)| d.to_string())).collect();
	crate::helper::utils::dedup_stable(&mut dids);
	let mut subjects = uris.to_vec();
	subjects.extend(dids.iter().cloned());
	let (labels, viewer) = futures::join!(labels(&subjects), viewer_hidden(&dids));
	let hides = |s: &str| labels.get(s).is_some_and(|v| forces_hide(v));
	uris.iter()
		.filter(|u| {
			hides(u) || split_at_uri(u).is_some_and(|(d, _, _)| hides(d) || viewer.contains(d))
		})
		.cloned()
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	#[test]
	fn label_subjects() {
		assert!(is_label_subject("at://did:plc:abc/app.bsky.feed.post/3k2"));
		assert!(is_label_subject("did:plc:abc"));
		assert!(is_label_subject("did:web:example.com"));
		assert!(!is_label_subject("at://did:plc:abc/app.bsky.feed.post/*"));
		assert!(!is_label_subject("at://did:plc:abc/app.bsky.feed.post/.."));
		assert!(!is_label_subject("at://did:plc:abc/app.bsky.feed.post"));
		assert!(!is_label_subject("at://alice.test/app.bsky.feed.post/x"));
		assert!(!is_label_subject("did:plc:"));
	}

	#[test]
	fn newest_label_wins_and_negation_removes() {
		let src = LABELER_DID;
		let l = |uri: &str, val: &str, cts: &str, neg: bool| json!({"src": src, "uri": uri, "val": val, "cts": cts, "neg": neg});
		let labels = vec![
			l("at://did:plc:a/c/1", "!hide", "2026-01-01T00:00:00Z", false),
			l("at://did:plc:a/c/1", "!hide", "2026-02-01T00:00:00Z", true),
			l("at://did:plc:a/c/2", "!takedown", "2026-01-01T00:00:00Z", false),
			l("did:plc:b", "porn", "2026-01-01T00:00:00Z", false),
			json!({"src": "did:plc:other", "uri": "did:plc:c", "val": "!hide", "cts": "2026-01-01T00:00:00Z"}),
			json!({"src": src, "uri": "did:plc:d", "val": "!hide", "cts": "2026-01-01T00:00:00Z",
				"exp": "2026-01-02T00:00:00Z"}),
		];
		let now = parse_datetime_ms("2026-06-01T00:00:00Z").unwrap();
		let a = active_labels(&labels, now, src);
		assert!(!a.contains_key("at://did:plc:a/c/1"));
		assert!(forces_hide(&a["at://did:plc:a/c/2"]));
		assert!(!forces_hide(&a["did:plc:b"]));
		assert!(!a.contains_key("did:plc:c"));
		assert!(!a.contains_key("did:plc:d"));
	}

	#[test]
	fn batches_are_capped() {
		let many: Vec<String> = (0..120).map(|i| format!("at://did:plc:a/c/{i}")).collect();
		let b = label_batches(&many);
		assert_eq!(b.iter().map(Vec::len).sum::<usize>(), 120);
		assert!(b.iter().all(|x| x.len() <= LABEL_BATCH));
		let long: Vec<String> =
			(0..20).map(|i| format!("at://did:plc:a/c/{}{i}", "x".repeat(200))).collect();
		assert!(label_batches(&long).iter().all(|x| x.len() < 20));
	}

	#[test]
	fn viewer_state() {
		assert!(viewer_hides(&json!({"viewer": {"muted": true}})));
		assert!(viewer_hides(&json!({"viewer": {"blocking": "at://x/app.bsky.graph.block/1"}})));
		assert!(viewer_hides(&json!({"viewer": {"blockedBy": true}})));
		assert!(!viewer_hides(&json!({"viewer": {"muted": false, "following": "at://x"}})));
		assert!(!viewer_hides(&json!({})));
	}
}
