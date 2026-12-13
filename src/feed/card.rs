//! What a Feed card shows (pure; port of atpage-app's `AtFeedCard` and
//! `renderers/{bodies,neodb}.tsx`). The body is chosen in this order: a
//! collection with code of its own (Leaflet, standard.site, NeoDB), the
//! generic card from the directory's `card` paths, else a best-effort guess.

use std::collections::HashMap;

use serde_json::Value;

use super::catalog::{AppEntry, CollectionSpec, fill_link};
use super::refs::{RefLookup, card_value, get_field};
use super::text::{
	blob_thumb_url, excerpt, guess_card, host_of, leaflet_image, leaflet_text, markdown_to_plain, neodb_meta,
	neodb_url, safe_http_url, semble_card_url, standard_doc_url, standard_text, text_of,
};
use super::check::SampleRecord;
use crate::core::feed::{FeedItem, FetchedPage, PageInput, RawRecord, SourceInput, page};

const TEXT_MAX: usize = 300;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardView {
	pub uri: String,
	pub cid: String,
	pub did: String,
	pub collection: String,
	/// Sort time (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
	pub time: String,
	pub app_id: Option<String>,
	pub app_name: Option<String>,
	pub title: Option<String>,
	pub text: Option<String>,
	pub image: Option<String>,
	pub image_alt: Option<String>,
	/// Small facts above the text (NeoDB category, status, rating).
	pub meta: Vec<String>,
	pub link: Option<String>,
	/// "Open in {app}" or "Open on {host}".
	pub link_label: Option<String>,
}

/// Referenced records as read (`uri → Some(value)`; `None`: unreadable).
pub struct RefMap<'a>(pub &'a HashMap<String, Option<Value>>);

impl RefLookup for RefMap<'_> {
	fn lookup(&self, uri: &str) -> Option<Option<Value>> {
		self.0.get(uri).cloned()
	}
}

fn str_value(v: Option<(Value, String)>) -> Option<String> {
	v.and_then(|(v, _)| text_of(Some(&v)))
}

/// Link of a standard.site document: `canonicalUrl`, else the author's own
/// publication (`pubs`: their `site.standard.publication` records) + `path`.
pub fn standard_link(item: &FeedItem, pubs: &HashMap<String, Value>) -> Option<String> {
	if let Some(c) = safe_http_url(item.value.get("canonicalUrl")) {
		return Some(c);
	}
	let site = item.value.get("site")?.as_str()?;
	let rest = site.strip_prefix("at://")?;
	let mut parts = rest.split('/');
	if parts.next()? != item.did || parts.next()? != "site.standard.publication" {
		return None;
	}
	let publication = pubs.get(site)?;
	standard_doc_url(publication.get("url"), item.value.get("path"))
}

/// Whether the card needs the author's publications for its link.
pub fn needs_publications(item: &FeedItem, spec: Option<&CollectionSpec>) -> bool {
	item.collection == "site.standard.document" && spec.is_none_or(|s| s.link.is_none())
}

/// Builds a card. `app`/`spec`: the directory entry the record belongs to.
pub fn card_view(
	item: &FeedItem,
	app: Option<&AppEntry>,
	spec: Option<&CollectionSpec>,
	refs: &dyn RefLookup,
	pubs: &HashMap<String, Value>,
) -> CardView {
	let v = &item.value;
	let did = &item.did;
	let mut c = CardView {
		uri: item.uri.clone(),
		cid: item.cid.clone(),
		did: did.clone(),
		collection: item.collection.clone(),
		time: item.sort_at.clone(),
		app_id: app.map(|a| a.id.clone()),
		app_name: app.map(|a| a.name.clone()),
		..Default::default()
	};
	let image_of = |blob: Option<(Value, String)>| blob.and_then(|(b, repo)| blob_thumb_url(&repo, &b));

	match item.collection.as_str() {
		"pub.leaflet.document" => {
			c.title = text_of(v.get("title"));
			let text = text_of(v.get("description")).unwrap_or_else(|| leaflet_text(v));
			c.text = Some(excerpt(&text, TEXT_MAX)).filter(|t| !t.is_empty());
			c.image = leaflet_image(v).and_then(|b| blob_thumb_url(did, &b));
		}
		"site.standard.document" => {
			c.title = text_of(v.get("title"));
			c.text = Some(excerpt(&standard_text(v), TEXT_MAX)).filter(|t| !t.is_empty());
			c.image = v
				.get("coverImage")
				.and_then(|b| blob_thumb_url(did, b))
				.or_else(|| leaflet_image(v).and_then(|b| blob_thumb_url(did, &b)));
		}
		"net.neodb.mark" | "net.neodb.review" => {
			let (work, category, status, rating) = neodb_meta(v);
			c.title = text_of(v.get("title")).or(work);
			c.meta.extend(category);
			c.meta.extend(status);
			if let Some((value, max)) = rating {
				c.meta.push(format!("{value}/{max}"));
			}
			let body = text_of(v.get("comment")).or_else(|| text_of(v.get("body")).map(|b| markdown_to_plain(&b)));
			c.text = body.map(|t| excerpt(&t, TEXT_MAX));
		}
		_ => match spec {
			Some(s) => {
				let card = &s.card;
				c.title = str_value(card_value(Some(s), v, did, card.title.as_deref(), refs));
				c.text = str_value(card_value(Some(s), v, did, card.text.as_deref(), refs)).map(|t| {
					let plain = if card.text_format.as_deref() == Some("markdown") { markdown_to_plain(&t) } else { t };
					excerpt(&plain, TEXT_MAX)
				});
				c.image = image_of(card_value(Some(s), v, did, card.image.as_deref(), refs));
				c.image_alt = str_value(card_value(Some(s), v, did, card.image_alt.as_deref(), refs));
			}
			None => {
				let g = guess_card(v);
				c.title = g.title;
				c.text = g.text.map(|t| excerpt(&t, TEXT_MAX));
				c.image = g.image.and_then(|b| blob_thumb_url(did, &b));
			}
		},
	}
	if c.title.is_none() && spec.is_some() {
		c.title = text_of(get_field(v, "title"));
	}

	// The link: the app's template, else code-derived, else the record's shared URL.
	let code_link = match item.collection.as_str() {
		"network.cosmik.card" => semble_card_url(v),
		x if x.starts_with("net.neodb.") => neodb_url(v),
		"site.standard.document" => standard_link(item, pubs),
		_ => None,
	};
	let template = spec.and_then(|s| s.link.as_deref());
	let shared = if template.is_none() && code_link.is_none() {
		spec.and_then(|s| card_value(Some(s), v, did, s.card.external_url.as_deref(), refs))
			.and_then(|(u, _)| safe_http_url(Some(&u)))
			.or_else(|| if spec.is_none() { guess_card(v).url } else { None })
	} else {
		None
	};
	c.link = match template {
		Some(t) => fill_link(t, did, &item.rkey),
		None => code_link.or(shared.clone()),
	};
	if let Some(link) = &c.link {
		let own = shared.is_none()
			&& app.is_some_and(|a| host_of(link).is_some() && host_of(link) == host_of(&a.homepage));
		c.link_label = Some(match (own, app) {
			(true, Some(a)) => format!("Open in {}", a.name),
			_ => format!("Open on {}", host_of(link).unwrap_or_else(|| link.clone())),
		});
	}
	c
}

/// Feed items core makes of sample records under `spec` (newest first, at
/// most `limit`), for the editor's preview.
pub fn preview_items(spec: &CollectionSpec, recs: &[SampleRecord], now_ms: i64, limit: u32) -> Vec<FeedItem> {
	let rule = spec.rule();
	let mut by_did: std::collections::BTreeMap<String, Vec<RawRecord>> = Default::default();
	for r in recs {
		let did = r.uri.split('/').nth(2).unwrap_or_default().to_string();
		by_did.entry(did).or_default().push(RawRecord { uri: r.uri.clone(), cid: String::new(), value: r.value.clone() });
	}
	let input = PageInput {
		collections: vec![rule.clone()],
		now_ms,
		cursor: None,
		limit: limit.clamp(1, 100),
		sources: by_did
			.into_iter()
			.map(|(did, records)| SourceInput {
				did,
				collection: rule.nsid.clone(),
				pages: vec![FetchedPage { cursor: None, next: None, records }],
			})
			.collect(),
	};
	page(&input).map(|o| o.items).unwrap_or_default()
}

/// "3m", "5h", "2d", else the date.
pub fn time_ago(iso: &str, now_ms: i64) -> String {
	let Ok(t) = chrono::DateTime::parse_from_rfc3339(iso) else { return String::new() };
	let secs = (now_ms - t.timestamp_millis()).max(0) / 1000;
	match secs {
		s if s < 60 => "now".into(),
		s if s < 3600 => format!("{}m", s / 60),
		s if s < 86_400 => format!("{}h", s / 3600),
		s if s < 7 * 86_400 => format!("{}d", s / 86_400),
		_ => t.format("%-d %b %Y").to_string(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::feed::catalog::bundled_catalog;
	use crate::feed::refs::NoRefs;
	use serde_json::json;

	fn item(col: &str, value: Value) -> FeedItem {
		FeedItem {
			uri: format!("at://did:plc:a/{col}/3l2aaaaaaaaaa"),
			cid: "c".into(),
			did: "did:plc:a".into(),
			collection: col.into(),
			rkey: "3l2aaaaaaaaaa".into(),
			sort_at: "2026-01-01T00:00:00.000Z".into(),
			announcement: None,
			value,
		}
	}

	#[test]
	fn generic_and_template_link() {
		let cat = bundled_catalog();
		let app = cat.apps.iter().find(|a| a.id == "popfeed").unwrap();
		let spec = &app.collections[0];
		let i = item(&spec.nsid, json!({"title": "Dune", "text": "Great", "createdAt": "2026-01-01T00:00:00Z"}));
		let c = card_view(&i, Some(app), Some(spec), &NoRefs, &HashMap::new());
		assert_eq!(c.title.as_deref(), Some("Dune"));
		assert_eq!(c.text.as_deref(), Some("Great"));
		assert!(c.link.is_some());
		assert_eq!(c.link_label.as_deref(), Some("Open in Popfeed"));
	}

	#[test]
	fn standard_links_need_own_publication() {
		let pub_uri = "at://did:plc:a/site.standard.publication/p";
		let i = item("site.standard.document", json!({"title": "T", "site": pub_uri, "path": "/post"}));
		let pubs = HashMap::from([(pub_uri.to_string(), json!({"url": "https://blog.example"}))]);
		assert_eq!(standard_link(&i, &pubs).as_deref(), Some("https://blog.example/post"));
		let other = item(
			"site.standard.document",
			json!({"site": "at://did:plc:b/site.standard.publication/p", "path": "/post"}),
		);
		assert_eq!(standard_link(&other, &pubs), None);
		let c = card_view(&i, None, None, &NoRefs, &pubs);
		assert_eq!(c.link_label.as_deref(), Some("Open on blog.example"));
	}

	#[test]
	fn fallback_guess() {
		let i = item("x.y.z", json!({"name": "N", "description": "D", "url": "https://e.com/a"}));
		let c = card_view(&i, None, None, &NoRefs, &HashMap::new());
		assert_eq!((c.title.as_deref(), c.text.as_deref()), (Some("N"), Some("D")));
		assert_eq!(c.link.as_deref(), Some("https://e.com/a"));
		assert_eq!(time_ago("2026-01-01T00:00:00.000Z", 1_767_225_600_000 + 7_200_000), "2h");
	}
}
