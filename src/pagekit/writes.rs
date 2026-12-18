//! Page record writes with the signed-in account. Every record is checked with
//! core's validation and the lexicon's lengths before it is written; edits use
//! `putRecord` with `swapRecord`, so an edit made elsewhere in the meantime
//! fails instead of being overwritten. Fields the page editor does not edit
//! (date notes, which the timeline edits, languages, fork origin, …) are
//! kept as they are.

use serde_json::{Map, Value, json};

use super::{PAGE, PAGE_FOLLOW, PAGE_ITEM, PAGE_REVIEW, next_tid, now_iso, page_tags_field};
use crate::core::feed::RawRecord;
use crate::core::lexicon::{Page, PageFollow, PageItem, PageReview, Validate};
use crate::core::time::parse_datetime_ms;
use crate::resources::auth::AuthData;
use crate::xrpc::{XrpcError, identity, repo, split_at_uri};

/// Records per `applyWrites` call (the PDS limit).
pub const APPLY_WRITES_MAX: usize = 200;
/// Followed pages read at most.
pub const MAX_FOLLOWED: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrongRef {
	pub uri: String,
	pub cid: String,
}

fn bad(msg: impl Into<String>) -> XrpcError {
	XrpcError::local("InvalidRecord", msg)
}

fn graphemes(s: &str) -> usize {
	s.chars().count()
}

fn check_len(field: &str, v: Option<&str>, max_graphemes: usize) -> Result<(), XrpcError> {
	match v {
		Some(s) if graphemes(s) > max_graphemes || s.len() > max_graphemes * 10 => {
			Err(bad(format!("{field}: at most {max_graphemes} characters")))
		}
		_ => Ok(()),
	}
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
	v.get(k).and_then(Value::as_str)
}

/// Drops empty strings, empty arrays (but `editors`) and nulls.
fn compact(mut m: Map<String, Value>) -> Map<String, Value> {
	m.retain(|k, v| match v {
		Value::Null => false,
		Value::String(s) => !s.is_empty(),
		Value::Array(a) => !a.is_empty() || k == "editors",
		_ => true,
	});
	m
}

// ---- Pages ----

/// The fields the page editor changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageEdit {
	pub title: String,
	pub description: String,
	/// `list` | `timeline` | `qa` | `board`.
	pub layout: String,
	/// `app.atpage.page#pageLabel` objects.
	pub labels: Vec<Value>,
	/// `closed` | `editors` (an `open` page keeps its mode and settings).
	pub mode: String,
	pub editors: Vec<String>,
	/// Default view: group by, sort, direction (empty = default).
	pub group_by: String,
	pub sort: String,
	pub direction: String,
	pub discoverable: bool,
	/// A new cover blob; `None` keeps the current one.
	pub cover: Option<Value>,
	pub remove_cover: bool,
}

impl PageEdit {
	/// The editor's fields of an existing record.
	pub fn from_record(v: &Value) -> Self {
		let collab = v.get("collaboration");
		let view = v.get("view");
		PageEdit {
			title: str_of(v, "title").unwrap_or_default().into(),
			description: str_of(v, "description").unwrap_or_default().into(),
			layout: str_of(v, "layout").unwrap_or("list").into(),
			labels: v.get("labels").and_then(Value::as_array).cloned().unwrap_or_default(),
			mode: collab.and_then(|c| str_of(c, "mode")).unwrap_or("closed").into(),
			editors: collab
				.and_then(|c| c.get("editors"))
				.and_then(Value::as_array)
				.map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
				.unwrap_or_default(),
			group_by: view.and_then(|x| str_of(x, "groupBy")).unwrap_or_default().into(),
			sort: view.and_then(|x| str_of(x, "sort")).unwrap_or_default().into(),
			direction: view.and_then(|x| str_of(x, "direction")).unwrap_or_default().into(),
			discoverable: v.get("discoverable").and_then(Value::as_bool) != Some(false),
			cover: None,
			remove_cover: false,
		}
	}
}

/// The page record for `edit`, on top of `base` (the current record, kept
/// fields and all). `tags` always follows the description.
pub fn page_record(
	base: Option<&Value>,
	edit: &PageEdit,
	created_at: &str,
	updated_at: &str,
) -> Value {
	let mut m: Map<String, Value> = base.and_then(Value::as_object).cloned().unwrap_or_default();
	m.insert("$type".into(), json!(PAGE));
	m.insert("title".into(), json!(edit.title.trim()));
	m.insert("description".into(), json!(edit.description.trim()));
	m.insert("tags".into(), json!(page_tags_field(Some(&edit.description)).unwrap_or_default()));
	m.insert("layout".into(), json!(if edit.layout == "list" { "" } else { edit.layout.as_str() }));
	m.insert("labels".into(), Value::Array(edit.labels.clone()));
	let view = compact(
		[("groupBy", &edit.group_by), ("sort", &edit.sort), ("direction", &edit.direction)]
			.into_iter()
			.map(|(k, v)| (k.to_string(), json!(v)))
			.collect(),
	);
	m.insert("view".into(), if view.is_empty() { Value::Null } else { Value::Object(view) });
	let current = m.get("collaboration").cloned();
	let collab = match edit.mode.as_str() {
		// An open page keeps its settings (this client does not edit them), with the new editors.
		"open" => {
			let mut c = current.and_then(|c| c.as_object().cloned()).unwrap_or_default();
			c.insert("mode".into(), json!("open"));
			c.insert("editors".into(), json!(edit.editors));
			Value::Object(c)
		}
		"editors" => json!({"mode": "editors", "editors": edit.editors}),
		// A closed page is saved without its editor list: a kept list would
		// stay public and grant editing again when the page is reopened.
		_ => Value::Null,
	};
	m.insert("collaboration".into(), collab);
	if edit.discoverable {
		m.remove("discoverable");
	} else {
		m.insert("discoverable".into(), json!(false));
	}
	if edit.remove_cover {
		m.remove("cover");
	} else if let Some(c) = &edit.cover {
		m.insert("cover".into(), c.clone());
	}
	m.insert("createdAt".into(), json!(created_at));
	m.insert("updatedAt".into(), json!(updated_at));
	Value::Object(compact(m))
}

/// Checks a page record before writing.
pub fn check_page(record: &Value, rkey: &str) -> Result<(), XrpcError> {
	let page: Page = serde_json::from_value(record.clone()).map_err(|e| bad(e.to_string()))?;
	page.validate(rkey).map_err(|e| bad(e.0))?;
	check_len("title", Some(&page.title), 300)?;
	check_len("description", page.description.as_deref(), 3000)?;
	for l in &page.labels {
		check_len("label name", Some(&l.name), 64)?;
		check_len("label description", l.description.as_deref(), 300)?;
	}
	if let Some(c) = &page.collaboration
		&& c.editors.len() > crate::core::lexicon::MAX_PAGE_EDITORS
	{
		return Err(bad("at most 50 editors"));
	}
	if let Some(c) = &page.collaboration
		&& let Some(d) = c.editors.iter().find(|d| !crate::core::lexicon::is_did(d))
	{
		return Err(bad(format!("editor {d} is not a DID")));
	}
	Ok(())
}

pub async fn create_page(auth: &AuthData, edit: &PageEdit) -> Result<repo::WriteOut, XrpcError> {
	let rkey = next_tid();
	let now = now_iso();
	let record = page_record(None, edit, &now, &now);
	check_page(&record, &rkey)?;
	repo::create_record(auth, PAGE, Some(&rkey), &record).await
}

/// Rewrites the page; fails if it changed since `swap_cid` was read.
pub async fn update_page(
	auth: &AuthData,
	rkey: &str,
	record: &Value,
	swap_cid: &str,
) -> Result<repo::WriteOut, XrpcError> {
	check_page(record, rkey)?;
	repo::put_record(auth, PAGE, rkey, record, Some(swap_cid)).await
}

/// Saves `edit` over the current record `current` (`uri`, `cid`, value).
pub async fn save_page(
	auth: &AuthData,
	current: &RawRecord,
	edit: &PageEdit,
) -> Result<repo::WriteOut, XrpcError> {
	let rkey = current.uri.rsplit('/').next().unwrap_or_default();
	let created = str_of(&current.value, "createdAt").map(str::to_string).unwrap_or_else(now_iso);
	let record = page_record(Some(&current.value), edit, &created, &now_iso());
	update_page(auth, rkey, &record, &current.cid).await
}

/// Label names typed in an entry form, as the page will hold them: trimmed,
/// at most 64 characters, without blanks or repeats (ignoring case).
pub fn clean_label_names(names: &[String]) -> Vec<String> {
	let mut out: Vec<String> = Vec::new();
	for n in names {
		let n: String = n.trim().chars().take(64).collect();
		if !n.is_empty() && !out.iter().any(|o| o.to_lowercase() == n.to_lowercase()) {
			out.push(n);
		}
	}
	out
}

/// The page record `value` with labels named `names` added: a label the page
/// already has under the same name (ignoring case) is reused. Returns the
/// new value (`None`: nothing to add) and each name's label id, in order.
pub fn with_new_labels(
	value: &Value,
	names: &[String],
	mut new_id: impl FnMut(&str, &[String]) -> String,
) -> Result<(Option<Value>, Vec<String>), XrpcError> {
	let mut labels: Vec<Value> =
		value.get("labels").and_then(Value::as_array).cloned().unwrap_or_default();
	let mut ids = Vec::new();
	let mut added = false;
	for name in clean_label_names(names) {
		let existing = labels.iter().find_map(|l| {
			let n = l.get("name")?.as_str()?;
			(n.trim().to_lowercase() == name.to_lowercase())
				.then(|| l.get("id")?.as_str().map(str::to_string))
				.flatten()
		});
		if let Some(id) = existing {
			ids.push(id);
			continue;
		}
		if labels.len() >= crate::core::lexicon::MAX_PAGE_LABELS {
			return Err(bad(format!(
				"a page has at most {} labels",
				crate::core::lexicon::MAX_PAGE_LABELS
			)));
		}
		let taken: Vec<String> = labels
			.iter()
			.filter_map(|l| l.get("id").and_then(Value::as_str).map(str::to_string))
			.collect();
		let id = new_id(&name, &taken);
		labels.push(json!({"id": id, "name": name}));
		ids.push(id);
		added = true;
	}
	if !added {
		return Ok((None, ids));
	}
	let mut m = value.as_object().cloned().unwrap_or_default();
	m.insert("labels".into(), Value::Array(labels));
	m.insert("updatedAt".into(), json!(now_iso()));
	Ok((Some(Value::Object(m)), ids))
}

/// Adds labels named `names` to the signed-in owner's page (reading it
/// fresh) and returns their ids.
pub async fn add_page_labels(
	auth: &AuthData,
	page_uri: &str,
	names: &[String],
) -> Result<Vec<String>, XrpcError> {
	let current = repo::get_record_by_uri(page_uri).await?;
	let (value, ids) = with_new_labels(&current.value, names, super::new_label_id)?;
	if let Some(v) = value {
		let rkey = page_uri.rsplit('/').next().unwrap_or_default();
		update_page(auth, rkey, &v, &current.cid).await?;
	}
	Ok(ids)
}

/// Date notes a page holds at most (lexicon `dateNotes` maxLength).
pub const MAX_DATE_NOTES: usize = 500;
/// A date note's length (lexicon `dateNote.description` maxGraphemes).
pub const MAX_DATE_NOTE: usize = 3000;

/// The page record `value` with the note on `date` set to `description`
/// (empty removes it). Notes another client wrote malformed or twice for a
/// day would fail validation and block every save, so only well-formed ones
/// stay; the list is sorted by date.
pub fn with_date_note(value: &Value, date: &str, description: &str) -> Result<Value, XrpcError> {
	use super::layout::is_day;
	if !is_day(date) {
		return Err(bad(format!("{date} is not a day")));
	}
	check_len("note", Some(description), MAX_DATE_NOTE)?;
	let mut seen = std::collections::HashSet::from([date.to_string()]);
	let mut notes: Vec<(String, String)> = value
		.get("dateNotes")
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter_map(|n| {
			let d = str_of(n, "date").filter(|d| is_day(d))?;
			let t = str_of(n, "description").filter(|t| !t.is_empty())?;
			seen.insert(d.to_string()).then(|| (d.to_string(), t.to_string()))
		})
		.collect();
	let description = description.trim();
	if !description.is_empty() {
		notes.push((date.to_string(), description.to_string()));
	}
	notes.sort();
	if notes.len() > MAX_DATE_NOTES {
		return Err(bad(format!("a page can have up to {MAX_DATE_NOTES} date notes")));
	}
	let mut m = value.as_object().cloned().unwrap_or_default();
	if notes.is_empty() {
		m.remove("dateNotes");
	} else {
		let list = notes.into_iter().map(|(d, t)| json!({"date": d, "description": t})).collect();
		m.insert("dateNotes".into(), Value::Array(list));
	}
	m.insert("updatedAt".into(), json!(now_iso()));
	Ok(Value::Object(m))
}

/// Sets (or, with an empty `description`, removes) the owner's note on `date`.
pub async fn save_date_note(
	auth: &AuthData,
	current: &RawRecord,
	date: &str,
	description: &str,
) -> Result<repo::WriteOut, XrpcError> {
	let rkey = current.uri.rsplit('/').next().unwrap_or_default();
	let record = with_date_note(&current.value, date, description)?;
	update_page(auth, rkey, &record, &current.cid).await
}

async fn list_own(
	auth: &AuthData,
	collection: &str,
	page_uri: &str,
) -> Result<Vec<String>, XrpcError> {
	let pds = identity::pds_for(&auth.did).await?;
	let (records, _) = repo::list_all(&pds, &auth.did, collection, 10_000).await?;
	Ok(records
		.into_iter()
		.filter(|r| r.value.get("page").and_then(Value::as_str) == Some(page_uri))
		.filter_map(|r| r.uri.rsplit('/').next().map(str::to_string))
		.collect())
}

/// Deletes the page and the account's own items and reviews in it. The page
/// goes in the first batch: a failure later leaves unreachable leftovers of
/// a deleted page, never a live page with part of its entries gone.
pub async fn delete_page(auth: &AuthData, page_uri: &str) -> Result<(), XrpcError> {
	let rkey = page_uri.rsplit('/').next().unwrap_or_default().to_string();
	let items = list_own(auth, PAGE_ITEM, page_uri).await?;
	let reviews = list_own(auth, PAGE_REVIEW, page_uri).await?;
	let all: Vec<repo::Write> =
		std::iter::once(repo::Write::Delete { collection: PAGE.into(), rkey })
			.chain(
				items
					.into_iter()
					.map(|k| repo::Write::Delete { collection: PAGE_ITEM.into(), rkey: k }),
			)
			.chain(
				reviews
					.into_iter()
					.map(|k| repo::Write::Delete { collection: PAGE_REVIEW.into(), rkey: k }),
			)
			.collect();
	for chunk in all.chunks(APPLY_WRITES_MAX) {
		repo::apply_writes(auth, chunk).await?;
	}
	Ok(())
}

// ---- Entries ----

#[derive(Debug, Clone, PartialEq)]
pub struct ItemInput {
	pub page: String,
	/// `#recordSubject` or `#linkSubject` object (with `$type`).
	pub subject: Value,
	pub labels: Vec<String>,
	pub title: String,
	pub note: String,
}

pub fn record_subject(r: &StrongRef) -> Value {
	json!({"$type": "app.atpage.pageItem#recordSubject", "ref": {"uri": r.uri, "cid": r.cid}})
}

pub fn item_record(input: &ItemInput, created_at: &str, base: Option<&Value>) -> Value {
	let mut m: Map<String, Value> = base.and_then(Value::as_object).cloned().unwrap_or_default();
	m.insert("$type".into(), json!(PAGE_ITEM));
	m.insert("page".into(), json!(input.page));
	m.insert("subject".into(), input.subject.clone());
	m.insert("labels".into(), json!(input.labels));
	m.insert("title".into(), json!(input.title.trim()));
	m.insert("note".into(), json!(input.note.trim()));
	m.insert("createdAt".into(), json!(created_at));
	Value::Object(compact(m))
}

pub fn check_item(record: &Value, rkey: &str) -> Result<(), XrpcError> {
	let item: PageItem = serde_json::from_value(record.clone()).map_err(|e| bad(e.to_string()))?;
	item.validate(rkey).map_err(|e| bad(e.0))?;
	check_len("title", item.title.as_deref(), 300)?;
	check_len("note", item.note.as_deref(), 1000)?;
	if let Some(s) = record.get("subject") {
		check_len("link title", str_of(s, "title"), 300)?;
		check_len("link description", str_of(s, "description"), 1000)?;
		check_len("site name", str_of(s, "siteName"), 100)?;
	}
	Ok(())
}

pub async fn add_item(auth: &AuthData, input: &ItemInput) -> Result<repo::WriteOut, XrpcError> {
	let rkey = next_tid();
	let record = item_record(input, &now_iso(), None);
	check_item(&record, &rkey)?;
	repo::create_record(auth, PAGE_ITEM, Some(&rkey), &record).await
}

/// Rewrites one's own entry (keeping when it was collected).
pub async fn update_item(
	auth: &AuthData,
	current: &RawRecord,
	input: &ItemInput,
) -> Result<repo::WriteOut, XrpcError> {
	let rkey = current.uri.rsplit('/').next().unwrap_or_default();
	let created = str_of(&current.value, "createdAt").map(str::to_string).unwrap_or_else(now_iso);
	let record = item_record(input, &created, Some(&current.value));
	check_item(&record, rkey)?;
	repo::put_record(auth, PAGE_ITEM, rkey, &record, Some(&current.cid)).await
}

pub async fn delete_item(auth: &AuthData, item_uri: &str) -> Result<(), XrpcError> {
	let rkey = item_uri.rsplit('/').next().unwrap_or_default();
	repo::delete_record(auth, PAGE_ITEM, rkey).await
}

// ---- Reviews ----

/// `decision` is `accept`, `hide` or `none` (`none` only sets labels and/or position).
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewInput {
	pub page: String,
	pub item: StrongRef,
	pub decision: String,
	pub labels: Option<Vec<String>>,
	pub position: Option<String>,
}

pub fn review_record(input: &ReviewInput, created_at: &str) -> Value {
	let mut m = Map::new();
	m.insert("$type".into(), json!(PAGE_REVIEW));
	m.insert("page".into(), json!(input.page));
	m.insert("item".into(), json!({"uri": input.item.uri, "cid": input.item.cid}));
	m.insert("decision".into(), json!(input.decision));
	if let Some(l) = &input.labels {
		// `[]` is meaningful: it clears the entry's labels.
		m.insert("labels".into(), json!(l));
	}
	if let Some(p) = &input.position {
		m.insert("position".into(), json!(p));
	}
	m.insert("createdAt".into(), json!(created_at));
	Value::Object(m)
}

/// Record keys of `did`'s reviews among `existing` that `input` makes
/// redundant: same page and item version, setting no field `input` does not
/// set. A `hide` is only superseded by a `hide` (it also hides later versions).
pub fn superseded_reviews(existing: &[RawRecord], did: &str, input: &ReviewInput) -> Vec<String> {
	let prefix = format!("at://{did}/{PAGE_REVIEW}/");
	existing
		.iter()
		.filter_map(|r| {
			let rkey = r.uri.strip_prefix(&prefix).filter(|k| !k.is_empty() && !k.contains('/'))?;
			let v = &r.value;
			let item = v.get("item")?;
			if str_of(v, "page") != Some(&input.page)
				|| str_of(item, "uri") != Some(&input.item.uri)
				|| str_of(item, "cid") != Some(&input.item.cid)
			{
				return None;
			}
			let decision = str_of(v, "decision").filter(|d| *d == "accept" || *d == "hide");
			if decision.is_some() && input.decision == "none" {
				return None;
			}
			if decision == Some("hide") && input.decision != "hide" {
				return None;
			}
			if v.get("labels").is_some() && input.labels.is_none() {
				return None;
			}
			if v.get("position").is_some() && input.position.is_none() {
				return None;
			}
			Some(rkey.to_string())
		})
		.collect()
}

/// Writes reviews, deleting the reviews each one supersedes in the same
/// `applyWrites`. If a review to delete is already gone the call fails as a
/// whole; it is then sent again without the deletes (same keys, never twice).
pub async fn write_reviews(
	auth: &AuthData,
	inputs: &[ReviewInput],
	existing: &[RawRecord],
) -> Result<(), XrpcError> {
	let mut replaced = std::collections::BTreeSet::new();
	let mut ops: Vec<(repo::Write, Vec<repo::Write>)> = Vec::new();
	for input in inputs {
		let rkey = next_tid();
		let record = review_record(input, &now_iso());
		let review: PageReview =
			serde_json::from_value(record.clone()).map_err(|e| bad(e.to_string()))?;
		review.validate(&rkey).map_err(|e| bad(e.0))?;
		let deletes = superseded_reviews(existing, &auth.did, input)
			.into_iter()
			.filter(|k| replaced.insert(k.clone()))
			.map(|k| repo::Write::Delete { collection: PAGE_REVIEW.into(), rkey: k })
			.collect();
		ops.push((
			repo::Write::Create { collection: PAGE_REVIEW.into(), rkey: Some(rkey), value: record },
			deletes,
		));
	}
	let mut chunks: Vec<Vec<(repo::Write, Vec<repo::Write>)>> = Vec::new();
	let mut n = 0;
	for op in ops {
		let size = 1 + op.1.len().min(APPLY_WRITES_MAX - 1);
		if chunks.is_empty() || n + size > APPLY_WRITES_MAX {
			chunks.push(Vec::new());
			n = 0;
		}
		n += size;
		if let Some(c) = chunks.last_mut() {
			c.push(op);
		}
	}
	for chunk in chunks {
		let with: Vec<repo::Write> = chunk
			.iter()
			.flat_map(|(c, d)| {
				std::iter::once(c.clone()).chain(d.iter().take(APPLY_WRITES_MAX - 1).cloned())
			})
			.collect();
		let has_deletes = with.len() > chunk.len();
		if let Err(e) = repo::apply_writes(auth, &with).await {
			if !has_deletes {
				return Err(e);
			}
			let without: Vec<repo::Write> = chunk.iter().map(|(c, _)| c.clone()).collect();
			repo::apply_writes(auth, &without).await?;
		}
	}
	Ok(())
}

/// Which of an entry's fields the owner's reviews decide, for an editor:
/// an editor's hide, relabel or move of such a field would change nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OwnerDecides {
	pub decision: bool,
	pub labels: bool,
	pub position: bool,
}

pub fn owner_decides(
	page_uri: &str,
	owner: &str,
	reviews: &[RawRecord],
	entry: &StrongRef,
	viewer: &str,
) -> OwnerDecides {
	let mut out = OwnerDecides::default();
	if viewer.is_empty() || viewer == owner {
		return out;
	}
	let prefix = format!("at://{owner}/{PAGE_REVIEW}/");
	let at = |v: &Value| str_of(v, "createdAt").and_then(parse_datetime_ms).unwrap_or(0);
	// The owner's hides of other versions, and the owner's latest accept of
	// any version: as in `core::page::assemble`, a hide follows the item to
	// its later versions until a strictly later accept of the owner lifts it.
	let mut other_hides: Vec<i64> = Vec::new();
	let mut last_accept: Option<i64> = None;
	for r in reviews.iter().filter(|r| r.uri.starts_with(&prefix)) {
		let v = &r.value;
		let Some(item) = v.get("item") else { continue };
		if str_of(v, "page") != Some(page_uri) || str_of(item, "uri") != Some(&entry.uri) {
			continue;
		}
		let same_version = str_of(item, "cid") == Some(&entry.cid);
		match str_of(v, "decision") {
			Some("hide") if same_version => out.decision = true,
			Some("hide") => other_hides.push(at(v)),
			Some("accept") => {
				last_accept = last_accept.max(Some(at(v)));
				if same_version {
					out.decision = true;
				}
			}
			_ => {}
		}
		if !same_version {
			continue;
		}
		if v.get("labels").is_some_and(Value::is_array) {
			out.labels = true;
		}
		if v.get("position").is_some_and(Value::is_string) {
			out.position = true;
		}
	}
	if other_hides.iter().any(|h| last_accept.is_none_or(|a| a <= *h)) {
		out.decision = true;
	}
	out
}

// ---- Follows ----

/// Followed page URI → the follow records' URIs (from the account's own repo).
pub async fn follows(did: &str) -> Result<Vec<(String, Vec<String>)>, XrpcError> {
	let pds = identity::pds_for(did).await?;
	let (records, _) = repo::list_all(&pds, did, PAGE_FOLLOW, 1000).await?;
	let mut out: Vec<(String, Vec<String>)> = Vec::new();
	for r in records {
		let Some(subject) = str_of(&r.value, "subject") else { continue };
		if split_at_uri(subject).is_none_or(|(_, c, _)| c != PAGE) {
			continue;
		}
		if let Some(i) = out.iter().position(|(s, _)| s == subject) {
			out[i].1.push(r.uri);
		} else if out.len() < MAX_FOLLOWED {
			out.push((subject.to_string(), vec![r.uri]));
		}
	}
	Ok(out)
}

pub async fn follow_page(auth: &AuthData, page_uri: &str) -> Result<repo::WriteOut, XrpcError> {
	if follows(&auth.did).await?.len() >= MAX_FOLLOWED {
		return Err(bad(format!("at most {MAX_FOLLOWED} pages can be followed")));
	}
	let rkey = next_tid();
	let record = json!({"$type": PAGE_FOLLOW, "subject": page_uri, "createdAt": now_iso()});
	let f: PageFollow = serde_json::from_value(record.clone()).map_err(|e| bad(e.to_string()))?;
	f.validate(&rkey).map_err(|e| bad(e.0))?;
	repo::create_record(auth, PAGE_FOLLOW, Some(&rkey), &record).await
}

/// Deletes every follow record of the page.
pub async fn unfollow_page(auth: &AuthData, page_uri: &str) -> Result<(), XrpcError> {
	let prefix = format!("at://{}/{PAGE_FOLLOW}/", auth.did);
	let uris = follows(&auth.did)
		.await?
		.into_iter()
		.find(|(s, _)| s == page_uri)
		.map(|(_, u)| u)
		.unwrap_or_default();
	let writes: Vec<repo::Write> = uris
		.iter()
		.filter_map(|u| u.strip_prefix(&prefix))
		.map(|k| repo::Write::Delete { collection: PAGE_FOLLOW.into(), rkey: k.to_string() })
		.collect();
	for chunk in writes.chunks(APPLY_WRITES_MAX) {
		repo::apply_writes(auth, chunk).await?;
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn new_labels_reuse_names_and_get_fresh_ids() {
		let page = json!({"title": "t", "labels": [{"id": "news-aaaa", "name": "News"}]});
		let mut n = 0;
		let make_id = |name: &str, taken: &[String]| {
			n += 1;
			assert!(taken.contains(&"news-aaaa".to_string()));
			format!("{}-{n}", name.to_lowercase())
		};
		let names = vec![" news ".to_string(), "Ideas".into(), "ideas".into(), "".into()];
		let (v, ids) = with_new_labels(&page, &names, make_id).unwrap();
		assert_eq!(ids, ["news-aaaa", "ideas-1"]);
		let v = v.unwrap();
		assert_eq!(v["labels"][1], json!({"id": "ideas-1", "name": "Ideas"}));
		assert_eq!(v["title"], "t");
		let (none, ids) = with_new_labels(&page, &["NEWS".into()], |_, _| unreachable!()).unwrap();
		assert!(none.is_none());
		assert_eq!(ids, ["news-aaaa"]);
	}

	const PAGE_URI: &str = "at://did:plc:o/app.atpage.page/3l2aaaaaaaaaa";

	#[test]
	fn page_records() {
		let edit = PageEdit {
			title: " Rust ".into(),
			description: "All about #Rust".into(),
			layout: "list".into(),
			mode: "closed".into(),
			editors: vec!["did:plc:e".into()],
			discoverable: true,
			..Default::default()
		};
		let base = json!({"title": "old", "langs": ["en"], "collaboration": {"mode": "editors", "editors": ["did:plc:e"]}});
		let r =
			page_record(Some(&base), &edit, "2026-01-01T00:00:00.000Z", "2026-01-02T00:00:00.000Z");
		assert_eq!(r["title"], "Rust");
		assert_eq!(r["tags"], json!(["rust"]));
		assert_eq!(r["langs"], json!(["en"]));
		assert!(
			r.get("collaboration").is_none()
				&& r.get("layout").is_none()
				&& r.get("view").is_none()
		);
		check_page(&r, "3l2aaaaaaaaaa").unwrap();
		let e = PageEdit { mode: "editors".into(), discoverable: false, ..edit.clone() };
		let r = page_record(None, &e, "2026-01-01T00:00:00.000Z", "2026-01-01T00:00:00.000Z");
		assert_eq!(r["collaboration"], json!({"mode": "editors", "editors": ["did:plc:e"]}));
		assert_eq!(r["discoverable"], json!(false));
		assert_eq!(PageEdit::from_record(&r).editors, vec!["did:plc:e"]);
		let empty = PageEdit { title: " ".into(), ..edit };
		let r = page_record(None, &empty, "2026-01-01T00:00:00.000Z", "2026-01-01T00:00:00.000Z");
		assert!(check_page(&r, "3l2aaaaaaaaaa").is_err());
	}

	#[test]
	fn date_notes() {
		let base = json!({"title": "t", "createdAt": "2026-01-01T00:00:00.000Z", "dateNotes": [
			{"date": "2026-03-01", "description": "march"},
			{"date": "2026-03-01", "description": "twice"},
			{"date": "nope", "description": "bad"},
			{"date": "2026-01-01", "description": "january"},
		]});
		let r = with_date_note(&base, "2026-02-01", " february ").unwrap();
		assert_eq!(
			r["dateNotes"],
			json!([
				{"date": "2026-01-01", "description": "january"},
				{"date": "2026-02-01", "description": "february"},
				{"date": "2026-03-01", "description": "march"},
			])
		);
		check_page(&r, "3l2aaaaaaaaaa").unwrap();
		let r = with_date_note(&r, "2026-03-01", "edited").unwrap();
		assert_eq!(r["dateNotes"][2]["description"], "edited");
		let r = with_date_note(&base, "2026-01-01", "").unwrap();
		assert_eq!(r["dateNotes"], json!([{"date": "2026-03-01", "description": "march"}]));
		let one = json!({"title": "t", "dateNotes": [{"date": "2026-01-01", "description": "x"}]});
		assert!(with_date_note(&one, "2026-01-01", "").unwrap().get("dateNotes").is_none());
		assert!(with_date_note(&base, "2026-1-1", "x").is_err());
		assert!(with_date_note(&base, "2026-01-02", &"x".repeat(3001)).is_err());
	}

	#[test]
	fn items_and_reviews() {
		let input = ItemInput {
			page: PAGE_URI.into(),
			subject: json!({"$type": "app.atpage.pageItem#linkSubject", "uri": "https://example.com/a"}),
			labels: vec![],
			title: String::new(),
			note: "nice".into(),
		};
		let r = item_record(&input, "2026-01-01T00:00:00.000Z", None);
		check_item(&r, "3l2aaaaaaaaab").unwrap();
		assert!(r.get("labels").is_none());
		let bad_link = ItemInput {
			subject: json!({"$type": "app.atpage.pageItem#linkSubject", "uri": "javascript:x"}),
			..input
		};
		assert!(
			check_item(&item_record(&bad_link, "2026-01-01T00:00:00.000Z", None), "3l2aaaaaaaaab")
				.is_err()
		);

		let item = StrongRef {
			uri: "at://did:plc:o/app.atpage.pageItem/3l2aaaaaaaaab".into(),
			cid: "c1".into(),
		};
		let rev = |rkey: &str, decision: &str, extra: Value| {
			let mut v = json!({"page": PAGE_URI, "item": {"uri": item.uri, "cid": "c1"}, "decision": decision});
			v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
			RawRecord {
				uri: format!("at://did:plc:o/app.atpage.pageReview/{rkey}"),
				cid: "x".into(),
				value: v,
			}
		};
		let existing = vec![
			rev("a", "none", json!({"position": "1"})),
			rev("b", "none", json!({"labels": ["x"]})),
			rev("c", "hide", json!({})),
			rev("d", "accept", json!({})),
		];
		let mv = ReviewInput {
			page: PAGE_URI.into(),
			item: item.clone(),
			decision: "none".into(),
			labels: None,
			position: Some("2".into()),
		};
		assert_eq!(superseded_reviews(&existing, "did:plc:o", &mv), vec!["a"]);
		let hide = ReviewInput { decision: "hide".into(), position: None, ..mv.clone() };
		assert_eq!(superseded_reviews(&existing, "did:plc:o", &hide), vec!["c", "d"]);
		assert!(superseded_reviews(&existing, "did:plc:e", &hide).is_empty());
		let od = owner_decides(PAGE_URI, "did:plc:o", &existing, &item, "did:plc:e");
		assert_eq!(od, OwnerDecides { decision: true, labels: true, position: true });

		// The owner hid version c1, restored it, then the item was edited (c2):
		// the hide no longer follows, so an editor may decide c2.
		let edited = StrongRef { cid: "c2".into(), ..item.clone() };
		let hide = rev("e", "hide", json!({"createdAt": "2026-01-01T00:00:00.000Z"}));
		let restore = rev("f", "accept", json!({"createdAt": "2026-01-02T00:00:00.000Z"}));
		let od =
			owner_decides(PAGE_URI, "did:plc:o", std::slice::from_ref(&hide), &edited, "did:plc:e");
		assert!(od.decision, "a hide follows to later versions");
		let od = owner_decides(PAGE_URI, "did:plc:o", &[hide, restore], &edited, "did:plc:e");
		assert_eq!(od, OwnerDecides::default());
		assert_eq!(
			review_record(&ReviewInput { labels: Some(vec![]), ..mv }, "t")["labels"],
			json!([])
		);
	}
}
