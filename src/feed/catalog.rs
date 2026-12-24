//! The app directory format (`catalog.json`, `app.atpage.feedApp` records):
//! types and strict validation.
//!
//! Strict on purpose: an entry with a field this client does not know may
//! rely on a feature it lacks, so the whole app entry is skipped instead of
//! being shown wrongly.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::core::feed::{CollectionRule, TimeRule, VisibilityRule};

/// Catalog format this client reads; a higher `format` is ignored entirely.
pub const CATALOG_FORMAT: i64 = 1;
/// `app.atpage.feedPrefs.enabledApps` holds at most 64 ids.
pub const MAX_APPS: usize = 64;
/// References per collection (each costs a record read per distinct target).
pub const MAX_REFS: usize = 2;

/// The catalog compiled into this build.
pub const BUNDLED_CATALOG_JSON: &str = include_str!("catalog.json");

/// Records whose `field` is not one of `public` are never shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibilitySpec {
	pub field: String,
	pub public: Vec<String>,
	pub default: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSpec {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub field: Option<String>,
}

/// How the generic card displays a record (dotted paths, or `@ref.path`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardSpec {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub title: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub text: Option<String>,
	/// `plain` or `markdown`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub text_format: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub image: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub image_alt: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub external_url: Option<String>,
}

/// A record that a record points to (a review's book), read one step only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefSpec {
	pub name: String,
	pub field: String,
	pub collection: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub same_repo: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub visibility: Option<Vec<VisibilitySpec>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionSpec {
	pub nsid: String,
	#[serde(default)]
	pub time: TimeSpec,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub visibility: Option<Vec<VisibilitySpec>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub announcement: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub tid_keys: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub unordered_keys: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub refs: Option<Vec<RefSpec>>,
	#[serde(default)]
	pub card: CardSpec,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub link: Option<String>,
}

impl CollectionSpec {
	pub fn visibility(&self) -> &[VisibilitySpec] {
		self.visibility.as_deref().unwrap_or(&[])
	}

	pub fn refs(&self) -> &[RefSpec] {
		self.refs.as_deref().unwrap_or(&[])
	}

	pub fn tid_keys(&self) -> bool {
		self.tid_keys == Some(true)
	}

	pub fn unordered_keys(&self) -> bool {
		self.unordered_keys == Some(true)
	}

	/// The ordering part, for the core's paging.
	pub fn rule(&self) -> CollectionRule {
		CollectionRule {
			nsid: self.nsid.clone(),
			time: TimeRule { field: self.time.field.clone() },
			visibility: self
				.visibility()
				.iter()
				.map(|v| VisibilityRule {
					field: v.field.clone(),
					public: v.public.clone(),
					default: v.default.clone(),
				})
				.collect(),
			announcement: self.announcement.clone(),
			tid_keys: self.tid_keys(),
			unordered_keys: self.unordered_keys(),
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppEntry {
	pub id: String,
	pub name: String,
	pub homepage: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub description: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub description_i18n: Option<BTreeMap<String, String>>,
	#[serde(default)]
	pub default_enabled: bool,
	pub collections: Vec<CollectionSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
	pub format: i64,
	pub revision: i64,
	pub apps: Vec<AppEntry>,
}

// ---- Syntax checks (the TS regexes, written out) ----

fn all(s: &str, ok: impl Fn(u8) -> bool) -> bool {
	s.bytes().all(ok)
}

/// `[a-z0-9-]{1,64}`.
pub fn is_app_id(s: &str) -> bool {
	!s.is_empty()
		&& s.len() <= 64
		&& all(s, |b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A domain label of an NSID authority: `[a-z0-9]` at both ends, `-` inside, ≤ 63.
fn is_label(s: &str, first: bool) -> bool {
	let b = s.as_bytes();
	if b.is_empty() || b.len() > 63 {
		return false;
	}
	let edge = |c: u8| c.is_ascii_lowercase() || (!first && c.is_ascii_digit());
	let end = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
	edge(b[0])
		&& end(b[b.len() - 1])
		&& all(s, |c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// NSID syntax: at least two authority labels and a name, ≤ 317 bytes.
pub fn is_nsid(s: &str) -> bool {
	if s.len() > 317 {
		return false;
	}
	let parts: Vec<&str> = s.split('.').collect();
	if parts.len() < 3 {
		return false;
	}
	let (name, auth) = parts.split_last().expect("3 parts");
	let nb = name.as_bytes();
	auth.iter().enumerate().all(|(i, l)| is_label(l, i == 0))
		&& !nb.is_empty()
		&& nb.len() <= 63
		&& nb[0].is_ascii_alphabetic()
		&& all(name, |c| c.is_ascii_alphanumeric())
}

/// Dotted field path: segments of `[A-Za-z0-9$_-]+`.
pub fn is_path(s: &str) -> bool {
	!s.is_empty()
		&& s.split('.').all(|seg| {
			!seg.is_empty() && all(seg, |c| c.is_ascii_alphanumeric() || b"$_-".contains(&c))
		})
}

/// `[a-z][a-zA-Z0-9]{0,31}`.
pub fn is_ref_name(s: &str) -> bool {
	let b = s.as_bytes();
	!b.is_empty()
		&& b.len() <= 32
		&& b[0].is_ascii_lowercase()
		&& all(s, |c| c.is_ascii_alphanumeric())
}

fn is_ctrl(c: char) -> bool {
	(c as u32) < 0x20 || c as u32 == 0x7f
}

/// An https URL without userinfo, whitespace or control characters.
pub fn is_https_url(s: &str) -> bool {
	if s != s.trim() || s.chars().any(is_ctrl) {
		return false;
	}
	match url::Url::parse(s) {
		Ok(u) => {
			u.scheme() == "https"
				&& u.username().is_empty()
				&& u.password().is_none()
				&& u.host().is_some()
		}
		Err(_) => false,
	}
}

/// "Open in app" template: https on a fixed host (`[a-z0-9.-]+`, optional
/// port), a path, and only the `{did}` / `{rkey}` placeholders.
pub fn is_link_template(s: &str) -> bool {
	if !is_https_url(s) {
		return false;
	}
	let Some(rest) = s.strip_prefix("https://") else {
		return false;
	};
	let Some(slash) = rest.find('/') else {
		return false;
	};
	let (hostport, path) = rest.split_at(slash);
	let (host, port) = match hostport.split_once(':') {
		Some((h, p)) => (h, Some(p)),
		None => (hostport, None),
	};
	if host.is_empty()
		|| !all(host, |c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
	{
		return false;
	}
	if let Some(p) = port
		&& (p.is_empty() || p.len() > 5 || !all(p, |c| c.is_ascii_digit()))
	{
		return false;
	}
	// Outside placeholders: no braces, whitespace or control characters.
	let mut rest = path;
	loop {
		match rest.find('{') {
			None => {
				break !rest.contains('}')
					&& !rest.chars().any(|c| c.is_whitespace() || is_ctrl(c));
			}
			Some(i) => {
				let (lit, tail) = rest.split_at(i);
				if lit.contains('}') || lit.chars().any(|c| c.is_whitespace() || is_ctrl(c)) {
					return false;
				}
				let Some((p, t)) = link_placeholder(tail) else { return false };
				if LinkPart::parse(p).is_none() {
					return false;
				}
				rest = t;
			}
		}
	}
}

/// What a link placeholder names: a part of the record's own address, or
/// of the address of its reference `name` (`{@name.part}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkPart<'a> {
	pub reference: Option<&'a str>,
	pub part: AddressPart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressPart {
	Did,
	Collection,
	Rkey,
	/// The whole `at://did/collection/rkey`.
	Uri,
}

impl<'a> LinkPart<'a> {
	/// `did`, `collection`, `rkey`, `uri`, or `@name.` before one of them.
	fn parse(p: &'a str) -> Option<Self> {
		let (reference, part) = match p.strip_prefix('@') {
			Some(r) => {
				let (name, part) = r.split_once('.')?;
				if !is_ref_name(name) {
					return None;
				}
				(Some(name), part)
			}
			None => (None, p),
		};
		let part = match part {
			"did" => AddressPart::Did,
			"collection" => AddressPart::Collection,
			"rkey" => AddressPart::Rkey,
			"uri" => AddressPart::Uri,
			_ => return None,
		};
		Some(Self { reference, part })
	}
}

/// The placeholder `s` starts with (`"{did}/x"` → `("did", "/x")`).
fn link_placeholder(s: &str) -> Option<(&str, &str)> {
	let (p, rest) = s.strip_prefix('{')?.split_once('}')?;
	Some((p, rest))
}

/// The references a link template uses (`{@name.…}`).
pub fn link_ref_names(template: &str) -> Vec<&str> {
	let mut out = Vec::new();
	let mut rest = template;
	while let Some(i) = rest.find('{') {
		let Some((p, t)) = link_placeholder(&rest[i..]) else { break };
		if let Some(LinkPart { reference: Some(name), .. }) = LinkPart::parse(p)
			&& !out.contains(&name)
		{
			out.push(name);
		}
		rest = t;
	}
	out
}

/// DID syntax as `fillLink` checks it.
fn is_link_did(s: &str) -> bool {
	let Some(rest) = s.strip_prefix("did:") else {
		return false;
	};
	let Some((method, id)) = rest.split_once(':') else {
		return false;
	};
	!method.is_empty()
		&& all(method, |c| c.is_ascii_lowercase())
		&& !id.is_empty()
		&& all(id, |c| c.is_ascii_alphanumeric() || b"._:%-".contains(&c))
		&& !id.ends_with(':')
		&& !id.ends_with('%')
}

fn is_rkey(s: &str) -> bool {
	!s.is_empty()
		&& s.len() <= 512
		&& s != "."
		&& s != ".."
		&& all(s, |c| c.is_ascii_alphanumeric() || b"._:~-".contains(&c))
}

/// Fills an "open in app" template from the record's address (`own`:
/// `at://did/collection/rkey`) and those of its references (`ref_uri(name)`,
/// read from the record itself). `None` when one is missing or could change
/// the URL's structure.
pub fn fill_link(
	template: &str,
	own: &str,
	ref_uri: impl Fn(&str) -> Option<String>,
) -> Option<String> {
	let address = |uri: &str| -> Option<(String, String, String)> {
		let (did, col, rkey) = crate::xrpc::split_at_uri(uri)?;
		(is_link_did(did) && is_nsid(col) && is_rkey(rkey))
			.then(|| (did.to_string(), col.to_string(), rkey.to_string()))
	};
	let own = address(own)?;
	let mut out = String::with_capacity(template.len() + 64);
	let mut rest = template;
	while let Some(i) = rest.find('{') {
		out.push_str(&rest[..i]);
		let (p, t) = link_placeholder(&rest[i..])?;
		let part = LinkPart::parse(p)?;
		let target = match part.reference {
			None => own.clone(),
			Some(name) => address(&ref_uri(name)?)?,
		};
		let (did, col, rkey) = target;
		match part.part {
			AddressPart::Did => out.push_str(&did),
			AddressPart::Collection => out.push_str(&col),
			AddressPart::Rkey => out.push_str(&rkey),
			AddressPart::Uri => out.push_str(&format!("at://{did}/{col}/{rkey}")),
		}
		rest = t;
	}
	out.push_str(rest);
	Some(out)
}

// ---- Parsing ----

struct Invalid(String);

type R<T> = Result<T, Invalid>;

fn bad<T>(msg: impl Into<String>) -> R<T> {
	Err(Invalid(msg.into()))
}

fn obj<'a>(v: &'a Value, at: &str, allowed: &[&str]) -> R<&'a Map<String, Value>> {
	let Some(o) = v.as_object() else {
		return bad(format!("{at}: expected an object"));
	};
	if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
		return bad(format!("{at}: unknown field \"{k}\""));
	}
	Ok(o)
}

/// Missing, or empty text.
fn is_blank(v: Option<&Value>) -> bool {
	v.is_none_or(|v| v.as_str() == Some(""))
}

fn string(v: Option<&Value>, at: &str, max: usize) -> R<String> {
	match v.and_then(Value::as_str) {
		Some(s) if !s.is_empty() && s.encode_utf16().count() <= max => Ok(s.to_string()),
		_ if is_blank(v) => bad(format!("{at}: required")),
		_ => bad(format!("{at}: expected text of at most {max} characters")),
	}
}

fn path(v: Option<&Value>, at: &str) -> R<String> {
	let s = string(v, at, 256)?;
	if is_path(&s) { Ok(s) } else { bad(format!("{at}: not a field path")) }
}

fn opt_path(v: Option<&Value>, at: &str) -> R<Option<String>> {
	v.map(|_| path(v, at)).transpose()
}

fn opt_bool(v: Option<&Value>, at: &str) -> R<Option<bool>> {
	match v {
		None => Ok(None),
		Some(Value::Bool(b)) => Ok(Some(*b)),
		Some(_) => bad(format!("{at}: expected a boolean")),
	}
}

fn https(v: Option<&Value>, at: &str) -> R<String> {
	let s = string(v, at, 512)?;
	if is_https_url(&s) { Ok(s) } else { bad(format!("{at}: must be an https URL")) }
}

fn visibility_rule(v: &Value, at: &str) -> R<VisibilitySpec> {
	let o = obj(v, at, &["field", "public", "default"])?;
	let public = match o.get("public").and_then(Value::as_array) {
		Some(list)
			if !list.is_empty()
				&& list.len() <= 20
				&& list
					.iter()
					.all(|p| p.as_str().is_some_and(|s| s.encode_utf16().count() <= 256)) =>
		{
			list.iter().filter_map(|p| p.as_str().map(str::to_string)).collect()
		}
		_ => return bad(format!("{at}.public: expected 1–20 strings (<= 256 chars)")),
	};
	let default = match o.get("default").and_then(Value::as_str) {
		Some(s) if s.encode_utf16().count() <= 256 => s.to_string(),
		_ => return bad(format!("{at}.default: expected a string <= 256 chars")),
	};
	Ok(VisibilitySpec { field: path(o.get("field"), &format!("{at}.field"))?, public, default })
}

fn visibility_rules(v: Option<&Value>, at: &str) -> R<Option<Vec<VisibilitySpec>>> {
	let Some(v) = v else { return Ok(None) };
	match v.as_array() {
		Some(list) if !list.is_empty() && list.len() <= 5 => Ok(Some(
			list.iter()
				.enumerate()
				.map(|(i, r)| visibility_rule(r, &format!("{at}[{i}]")))
				.collect::<R<Vec<_>>>()?,
		)),
		_ => bad(format!("{at}: expected 1–5 rules")),
	}
}

fn ref_spec(v: &Value, at: &str) -> R<RefSpec> {
	let o = obj(v, at, &["name", "field", "collection", "sameRepo", "visibility"])?;
	let name = string(o.get("name"), &format!("{at}.name"), 32)?;
	if !is_ref_name(&name) {
		return bad(format!("{at}.name: [a-z][a-zA-Z0-9]{{0,31}}"));
	}
	let collection = string(o.get("collection"), &format!("{at}.collection"), 317)?;
	if !is_nsid(&collection) {
		return bad(format!("{at}.collection: not an NSID"));
	}
	Ok(RefSpec {
		name,
		field: path(o.get("field"), &format!("{at}.field"))?,
		collection,
		same_repo: opt_bool(o.get("sameRepo"), &format!("{at}.sameRepo"))?,
		visibility: visibility_rules(o.get("visibility"), &format!("{at}.visibility"))?,
	})
}

fn refs(v: Option<&Value>, at: &str) -> R<Option<Vec<RefSpec>>> {
	let Some(v) = v else { return Ok(None) };
	let list = match v.as_array() {
		Some(l) if !l.is_empty() && l.len() <= MAX_REFS => l,
		_ => return bad(format!("{at}: expected 1–{MAX_REFS} references")),
	};
	let out = list
		.iter()
		.enumerate()
		.map(|(i, r)| ref_spec(r, &format!("{at}[{i}]")))
		.collect::<R<Vec<_>>>()?;
	let mut names = BTreeSet::new();
	for r in &out {
		if !names.insert(r.name.as_str()) {
			return bad(format!("{at}: names \"{}\" twice", r.name));
		}
	}
	Ok(Some(out))
}

fn card_path(v: Option<&Value>, at: &str, ref_names: &BTreeSet<String>) -> R<Option<String>> {
	if v.is_none() {
		return Ok(None);
	}
	let s = string(v, at, 256)?;
	let Some(rest) = s.strip_prefix('@') else {
		return path(v, at).map(Some);
	};
	let (name, p) = rest.split_once('.').unwrap_or(("", ""));
	if !is_ref_name(name) || !is_path(p) {
		return bad(format!("{at}: not a field path (@ref.path)"));
	}
	if !ref_names.contains(name) {
		return bad(format!("{at}: no reference named \"{name}\""));
	}
	Ok(Some(s))
}

fn card(v: Option<&Value>, at: &str, ref_names: &BTreeSet<String>) -> R<CardSpec> {
	let v = v.unwrap_or(&Value::Null);
	let o = obj(v, at, &["title", "text", "textFormat", "image", "imageAlt", "externalUrl"])?;
	let text_format = match o.get("textFormat") {
		None => None,
		Some(Value::String(s)) if s == "plain" || s == "markdown" => Some(s.clone()),
		Some(_) => return bad(format!("{at}.textFormat: \"plain\" or \"markdown\"")),
	};
	let c = CardSpec {
		title: card_path(o.get("title"), &format!("{at}.title"), ref_names)?,
		text: card_path(o.get("text"), &format!("{at}.text"), ref_names)?,
		text_format,
		image: card_path(o.get("image"), &format!("{at}.image"), ref_names)?,
		image_alt: card_path(o.get("imageAlt"), &format!("{at}.imageAlt"), ref_names)?,
		external_url: card_path(o.get("externalUrl"), &format!("{at}.externalUrl"), ref_names)?,
	};
	if c.title.is_none() && c.text.is_none() && c.image.is_none() {
		return bad(format!("{at}: shows nothing (needs title, text or image)"));
	}
	Ok(c)
}

fn collection(v: &Value, at: &str, extra: &[&str]) -> R<CollectionSpec> {
	let mut allowed =
		vec!["nsid", "time", "visibility", "tidKeys", "unorderedKeys", "refs", "card", "link"];
	allowed.extend_from_slice(extra);
	let o = obj(v, at, &allowed)?;
	let nsid = string(o.get("nsid"), &format!("{at}.nsid"), 317)?;
	if !is_nsid(&nsid) {
		return bad(format!("{at}.nsid: not an NSID"));
	}
	let time_v = o.get("time").unwrap_or(&Value::Null);
	let time = obj(time_v, &format!("{at}.time"), &["field"])?;
	let time = TimeSpec { field: opt_path(time.get("field"), &format!("{at}.time.field"))? };
	let visibility = visibility_rules(o.get("visibility"), &format!("{at}.visibility"))?;
	let ref_list = refs(o.get("refs"), &format!("{at}.refs"))?;
	let link = match o.get("link") {
		None => None,
		Some(_) => {
			let l = https(o.get("link"), &format!("{at}.link"))?;
			if !is_link_template(&l) {
				return bad(format!(
					"{at}.link: fixed https host; placeholders {{did}}, {{collection}}, {{rkey}}, {{uri}}, or {{@name.did}} etc. of a reference"
				));
			}
			let names: BTreeSet<&str> =
				ref_list.iter().flatten().map(|r| r.name.as_str()).collect();
			if let Some(n) = link_ref_names(&l).into_iter().find(|n| !names.contains(n)) {
				return bad(format!("{at}.link: no reference named \"{n}\""));
			}
			Some(l)
		}
	};
	let tid_keys = opt_bool(o.get("tidKeys"), &format!("{at}.tidKeys"))?;
	let unordered_keys = opt_bool(o.get("unorderedKeys"), &format!("{at}.unorderedKeys"))?;
	if tid_keys == Some(true) && unordered_keys == Some(true) {
		return bad(format!("{at}: tidKeys and unorderedKeys exclude each other"));
	}
	if unordered_keys == Some(true) && time.field.is_none() {
		return bad(format!("{at}: unorderedKeys needs a time field"));
	}
	if o.contains_key("notes") {
		string(o.get("notes"), &format!("{at}.notes"), 4000)?;
	}
	let names: BTreeSet<String> = ref_list.iter().flatten().map(|r| r.name.clone()).collect();
	Ok(CollectionSpec {
		nsid,
		time,
		visibility,
		announcement: opt_path(o.get("announcement"), &format!("{at}.announcement"))?,
		tid_keys,
		unordered_keys,
		refs: ref_list,
		card: card(o.get("card"), &format!("{at}.card"), &names)?,
		link,
	})
}

/// Grapheme-ish length (code points; stricter than graphemes) and UTF-8 bytes.
fn lex_text(v: Option<&Value>, at: &str, chars: usize, bytes: usize) -> R<String> {
	match v.and_then(Value::as_str) {
		Some(s) if !s.is_empty() && s.len() <= bytes && s.chars().count() <= chars => {
			Ok(s.to_string())
		}
		_ if is_blank(v) => bad(format!("{at}: required")),
		_ => bad(format!("{at}: expected text of at most {chars} characters")),
	}
}

/// How an app entry is validated: catalog entries, or `app.atpage.feedApp`
/// records (custom ids, lexicon text limits, no catalog-only fields).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
	Catalog,
	Custom,
}

fn app(v: &Value, at: &str, kind: EntryKind) -> R<AppEntry> {
	let o = obj(
		v,
		at,
		&[
			"id",
			"name",
			"homepage",
			"description",
			"descriptionI18n",
			"defaultEnabled",
			"collections",
			"notes",
		],
	)?;
	let id = string(o.get("id"), &format!("{at}.id"), 64)?;
	let id_ok = match kind {
		EntryKind::Catalog => is_app_id(&id),
		EntryKind::Custom => id
			.strip_prefix(super::custom::CUSTOM_APP_PREFIX)
			.is_some_and(super::custom::is_custom_key),
	};
	if !id_ok {
		return bad(format!("{at}.id: not a valid app id"));
	}
	let list = match o.get("collections").and_then(Value::as_array) {
		Some(l) if !l.is_empty() => l,
		_ => return bad(format!("{at}.collections: expected a non-empty list")),
	};
	let extra: &[&str] = if kind == EntryKind::Catalog { &["announcement", "notes"] } else { &[] };
	let collections = list
		.iter()
		.enumerate()
		.map(|(i, c)| collection(c, &format!("{at}.collections[{i}]"), extra))
		.collect::<R<Vec<_>>>()?;
	let mut nsids = BTreeSet::new();
	for c in &collections {
		if !nsids.insert(c.nsid.as_str()) {
			return bad(format!("{at}: lists {} twice", c.nsid));
		}
	}
	if o.contains_key("notes") {
		string(o.get("notes"), &format!("{at}.notes"), 4000)?;
	}
	let description_i18n = match o.get("descriptionI18n") {
		None => None,
		Some(Value::Object(m)) => Some(
			m.iter()
				.map(|(k, v)| {
					Ok((k.clone(), string(Some(v), &format!("{at}.descriptionI18n.{k}"), 300)?))
				})
				.collect::<R<BTreeMap<_, _>>>()?,
		),
		Some(_) => return bad(format!("{at}.descriptionI18n: expected an object")),
	};
	let lexicon = kind == EntryKind::Custom;
	Ok(AppEntry {
		id,
		name: if lexicon {
			lex_text(o.get("name"), &format!("{at}.name"), 64, 640)?
		} else {
			string(o.get("name"), &format!("{at}.name"), 64)?
		},
		homepage: https(o.get("homepage"), &format!("{at}.homepage"))?,
		description: match o.get("description") {
			None => None,
			Some(_) if lexicon => {
				Some(lex_text(o.get("description"), &format!("{at}.description"), 300, 3000)?)
			}
			Some(_) => Some(string(o.get("description"), &format!("{at}.description"), 300)?),
		},
		description_i18n,
		default_enabled: opt_bool(o.get("defaultEnabled"), &format!("{at}.defaultEnabled"))?
			.unwrap_or(false),
		collections,
	})
}

/// Validates one app entry; `Err` names the first problem.
pub fn parse_app_entry(v: &Value, at: &str, kind: EntryKind) -> Result<AppEntry, String> {
	app(v, at, kind).map_err(|e| e.0)
}

/// Parses catalog JSON. Invalid app entries are skipped (and reported); the
/// catalog is `None` only when the document as a whole cannot be used.
pub fn parse_catalog(json: &Value) -> (Option<Catalog>, Vec<String>) {
	let mut errors = Vec::new();
	let Some(o) = json.as_object() else {
		return (None, vec!["catalog: expected an object".into()]);
	};
	let format = match o.get("format").and_then(Value::as_i64) {
		Some(f) if f >= 1 => f,
		_ => return (None, vec!["format: expected a positive integer".into()]),
	};
	if format > CATALOG_FORMAT {
		return (
			None,
			vec![format!("format {format} is newer than this client ({CATALOG_FORMAT})")],
		);
	}
	let revision = match o.get("revision").and_then(Value::as_i64) {
		Some(r) if r >= 1 => r,
		_ => return (None, vec!["revision: expected a positive integer".into()]),
	};
	let Some(apps) = o.get("apps").and_then(Value::as_array) else {
		return (None, vec!["apps: expected a list".into()]);
	};
	let mut out: Vec<AppEntry> = Vec::new();
	for (i, v) in apps.iter().enumerate() {
		let label = match v.get("id").and_then(Value::as_str) {
			Some(id) => format!("apps[{i}] ({id})"),
			None => format!("apps[{i}]"),
		};
		match app(v, &label, EntryKind::Catalog) {
			Ok(a) if out.iter().any(|x| x.id == a.id) => {
				errors.push(format!("{label}: duplicate id (app skipped)"))
			}
			Ok(_) if out.len() >= MAX_APPS => {
				errors.push(format!("{label}: more than {MAX_APPS} apps (app skipped)"))
			}
			Ok(a) => out.push(a),
			Err(e) => errors.push(format!("{} (app skipped)", e.0)),
		}
	}
	(Some(Catalog { format, revision, apps: out }), errors)
}

/// The catalog compiled into this build.
pub fn bundled_catalog() -> Catalog {
	let json: Value = serde_json::from_str(BUNDLED_CATALOG_JSON).unwrap_or(Value::Null);
	parse_catalog(&json).0.unwrap_or(Catalog { format: 1, revision: 1, apps: Vec::new() })
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	#[test]
	fn bundled_catalog_parses_cleanly() {
		let json: Value = serde_json::from_str(BUNDLED_CATALOG_JSON).unwrap();
		let (cat, errors) = parse_catalog(&json);
		assert!(errors.is_empty(), "{errors:?}");
		let cat = cat.unwrap();
		assert!(cat.apps.iter().any(|a| a.id == "leaflet"));
		assert!(cat.apps.iter().any(|a| a.id == "pinksea"));
	}

	#[test]
	fn nsids() {
		assert!(is_nsid("com.shinolabs.pinksea.oekaki"));
		assert!(is_nsid("site.standard.document"));
		assert!(is_nsid("a.b.c"));
		assert!(!is_nsid("a.b"));
		assert!(!is_nsid("1a.b.c"));
		assert!(!is_nsid("a.b-.c"));
		assert!(!is_nsid("a.b.1c"));
		assert!(!is_nsid("A.b.c"));
	}

	#[test]
	fn link_templates() {
		assert!(is_link_template("https://pinksea.art/{did}/oekaki/{rkey}"));
		assert!(is_link_template(
			"https://popfeed.social/review/at://{did}/social.popfeed.feed.review/{rkey}"
		));
		assert!(is_link_template("https://books.example/share?id={rkey}&did={did}"));
		assert!(!is_link_template("https://{did}.example/x"));
		assert!(!is_link_template("https://example.com/{handle}"));
		assert!(!is_link_template("http://example.com/{did}"));
		assert!(!is_link_template("https://example.com"));
		assert!(!is_link_template("https://Example.com/x"));
	}

	#[test]
	fn fills_links_safely() {
		let t = "https://pinksea.art/{did}/oekaki/{rkey}";
		let no_refs = |_: &str| None;
		assert_eq!(
			fill_link(t, "at://did:plc:abc/com.example.a.b/3l2aaaaaaaaaa", no_refs).as_deref(),
			Some("https://pinksea.art/did:plc:abc/oekaki/3l2aaaaaaaaaa")
		);
		assert_eq!(fill_link(t, "at://did:plc:abc/com.example.a.b/..", no_refs), None);
		assert_eq!(fill_link(t, "at://did:plc:a/b/com.example.a.b/k", no_refs), None);
	}

	#[test]
	fn links_to_references() {
		let t = "https://popfeed.social/list/{@list.uri}?from={collection}/{rkey}";
		assert!(is_link_template(t));
		assert_eq!(link_ref_names(t), vec!["list"]);
		let list = "at://did:plc:b/social.popfeed.feed.list/3m42";
		let refs = |n: &str| (n == "list").then(|| list.to_string());
		assert_eq!(
			fill_link(t, "at://did:plc:a/social.popfeed.feed.listItem/3m43", refs).as_deref(),
			Some(
				"https://popfeed.social/list/at://did:plc:b/social.popfeed.feed.list/3m42?from=social.popfeed.feed.listItem/3m43"
			)
		);
		let parts = "https://x.example/{@list.did}/{@list.collection}/{@list.rkey}";
		assert_eq!(
			fill_link(parts, "at://did:plc:a/social.popfeed.feed.listItem/3m43", refs).as_deref(),
			Some("https://x.example/did:plc:b/social.popfeed.feed.list/3m42")
		);
		// Unread reference, or one whose address could break the URL: no link.
		assert_eq!(
			fill_link(t, "at://did:plc:a/social.popfeed.feed.listItem/3m43", |_| None),
			None
		);
		let evil = |_: &str| Some("at://did:plc:b/social.popfeed.feed.list/x?y#z".to_string());
		assert_eq!(fill_link(t, "at://did:plc:a/social.popfeed.feed.listItem/3m43", evil), None);
		for bad in [
			"https://x.example/{@List.uri}",
			"https://x.example/{@list}",
			"https://x.example/{@list.name}",
			"https://x.example/{uri",
		] {
			assert!(!is_link_template(bad), "{bad}");
		}
		// A link may only use declared references.
		let app = |link: &str| {
			json!({"id": "x", "name": "X", "homepage": "https://x.example", "collections": [{
				"nsid": "social.popfeed.feed.listItem", "time": {}, "card": {"title": "title"}, "link": link,
				"refs": [{"name": "list", "field": "listUri", "collection": "social.popfeed.feed.list"}]
			}]})
		};
		parse_app_entry(&app(t), "x", EntryKind::Catalog).unwrap_or_else(|e| panic!("{e}"));
		let e = parse_app_entry(&app("https://x.example/{@book.uri}"), "x", EntryKind::Catalog);
		assert!(e.unwrap_err().contains("no reference named \"book\""));
	}

	#[test]
	fn strict_entries() {
		let ok = json!({
			"id": "x", "name": "X", "homepage": "https://x.example",
			"collections": [{"nsid": "com.example.x.post", "time": {}, "card": {"title": "title"}}]
		});
		assert!(parse_app_entry(&ok, "x", EntryKind::Catalog).is_ok());
		let mut unknown = ok.clone();
		unknown["future"] = json!(1);
		assert!(
			parse_app_entry(&unknown, "x", EntryKind::Catalog)
				.unwrap_err()
				.contains("unknown field")
		);
		let mut empty = ok.clone();
		empty["collections"][0]["card"] = json!({});
		assert!(
			parse_app_entry(&empty, "x", EntryKind::Catalog).unwrap_err().contains("shows nothing")
		);
		let mut refcard = ok.clone();
		refcard["collections"][0]["card"] = json!({"title": "@book.title"});
		assert!(
			parse_app_entry(&refcard, "x", EntryKind::Catalog)
				.unwrap_err()
				.contains("no reference")
		);
		refcard["collections"][0]["refs"] =
			json!([{"name": "book", "field": "subject", "collection": "com.example.book.item"}]);
		assert!(parse_app_entry(&refcard, "x", EntryKind::Catalog).is_ok());
	}

	#[test]
	fn rule_round_trip() {
		let cat = bundled_catalog();
		let pinksea = cat.apps.iter().find(|a| a.id == "pinksea").unwrap();
		let rule = pinksea.collections[0].rule();
		assert_eq!(rule.visibility.len(), 2);
		assert_eq!(rule.time.field.as_deref(), Some("createdAt"));
	}
}
