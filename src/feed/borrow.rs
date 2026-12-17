//! Card definitions borrowed from other people's custom apps. A record
//! collected into a topic page may belong to an app the viewer's directory
//! does not know. The people who put it there most likely added that app, and
//! their `app.atpage.feedApp` records are public: the card then uses theirs
//! (the collector's, the original collector's, then the page owner's), for
//! display only.
//!
//! Borrowed definitions pass the same validation as the viewer's own
//! (`parse_custom_app`), never change what the Feed reads, and are used only
//! where the card would otherwise have no app. Their references reach only
//! the record's own repo: someone else wrote the definition, so it must not
//! make the viewer's client read records anywhere they choose. Since someone
//! else named the app, the card names the link's host rather than the app.

use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::Value;

use super::catalog::{AppEntry, CollectionSpec};
use super::custom::templates_in;
use super::refs::accepts_record;
use crate::core::lexicon::is_tid;
use crate::xrpc::flight::{self, Flights};
use crate::xrpc::now_ms;

/// Repos whose definitions are tried, in order (at most this many).
pub const MAX_BORROW_REPOS: usize = 3;
/// How long a repo's definitions are kept.
const TTL_MS: i64 = 60 * 60 * 1000;
const CACHE_MAX: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct Borrowed {
	/// The app, named after its link's host.
	pub app: AppEntry,
	pub spec: CollectionSpec,
	/// The repo it came from.
	pub from: String,
}

/// Distinct DIDs, in order, up to [`MAX_BORROW_REPOS`].
pub fn borrow_repos<'a>(dids: impl IntoIterator<Item = &'a str>) -> Vec<String> {
	let mut out: Vec<String> = Vec::new();
	for d in dids {
		if d.starts_with("did:") && !out.iter().any(|x| x == d) {
			out.push(d.to_string());
		}
		if out.len() >= MAX_BORROW_REPOS {
			break;
		}
	}
	out
}

/// The first definition, in `repos` order, that reads `collection` and
/// accepts the record as the directory's own apps would (its filters,
/// `tidKeys`). Reference filters need the referenced records: the caller
/// applies them once read.
pub fn pick_borrowed(
	repos: &[String],
	apps: &HashMap<String, Vec<AppEntry>>,
	collection: &str,
	value: &Value,
	rkey: &str,
) -> Option<Borrowed> {
	let tid = is_tid(rkey);
	for did in repos {
		for app in apps.get(did).into_iter().flatten() {
			let Some(spec) = app.collections.iter().find(|c| c.nsid == collection) else {
				continue;
			};
			if spec.tid_keys == Some(true) && !tid {
				continue;
			}
			if !accepts_record(spec, value, None) {
				continue;
			}
			return Some(Borrowed {
				app: renamed(app),
				spec: own_repo_refs(spec),
				from: did.clone(),
			});
		}
	}
	None
}

/// References limited to the record's own repo.
fn own_repo_refs(spec: &CollectionSpec) -> CollectionSpec {
	let mut s = spec.clone();
	if let Some(refs) = s.refs.as_mut() {
		for r in refs {
			r.same_repo = Some(true);
		}
	}
	s
}

/// Someone else named the app: show where its link goes instead.
fn renamed(app: &AppEntry) -> AppEntry {
	let name = super::text::host_of(&app.homepage).unwrap_or_else(|| app.homepage.clone());
	AppEntry { name, description: None, description_i18n: None, ..app.clone() }
}

thread_local! {
	static APPS: RefCell<HashMap<String, (Vec<AppEntry>, i64)>> = RefCell::new(HashMap::new());
	static READS: Flights<String, Vec<AppEntry>> = RefCell::new(HashMap::new());
}

/// A repo's usable custom apps (cached an hour; none when unreadable).
pub async fn apps_of(did: &str) -> Vec<AppEntry> {
	let now = now_ms();
	if let Some((a, at)) = APPS.with(|m| m.borrow().get(did).cloned())
		&& now - at < TTL_MS
	{
		return a;
	}
	let did = did.to_string();
	flight::join(&READS, did.clone(), async move {
		let apps: Vec<AppEntry> = match templates_in(&did, None).await {
			Ok(t) => t.into_iter().map(|t| t.app).collect(),
			Err(e) if e.is_transient() => return Vec::new(),
			Err(_) => Vec::new(),
		};
		APPS.with(|m| {
			let mut m = m.borrow_mut();
			flight::prune(&mut m, CACHE_MAX, TTL_MS, now, |(_, at)| *at);
			m.insert(did, (apps.clone(), now));
		});
		apps
	})
	.await
}

/// A borrowed definition for a record, from the first of `repos` that has one.
pub async fn borrowed_for(
	repos: &[String],
	collection: &str,
	value: &Value,
	rkey: &str,
) -> Option<Borrowed> {
	let lists = futures::future::join_all(repos.iter().map(|d| apps_of(d))).await;
	let apps: HashMap<String, Vec<AppEntry>> = repos.iter().cloned().zip(lists).collect();
	pick_borrowed(repos, &apps, collection, value, rkey)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::feed::catalog::{RefSpec, VisibilitySpec};
	use serde_json::json;

	fn app(id: &str, spec: CollectionSpec) -> AppEntry {
		AppEntry {
			id: format!("custom:{id}"),
			name: "Their name".into(),
			homepage: "https://example.com/x".into(),
			description: Some("theirs".into()),
			description_i18n: None,
			default_enabled: false,
			collections: vec![spec],
		}
	}

	#[test]
	fn repos_are_distinct_and_capped() {
		let r = borrow_repos([
			"did:plc:a",
			"",
			"did:plc:a",
			"x",
			"did:plc:b",
			"did:plc:c",
			"did:plc:d",
		]);
		assert_eq!(r, vec!["did:plc:a", "did:plc:b", "did:plc:c"]);
	}

	#[test]
	fn picks_first_accepting_repo_with_own_repo_refs() {
		let filtered = CollectionSpec {
			nsid: "com.example.post".into(),
			visibility: Some(vec![VisibilitySpec {
				field: "kind".into(),
				public: vec!["a".into()],
				default: "none".into(),
			}]),
			..Default::default()
		};
		let open = CollectionSpec {
			nsid: "com.example.post".into(),
			refs: Some(vec![RefSpec {
				name: "s".into(),
				field: "subject".into(),
				collection: "com.example.thing".into(),
				same_repo: None,
				visibility: None,
			}]),
			..Default::default()
		};
		let repos = vec!["did:plc:a".to_string(), "did:plc:b".to_string()];
		let apps = HashMap::from([
			("did:plc:a".to_string(), vec![app("a", filtered)]),
			("did:plc:b".to_string(), vec![app("b", open)]),
		]);
		let v = json!({"kind": "b"});
		let b = pick_borrowed(&repos, &apps, "com.example.post", &v, "3l2xyzabc2222").unwrap();
		assert_eq!(b.from, "did:plc:b");
		assert_eq!(b.app.name, "example.com");
		assert_eq!(b.app.description, None);
		assert_eq!(b.spec.refs()[0].same_repo, Some(true));
		let v = json!({"kind": "a"});
		assert_eq!(
			pick_borrowed(&repos, &apps, "com.example.post", &v, "x").unwrap().from,
			"did:plc:a"
		);
		assert!(pick_borrowed(&repos, &apps, "com.example.other", &v, "x").is_none());
	}
}
