//! Custom apps: atproto apps a user adds to their own Feed, stored as
//! `app.atpage.feedApp` records in their repo (one per app, keyed by a slug),
//! and templates other accounts publish.
//!
//! In the active directory a custom app's id is `custom:<record key>`, so it
//! can never collide with a catalog id.

use serde::Serialize;
use serde_json::{Value, json};

use super::catalog::{AppEntry, CollectionSpec, EntryKind, is_nsid, parse_app_entry};
use crate::core::lexicon::nsid::FEED_APP;
use crate::resources::auth::AuthData;
use crate::xrpc::{self, XrpcError, identity, repo};

pub const CUSTOM_APP_PREFIX: &str = "custom:";
/// Custom apps per account (catalog + custom ids must fit `feedPrefs`' 64).
pub const MAX_CUSTOM_APPS: usize = 20;
/// Collections per custom app (the lexicon's limit).
pub const MAX_CUSTOM_COLLECTIONS: usize = 5;
/// Records read per account.
const MAX_RECORDS: usize = 100;

/// Collections a custom app may not read: Bluesky's own records, atproto
/// internals, chat, and atpage's own records.
const RESERVED_PREFIXES: [&str; 5] =
	["app.bsky.", "chat.bsky.", "com.atproto.", "tools.ozone.", "app.atpage."];

const RECORD_FIELDS: [&str; 7] =
	["$type", "name", "homepage", "description", "collections", "createdAt", "updatedAt"];

pub fn custom_app_id(rkey: &str) -> String {
	format!("{CUSTOM_APP_PREFIX}{rkey}")
}

pub fn is_custom_app_id(id: &str) -> bool {
	id.starts_with(CUSTOM_APP_PREFIX)
}

/// Lowercase letters, digits and inner `-`, at most 48.
pub fn is_custom_key(k: &str) -> bool {
	let b = k.as_bytes();
	!b.is_empty()
		&& b.len() <= 48
		&& b[0] != b'-'
		&& b[b.len() - 1] != b'-'
		&& b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub fn is_reserved_collection(nsid: &str) -> bool {
	RESERVED_PREFIXES.iter().any(|p| nsid.starts_with(p))
}

/// An atproto datetime: RFC 3339 with a time zone, at most 64 characters.
fn is_datetime(v: Option<&Value>) -> bool {
	v.and_then(Value::as_str).is_some_and(|s| {
		s.len() <= 64 && chrono::DateTime::parse_from_rfc3339(s).is_ok() && s.contains('T')
	})
}

/// A custom app from its record; `Err` says why it is unusable.
pub fn parse_custom_app(rkey: &str, value: &Value) -> Result<AppEntry, String> {
	if !is_custom_key(rkey) {
		return Err(format!("record key \"{rkey}\" is not a custom app key"));
	}
	let Some(v) = value.as_object() else {
		return Err("not an object".into());
	};
	if let Some(k) = v.keys().find(|k| !RECORD_FIELDS.contains(&k.as_str())) {
		return Err(format!("unknown field \"{k}\" (made by a newer atpage?)"));
	}
	if let Some(t) = v.get("$type")
		&& t.as_str() != Some(FEED_APP)
	{
		return Err(format!("$type is not {FEED_APP}"));
	}
	if !is_datetime(v.get("createdAt")) {
		return Err("createdAt: expected a datetime".into());
	}
	if v.contains_key("updatedAt") && !is_datetime(v.get("updatedAt")) {
		return Err("updatedAt: expected a datetime".into());
	}
	if v.get("collections")
		.and_then(Value::as_array)
		.is_some_and(|c| c.len() > MAX_CUSTOM_COLLECTIONS)
	{
		return Err(format!("more than {MAX_CUSTOM_COLLECTIONS} collections"));
	}
	let mut entry = json!({
		"id": custom_app_id(rkey),
		"name": v.get("name").cloned().unwrap_or(Value::Null),
		"homepage": v.get("homepage").cloned().unwrap_or(Value::Null),
		"collections": v.get("collections").cloned().unwrap_or(Value::Null),
	});
	if let Some(d) = v.get("description") {
		entry["description"] = d.clone();
	}
	let app = parse_app_entry(&entry, rkey, EntryKind::Custom)?;
	if let Some(c) = app.collections.iter().find(|c| is_reserved_collection(&c.nsid)) {
		return Err(format!("{}: not an app collection the Feed can read", c.nsid));
	}
	Ok(app)
}

/// A custom app record still being written, read for the editor's form:
/// only its shape is checked (known fields, the right JSON types), so an
/// unfinished app can go back to the form. Saving still runs
/// `parse_custom_app`.
pub fn parse_custom_draft(rkey: &str, value: &Value) -> Result<AppEntry, String> {
	if let Ok(app) = parse_custom_app(rkey, value) {
		return Ok(app);
	}
	let Some(v) = value.as_object() else {
		return Err("not an object".into());
	};
	if let Some(k) = v.keys().find(|k| !RECORD_FIELDS.contains(&k.as_str())) {
		return Err(format!("unknown field \"{k}\""));
	}
	let text = |k: &str| match v.get(k) {
		None | Some(Value::Null) => Ok(None),
		Some(Value::String(s)) => Ok(Some(s.clone())),
		Some(_) => Err(format!("{k}: expected text")),
	};
	let collections: Vec<CollectionSpec> = match v.get("collections") {
		None | Some(Value::Null) => Vec::new(),
		Some(c) => serde_json::from_value(c.clone()).map_err(|e| format!("collections: {e}"))?,
	};
	Ok(AppEntry {
		id: custom_app_id(rkey),
		name: text("name")?.unwrap_or_default(),
		homepage: text("homepage")?.unwrap_or_default(),
		description: text("description")?.filter(|d| !d.is_empty()),
		description_i18n: None,
		default_enabled: false,
		collections,
	})
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordBody<'a> {
	#[serde(rename = "$type")]
	kind: &'a str,
	name: &'a str,
	homepage: &'a str,
	#[serde(skip_serializing_if = "Option::is_none")]
	description: Option<&'a str>,
	collections: &'a [CollectionSpec],
	created_at: &'a str,
	#[serde(skip_serializing_if = "Option::is_none")]
	updated_at: Option<&'a str>,
}

/// The record body for an app (custom apps carry no catalog-only fields).
pub fn custom_app_record(app: &AppEntry, created_at: &str, updated_at: Option<&str>) -> Value {
	serde_json::to_value(RecordBody {
		kind: FEED_APP,
		name: &app.name,
		homepage: &app.homepage,
		description: app.description.as_deref().filter(|d| !d.is_empty()),
		collections: &app.collections,
		created_at,
		updated_at,
	})
	.unwrap_or(Value::Null)
}

/// A record key from an app name (`"Pink Sea!"` → `pink-sea`); `""` when
/// nothing usable remains.
pub fn slugify(name: &str) -> String {
	let mut out = String::new();
	let mut dash = false;
	for c in name.to_lowercase().chars() {
		if c.is_ascii_lowercase() || c.is_ascii_digit() {
			if dash && !out.is_empty() {
				out.push('-');
			}
			dash = false;
			out.push(c);
		} else {
			dash = true;
		}
		if out.len() >= 48 {
			break;
		}
	}
	out.truncate(48);
	out.trim_end_matches('-').to_string()
}

/// One `app.atpage.feedApp` record as read.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomAppEntry {
	pub rkey: String,
	pub cid: String,
	pub value: Value,
	/// `Err` when this client cannot show it.
	pub app: Result<AppEntry, String>,
}

impl CustomAppEntry {
	pub fn new(rkey: &str, cid: &str, value: Value) -> Self {
		let app = parse_custom_app(rkey, &value);
		CustomAppEntry { rkey: rkey.into(), cid: cid.into(), value, app }
	}

	pub fn created_at(&self) -> Option<&str> {
		self.value.get("createdAt").and_then(Value::as_str)
	}
}

fn rkey_of(uri: &str) -> &str {
	uri.rsplit('/').next().unwrap_or_default()
}

/// The account's custom app records (sorted by key). The bool says whether
/// the list is complete.
pub async fn list_custom_apps(did: &str) -> Result<(Vec<CustomAppEntry>, bool), XrpcError> {
	let pds = identity::pds_for(did).await?;
	let (records, more) = repo::list_all(&pds, did, FEED_APP, MAX_RECORDS).await?;
	let mut out: Vec<CustomAppEntry> = records
		.into_iter()
		.map(|r| CustomAppEntry::new(rkey_of(&r.uri), &r.cid, r.value))
		.collect();
	out.sort_by(|a, b| a.rkey.cmp(&b.rkey));
	Ok((out, !more))
}

/// Creates a new custom app record; fails if the key is taken.
pub async fn create_custom_app(
	auth: &AuthData,
	rkey: &str,
	app: &AppEntry,
) -> Result<repo::WriteOut, String> {
	let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
	let record = custom_app_record(app, &now, None);
	parse_custom_app(rkey, &record)?;
	repo::create_record(auth, FEED_APP, Some(rkey), &record).await.map_err(|e| {
		if e.message.to_lowercase().contains("already exists") {
			format!("an app with the key \"{rkey}\" already exists")
		} else {
			e.to_string()
		}
	})
}

/// Rewrites a custom app record (swapping on the CID read).
pub async fn update_custom_app(
	auth: &AuthData,
	rkey: &str,
	app: &AppEntry,
	created_at: &str,
	cid: &str,
) -> Result<repo::WriteOut, String> {
	let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
	let record = custom_app_record(app, created_at, Some(&now));
	parse_custom_app(rkey, &record)?;
	repo::put_record(auth, FEED_APP, rkey, &record, Some(cid)).await.map_err(|e| {
		if e.error == "InvalidSwap" {
			"this app was changed elsewhere; reload and edit again".to_string()
		} else {
			e.to_string()
		}
	})
}

pub async fn delete_custom_app(auth: &AuthData, rkey: &str) -> Result<(), XrpcError> {
	repo::delete_record(auth, FEED_APP, rkey).await
}

// ---- Templates published by apps ----

/// A usable `app.atpage.feedApp` record of some repo.
#[derive(Debug, Clone, PartialEq)]
pub struct AppTemplate {
	pub uri: String,
	pub rkey: String,
	pub app: AppEntry,
}

/// Usable templates in a repo (optionally only those reading `nsid`).
pub async fn templates_in(did: &str, nsid: Option<&str>) -> Result<Vec<AppTemplate>, XrpcError> {
	let pds = identity::pds_for(did).await?;
	let (records, _) = repo::list_all(&pds, did, FEED_APP, MAX_RECORDS).await?;
	Ok(records
		.into_iter()
		.filter_map(|r| {
			let rkey = rkey_of(&r.uri).to_string();
			let app = parse_custom_app(&rkey, &r.value).ok()?;
			nsid.is_none_or(|n| app.collections.iter().any(|c| c.nsid == n)).then(|| AppTemplate {
				uri: r.uri.clone(),
				rkey,
				app,
			})
		})
		.collect())
}

/// Templates a user points at: an `at://…/app.atpage.feedApp/<key>` link, or
/// a handle or DID (all of that account's).
pub async fn templates_from_input(input: &str) -> Result<Vec<AppTemplate>, XrpcError> {
	let x = input.trim().trim_start_matches('@');
	if let Some(rest) = x.strip_prefix("at://") {
		let mut parts = rest.split('/');
		let (Some(who), Some(col), Some(rkey), None) =
			(parts.next(), parts.next(), parts.next(), parts.next())
		else {
			return Ok(Vec::new());
		};
		if col != FEED_APP {
			return Ok(Vec::new());
		}
		let did = identity::resolve_actor(who).await?;
		let uri = format!("at://{did}/{FEED_APP}/{rkey}");
		let rec = repo::get_record_by_uri(&uri).await?;
		return Ok(parse_custom_app(rkey, &rec.value)
			.ok()
			.map(|app| vec![AppTemplate { uri, rkey: rkey.to_string(), app }])
			.unwrap_or_default());
	}
	let did = identity::resolve_actor(x).await?;
	templates_in(&did, None).await
}

/// The DNS name holding an NSID's lexicon authority
/// (`com.example.blog.post` → `_lexicon.blog.example.com`).
pub fn lexicon_dns_name(nsid: &str) -> Option<String> {
	if !is_nsid(nsid) {
		return None;
	}
	let mut parts: Vec<&str> = nsid.split('.').collect();
	parts.pop();
	parts.reverse();
	Some(format!("_lexicon.{}", parts.join(".")))
}

/// The DID in `_lexicon` TXT values (`did=did:plc:…`); `None` when none or several differ.
pub fn lexicon_did_from_txt(values: &[String]) -> Option<String> {
	let mut dids: Vec<String> = Vec::new();
	for raw in values {
		// DNS JSON answers quote strings and may split long ones ("a" "b").
		let v: String =
			raw.split('"').filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join("");
		if let Some(did) = v.trim().strip_prefix("did=")
			&& crate::core::lexicon::is_did(did)
			&& !dids.iter().any(|d| d == did)
		{
			dids.push(did.to_string());
		}
	}
	if dids.len() == 1 { dids.pop() } else { None }
}

/// The account holding `nsid`'s lexicon, from DNS over HTTPS (Cloudflare,
/// then Google). Only the app's domain is sent.
pub async fn lexicon_account(nsid: &str) -> Option<String> {
	let name = lexicon_dns_name(nsid)?;
	let urls = [
		format!(
			"https://cloudflare-dns.com/dns-query?name={}&type=TXT",
			super::text::js_encode(&name)
		),
		format!("https://dns.google/resolve?name={}&type=TXT", super::text::js_encode(&name)),
	];
	for url in urls {
		let req = xrpc::client().get(url).header("accept", "application/dns-json");
		let Ok(out) = xrpc::send::<Value>(req).await else { continue };
		let status = out.get("Status").and_then(Value::as_i64).unwrap_or(0);
		if status != 0 && status != 3 {
			continue;
		}
		let txt: Vec<String> = out
			.get("Answer")
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.filter(|a| a.get("type").and_then(Value::as_i64) == Some(16))
			.filter_map(|a| a.get("data").and_then(Value::as_str).map(str::to_string))
			.collect();
		return lexicon_did_from_txt(&txt);
	}
	None
}

/// Templates the app's developer published for `nsid` (in the lexicon account's repo).
pub async fn developer_templates(nsid: &str) -> Vec<AppTemplate> {
	match lexicon_account(nsid).await {
		Some(did) => templates_in(&did, Some(nsid)).await.unwrap_or_default(),
		None => Vec::new(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn record() -> Value {
		json!({
			"$type": "app.atpage.feedApp",
			"name": "Example Blog",
			"homepage": "https://blog.example.com",
			"collections": [{
				"nsid": "com.example.blog.post",
				"time": {"field": "createdAt"},
				"card": {"title": "title", "text": "content", "textFormat": "markdown"},
				"link": "https://blog.example.com/{did}/post/{rkey}"
			}],
			"createdAt": "2026-11-30T00:00:00.000Z"
		})
	}

	#[test]
	fn parses_and_writes_records() {
		let app = parse_custom_app("example-blog", &record()).unwrap();
		assert_eq!(app.id, "custom:example-blog");
		let body = custom_app_record(&app, "2026-11-30T00:00:00.000Z", None);
		assert_eq!(body, record());
	}

	#[test]
	fn rejects_bad_records() {
		assert!(parse_custom_app("-bad", &record()).is_err());
		let mut r = record();
		r["defaultEnabled"] = json!(true);
		assert!(parse_custom_app("x", &r).unwrap_err().contains("unknown field"));
		let mut r = record();
		r["collections"][0]["nsid"] = json!("app.bsky.feed.post");
		assert!(parse_custom_app("x", &r).unwrap_err().contains("not an app collection"));
		let mut r = record();
		r["collections"][0]["announcement"] = json!("postRef");
		assert!(parse_custom_app("x", &r).is_err());
	}

	#[test]
	fn drafts_need_only_their_shape() {
		let draft = json!({"name": "", "homepage": "https://",
			"collections": [{"nsid": "", "card": {}}], "createdAt": "2026-01-01T00:00:00Z"});
		assert!(parse_custom_app("x", &draft).is_err());
		let app = parse_custom_draft("x", &draft).unwrap();
		assert_eq!(app.collections.len(), 1);
		assert_eq!(app.homepage, "https://");
		assert!(parse_custom_draft("x", &json!({"nope": 1})).is_err());
		assert!(parse_custom_draft("x", &json!({"collections": [{"nsid": 3}]})).is_err());
		assert_eq!(
			parse_custom_draft("x", &record()).unwrap(),
			parse_custom_app("x", &record()).unwrap()
		);
	}

	#[test]
	fn slugs_and_dns() {
		assert_eq!(slugify("Pink Sea!"), "pink-sea");
		assert_eq!(slugify("  --  "), "");
		assert_eq!(
			lexicon_dns_name("com.example.blog.post").as_deref(),
			Some("_lexicon.blog.example.com")
		);
		assert_eq!(
			lexicon_did_from_txt(&["\"did=did:plc:abc\"".to_string()]).as_deref(),
			Some("did:plc:abc")
		);
		assert_eq!(lexicon_did_from_txt(&["did=did:plc:a".into(), "did=did:plc:b".into()]), None);
	}
}
