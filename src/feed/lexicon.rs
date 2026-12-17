//! Suggestions from an app's published lexicon (atproto lexicon resolution:
//! the NSID's authority domain has a `_lexicon` DNS TXT record `did=<DID>`,
//! and that account's repo holds `com.atproto.lexicon.schema/<nsid>`).
//!
//! The schema says which fields exist and what they are (date-times, text,
//! URLs, image blobs, lists, references) even when no records can be
//! sampled; records say which are actually filled. Records win where both
//! speak ([`merge_suggestions`]). Ported from atpage-app's
//! `app-directory/src/lexicon.ts`.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::catalog::CollectionSpec;
use super::check::{Stats, Unsupported, spec_from_stats, support_from_stats};
use crate::xrpc::{identity, repo};

/// String formats that hold identifiers, never text to show.
const MACHINE_FORMATS: [&str; 8] =
	["did", "cid", "handle", "nsid", "tid", "record-key", "language", "at-identifier"];
const TITLE_LIKE: [&str; 5] = ["title", "name", "headline", "subject", "label"];
const MAX_VISITS: usize = 1_000;
const SCHEMA: &str = "com.atproto.lexicon.schema";

#[derive(Debug, Clone, PartialEq)]
pub struct LexiconSuggestion {
	pub spec: CollectionSpec,
	pub unsupported: Option<Unsupported>,
	/// The record key type the lexicon declares (`tid`, `any`, `literal:self`, …).
	pub key: Option<String>,
	/// The record description, if any.
	pub description: Option<String>,
}

struct Walker<'a> {
	nsid: &'a str,
	defs: &'a Map<String, Value>,
	stats: Stats,
	open: bool,
	visits: usize,
	visiting: BTreeSet<String>,
}

impl Walker<'_> {
	fn local_ref_name(&self, r: &str) -> Option<String> {
		r.strip_prefix('#')
			.or_else(|| r.strip_prefix(self.nsid).and_then(|x| x.strip_prefix('#')))
			.map(str::to_string)
	}

	fn visit(&mut self, p: &Value, path: &str, in_array: bool, depth: usize) {
		let Some(p) = p.as_object() else { return };
		self.visits += 1;
		if depth > 6 || self.visits > MAX_VISITS {
			return;
		}
		let leaf = path.trim_end_matches("[]").rsplit('.').next().unwrap_or_default().to_string();
		match p.get("type").and_then(Value::as_str) {
			Some("object") => {
				if let Some(props) = p.get("properties").and_then(Value::as_object) {
					for (k, v) in props {
						if self.visits > MAX_VISITS {
							break;
						}
						let sub = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
						self.visit(v, &sub, in_array, depth + 1);
					}
				}
			}
			Some("ref") => {
				let Some(r) = p.get("ref").and_then(Value::as_str) else { return };
				if r == "com.atproto.repo.strongRef" {
					self.stats.stat(path, in_array).reference = 1;
					return;
				}
				if let Some(name) = self.local_ref_name(r)
					&& !self.visiting.contains(&name)
					&& let Some(def) = self.defs.get(&name)
				{
					self.visiting.insert(name.clone());
					self.visit(def, path, in_array, depth + 1);
					self.visiting.remove(&name);
				}
			}
			Some("array") => {
				if let Some(items) = p.get("items") {
					self.visit(items, &format!("{path}[]"), true, depth + 1);
				}
			}
			Some("blob") => {
				let accept: Vec<&str> = p
					.get("accept")
					.and_then(Value::as_array)
					.map(|a| a.iter().filter_map(Value::as_str).collect())
					.unwrap_or_default();
				if accept.is_empty()
					|| accept.iter().any(|x| x.starts_with("image/") || *x == "*/*")
				{
					self.stats.stat(path, in_array).blob = 1;
				}
			}
			Some("boolean") => {
				self.stats.stat(path, in_array).bools.insert("false".into());
			}
			Some("string") => {
				let format = p.get("format").and_then(Value::as_str);
				match format {
					Some("datetime") => self.stats.stat(path, in_array).datetime = 1,
					Some("uri") => self.stats.stat(path, in_array).url = 1,
					Some("at-uri") => self.stats.stat(path, in_array).reference = 1,
					Some(f) if MACHINE_FORMATS.contains(&f) => {}
					// Tokens and enums (statuses, kinds) are not text to show.
					_ if p.contains_key("knownValues")
						|| p.contains_key("enum")
						|| p.contains_key("const") => {}
					_ => {
						let num = |k: &str| p.get(k).and_then(Value::as_f64);
						let limit =
							num("maxGraphemes").or_else(|| num("maxLength").map(|n| n / 4.0));
						// Short limits read as titles; no limit: by name.
						let chars = if TITLE_LIKE.contains(&leaf.as_str()) {
							limit.unwrap_or(80.0).min(150.0)
						} else {
							limit.unwrap_or(400.0)
						};
						let markdown = p
							.get("description")
							.and_then(Value::as_str)
							.is_some_and(|d| d.to_lowercase().contains("markdown"));
						let s = self.stats.stat(path, in_array);
						s.text = 1;
						s.chars = chars as usize;
						if markdown {
							s.markdown = 1;
						}
					}
				}
			}
			// Content of an open shape: the schema cannot tell what it holds.
			Some("union" | "unknown") => self.open = true,
			// Numbers, bytes, CID links: nothing a card field can use.
			_ => {}
		}
	}
}

/// A spec for `nsid` from its lexicon document, or `None` when the document
/// is not a record lexicon for `nsid`. Local refs (`#def`, `<nsid>#def`) and
/// inline objects are followed; lists are marked as lists, so content only
/// inside lists is reported like it is for records.
pub fn suggest_from_lexicon(nsid: &str, doc: &Value) -> Option<LexiconSuggestion> {
	if doc.get("id").and_then(Value::as_str) != Some(nsid) {
		return None;
	}
	let defs = doc.get("defs")?.as_object()?;
	let main = defs.get("main")?.as_object()?;
	if main.get("type").and_then(Value::as_str) != Some("record") {
		return None;
	}
	let record = main.get("record").filter(|r| r.is_object())?;
	let mut w = Walker {
		nsid,
		defs,
		stats: Stats::default(),
		open: false,
		visits: 0,
		visiting: BTreeSet::new(),
	};
	w.visit(record, "", false, 0);
	let key = main.get("key").and_then(Value::as_str).map(str::to_string);
	let tid_share = if key.as_deref() == Some("tid") { 1.0 } else { 0.0 };
	Some(LexiconSuggestion {
		spec: spec_from_stats(nsid, &w.stats, 1, tid_share),
		// Unions may hold the content: only records can tell then.
		unsupported: if w.open { None } else { support_from_stats(&w.stats, 1, tid_share) },
		key,
		description: main.get("description").and_then(Value::as_str).map(str::to_string),
	})
}

/// Record-based suggestion completed by the lexicon's: card fields and the
/// time field the records left empty are taken from the lexicon (a field
/// seldom filled in the sample may still be the right one).
pub fn merge_suggestions(records: &CollectionSpec, lexicon: &CollectionSpec) -> CollectionSpec {
	let rc = &records.card;
	let lc = &lexicon.card;
	// Do not pair a lexicon title with a record body that is the same field, etc.
	let used: BTreeSet<&String> = [&rc.title, &rc.text, &rc.image, &rc.image_alt, &rc.external_url]
		.into_iter()
		.flatten()
		.collect();
	let pick = |r: &Option<String>, l: &Option<String>| {
		r.clone().or_else(|| l.clone().filter(|v| !used.contains(v)))
	};
	let mut card = rc.clone();
	card.title = pick(&rc.title, &lc.title);
	card.text = pick(&rc.text, &lc.text);
	card.image = pick(&rc.image, &lc.image);
	card.image_alt = pick(&rc.image_alt, &lc.image_alt);
	card.external_url = pick(&rc.external_url, &lc.external_url);
	card.text_format = if rc.text.is_some() {
		rc.text_format.clone().or_else(|| lc.text_format.clone().filter(|_| lc.text == rc.text))
	} else if card.text.is_some() {
		lc.text_format.clone()
	} else {
		None
	};
	CollectionSpec {
		time: if records.time.field.is_some() {
			records.time.clone()
		} else {
			lexicon.time.clone()
		},
		visibility: records.visibility.clone().or_else(|| lexicon.visibility.clone()),
		card,
		..records.clone()
	}
}

/// The lexicon document of `nsid`, published by its authority (DNS
/// `_lexicon` record, then `com.atproto.lexicon.schema/<nsid>` in that repo).
pub async fn fetch_lexicon(nsid: &str) -> Option<Value> {
	let did = super::custom::lexicon_account(nsid).await?;
	let pds = identity::pds_for(&did).await.ok()?;
	repo::get_record(&pds, &did, SCHEMA, nsid).await.ok().map(|r| r.value)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn doc() -> Value {
		json!({
			"lexicon": 1,
			"id": "com.example.blog.post",
			"defs": {
				"main": {
					"type": "record",
					"key": "tid",
					"description": "A blog post.",
					"record": {
						"type": "object",
						"properties": {
							"title": {"type": "string", "maxGraphemes": 120},
							"content": {"type": "string", "description": "Markdown body"},
							"cover": {"type": "blob", "accept": ["image/png", "image/jpeg"]},
							"createdAt": {"type": "string", "format": "datetime"},
							"status": {"type": "string", "knownValues": ["draft", "published"]},
							"author": {"type": "string", "format": "did"},
							"meta": {"type": "ref", "ref": "#meta"}
						}
					}
				},
				"meta": {"type": "object", "properties": {"link": {"type": "string", "format": "uri"}}}
			}
		})
	}

	#[test]
	fn suggests_card_fields_from_the_schema() {
		let s = suggest_from_lexicon("com.example.blog.post", &doc()).unwrap();
		assert_eq!(s.key.as_deref(), Some("tid"));
		assert_eq!(s.description.as_deref(), Some("A blog post."));
		assert_eq!(s.spec.time.field.as_deref(), Some("createdAt"));
		assert_eq!(s.spec.card.title.as_deref(), Some("title"));
		assert_eq!(s.spec.card.text.as_deref(), Some("content"));
		assert_eq!(s.spec.card.image.as_deref(), Some("cover"));
		assert!(s.unsupported.is_none());
		assert!(suggest_from_lexicon("com.other.post", &doc()).is_none(), "another NSID");
	}

	#[test]
	fn records_win_over_the_lexicon() {
		let lex = suggest_from_lexicon("com.example.blog.post", &doc()).unwrap().spec;
		let mut rec = CollectionSpec { nsid: "com.example.blog.post".into(), ..Default::default() };
		rec.card.text = Some("title".into());
		let m = merge_suggestions(&rec, &lex);
		assert_eq!(m.card.text.as_deref(), Some("title"));
		// The lexicon's title is the records' text field: not paired with it.
		assert_eq!(m.card.title, None);
		assert_eq!(m.card.image.as_deref(), Some("cover"));
		assert_eq!(m.time.field.as_deref(), Some("createdAt"));
	}
}
