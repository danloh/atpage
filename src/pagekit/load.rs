//! Loads a page for one viewer: gather → assemble (core) → hydrate what the
//! page shows → assemble again with what this viewer must not see (deleted
//! subjects; records and posts Bluesky's moderation hides, or by accounts the
//! viewer mutes or blocks; for signed-out viewers, accounts, posts and records
//! labelled `!no-unauthenticated`). Hiding an entry can let a duplicate take its place, so this repeats
//! until nothing new appears (a few rounds at most).

use std::collections::{BTreeSet, HashMap};

use serde::Deserialize;
use serde_json::Value;

use super::gather::{Gathered, gather_page};
use super::layout::{layout_of, layout_view};
use crate::core::feed::{FeedItem, RawRecord};
use crate::core::lexicon::{Page, ViewPrefs};
use crate::core::page::{PageAssembleRequest, PageAssembly, PageEntry, SubjectTime, page_assemble};
use crate::feed::card::{CardView, RefMap, card_view, needs_publications};
use crate::feed::refs::{ref_uris, refs_accept};
use crate::feed::text::blob_thumb_url;
use crate::feed::{borrow, moderation};
use crate::resources::auth::ProfileRes;
use crate::xrpc::{APPVIEW, XrpcError, graph, now_ms, pool, query, split_at_uri};

pub const POST: &str = "app.bsky.feed.post";
const MAX_ROUNDS: usize = 4;

/// What an entry shows.
#[derive(Debug, Clone, PartialEq)]
pub enum SubjectView {
	/// A Bluesky post (`app.bsky.feed.defs#postView`).
	Post(Value),
	/// A record of another app, as a Feed card.
	Record(CardView),
	Link {
		uri: String,
		title: Option<String>,
		description: Option<String>,
		site_name: Option<String>,
		thumb: Option<String>,
	},
}

/// An entry hidden by a review, shown to the owner and editors so they can restore it.
#[derive(Debug, Clone, PartialEq)]
pub struct Hidden {
	pub item: RawRecord,
	pub collector: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadedPage {
	pub uri: String,
	pub cid: String,
	/// The page record as read.
	pub value: Value,
	pub page: Page,
	/// The layout shown (`list` | `timeline` | `qa` | `board`), see [`layout_of`].
	pub layout: &'static str,
	pub gathered: Gathered,
	pub assembly: PageAssembly,
	/// Subject key → what it shows.
	pub subjects: HashMap<String, SubjectView>,
	/// Owner, editors and collectors.
	pub profiles: HashMap<String, ProfileRes>,
	/// Owner and editors only: entries hidden by reviews.
	pub hidden: Vec<Hidden>,
	/// The owner does not want to be shown to signed-out viewers.
	pub owner_hidden: bool,
	/// Only the `latest` most recently collected entries were hydrated.
	pub latest: Option<Vec<PageEntry>>,
	/// What hydrating found: subjects this viewer must not see, and the
	/// subjects' own times (see [`LoadedPage::relayout`]).
	hidden_subjects: BTreeSet<String>,
	subject_times: HashMap<String, String>,
}

impl LoadedPage {
	pub fn owner(&self) -> &str {
		&self.assembly.owner
	}

	/// The owner or a current editor.
	pub fn is_curator(&self, did: &str) -> bool {
		!did.is_empty()
			&& (did == self.assembly.owner || self.assembly.editors.iter().any(|e| e == did))
	}

	pub fn rkey(&self) -> &str {
		self.uri.rsplit('/').next().unwrap_or_default()
	}

	/// The page in another layout, sort or grouping, without reading
	/// anything again: these change the order, not which entries show, so
	/// what hydrating found still holds. `None` for an Updates page (only
	/// its latest entries were hydrated).
	pub fn relayout(
		&self,
		view: Option<ViewPrefs>,
		layout: Option<&str>,
	) -> Option<Result<LoadedPage, XrpcError>> {
		self.latest.is_none().then(|| {
			let layout = layout_of(&self.page, layout);
			let view = layout_view(layout, view);
			let assembly = assemble(
				&self.gathered,
				view,
				&self.hidden_subjects,
				&self.subject_times,
				now_ms(),
			)?;
			Ok(LoadedPage { layout, assembly, ..self.clone() })
		})
	}
}

/// Assembles `gathered` (core) with what this viewer must not see and the
/// subjects' times.
fn assemble(
	gathered: &Gathered,
	view: Option<ViewPrefs>,
	hidden: &BTreeSet<String>,
	times: &HashMap<String, String>,
	now: i64,
) -> Result<PageAssembly, XrpcError> {
	let mut subject_times: Vec<SubjectTime> =
		times.iter().map(|(s, t)| SubjectTime { subject: s.clone(), time: t.clone() }).collect();
	subject_times.sort_by(|a, b| a.subject.cmp(&b.subject));
	page_assemble(&PageAssembleRequest {
		page: gathered.page.clone(),
		items: gathered.items.clone(),
		reviews: gathered.reviews.clone(),
		view,
		subject_times,
		hidden: hidden.iter().cloned().collect(),
		now_ms: now,
	})
	.map_err(|e| XrpcError::local("InvalidPage", e.0))
}

#[derive(Deserialize)]
struct PostsOut {
	posts: Vec<Value>,
}

/// Posts by URI (public AppView, batches of 25); missing ones are gone.
async fn posts(uris: &[String]) -> Result<HashMap<String, Value>, XrpcError> {
	let batches: Vec<Vec<String>> = uris.chunks(25).map(<[String]>::to_vec).collect();
	let out = pool(batches, 4, |b| async move {
		let params: Vec<(&str, &str)> = b.iter().map(|u| ("uris", u.as_str())).collect();
		query::<PostsOut, _>(APPVIEW, "app.bsky.feed.getPosts", &params).await
	})
	.await;
	let mut map = HashMap::new();
	for r in out {
		for p in r?.posts {
			if let Some(u) = p.get("uri").and_then(Value::as_str) {
				map.insert(u.to_string(), p);
			}
		}
	}
	Ok(map)
}

fn subject_record_uri(subject: &Value) -> Option<String> {
	subject.get("ref").and_then(|r| r.get("uri")).and_then(Value::as_str).map(str::to_string)
}

/// Whether the directory reads `collection` but none of its apps' filters
/// take this record. Unknown collections are not judged here.
pub fn rejected_by_app(
	dir: &crate::feed::directory::Directory,
	collection: &str,
	value: &Value,
) -> bool {
	dir.find_collection(collection).is_some()
		&& dir.app_for_record(collection, value, None, None, None).is_none()
}

/// The card of a record of another app: the catalog's or the viewer's custom
/// apps, else one borrowed from `repos` (collectors, then the page owner).
async fn record_card(uri: &str, cid: &str, value: Value, repos: &[String]) -> Option<CardView> {
	let (did, collection, rkey) = split_at_uri(uri)?;
	let item = FeedItem {
		uri: uri.to_string(),
		cid: cid.to_string(),
		did: did.to_string(),
		collection: collection.to_string(),
		rkey: rkey.to_string(),
		sort_at: value.get("createdAt").and_then(Value::as_str).unwrap_or_default().to_string(),
		announcement: None,
		value,
	};
	let dir = leptos::prelude::GetUntracked::get_untracked(&crate::feed::state().dir);
	// The directory knows the collection but none of its apps shows this
	// record (a draft, an NSFW flag, spoilers): left out, as in the Feed.
	if rejected_by_app(&dir, collection, &item.value) {
		return None;
	}
	let (app, spec, borrowed) =
		match dir.app_for_record(collection, &item.value, None, Some(rkey), None) {
			Some((a, s)) => (Some(a.clone()), Some(s.clone()), false),
			None => match borrow::borrowed_for(repos, collection, &item.value, rkey).await {
				Some(b) => (Some(b.app), Some(b.spec), true),
				None => (None, None, false),
			},
		};
	// Referenced records the card shows or filters on.
	let refs = match &spec {
		Some(s) if !s.refs().is_empty() => {
			crate::feed::gather::records_by_uri(ref_uris(s, &item.value, did)).await
		}
		_ => HashMap::new(),
	};
	let lookup = RefMap(&refs);
	// A borrowed definition whose reference filters turn the record down is
	// not used (the card guesses, as without it).
	let (app, spec) = match (&spec, borrowed) {
		(Some(s), true) if refs_accept(s, &item.value, did, &lookup) != Some(true) => (None, None),
		_ => (app, spec),
	};
	// The card shows no referenced record the viewer must not see.
	let read: Vec<String> =
		refs.iter().filter(|(_, v)| v.is_some()).map(|(u, _)| u.clone()).collect();
	let hidden =
		if read.is_empty() { Default::default() } else { moderation::hidden_records(&read).await };
	let shown: HashMap<String, Option<Value>> = refs
		.into_iter()
		.map(|(u, v)| {
			let v = if hidden.contains(&u) { None } else { v };
			(u, v)
		})
		.collect();
	let pubs = if needs_publications(&item, spec.as_ref()) {
		crate::feed::gather::publications(did).await
	} else {
		HashMap::new()
	};
	Some(card_view(&item, app.as_ref(), spec.as_ref(), &RefMap(&shown), &pubs))
}

fn link_view(subject: &Value, collector: &str) -> SubjectView {
	let s = |k: &str| {
		subject.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string)
	};
	SubjectView::Link {
		uri: s("uri").unwrap_or_default(),
		title: s("title"),
		description: s("description"),
		site_name: s("siteName"),
		thumb: subject.get("thumb").and_then(|b| blob_thumb_url(collector, b)),
	}
}

/// Loads the page at `uri` for `viewer` (`None`: signed out), laid out as
/// `layout` (the viewer's choice; `None`: the page's). `latest`: only
/// hydrate the most recently collected entries (Updates).
pub async fn load_page(
	uri: &str,
	viewer: Option<&str>,
	view: Option<ViewPrefs>,
	layout: Option<&str>,
	latest: Option<usize>,
) -> Result<LoadedPage, XrpcError> {
	let gathered = gather_page(uri).await?;
	let page: Page = serde_json::from_value(gathered.page.value.clone())
		.map_err(|e| XrpcError::local("InvalidPage", format!("unusable page record: {e}")))?;
	let layout = layout_of(&page, layout);
	let view = layout_view(layout, view);
	let now = now_ms();
	let mut hidden: BTreeSet<String> = BTreeSet::new();
	let mut times: HashMap<String, String> = HashMap::new();
	let mut subjects: HashMap<String, SubjectView> = HashMap::new();
	let mut checked: BTreeSet<String> = BTreeSet::new();
	let mut profiles: HashMap<String, ProfileRes> = HashMap::new();
	let signed_out = viewer.is_none();

	let assemble = |hidden: &BTreeSet<String>, times: &HashMap<String, String>| {
		assemble(&gathered, view.clone(), hidden, times, now)
	};

	let mut assembly = assemble(&hidden, &times)?;
	// Owner, editors, and (signed out) everyone whose visibility matters.
	let mut people: Vec<String> =
		std::iter::once(assembly.owner.clone()).chain(assembly.editors.iter().cloned()).collect();
	people.extend(
		gathered.items.iter().filter_map(|i| split_at_uri(&i.uri).map(|(d, _, _)| d.to_string())),
	);
	people.sort();
	people.dedup();
	profiles.extend(graph::profiles(&people).await);
	let owner_hidden =
		signed_out && profiles.get(&assembly.owner).is_some_and(ProfileRes::no_unauthenticated);
	if signed_out {
		for i in &gathered.items {
			if let Some((d, _, _)) = split_at_uri(&i.uri)
				&& profiles.get(d).is_some_and(ProfileRes::no_unauthenticated)
			{
				hidden.insert(i.uri.clone());
			}
		}
		if !hidden.is_empty() {
			assembly = assemble(&hidden, &times)?;
		}
	}

	for _ in 0..MAX_ROUNDS {
		let shown: Vec<PageEntry> = match latest {
			Some(n) => {
				let mut e = assembly.entries.clone();
				e.sort_by(|a, b| b.collected_at.cmp(&a.collected_at).then(b.uri.cmp(&a.uri)));
				e.truncate(n);
				e
			}
			None => assembly.entries.clone(),
		};
		let todo: Vec<&PageEntry> =
			shown.iter().filter(|e| !checked.contains(&e.subject_key)).collect();
		if todo.is_empty() {
			break;
		}
		let before = hidden.len();
		let mut post_uris = Vec::new();
		let mut record_uris = Vec::new();
		// Whose custom apps a record's card may borrow.
		let mut lenders: HashMap<String, Vec<String>> = HashMap::new();
		for e in &todo {
			checked.insert(e.subject_key.clone());
			match e.subject.get("$type").and_then(Value::as_str) {
				Some("app.atpage.pageItem#linkSubject") => {
					subjects.insert(e.subject_key.clone(), link_view(&e.subject, &e.collector));
				}
				_ => match subject_record_uri(&e.subject) {
					Some(u) if split_at_uri(&u).is_some_and(|(_, c, _)| c == POST) => {
						post_uris.push(u)
					}
					Some(u) => {
						let ds = [
							Some(e.collector.as_str()),
							e.original_collector.as_deref(),
							Some(assembly.owner.as_str()),
						];
						lenders.insert(u.clone(), borrow::borrow_repos(ds.into_iter().flatten()));
						record_uris.push(u)
					}
					None => {
						hidden.insert(e.subject_key.clone());
					}
				},
			}
		}
		let got = posts(&post_uris).await?;
		// Posts carry Bluesky's labels; the viewer's mutes and blocks are read.
		let post_authors: Vec<String> = got
			.values()
			.filter_map(|p| p.get("author")?.get("did")?.as_str().map(str::to_string))
			.collect();
		let muted = moderation::viewer_hidden(&post_authors).await;
		for u in &post_uris {
			match got.get(u) {
				Some(p) if moderation::post_hidden(p, &muted) => {
					hidden.insert(u.clone());
				}
				Some(p) => {
					// The author's account, or the post itself, asked not to be
					// shown to signed-out viewers.
					let signed_in_only = |labels: Option<&Value>| {
						labels.and_then(Value::as_array).is_some_and(|l| {
							l.iter().any(|x| {
								x.get("val").and_then(Value::as_str) == Some("!no-unauthenticated")
									&& x.get("neg").and_then(Value::as_bool) != Some(true)
							})
						})
					};
					let author_hidden = signed_out
						&& (signed_in_only(p.get("author").and_then(|a| a.get("labels")))
							|| signed_in_only(p.get("labels")));
					if author_hidden {
						hidden.insert(u.clone());
						continue;
					}
					if let Some(t) = p.get("indexedAt").and_then(Value::as_str) {
						times.insert(u.clone(), t.to_string());
					}
					subjects.insert(u.clone(), SubjectView::Post(p.clone()));
				}
				None => {
					hidden.insert(u.clone());
				}
			}
		}
		// Signed out: records by accounts that asked not to be shown then.
		if signed_out && !record_uris.is_empty() {
			let mut authors: Vec<String> = record_uris
				.iter()
				.filter_map(|u| split_at_uri(u).map(|(d, _, _)| d.to_string()))
				.filter(|d| !profiles.contains_key(d))
				.collect();
			authors.sort();
			authors.dedup();
			if !authors.is_empty() {
				profiles.extend(graph::profiles(&authors).await);
			}
			record_uris.retain(|u| {
				let hide = split_at_uri(u).is_some_and(|(d, _, _)| {
					profiles.get(d).is_some_and(ProfileRes::no_unauthenticated)
				});
				if hide {
					hidden.insert(u.clone());
				}
				!hide
			});
		}
		// Bluesky's labels and the viewer's mutes and blocks.
		let moderated = moderation::hidden_records(&record_uris).await;
		record_uris.retain(|u| {
			let hide = moderated.contains(u);
			if hide {
				hidden.insert(u.clone());
			}
			!hide
		});
		let records = crate::feed::gather::records_by_uri(record_uris.clone()).await;
		let cids: HashMap<String, String> = gathered
			.items
			.iter()
			.filter_map(|i| {
				let r = i.value.get("subject")?.get("ref")?;
				Some((r.get("uri")?.as_str()?.to_string(), r.get("cid")?.as_str()?.to_string()))
			})
			.collect();
		// Cards built side by side (a card may read its author's publications).
		let jobs: Vec<(String, Option<Value>)> =
			record_uris.iter().map(|u| (u.clone(), records.get(u).cloned().flatten())).collect();
		let cards = pool(jobs, 8, |(u, v)| {
			let cid = cids.get(&u).cloned().unwrap_or_default();
			let repos = lenders.get(&u).cloned().unwrap_or_default();
			async move {
				let Some(v) = v else { return None };
				let created = v.get("createdAt").and_then(Value::as_str).map(str::to_string);
				Some((created, record_card(&u, &cid, v, &repos).await))
			}
		})
		.await;
		for (u, card) in record_uris.iter().zip(cards) {
			match card {
				Some((created, Some(c))) if !(signed_out && c.signed_in_only) => {
					if let Some(t) = created {
						times.insert(u.clone(), t);
					}
					subjects.insert(u.clone(), SubjectView::Record(c));
				}
				// Unreadable, turned down by its app, or not for signed-out viewers.
				_ => {
					hidden.insert(u.clone());
				}
			}
		}
		let times_matter = assembly.view.sort == "subjectTime";
		if hidden.len() == before && !times_matter {
			break;
		}
		assembly = assemble(&hidden, &times)?;
	}

	// Collectors of what is shown (credit goes to the original collector of a copy).
	let more: Vec<String> = assembly
		.entries
		.iter()
		.flat_map(|e| std::iter::once(e.collector.clone()).chain(e.original_collector.clone()))
		.filter(|d| !profiles.contains_key(d))
		.collect();
	if !more.is_empty() {
		profiles.extend(graph::profiles(&more).await);
	}

	let curator =
		viewer.is_some_and(|v| v == assembly.owner || assembly.editors.iter().any(|e| e == v));
	let hidden_entries = if curator && latest.is_none() {
		let by_uri: HashMap<&str, &RawRecord> =
			gathered.items.iter().map(|i| (i.uri.as_str(), i)).collect();
		assembly
			.rejected
			.iter()
			.filter(|r| r.reason == "hidden")
			.filter_map(|r| by_uri.get(r.uri.as_str()))
			.map(|i| Hidden {
				item: (*i).clone(),
				collector: split_at_uri(&i.uri).map(|(d, _, _)| d.to_string()).unwrap_or_default(),
			})
			.collect()
	} else {
		Vec::new()
	};

	let latest_entries = latest.map(|n| {
		let mut e: Vec<PageEntry> = assembly
			.entries
			.iter()
			.filter(|e| subjects.contains_key(&e.subject_key))
			.cloned()
			.collect();
		e.sort_by(|a, b| b.collected_at.cmp(&a.collected_at).then(b.uri.cmp(&a.uri)));
		e.truncate(n);
		e
	});

	Ok(LoadedPage {
		uri: gathered.page.uri.clone(),
		cid: gathered.page.cid.clone(),
		value: gathered.page.value.clone(),
		page,
		layout,
		gathered,
		assembly,
		subjects,
		profiles,
		hidden: hidden_entries,
		owner_hidden,
		latest: latest_entries,
		hidden_subjects: hidden,
		subject_times: times,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::feed::catalog::bundled_catalog;
	use crate::feed::directory::Directory;
	use serde_json::json;

	#[test]
	fn records_their_app_turns_down() {
		let dir = Directory::new(bundled_catalog());
		let review = "social.popfeed.feed.review";
		assert!(rejected_by_app(&dir, review, &json!({"containsSpoilers": true})));
		assert!(!rejected_by_app(&dir, review, &json!({"containsSpoilers": false})));
		assert!(!rejected_by_app(&dir, "com.example.unknown", &json!({})));
	}
}
