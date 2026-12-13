//! What a user pastes into "Add entry" (port of `resolveSubject.ts`): an
//! `at://` URI (any record), a bsky.app (or atpage.app) link to a post, feed,
//! list or starter pack (a record), or any other web link, with a preview
//! snapshot from Bluesky's card service (the image is uploaded to the
//! collector's PDS when the entry is added).

use serde::Deserialize;
use serde_json::{Value, json};

use super::writes::{StrongRef, record_subject};
use crate::core::page::canonical_url;
use crate::resources::auth::AuthData;
use crate::xrpc::{XrpcError, client, identity, repo};

const CARDYB: &str = "https://cardyb.bsky.app/v1/extract";
/// Largest thumb the lexicon accepts.
const MAX_THUMB: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct LinkDraft {
	pub uri: String,
	pub title: Option<String>,
	pub description: Option<String>,
	pub site_name: Option<String>,
	/// Preview image URL (fetched and uploaded when adding).
	pub image: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Collect {
	Record { r: StrongRef, collection: String },
	Link(LinkDraft),
}

fn invalid(msg: &str) -> XrpcError {
	XrpcError::local("InvalidInput", msg)
}

/// `(actor, collection, rkey)` of a bsky.app / atpage.app record link.
pub fn bsky_record_path(url: &str) -> Option<(String, &'static str, String)> {
	let rest = ["https://bsky.app/", "https://atpage.app/", "https://www.bsky.app/"]
		.iter()
		.find_map(|p| url.strip_prefix(p))?;
	let rest = rest.split(['?', '#']).next()?.trim_end_matches('/');
	let parts: Vec<&str> = rest.split('/').collect();
	let (actor, col, rkey) = match parts.as_slice() {
		["profile", a, "post", k] => (a, "app.bsky.feed.post", k),
		["profile", a, "feed", k] => (a, "app.bsky.feed.generator", k),
		["profile", a, "lists", k] => (a, "app.bsky.graph.list", k),
		["starter-pack", a, k] | ["start", a, k] => (a, "app.bsky.graph.starterpack", k),
		_ => return None,
	};
	(!actor.is_empty() && !rkey.is_empty()).then(|| (actor.to_string(), col, rkey.to_string()))
}

async fn record_ref(actor: &str, collection: &str, rkey: &str) -> Result<Collect, XrpcError> {
	let did = identity::resolve_actor(actor).await?;
	let r = repo::get_record_by_uri(&format!("at://{did}/{collection}/{rkey}")).await.map_err(|e| {
		if e.is_not_found() { invalid("That record was not found.") } else { e }
	})?;
	Ok(Collect::Record { r: StrongRef { uri: r.uri, cid: r.cid }, collection: collection.to_string() })
}

#[derive(Deserialize)]
struct CardOut {
	#[serde(default)]
	error: String,
	#[serde(default)]
	title: String,
	#[serde(default)]
	description: String,
	#[serde(default)]
	image: String,
}

/// A link preview from the card service: `(title, description, image)`.
pub async fn link_meta(url: &str) -> Result<(String, String, String), XrpcError> {
	let c = crate::xrpc::send::<CardOut>(client().get(CARDYB).query(&[("url", url)])).await?;
	if !c.error.is_empty() {
		return Err(XrpcError::local("LinkPreview", c.error));
	}
	Ok((c.title, c.description, c.image))
}

fn opt(s: String) -> Option<String> {
	let t = s.trim();
	(!t.is_empty()).then(|| t.to_string())
}

/// Resolves pasted input into something to collect.
pub async fn resolve_input(input: &str) -> Result<Collect, XrpcError> {
	let mut s = input.trim().to_string();
	if s.is_empty() {
		return Err(invalid("Paste a link or an at:// URI."));
	}
	if let Some(rest) = s.strip_prefix("at://") {
		let parts: Vec<&str> = rest.split('/').collect();
		let [authority, collection, rkey] = parts.as_slice() else {
			return Err(invalid("An at:// URI names one record: at://<account>/<collection>/<key>."));
		};
		return record_ref(authority, collection, rkey).await;
	}
	if !s.starts_with("http://") && !s.starts_with("https://") {
		let host_like = s.split('/').next().is_some_and(|h| h.contains('.') && !h.contains(' '));
		if !host_like {
			return Err(invalid("Paste a link or an at:// URI."));
		}
		s = format!("https://{s}");
	}
	if let Some((actor, col, rkey)) = bsky_record_path(&s) {
		return record_ref(&actor, col, &rkey).await;
	}
	if canonical_url(&s).is_none() || s.len() > 2000 {
		return Err(invalid("That link cannot be collected."));
	}
	// The preview is a convenience: without it the link is collected bare.
	let card = crate::xrpc::send::<CardOut>(client().get(CARDYB).query(&[("url", s.as_str())])).await.ok();
	let host = crate::feed::text::host_of(&s);
	Ok(Collect::Link(match card.filter(|c| c.error.is_empty()) {
		Some(c) => LinkDraft {
			uri: s,
			title: opt(c.title),
			description: opt(c.description),
			site_name: host,
			image: opt(c.image).filter(|u| u.starts_with("https://")),
		},
		None => LinkDraft { uri: s, title: None, description: None, site_name: host, image: None },
	}))
}

fn cut(s: &str, max: usize) -> String {
	s.chars().take(max).collect()
}

/// Fetches a preview image and uploads it to the collector's PDS (PNG, JPEG
/// or WebP, at most 1 MB); `None` when that fails (the entry goes without).
async fn upload_thumb(auth: &AuthData, url: &str) -> Option<Value> {
	let resp = client().get(url).send().await.ok()?;
	let mime = resp
		.headers()
		.get("content-type")
		.and_then(|v| v.to_str().ok())
		.map(|m| m.split(';').next().unwrap_or_default().trim().to_string())?;
	if !["image/png", "image/jpeg", "image/webp"].contains(&mime.as_str()) {
		return None;
	}
	let bytes = resp.bytes().await.ok()?;
	if bytes.len() > MAX_THUMB {
		return None;
	}
	repo::upload_blob(auth, bytes.to_vec(), &mime).await.ok()
}

/// The `subject` of an entry for `c` (uploads a link's preview image).
pub async fn subject_value(auth: &AuthData, c: &Collect) -> Value {
	match c {
		Collect::Record { r, .. } => record_subject(r),
		Collect::Link(l) => {
			let mut v = json!({"$type": "app.atpage.pageItem#linkSubject", "uri": l.uri});
			let o = v.as_object_mut().expect("object");
			if let Some(t) = &l.title {
				o.insert("title".into(), json!(cut(t, 300)));
			}
			if let Some(d) = &l.description {
				o.insert("description".into(), json!(cut(d, 1000)));
			}
			if let Some(s) = &l.site_name {
				o.insert("siteName".into(), json!(cut(s, 100)));
			}
			if let Some(img) = &l.image
				&& let Some(blob) = upload_thumb(auth, img).await
			{
				o.insert("thumb".into(), blob);
			}
			v
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn bsky_paths() {
		assert_eq!(
			bsky_record_path("https://bsky.app/profile/alice.test/post/3kabc?x=1"),
			Some(("alice.test".into(), "app.bsky.feed.post", "3kabc".into()))
		);
		assert_eq!(
			bsky_record_path("https://atpage.app/starter-pack/did:plc:a/3k"),
			Some(("did:plc:a".into(), "app.bsky.graph.starterpack", "3k".into()))
		);
		assert_eq!(bsky_record_path("https://atpage.app/page/alice.test/3k"), None);
		assert_eq!(bsky_record_path("https://example.com/profile/a/post/b"), None);
	}
}
