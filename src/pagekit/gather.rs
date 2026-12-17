//! The records a page is assembled from (`closed` and `editors` modes): the page record from the owner's
//! PDS, then the items and reviews pointing at it in the owner's and the
//! editors' repos, each listed newest first (at most 20 pages of 100 per
//! collection, so 2,000 records). Accepted suggestions stored in other repos
//! (open pages) are not read.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{PAGE, PAGE_ITEM, PAGE_REVIEW};
use crate::core::feed::RawRecord;
use crate::core::lexicon::{MAX_PAGE_EDITORS, is_did};
use crate::xrpc::{XrpcError, identity, pool, repo, split_at_uri};

/// `listRecords` pages read per repo and collection.
const MAX_PAGES: usize = 20;
const CONCURRENCY: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Gathered {
	pub page: RawRecord,
	pub items: Vec<RawRecord>,
	pub reviews: Vec<RawRecord>,
	/// The repos read: the owner, then the editors.
	pub repos: Vec<String>,
	/// Editors whose repos could not be read (their records are left out).
	pub unreachable: Vec<String>,
	/// Some repo had more records than were read: older entries may be missing.
	pub truncated: bool,
}

/// The owner, then the editors listed while the mode is `editors` or `open`
/// (DIDs, first 50, deduplicated, sorted).
pub fn repos_of(owner: &str, page: &Value) -> Vec<String> {
	let collab = page.get("collaboration");
	let mode = collab.and_then(|c| c.get("mode")).and_then(Value::as_str);
	let mut editors = BTreeSet::new();
	if matches!(mode, Some("editors" | "open"))
		&& let Some(list) = collab.and_then(|c| c.get("editors")).and_then(Value::as_array)
	{
		for d in list.iter().take(MAX_PAGE_EDITORS).filter_map(Value::as_str) {
			if is_did(d) && d != owner {
				editors.insert(d.to_string());
			}
		}
	}
	std::iter::once(owner.to_string()).chain(editors).collect()
}

fn raw(r: repo::Record) -> RawRecord {
	RawRecord { uri: r.uri, cid: r.cid, value: r.value }
}

/// A repo's records of `collection` that point at `page_uri`; the bool says
/// whether the listing stopped at the cap.
async fn list_for_page(
	did: &str,
	collection: &str,
	page_uri: &str,
) -> Result<(Vec<RawRecord>, bool), XrpcError> {
	let mut pds = identity::pds_for(did).await?;
	let mut moved = false;
	let mut out = Vec::new();
	let mut cursor: Option<String> = None;
	let mut seen = BTreeSet::new();
	for _ in 0..MAX_PAGES {
		let page =
			match repo::list_records(&pds, did, collection, 100, cursor.as_deref(), false).await {
				Ok(p) => p,
				// The account may have moved since its DID was cached.
				Err(e) if !moved && !e.is_transient() => {
					identity::forget(did);
					let fresh = identity::pds_for(did).await?;
					if fresh == pds {
						return Err(e);
					}
					moved = true;
					pds = fresh;
					repo::list_records(&pds, did, collection, 100, cursor.as_deref(), false).await?
				}
				Err(e) => return Err(e),
			};
		out.extend(
			page.records
				.into_iter()
				.filter(|r| r.value.get("page").and_then(Value::as_str) == Some(page_uri))
				.map(raw),
		);
		match page.cursor {
			Some(c) if seen.insert(c.clone()) => cursor = Some(c),
			_ => return Ok((out, false)),
		}
	}
	Ok((out, true))
}

fn sorted_unique(mut v: Vec<RawRecord>) -> Vec<RawRecord> {
	v.sort_by(|a, b| a.uri.cmp(&b.uri));
	v.dedup_by(|a, b| a.uri == b.uri);
	v
}

/// Gathers the page at `page_uri` (`at://did/app.atpage.page/rkey`).
pub async fn gather_page(page_uri: &str) -> Result<Gathered, XrpcError> {
	let (owner, collection, _) = split_at_uri(page_uri)
		.ok_or_else(|| XrpcError::local("InvalidInput", "not a page link"))?;
	if collection != PAGE {
		return Err(XrpcError::local("InvalidInput", "not a page link"));
	}
	// Re-resolves the owner's PDS when the account has moved.
	let page = raw(repo::get_record_by_uri(page_uri).await?);
	let repos = repos_of(owner, &page.value);

	let jobs: Vec<(usize, String, bool)> = repos
		.iter()
		.enumerate()
		.flat_map(|(i, d)| [(i, d.clone(), true), (i, d.clone(), false)])
		.collect();
	let listed = pool(jobs.clone(), CONCURRENCY, |(_, did, items)| async move {
		list_for_page(&did, if items { PAGE_ITEM } else { PAGE_REVIEW }, page_uri).await
	})
	.await;

	let mut out = Gathered {
		page,
		items: Vec::new(),
		reviews: Vec::new(),
		repos: repos.clone(),
		unreachable: Vec::new(),
		truncated: false,
	};
	let mut unreachable = BTreeSet::new();
	for ((i, did, items), res) in jobs.into_iter().zip(listed) {
		match res {
			Ok((records, cut)) => {
				out.truncated |= cut;
				if items { out.items.extend(records) } else { out.reviews.extend(records) }
			}
			// Without the owner's records there is no page to show.
			Err(e) if i == 0 => return Err(e),
			Err(_) => {
				unreachable.insert(did);
			}
		}
	}
	// An unreadable editor contributes nothing (not half of their records).
	let from_unreachable =
		|r: &RawRecord| split_at_uri(&r.uri).is_some_and(|(d, _, _)| unreachable.contains(d));
	out.items.retain(|r| !from_unreachable(r));
	out.reviews.retain(|r| !from_unreachable(r));
	out.items = sorted_unique(out.items);
	out.reviews = sorted_unique(out.reviews);
	out.unreachable = unreachable.into_iter().collect();
	Ok(out)
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	#[test]
	fn repos() {
		let page = json!({"collaboration": {"mode": "editors", "editors": ["did:plc:b", "did:plc:a", "did:plc:o", "x", "did:plc:a"]}});
		assert_eq!(repos_of("did:plc:o", &page), vec!["did:plc:o", "did:plc:a", "did:plc:b"]);
		let closed = json!({"collaboration": {"mode": "closed", "editors": ["did:plc:a"]}});
		assert_eq!(repos_of("did:plc:o", &closed), vec!["did:plc:o"]);
	}
}
