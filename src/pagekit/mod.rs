//! Pages: curated topic pages built from public records in several repos
//! (`app.atpage.page`, `pageItem`, `pageReview`, `pageFollow`), shared with
//! atpage.app. Ported from atpage-app (`docs/pages.md`,
//! `atp-data-web/src/page.ts`, `social-core/src/ext/page/*`). This client
//! supports the `closed` and `editors` collaboration modes; `open` pages are
//! shown like `editors` pages (suggestions are not read).
//!
//! - `gather`: the records a page is assembled from;
//! - `load`: gather → assemble (vendored `core::page`) → hydrate subjects;
//! - `writes`: page, entry, review and follow records;
//! - `positions`: manual order keys;
//! - `resolve`: what a user pastes into "Add entry";
//! - `mine`: the account's pages and their updates.

pub mod gather;
pub mod load;
pub mod mine;
pub mod positions;
pub mod resolve;
pub mod writes;

use std::cell::Cell;

pub use crate::core::lexicon::nsid::{PAGE, PAGE_FOLLOW, PAGE_ITEM, PAGE_REVIEW};
use crate::core::lexicon::is_did;

// ---- Page links ----

/// `(did, rkey)` of a page AT-URI.
pub fn parse_page_uri(uri: &str) -> Option<(String, String)> {
	let rest = uri.strip_prefix("at://")?;
	let mut p = rest.split('/');
	let (did, col, rkey) = (p.next()?, p.next()?, p.next()?);
	(p.next().is_none() && is_did(did) && col == PAGE && !rkey.is_empty())
		.then(|| (did.to_string(), rkey.to_string()))
}

pub fn page_uri(did: &str, rkey: &str) -> String {
	format!("at://{did}/{PAGE}/{rkey}")
}

/// In-app path of a page: `/page/<handle or DID>/<rkey>`.
pub fn page_path(name: &str, rkey: &str) -> String {
	let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b));
	let seg = |s: &str| {
		if s == "." || s == ".." {
			s.replace('.', "%2E")
		} else if plain(s) {
			s.to_string()
		} else {
			crate::feed::text::js_encode(s)
		}
	};
	format!("/page/{}/{}", seg(name), seg(rkey))
}

/// The same page on atpage.app (for sharing).
pub fn page_share_url(name: &str, rkey: &str) -> String {
	format!("https://atpage.app{}", page_path(name, rkey))
}

// ---- Labels ----

/// Label color tokens (lexicon knownValues) and how they render.
pub const LABEL_COLORS: [(&str, &str); 9] = [
	("gray", "#8b8d98"),
	("red", "#e5484d"),
	("orange", "#f76b15"),
	("yellow", "#e2a336"),
	("green", "#30a46c"),
	("teal", "#12a594"),
	("blue", "#0090ff"),
	("purple", "#8e4ec6"),
	("pink", "#d6409f"),
];

/// CSS color of a label color token (unknown → gray).
pub fn label_color(token: Option<&str>) -> &'static str {
	token
		.and_then(|t| LABEL_COLORS.iter().find(|(k, _)| *k == t))
		.map_or(LABEL_COLORS[0].1, |(_, c)| c)
}

fn random_suffix(n: usize) -> String {
	const A: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
	(0..n).map(|_| A[(js_sys::Math::random() * A.len() as f64) as usize % A.len()] as char).collect()
}

/// A fresh label id: the name's slug plus a random suffix (`society-k3x9q2ma`),
/// never one in `taken`, so a deleted label's id is never reused.
pub fn new_label_id(name: &str, taken: &[String]) -> String {
	let mut base = String::new();
	for c in name.to_lowercase().chars() {
		if c.is_ascii_alphanumeric() {
			base.push(c);
		} else if !base.ends_with('-') {
			base.push('-');
		}
	}
	let mut base: String = base.trim_matches('-').chars().take(40).collect();
	base = base.trim_end_matches('-').to_string();
	if base.is_empty() {
		base = "label".into();
	}
	loop {
		let id = format!("{base}-{}", random_suffix(8));
		if !taken.contains(&id) {
			return id;
		}
	}
}

// ---- Tags ----

/// Tags a page record holds (lexicon maxLength).
pub const MAX_PAGE_TAGS: usize = 8;

fn is_tag_punct(c: char) -> bool {
	c.is_ascii_punctuation() || matches!(c, '…' | '。' | '、' | '，' | '！' | '？' | '：' | '；' | '“' | '”' | '‘' | '’')
}

/// Canonical form of a tag: no `#`, lowercase, no whitespace, ≤ 64 characters.
pub fn canonical_tag(tag: &str) -> Option<String> {
	let t = tag.trim_start_matches(['#', '＃']).to_lowercase();
	let ok = !t.is_empty()
		&& t.chars().count() <= 64
		&& !t.chars().any(char::is_whitespace)
		&& t.chars().any(|c| !c.is_ascii_digit() && !is_tag_punct(c));
	ok.then_some(t)
}

/// Every distinct `#tag` in `text`, in order (Bluesky's rule, simplified: a
/// `#` at the start or after whitespace, up to the next whitespace, trailing
/// punctuation dropped, not only digits).
pub fn tags_in_text(text: &str) -> Vec<String> {
	let mut out: Vec<String> = Vec::new();
	let chars: Vec<char> = text.chars().collect();
	let mut i = 0;
	while i < chars.len() {
		let starts = (chars[i] == '#' || chars[i] == '＃') && (i == 0 || chars[i - 1].is_whitespace());
		if !starts {
			i += 1;
			continue;
		}
		let mut j = i + 1;
		while j < chars.len() && !chars[j].is_whitespace() {
			j += 1;
		}
		let raw: String = chars[i + 1..j].iter().collect();
		let raw = raw.trim_end_matches(is_tag_punct);
		if let Some(t) = canonical_tag(raw)
			&& !out.contains(&t)
		{
			out.push(t);
		}
		i = j;
	}
	out
}

/// The `tags` field for a description (absent when none).
pub fn page_tags_field(description: Option<&str>) -> Option<Vec<String>> {
	let tags: Vec<String> = tags_in_text(description.unwrap_or("")).into_iter().take(MAX_PAGE_TAGS).collect();
	(!tags.is_empty()).then_some(tags)
}

/// A page record's tags; records without the field fall back to the description.
pub fn page_tags(value: &serde_json::Value) -> Vec<String> {
	match value.get("tags").and_then(|t| t.as_array()) {
		Some(list) => {
			let mut out: Vec<String> = Vec::new();
			for t in list.iter().filter_map(|t| t.as_str()).filter_map(canonical_tag) {
				if !out.contains(&t) {
					out.push(t);
				}
				if out.len() >= MAX_PAGE_TAGS {
					break;
				}
			}
			out
		}
		None => page_tags_field(value.get("description").and_then(|d| d.as_str())).unwrap_or_default(),
	}
}

// ---- Record keys ----

thread_local! {
	static LAST_TID_US: Cell<i64> = const { Cell::new(0) };
	static CLOCK_ID: Cell<u64> = Cell::new((js_sys::Math::random() * 1024.0) as u64 & 0x3ff);
}

/// A TID from a microsecond timestamp and a 10-bit clock id.
pub fn tid_from(us: i64, clock: u64) -> String {
	const ALPHABET: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";
	let n = ((us as u64 & ((1 << 53) - 1)) << 10) | (clock & 0x3ff);
	(0..13).rev().map(|i| ALPHABET[((n >> (i * 5)) & 31) as usize] as char).collect()
}

/// A new record key (TID), strictly increasing within this tab.
pub fn next_tid() -> String {
	let now = crate::xrpc::now_ms() * 1000;
	let us = LAST_TID_US.with(|l| {
		let us = now.max(l.get() + 1);
		l.set(us);
		us
	});
	tid_from(us, CLOCK_ID.with(Cell::get))
}

/// Now, as the records write it.
pub fn now_iso() -> String {
	chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::core::lexicon::is_tid;

	#[test]
	fn tags() {
		assert_eq!(tags_in_text("About #Rust and #atproto, #rust #123 x#no #ok."), vec!["rust", "atproto", "ok"]);
		assert_eq!(page_tags_field(Some("none")), None);
		let many = (0..10).map(|i| format!("#t{i}")).collect::<Vec<_>>().join(" ");
		assert_eq!(page_tags_field(Some(&many)).unwrap().len(), 8);
		assert_eq!(page_tags(&serde_json::json!({"description": "#A"})), vec!["a"]);
	}

	#[test]
	fn uris_and_paths() {
		let uri = page_uri("did:plc:abc", "3l2aaaaaaaaaa");
		assert_eq!(parse_page_uri(&uri), Some(("did:plc:abc".into(), "3l2aaaaaaaaaa".into())));
		assert_eq!(parse_page_uri("at://did:plc:abc/app.bsky.feed.post/x"), None);
		assert_eq!(page_path("alice.bsky.social", "3l2"), "/page/alice.bsky.social/3l2");
		assert_eq!(page_path("..", "a b"), "/page/%2E%2E/a%20b");
	}

	#[test]
	fn tids_are_valid() {
		let t = tid_from(1_700_000_000_000_000, 5);
		assert!(is_tid(&t), "{t}");
		assert!(tid_from(1_700_000_000_000_001, 0) > tid_from(1_700_000_000_000_000, 1023));
		assert_eq!(label_color(Some("red")), "#e5484d");
		assert_eq!(label_color(Some("constructor")), "#8b8d98");
	}
}
