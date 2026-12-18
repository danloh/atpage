//! Record fields and referenced records ("lexicon chains"). Pure: the caller reads
//! referenced records and passes them in as a lookup.

use serde_json::Value;

use super::catalog::{CardSpec, CollectionSpec, RefSpec, VisibilitySpec};
pub use crate::core::feed::get_field;

/// Referenced records by URI: `Some(Some(value))` read, `Some(None)` cannot
/// be read, `None` not known yet.
pub trait RefLookup {
	fn lookup(&self, uri: &str) -> Option<Option<Value>>;
}

/// No referenced records known.
pub struct NoRefs;

impl RefLookup for NoRefs {
	fn lookup(&self, _uri: &str) -> Option<Option<Value>> {
		None
	}
}

impl<F: Fn(&str) -> Option<Option<Value>>> RefLookup for F {
	fn lookup(&self, uri: &str) -> Option<Option<Value>> {
		self(uri)
	}
}

/// Whether a value passes record filters (mirrors core's visibility rule).
pub fn passes_filters(rules: &[VisibilitySpec], value: &Value) -> bool {
	rules.iter().all(|vis| match get_field(value, &vis.field) {
		None => vis.public.contains(&vis.default),
		Some(Value::String(s)) => vis.public.contains(s),
		Some(Value::Bool(b)) => vis.public.iter().any(|p| p == if *b { "true" } else { "false" }),
		Some(_) => false,
	})
}

/// `(did, collection, rkey)` of an `at://` URI with a DID authority.
pub fn parse_at_uri(uri: &str) -> Option<(&str, &str, &str)> {
	let (did, col, rkey) = crate::xrpc::split_at_uri(uri)?;
	let did_ok = did.strip_prefix("did:").and_then(|r| r.split_once(':')).is_some_and(|(m, id)| {
		!m.is_empty()
			&& m.bytes().all(|c| c.is_ascii_lowercase())
			&& !id.is_empty()
			&& id.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:%-".contains(&c))
	});
	let col_ok = col.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-');
	let rkey_ok = rkey.len() <= 512
		&& rkey != "."
		&& rkey != ".."
		&& rkey.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:~-".contains(&c));
	(did_ok && col_ok && rkey_ok).then_some((did, col, rkey))
}

/// The URI `r` points at in a record by `did`; `None` when absent or not allowed.
pub fn ref_uri(r: &RefSpec, value: &Value, did: &str) -> Option<String> {
	let raw = match get_field(value, &r.field)? {
		Value::String(s) => s.as_str(),
		Value::Object(o) => o.get("uri")?.as_str()?,
		_ => return None,
	};
	if raw.len() > 8192 {
		return None;
	}
	let (rdid, col, _) = parse_at_uri(raw)?;
	if col != r.collection || (r.same_repo == Some(true) && rdid != did) {
		return None;
	}
	Some(raw.to_string())
}

/// The "open in app" link of a record at `uri` (by `did`) under `spec`:
/// its link template filled from the record's address and those of its
/// references (read from the record; the referenced records need not be known).
pub fn record_link(spec: &CollectionSpec, uri: &str, value: &Value, did: &str) -> Option<String> {
	let template = spec.link.as_deref()?;
	super::catalog::fill_link(template, uri, |name| {
		spec.refs().iter().find(|r| r.name == name).and_then(|r| ref_uri(r, value, did))
	})
}

/// Every URI a record's references point at under `spec`.
pub fn ref_uris(spec: &CollectionSpec, value: &Value, did: &str) -> Vec<String> {
	let mut out: Vec<String> = Vec::new();
	for r in spec.refs() {
		if let Some(u) = ref_uri(r, value, did)
			&& !out.contains(&u)
		{
			out.push(u);
		}
	}
	out
}

pub fn has_ref_filters(spec: &CollectionSpec) -> bool {
	spec.refs().iter().any(|r| r.visibility.as_ref().is_some_and(|v| !v.is_empty()))
}

/// Filter rules a spec applies, its own and its references' (more = more specific).
pub fn filter_count(spec: &CollectionSpec) -> usize {
	spec.visibility().len()
		+ spec.refs().iter().map(|r| r.visibility.as_ref().map_or(0, Vec::len)).sum::<usize>()
}

/// Whether a record passes its references' filters; `None` while a
/// referenced record it depends on is not known yet.
pub fn refs_accept(
	spec: &CollectionSpec,
	value: &Value,
	did: &str,
	refs: &dyn RefLookup,
) -> Option<bool> {
	let mut pending = false;
	for r in spec.refs() {
		let Some(vis) = r.visibility.as_ref().filter(|v| !v.is_empty()) else {
			continue;
		};
		let Some(uri) = ref_uri(r, value, did) else {
			return Some(false);
		};
		match refs.lookup(&uri) {
			None => pending = true,
			Some(None) => return Some(false),
			Some(Some(rec)) => {
				if !passes_filters(vis, &rec) {
					return Some(false);
				}
			}
		}
	}
	if pending { None } else { Some(true) }
}

/// Whether a record passes a spec's filters; with `refs`, also its
/// references' filters (a referenced record not known yet fails).
pub fn accepts_record(
	spec: &CollectionSpec,
	value: &Value,
	did_refs: Option<(&str, &dyn RefLookup)>,
) -> bool {
	if !passes_filters(spec.visibility(), value) {
		return false;
	}
	match did_refs {
		Some((did, refs)) if has_ref_filters(spec) => {
			refs_accept(spec, value, did, refs) == Some(true)
		}
		_ => true,
	}
}

/// A card field's value and the repo it lives in (image blobs are served by
/// that repo's PDS). `@name.path` reads the referenced record.
pub fn card_value(
	spec: Option<&CollectionSpec>,
	value: &Value,
	did: &str,
	path: Option<&str>,
	refs: &dyn RefLookup,
) -> Option<(Value, String)> {
	let path = path?;
	let Some(rest) = path.strip_prefix('@') else {
		return get_field(value, path).map(|v| (v.clone(), did.to_string()));
	};
	let (name, p) = rest.split_once('.')?;
	let r = spec?.refs().iter().find(|r| r.name == name)?;
	let uri = ref_uri(r, value, did)?;
	let rec = refs.lookup(&uri)??;
	let v = get_field(&rec, p)?.clone();
	let rdid = parse_at_uri(&uri)?.0.to_string();
	Some((v, rdid))
}

/// Card fields that read references (`@name.…`), by reference name.
pub fn card_ref_names(card: &CardSpec) -> Vec<String> {
	[&card.title, &card.text, &card.image, &card.image_alt, &card.external_url]
		.into_iter()
		.flatten()
		.filter_map(|p| {
			p.strip_prefix('@').and_then(|r| r.split_once('.')).map(|(n, _)| n.to_string())
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	fn spec() -> CollectionSpec {
		serde_json::from_value(json!({
			"nsid": "com.example.review",
			"time": {},
			"refs": [{"name": "book", "field": "subject", "collection": "com.example.book",
				"visibility": [{"field": "genre", "public": ["fiction"], "default": ""}]}],
			"card": {"title": "@book.title", "text": "text"}
		}))
		.unwrap()
	}

	#[test]
	fn refs_and_card_values() {
		let s = spec();
		let rec = json!({"subject": {"uri": "at://did:plc:b/com.example.book/1", "cid": "x"}, "text": "hi"});
		let lookup = |uri: &str| {
			(uri == "at://did:plc:b/com.example.book/1")
				.then(|| Some(json!({"title": "Dune", "genre": "fiction"})))
		};
		assert_eq!(ref_uris(&s, &rec, "did:plc:a"), vec!["at://did:plc:b/com.example.book/1"]);
		assert_eq!(refs_accept(&s, &rec, "did:plc:a", &lookup), Some(true));
		assert_eq!(refs_accept(&s, &rec, "did:plc:a", &NoRefs), None);
		let (v, did) =
			card_value(Some(&s), &rec, "did:plc:a", s.card.title.as_deref(), &lookup).unwrap();
		assert_eq!((v, did.as_str()), (json!("Dune"), "did:plc:b"));
		let other = json!({"subject": "at://did:plc:b/com.example.other/1"});
		assert_eq!(refs_accept(&s, &other, "did:plc:a", &lookup), Some(false));
	}

	#[test]
	fn filters() {
		let rules = vec![VisibilitySpec {
			field: "nsfw".into(),
			public: vec!["false".into()],
			default: "false".into(),
		}];
		assert!(passes_filters(&rules, &json!({})));
		assert!(passes_filters(&rules, &json!({"nsfw": false})));
		assert!(!passes_filters(&rules, &json!({"nsfw": true})));
		assert!(!passes_filters(&rules, &json!({"nsfw": 1})));
	}
}
