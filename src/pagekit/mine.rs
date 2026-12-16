//! The signed-in account's pages and their updates: pages it owns (`app.atpage.page` in its repo), follows
//! (`app.atpage.pageFollow`) and contributed to (the `page` of its
//! `app.atpage.pageItem` records), all read from its own repo. Pages that
//! list it as an editor show up once it has contributed or followed (finding
//! them earlier needs a backlink index).

use std::sync::Arc;

use serde_json::Value;

use super::load::{LoadedPage, load_page};
use super::writes::follows;
use super::{PAGE, PAGE_ITEM};
use crate::core::feed::RawRecord;
use crate::core::page::PageEntry;
use crate::xrpc::{XrpcError, identity, pool, repo};

/// Contributed-to pages looked up at most.
const MAX_CONTRIBUTED: usize = 50;
/// Pages whose updates are loaded at most.
pub const MAX_UPDATE_PAGES: usize = 50;
/// Latest entries loaded per page.
pub const UPDATES_PER_PAGE: usize = 10;
/// Updates shown at most.
pub const MAX_UPDATES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
	Owner,
	Editor,
	Following,
	Contributor,
}

impl Role {
	pub fn label(self) -> &'static str {
		match self {
			Role::Owner => "Yours",
			Role::Editor => "Editor",
			Role::Following => "Following",
			Role::Contributor => "Contributed",
		}
	}
}

#[derive(Debug, Clone, PartialEq)]
pub struct MyPage {
	pub record: RawRecord,
	pub role: Role,
}

impl MyPage {
	pub fn title(&self) -> String {
		self.record.value.get("title").and_then(Value::as_str).unwrap_or("Untitled").to_string()
	}
}

fn lists_editor(page: &Value, did: &str) -> bool {
	let c = page.get("collaboration");
	matches!(c.and_then(|c| c.get("mode")).and_then(Value::as_str), Some("editors" | "open"))
		&& c.and_then(|c| c.get("editors"))
			.and_then(Value::as_array)
			.is_some_and(|a| a.iter().any(|d| d.as_str() == Some(did)))
}

fn edited_at(r: &RawRecord) -> String {
	let v = &r.value;
	v.get("updatedAt")
		.or(v.get("createdAt"))
		.and_then(Value::as_str)
		.unwrap_or_default()
		.to_string()
}

/// Owned pages (most recently edited first), pages it edits, followed pages,
/// then pages it contributed to.
pub async fn my_pages(did: &str) -> Result<Vec<MyPage>, XrpcError> {
	let pds = identity::pds_for(did).await?;
	let (owned, follows, items) = futures::join!(
		repo::list_all(&pds, did, PAGE, 2000),
		follows(did),
		repo::list_all(&pds, did, PAGE_ITEM, 2000),
	);
	let mut owned: Vec<RawRecord> = owned?
		.0
		.into_iter()
		.map(|r| RawRecord { uri: r.uri, cid: r.cid, value: r.value })
		.collect();
	owned.sort_by_key(|r| std::cmp::Reverse(edited_at(r)));
	let own_prefix = format!("at://{did}/");
	let followed: Vec<String> =
		follows?.into_iter().map(|(s, _)| s).filter(|s| !s.starts_with(&own_prefix)).collect();
	let mut contributed: Vec<String> = Vec::new();
	for i in items.map(|x| x.0).unwrap_or_default() {
		if let Some(p) = i.value.get("page").and_then(Value::as_str)
			&& p.starts_with("at://")
			&& !p.starts_with(&own_prefix)
			&& !contributed.iter().any(|c| c == p)
		{
			contributed.push(p.to_string());
			if contributed.len() >= MAX_CONTRIBUTED {
				break;
			}
		}
	}
	let mut wanted = followed.clone();
	for c in &contributed {
		if !wanted.contains(c) {
			wanted.push(c.clone());
		}
	}
	let read =
		pool(wanted.clone(), 4, |u| async move { repo::get_record_by_uri(&u).await.ok() }).await;
	// Deleted pages (and follows of them) drop out.
	let found: Vec<RawRecord> = read
		.into_iter()
		.flatten()
		.map(|r| RawRecord { uri: r.uri, cid: r.cid, value: r.value })
		.collect();
	let get = |u: &str| found.iter().find(|r| r.uri == u).cloned();
	let mut out: Vec<MyPage> =
		owned.into_iter().map(|record| MyPage { record, role: Role::Owner }).collect();
	for r in found.iter().filter(|r| lists_editor(&r.value, did)) {
		out.push(MyPage { record: r.clone(), role: Role::Editor });
	}
	for u in &followed {
		if let Some(r) = get(u).filter(|r| !lists_editor(&r.value, did)) {
			out.push(MyPage { record: r, role: Role::Following });
		}
	}
	for u in contributed.iter().filter(|u| !followed.contains(u)) {
		if let Some(r) = get(u).filter(|r| !lists_editor(&r.value, did)) {
			out.push(MyPage { record: r, role: Role::Contributor });
		}
	}
	Ok(out)
}

/// One update: an entry of a page.
#[derive(Debug, Clone)]
pub struct Update {
	pub page: Arc<LoadedPage>,
	pub entry: PageEntry,
}

/// The pages whose updates are shown: owned, edited, followed (not those only contributed to).
pub fn update_sources(pages: &[MyPage]) -> Vec<String> {
	let mut v: Vec<&MyPage> = pages.iter().filter(|p| p.role != Role::Contributor).collect();
	v.sort_by_key(|p| p.role);
	v.into_iter().map(|p| p.record.uri.clone()).take(MAX_UPDATE_PAGES).collect()
}

/// The latest entries of `pages`, newest collected first.
pub async fn updates(viewer: &str, pages: &[String]) -> Vec<Update> {
	let loaded = pool(pages.to_vec(), 4, |u| async move {
		load_page(&u, Some(viewer), None, None, Some(UPDATES_PER_PAGE)).await.ok()
	})
	.await;
	let mut out: Vec<Update> = loaded
		.into_iter()
		.flatten()
		.map(Arc::new)
		.flat_map(|p| {
			p.latest
				.clone()
				.unwrap_or_default()
				.into_iter()
				.map(move |entry| Update { page: p.clone(), entry })
		})
		.collect();
	out.sort_by(|a, b| {
		b.entry.collected_at.cmp(&a.entry.collected_at).then(b.entry.uri.cmp(&a.entry.uri))
	});
	out.truncate(MAX_UPDATES);
	out
}
