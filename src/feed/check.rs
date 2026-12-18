//! Checks a collection spec against sample records, suggests a spec from
//! records, and tells when records cannot be shown by the generic card at
//! all, for the custom app editor. Pure: the caller fetches the records.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use super::catalog::{
	CardSpec, CollectionSpec, MAX_REFS, RefSpec, VisibilitySpec, is_nsid, is_ref_name,
	link_ref_names,
};
use super::custom::is_reserved_collection;
use super::refs::{
	RefLookup, accepts_record, card_value, get_field, has_ref_filters, parse_at_uri, record_link,
	ref_uri, refs_accept,
};
use crate::core::lexicon::is_tid;

/// A record as `listRecords` returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct SampleRecord {
	pub uri: String,
	pub value: Value,
}

impl SampleRecord {
	fn rkey(&self) -> &str {
		self.uri.rsplit('/').next().unwrap_or_default()
	}

	fn did(&self) -> &str {
		self.uri.split('/').nth(2).unwrap_or_default()
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
	Ok,
	Warn,
	Fail,
}

/// One finding, in English.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
	pub level: Level,
	pub text: String,
}

/// Why records cannot be shown by the generic card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsupported {
	/// The content is inside lists (blocks, pages), which paths cannot index.
	Arrays(Vec<String>),
	/// Records only point at other records.
	Reference(Vec<String>),
	/// No text or image at all.
	NoContent,
	/// Keys are not time-ordered and records carry no time.
	Keys,
}

impl Unsupported {
	pub fn describe(&self) -> String {
		match self {
			Unsupported::Arrays(p) => format!(
				"the content sits inside lists ({}), which a card cannot read; this app needs dedicated support",
				p.join(", ")
			),
			Unsupported::Reference(p) => {
				format!("these records only point at other records ({})", p.join(", "))
			}
			Unsupported::NoContent => "these records hold no text or image to show".into(),
			Unsupported::Keys => {
				"record keys say nothing about time and records carry no date".into()
			}
		}
	}
}

#[derive(Debug, Clone, PartialEq)]
pub struct CollectionReport {
	pub checks: Vec<Check>,
	/// Sampled records the spec shows.
	pub shown: Vec<SampleRecord>,
	pub unsupported: Option<Unsupported>,
}

impl CollectionReport {
	pub fn failed(&self) -> bool {
		self.checks.iter().any(|c| c.level == Level::Fail)
	}
}

// ---- Value classes (the TS regexes, written out) ----

fn digits(s: &[u8]) -> bool {
	!s.is_empty() && s.iter().all(u8::is_ascii_digit)
}

/// `YYYY-MM-DDTHH:MM:SS(.fff)?(Z|±HH:MM)`.
pub fn is_rfc3339(s: &str) -> bool {
	let b = s.as_bytes();
	if b.len() < 20
		|| !digits(&b[0..4])
		|| b[4] != b'-'
		|| !digits(&b[5..7])
		|| b[7] != b'-'
		|| !digits(&b[8..10])
		|| b[10] != b'T'
		|| !digits(&b[11..13])
		|| b[13] != b':'
		|| !digits(&b[14..16])
		|| b[16] != b':'
		|| !digits(&b[17..19])
	{
		return false;
	}
	let mut rest = &b[19..];
	if rest.first() == Some(&b'.') {
		let n = rest[1..].iter().take_while(|c| c.is_ascii_digit()).count();
		if n == 0 {
			return false;
		}
		rest = &rest[1 + n..];
	}
	rest == b"Z"
		|| (rest.len() == 6
			&& (rest[0] == b'+' || rest[0] == b'-')
			&& digits(&rest[1..3])
			&& rest[3] == b':'
			&& digits(&rest[4..6]))
}

fn is_url(s: &str) -> bool {
	let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"));
	rest.is_some_and(|r| !r.is_empty() && !r.chars().any(char::is_whitespace))
}

fn is_machine_string(s: &str) -> bool {
	let did = s.strip_prefix("did:").and_then(|r| r.split_once(':')).is_some_and(|(m, id)| {
		!m.is_empty()
			&& m.bytes().all(|c| c.is_ascii_lowercase())
			&& !id.is_empty()
			&& !id.contains(char::is_whitespace)
	});
	let nsid_token = {
		let (main, frag) = s.split_once('#').unwrap_or((s, ""));
		let parts: Vec<&str> = main.split('.').collect();
		parts.len() >= 2
			&& !parts[0].is_empty()
			&& parts[0].bytes().all(|c| c.is_ascii_lowercase())
			&& parts[1..].iter().all(|p| {
				!p.is_empty()
					&& p.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
			})
			&& (!s.contains('#')
				|| (!frag.is_empty() && frag.bytes().all(|c| c.is_ascii_alphabetic())))
	};
	let cid = s.len() >= 51
		&& s.starts_with('b')
		&& s[1..].bytes().all(|c| c.is_ascii_lowercase() || (b'2'..=b'7').contains(&c));
	let hex = s.len() >= 32 && s.bytes().all(|c| c.is_ascii_hexdigit());
	did || s.starts_with("at://") || nsid_token || cid || hex || is_rfc3339(s) || is_url(s)
}

const MACHINE_KEYS: [&str; 12] = [
	"cid", "$link", "did", "rkey", "uri", "lang", "langs", "mimeType", "encoding", "id", "type",
	"kind",
];

fn looks_markdown(s: &str) -> bool {
	let s = match s.char_indices().nth(8_000) {
		Some((i, _)) => &s[..i],
		None => s,
	};
	let line_start = s.lines().any(|l| {
		let h = l.bytes().take_while(|&b| b == b'#').count();
		((1..=6).contains(&h) && l[h..].starts_with(char::is_whitespace))
			|| l.starts_with("- ")
			|| l.starts_with("* ")
	});
	let bold = s.find("**").is_some_and(|i| {
		s[i + 2..].find("**").is_some_and(|j| j > 0 && !s[i + 2..i + 2 + j].contains('\n'))
	});
	let link = s.find("](").is_some_and(|i| s[..i].contains('['));
	line_start || bold || link
}

pub fn is_text(v: Option<&Value>) -> bool {
	v.and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
}

pub fn is_image_blob(v: Option<&Value>) -> bool {
	v.is_some_and(|b| {
		b.get("mimeType").and_then(Value::as_str).is_some_and(|m| m.starts_with("image/"))
			&& b.get("ref").and_then(|r| r.get("$link")).is_some_and(Value::is_string)
	})
}

fn is_http_url(v: Option<&Value>) -> bool {
	v.and_then(Value::as_str).is_some_and(is_url)
}

fn pct(n: usize, d: usize) -> usize {
	(100 * n + d / 2).checked_div(d).unwrap_or(0)
}

// ---- Record shapes ----

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PathStat {
	pub text: usize,
	pub datetime: usize,
	pub url: usize,
	pub blob: usize,
	pub reference: usize,
	pub bools: BTreeSet<String>,
	pub chars: usize,
	pub markdown: usize,
	pub in_array: bool,
}

/// Path statistics in first-seen order (ties in suggestions keep that order).
#[derive(Debug, Clone, Default)]
pub struct Stats {
	order: Vec<String>,
	map: HashMap<String, PathStat>,
}

impl Stats {
	pub(crate) fn stat(&mut self, path: &str, in_array: bool) -> &mut PathStat {
		if !self.map.contains_key(path) {
			self.order.push(path.to_string());
			self.map.insert(path.to_string(), PathStat { in_array, ..Default::default() });
		}
		self.map.get_mut(path).expect("inserted")
	}

	pub fn get(&self, path: &str) -> Option<&PathStat> {
		self.map.get(path)
	}

	fn iter(&self) -> impl Iterator<Item = (&String, &PathStat)> {
		self.order.iter().map(|p| (p, &self.map[p]))
	}

	/// Paths reachable without lists (what card field paths can address).
	pub fn direct(&self) -> Vec<(&String, &PathStat)> {
		self.iter().filter(|(p, s)| !s.in_array && !p.is_empty()).collect()
	}
}

fn leaf(path: &str) -> &str {
	path.rsplit('.').next().unwrap_or(path)
}

/// Statistics per field path over the records (`[]` marks a list).
pub fn inventory(recs: &[SampleRecord]) -> Stats {
	let mut stats = Stats::default();
	for r in recs {
		let mut seen: BTreeSet<(String, &'static str)> = BTreeSet::new();
		let mut nodes = 0usize;
		walk(&r.value, "", false, 0, &mut stats, &mut seen, &mut nodes);
	}
	stats
}

fn walk(
	v: &Value,
	path: &str,
	in_array: bool,
	depth: usize,
	stats: &mut Stats,
	seen: &mut BTreeSet<(String, &'static str)>,
	nodes: &mut usize,
) {
	*nodes += 1;
	if depth > 8 || *nodes > 1_000 {
		return;
	}
	let mut once = |kind: &'static str| seen.insert((path.to_string(), kind));
	match v {
		Value::Array(a) => {
			for x in a.iter().take(10) {
				walk(x, &format!("{path}[]"), true, depth + 1, stats, seen, nodes);
			}
		}
		Value::Object(o) => {
			if is_image_blob(Some(v)) {
				if once("blob") {
					stats.stat(path, in_array).blob += 1;
				}
				return;
			}
			if o.get("uri").and_then(Value::as_str).is_some_and(|u| u.starts_with("at://"))
				&& once("ref")
			{
				stats.stat(path, in_array).reference += 1;
			}
			for (k, x) in o.iter().filter(|(k, _)| *k != "$type").take(200) {
				let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
				walk(x, &p, in_array, depth + 1, stats, seen, nodes);
			}
		}
		Value::Bool(b) => {
			stats.stat(path, in_array).bools.insert(b.to_string());
		}
		Value::String(s) if !s.trim().is_empty() => {
			if is_rfc3339(s) {
				if once("dt") {
					stats.stat(path, in_array).datetime += 1;
				}
			} else if is_url(s) {
				if once("url") {
					stats.stat(path, in_array).url += 1;
				}
			} else if s.starts_with("at://") {
				if once("ref") {
					stats.stat(path, in_array).reference += 1;
				}
			} else if !is_machine_string(s)
				&& !MACHINE_KEYS.contains(&leaf(path.trim_end_matches("[]")))
				&& once("text")
			{
				let st = stats.stat(path, in_array);
				st.text += 1;
				st.chars += s.chars().count();
				if looks_markdown(s) {
					st.markdown += 1;
				}
			}
		}
		_ => {}
	}
}

/// `None` when the generic card can show these records, otherwise why not.
pub fn generic_support(recs: &[SampleRecord]) -> Option<Unsupported> {
	if recs.is_empty() {
		return None;
	}
	let tids = recs.iter().filter(|r| is_tid(r.rkey())).count();
	support_from_stats(&inventory(recs), recs.len(), tids as f64 / recs.len() as f64)
}

pub(crate) fn support_from_stats(stats: &Stats, n: usize, tid_share: f64) -> Option<Unsupported> {
	let min = n.div_ceil(3).max(1);
	let usable = stats.direct().into_iter().any(|(_, s)| s.text >= min || s.blob >= min);
	if !usable {
		let nested: Vec<String> = stats
			.iter()
			.filter(|(_, s)| s.in_array && (s.text >= min || s.blob >= min))
			.map(|(p, _)| p.clone())
			.take(5)
			.collect();
		if !nested.is_empty() {
			return Some(Unsupported::Arrays(nested));
		}
		let refs: Vec<String> = stats
			.iter()
			.filter(|(_, s)| s.reference >= min)
			.map(|(p, _)| p.clone())
			.take(5)
			.collect();
		if !refs.is_empty() {
			return Some(Unsupported::Reference(refs));
		}
		return Some(Unsupported::NoContent);
	}
	let times = stats.direct().into_iter().any(|(_, s)| s.datetime as f64 >= n as f64 * 0.8);
	if tid_share < 0.5 && !times { Some(Unsupported::Keys) } else { None }
}

// ---- Suggestions ----

const TIME_NAMES: [&str; 7] =
	["createdAt", "publishedAt", "postedAt", "startsAt", "date", "indexedAt", "updatedAt"];
const TITLE_NAMES: [&str; 5] = ["title", "name", "headline", "subject", "label"];
const TEXT_NAMES: [&str; 12] = [
	"text",
	"description",
	"content",
	"body",
	"summary",
	"textContent",
	"plaintext",
	"message",
	"caption",
	"note",
	"status",
	"markdown",
];
const URL_NAMES: [&str; 6] = ["url", "link", "href", "source", "website", "uri"];
const ALT_NAMES: [&str; 4] = ["alt", "altText", "imageAlt", "caption"];
const IMAGE_NAMES: [&str; 9] =
	["image", "cover", "coverImage", "thumb", "thumbnail", "avatar", "banner", "photo", "blob"];
/// Booleans that mark records as not public when true.
pub const HIDDEN_FLAGS: [&str; 5] = ["draft", "isDraft", "hidden", "private", "unlisted"];
/// Booleans that mark records as sensitive when true.
pub const SENSITIVE_FLAGS: [&str; 11] = [
	"nsfw",
	"isNsfw",
	"sensitive",
	"isSensitive",
	"adult",
	"isAdult",
	"explicit",
	"containsSpoilers",
	"hasSpoilers",
	"spoiler",
	"spoilers",
];
const GENERIC_REF_NAMES: [&str; 9] =
	["subject", "ref", "uri", "target", "record", "item", "parent", "of", "about"];

fn rank(names: &[&str], path: &str) -> usize {
	names.iter().position(|n| *n == leaf(path)).unwrap_or(names.len())
}

/// The best path by name preference, then by how many records have it.
fn pick(
	cands: &[(&String, &PathStat)],
	names: &[&str],
	count: fn(&PathStat) -> usize,
	needs_name: bool,
) -> Option<String> {
	let mut ranked: Vec<&(&String, &PathStat)> = cands
		.iter()
		.filter(|(p, s)| count(s) > 0 && (!needs_name || rank(names, p) < names.len()))
		.collect();
	ranked.sort_by(|(pa, sa), (pb, sb)| {
		rank(names, pa)
			.cmp(&rank(names, pb))
			.then(count(sb).cmp(&count(sa)))
			.then(pa.len().cmp(&pb.len()))
	});
	ranked.first().map(|(p, _)| (*p).clone())
}

/// A spec from path statistics of `n` records (`tid_share`: share of TID keys).
pub fn spec_from_stats(nsid: &str, stats: &Stats, n: usize, tid_share: f64) -> CollectionSpec {
	let plain = stats.direct();
	let nf = n as f64;
	let time_cands: Vec<_> =
		plain.iter().copied().filter(|(_, s)| s.datetime as f64 >= nf * 0.8).collect();
	let time_field = pick(&time_cands, &TIME_NAMES, |s| s.datetime, false);
	let texts: Vec<_> =
		plain.iter().copied().filter(|(_, s)| s.text as f64 >= (nf / 3.0).max(1.0)).collect();
	let avg = |s: &PathStat| s.chars as f64 / s.text.max(1) as f64;
	let short: Vec<_> = texts.iter().copied().filter(|(_, s)| avg(s) <= 200.0).collect();
	let mut title = pick(&short, &TITLE_NAMES, |s| s.text, true);
	let rest: Vec<_> = texts.iter().copied().filter(|(p, _)| Some(*p) != title.as_ref()).collect();
	let mut text = pick(&rest, &TEXT_NAMES, |s| s.text, true);
	if text.is_none() && title.is_none() {
		let mut body: Vec<_> =
			texts.iter().copied().filter(|(p, _)| !ALT_NAMES.contains(&leaf(p))).collect();
		body.sort_by(|(_, a), (_, b)| {
			(avg(b) * b.text as f64).total_cmp(&(avg(a) * a.text as f64))
		});
		text = body.first().map(|(p, _)| (*p).clone());
	}
	if let Some(t) = title.clone()
		&& text.is_none()
		&& stats.get(&t).is_some_and(|s| avg(s) > 120.0)
	{
		text = Some(t);
		title = None;
	}
	let blobs: Vec<_> = plain.iter().copied().filter(|(_, s)| s.blob > 0).collect();
	let image = pick(&blobs, &IMAGE_NAMES, |s| s.blob, false);
	let image_parent =
		image.as_deref().and_then(|i| i.rsplit_once('.')).map(|(p, _)| p.to_string());
	let image_alt = image.as_ref().and_then(|_| {
		let cands: Vec<_> = texts
			.iter()
			.copied()
			.filter(|(p, _)| {
				Some(*p) != title.as_ref()
					&& Some(*p) != text.as_ref()
					&& match &image_parent {
						Some(parent) => p.starts_with(&format!("{parent}.")),
						None => !p.contains('.'),
					}
			})
			.collect();
		pick(&cands, &ALT_NAMES, |s| s.text, true)
	});
	let urls: Vec<_> = plain.iter().copied().filter(|(_, s)| s.url as f64 >= nf * 0.5).collect();
	let external_url = pick(&urls, &URL_NAMES, |s| s.url, true);

	let markdown = text.as_ref().and_then(|t| stats.get(t)).is_some_and(|s| {
		text.as_deref().map(leaf) == Some("markdown")
			|| s.markdown as f64 >= (s.text as f64 * 0.3).max(1.0)
	});
	let card = CardSpec {
		title,
		text,
		text_format: markdown.then(|| "markdown".to_string()),
		image,
		image_alt,
		external_url,
	};
	let visibility: Vec<VisibilitySpec> = plain
		.iter()
		.filter(|(p, s)| {
			(HIDDEN_FLAGS.contains(&p.as_str()) || SENSITIVE_FLAGS.contains(&p.as_str()))
				&& !s.bools.is_empty()
		})
		.map(|(p, _)| VisibilitySpec {
			field: (*p).clone(),
			public: vec!["false".into()],
			default: "false".into(),
		})
		.collect();
	let (tid_keys, unordered_keys) = if tid_share >= 1.0 {
		(None, None)
	} else if tid_share >= 0.5 {
		(Some(true), None)
	} else if time_field.is_some() {
		(None, Some(true))
	} else {
		(None, None)
	};
	CollectionSpec {
		nsid: nsid.to_string(),
		time: super::catalog::TimeSpec { field: time_field },
		visibility: (!visibility.is_empty()).then_some(visibility),
		tid_keys,
		unordered_keys,
		card,
		..Default::default()
	}
}

/// A spec for `nsid` guessed from sample records (a starting point).
pub fn suggest_collection(
	nsid: &str,
	recs: &[SampleRecord],
) -> (CollectionSpec, Option<Unsupported>) {
	let tids = recs.iter().filter(|r| is_tid(r.rkey())).count();
	let share = if recs.is_empty() { 1.0 } else { tids as f64 / recs.len() as f64 };
	let spec = spec_from_stats(nsid, &inventory(recs), recs.len().max(1), share);
	let unsupported = generic_support(recs);
	if matches!(unsupported, Some(Unsupported::Reference(_))) {
		let refs = suggest_refs(recs, false);
		if !refs.is_empty() {
			return (CollectionSpec { refs: Some(refs), ..spec }, None);
		}
	}
	if unsupported.is_none() {
		let refs = suggest_refs(recs, true);
		if !refs.is_empty() {
			return (CollectionSpec { refs: Some(refs), ..spec }, None);
		}
	}
	(spec, unsupported)
}

/// References suggested from sample records: plain paths holding `at://`
/// URIs in most records. `same_repo_only`: only references into the
/// author's own repo, never into reserved collections.
pub fn suggest_refs(recs: &[SampleRecord], same_repo_only: bool) -> Vec<RefSpec> {
	let stats = inventory(recs);
	let min = recs.len().div_ceil(2).max(1);
	let ref_paths: BTreeSet<&String> =
		stats.direct().into_iter().filter(|(_, s)| s.reference >= min).map(|(p, _)| p).collect();
	let mut paths: Vec<(&String, &PathStat)> = stats
		.direct()
		.into_iter()
		.filter(|(p, s)| {
			s.reference >= min
				&& !(p.ends_with(".uri") && ref_paths.contains(&p[..p.len() - 4].to_string()))
		})
		.collect();
	paths.sort_by(|(pa, a), (pb, b)| b.reference.cmp(&a.reference).then(pa.len().cmp(&pb.len())));
	let mut out: Vec<RefSpec> = Vec::new();
	for (path, _) in paths {
		let mut targets: Vec<(String, bool)> = Vec::new();
		for r in recs {
			let uri = match get_field(&r.value, path) {
				Some(Value::String(s)) => s.as_str(),
				Some(Value::Object(o)) => o.get("uri").and_then(Value::as_str).unwrap_or(""),
				_ => "",
			};
			if let Some((did, col, _)) = parse_at_uri(uri) {
				targets.push((col.to_string(), did == r.did()));
			}
		}
		let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
		for (c, _) in &targets {
			*counts.entry(c.as_str()).or_default() += 1;
		}
		let Some(collection) = counts
			.iter()
			.max_by(|(ca, a), (cb, b)| a.cmp(b).then(cb.cmp(ca)))
			.map(|(c, _)| c.to_string())
		else {
			continue;
		};
		if !is_nsid(&collection) {
			continue;
		}
		let same_repo = targets.iter().filter(|(c, _)| *c == collection).all(|(_, same)| *same);
		if same_repo_only && (!same_repo || is_reserved_collection(&collection)) {
			continue;
		}
		let field = leaf(path);
		let base_src = if GENERIC_REF_NAMES.contains(&field) {
			collection.rsplit('.').next().unwrap_or_default()
		} else {
			field
		};
		let base: String = base_src.chars().filter(char::is_ascii_alphanumeric).collect();
		let base = base.trim_start_matches(|c: char| !c.is_ascii_alphabetic()).to_string();
		let mut name = if base.is_empty() {
			"ref".to_string()
		} else {
			let mut s = base[..1].to_lowercase();
			s.push_str(&base[1..base.len().min(32)]);
			s
		};
		if !is_ref_name(&name) {
			name = "ref".into();
		}
		let stem = name.clone();
		let mut n = 2;
		while out.iter().any(|r| r.name == name) {
			let suffix = n.to_string();
			name = format!("{}{suffix}", &stem[..stem.len().min(32 - suffix.len())]);
			n += 1;
		}
		out.push(RefSpec {
			name,
			field: path.clone(),
			collection,
			same_repo: same_repo.then_some(true),
			visibility: None,
		});
		if out.len() >= MAX_REFS {
			break;
		}
	}
	out
}

/// `spec` without references that neither a card field nor a filter uses.
pub fn prune_refs(spec: &CollectionSpec) -> CollectionSpec {
	let used: BTreeSet<String> = super::refs::card_ref_names(&spec.card).into_iter().collect();
	let refs: Vec<RefSpec> = spec
		.refs()
		.iter()
		.filter(|r| used.contains(&r.name) || r.visibility.as_ref().is_some_and(|v| !v.is_empty()))
		.cloned()
		.collect();
	CollectionSpec { refs: (!refs.is_empty()).then_some(refs), ..spec.clone() }
}

/// `spec` with its empty card parts taken from the referenced records (`@name.path`).
pub fn with_ref_card(
	spec: &CollectionSpec,
	name: &str,
	ref_recs: &[SampleRecord],
) -> CollectionSpec {
	let Some(r) = spec.refs().iter().find(|r| r.name == name) else {
		return spec.clone();
	};
	if ref_recs.is_empty() {
		return spec.clone();
	}
	let mut sub = suggest_collection(&r.collection, ref_recs).0.card;
	if sub.external_url.is_none() {
		let n = ref_recs.len();
		let stats = inventory(ref_recs);
		let mut urls: Vec<_> =
			stats.direct().into_iter().filter(|(_, s)| s.url as f64 >= n as f64 * 0.5).collect();
		urls.sort_by(|(pa, a), (pb, b)| b.url.cmp(&a.url).then(pa.len().cmp(&pb.len())));
		sub.external_url = urls.first().map(|(p, _)| (*p).clone());
	}
	let mut card = spec.card.clone();
	let at = |p: &Option<String>| p.as_ref().map(|p| format!("@{name}.{p}"));
	if card.title.is_none() {
		card.title = at(&sub.title);
	}
	if card.text.is_none() {
		card.text = at(&sub.text);
		if sub.text.is_some() && sub.text_format.is_some() {
			card.text_format = sub.text_format.clone();
		}
	}
	if card.image.is_none() {
		card.image = at(&sub.image);
	}
	if card.image_alt.is_none() {
		card.image_alt = at(&sub.image_alt);
	}
	if card.external_url.is_none() {
		card.external_url = at(&sub.external_url);
	}
	CollectionSpec { card, ..spec.clone() }
}

/// The URIs sample records reference under `spec` (at most `max`).
pub fn sample_ref_uris(spec: &CollectionSpec, recs: &[SampleRecord], max: usize) -> Vec<String> {
	let mut out: Vec<String> = Vec::new();
	for r in recs {
		for rf in spec.refs() {
			if let Some(u) = ref_uri(rf, &r.value, r.did())
				&& !out.contains(&u)
			{
				out.push(u);
			}
			if out.len() >= max {
				return out;
			}
		}
	}
	out
}

// ---- Checks ----

/// Checks `spec` against sample records. Every failure means the Feed would
/// show these records badly or not at all. `refs`: the records the samples
/// reference; without it, reference fields and filters are reported as unchecked.
pub fn check_collection(
	spec: &CollectionSpec,
	recs: &[SampleRecord],
	refs: Option<&dyn RefLookup>,
) -> CollectionReport {
	let mut checks: Vec<Check> = Vec::new();
	let mut add = |level: Level, text: String| checks.push(Check { level, text });
	if recs.is_empty() {
		add(Level::Fail, "no records in the sample".into());
		return CollectionReport { checks, shown: Vec::new(), unsupported: None };
	}
	let support = generic_support(recs);
	let unsupported = match support {
		Some(Unsupported::Reference(_)) if !spec.refs().is_empty() => None,
		s => s,
	};
	let n = recs.len();
	let typed = recs
		.iter()
		.filter(|r| {
			get_field(&r.value, "$type").and_then(Value::as_str) == Some(spec.nsid.as_str())
		})
		.count();
	if typed != n {
		add(Level::Warn, format!("$type matches {} %", pct(typed, n)));
	}
	let tids = recs.iter().filter(|r| is_tid(r.rkey())).count();
	if tids == n {
		add(Level::Ok, "all keys are TIDs".into());
	} else if spec.tid_keys() {
		add(Level::Ok, format!("TID keys {} % (others skipped)", pct(tids, n)));
	} else if spec.unordered_keys() {
		add(
			Level::Ok,
			format!("TID keys {} % (each account's records are read through)", pct(tids, n)),
		);
	} else {
		add(
			Level::Fail,
			format!(
				"TID keys {} %: turn on \"Only TID keys\" (or \"Keys are not time-ordered\" when keys are hashes)",
				pct(tids, n)
			),
		);
	}
	let pool: Vec<&SampleRecord> =
		recs.iter().filter(|r| !spec.tid_keys() || is_tid(r.rkey())).collect();
	if let Some(tf) = &spec.time.field
		&& !pool.is_empty()
	{
		let good = pool
			.iter()
			.filter(|r| get_field(&r.value, tf).and_then(Value::as_str).is_some_and(is_rfc3339))
			.count();
		let level = if good * 10 >= pool.len() * 9 { Level::Ok } else { Level::Warn };
		add(
			level,
			format!(
				"time \"{tf}\" valid in {} % (record key time otherwise)",
				pct(good, pool.len())
			),
		);
	}
	let filtered: BTreeSet<&str> = spec.visibility().iter().map(|v| v.field.as_str()).collect();
	for flag in HIDDEN_FLAGS.iter().chain(SENSITIVE_FLAGS.iter()) {
		if filtered.contains(flag) {
			continue;
		}
		let set =
			pool.iter().filter(|r| get_field(&r.value, flag) == Some(&Value::Bool(true))).count();
		if set > 0 {
			add(
				Level::Warn,
				format!(
					"\"{flag}\" is true in {} % of the records but no filter reads it (they would be shown)",
					pct(set, pool.len())
				),
			);
		}
	}
	let mut shown: Vec<SampleRecord> = pool
		.iter()
		.filter(|r| accepts_record(spec, &r.value, None))
		.map(|r| (*r).clone())
		.collect();
	if spec.visibility.is_some() {
		add(Level::Ok, format!("record filters pass {} %", pct(shown.len(), pool.len())));
	}
	if !spec.refs().is_empty() && refs.is_none() {
		add(
			Level::Warn,
			"referenced records not read: reference fields and filters unchecked".into(),
		);
	}
	if let Some(refs) = refs
		&& !shown.is_empty()
	{
		for rf in spec.refs() {
			let found = shown
				.iter()
				.filter(|r| {
					ref_uri(rf, &r.value, r.did())
						.is_some_and(|u| matches!(refs.lookup(&u), Some(Some(_))))
				})
				.count();
			let level = if found * 2 >= shown.len() { Level::Ok } else { Level::Warn };
			add(
				level,
				format!(
					"reference \"{}\" (\"{}\") read in {} % of shown records",
					rf.name,
					rf.field,
					pct(found, shown.len())
				),
			);
		}
		if has_ref_filters(spec) {
			let before = shown.len();
			shown.retain(|r| refs_accept(spec, &r.value, r.did(), refs) == Some(true));
			add(Level::Ok, format!("reference filters pass {} %", pct(shown.len(), before)));
		}
	}
	if shown.is_empty() {
		add(Level::Fail, "no sampled record is shown".into());
		return CollectionReport { checks, shown, unsupported };
	}
	let no_refs = super::refs::NoRefs;
	let lookup: &dyn RefLookup = refs.unwrap_or(&no_refs);
	let at = |r: &SampleRecord, p: Option<&str>| {
		card_value(Some(spec), &r.value, r.did(), p, lookup).map(|(v, _)| v)
	};
	let card = &spec.card;
	type Field<'a> = (&'a str, Option<&'a String>, fn(Option<&Value>) -> bool, bool);
	let fields: [Field; 5] = [
		("title", card.title.as_ref(), is_text, false),
		("text", card.text.as_ref(), is_text, false),
		("image", card.image.as_ref(), is_image_blob, true),
		("imageAlt", card.image_alt.as_ref(), is_text, false),
		("externalUrl", card.external_url.as_ref(), is_http_url, false),
	];
	for (label, path, test, strict) in fields {
		let Some(path) = path else { continue };
		if path.starts_with('@') && refs.is_none() {
			continue;
		}
		let values: Vec<Value> = shown.iter().filter_map(|r| at(r, Some(path))).collect();
		let good = values.iter().filter(|v| test(Some(v))).count();
		let level = if good * 2 >= shown.len() { Level::Ok } else { Level::Warn };
		add(level, format!("card.{label} \"{path}\" present in {} %", pct(good, shown.len())));
		if !values.is_empty() && good * 2 < values.len() {
			let what = match label {
				"image" => "an image blob (image URLs are never loaded)",
				"externalUrl" => "an http(s) URL",
				_ => "text",
			};
			add(
				if strict { Level::Fail } else { Level::Warn },
				format!(
					"card.{label} \"{path}\" is not {what} in {} % of the records that have it",
					pct(values.len() - good, values.len())
				),
			);
		}
	}
	let uses_refs = [&card.title, &card.text, &card.image]
		.iter()
		.any(|p| p.as_ref().is_some_and(|p| p.starts_with('@')));
	let empty = shown
		.iter()
		.filter(|r| {
			!is_text(at(r, card.title.as_deref()).as_ref())
				&& !is_text(at(r, card.text.as_deref()).as_ref())
				&& !is_image_blob(at(r, card.image.as_deref()).as_ref())
		})
		.count();
	if (refs.is_some() || !uses_refs) && empty * 5 > shown.len() {
		add(
			Level::Fail,
			format!("{} % of shown records would render an empty card", pct(empty, shown.len())),
		);
	}
	match &spec.link {
		None if card.external_url.is_some() => {
			add(Level::Ok, "no link template: cards open the shared link".into())
		}
		None => add(Level::Warn, "no link template: cards have no \"Open in app\" link".into()),
		Some(link) => {
			let unfilled: Vec<&SampleRecord> = shown
				.iter()
				.filter(|r| record_link(spec, &r.uri, &r.value, r.did()).is_none())
				.collect();
			match unfilled.first() {
				None => {}
				// A record may lack a reference: its card has no link, like any other.
				Some(_) if !link_ref_names(link).is_empty() => add(
					Level::Warn,
					format!(
						"no link for {} % of shown records (the reference is missing)",
						pct(unfilled.len(), shown.len())
					),
				),
				Some(bad) => add(Level::Fail, format!("link not fillable for {}", bad.uri)),
			}
		}
	}
	CollectionReport { checks, shown, unsupported }
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	fn recs() -> Vec<SampleRecord> {
		(0..4)
			.map(|i| SampleRecord {
				uri: format!(
					"at://did:plc:a/com.example.blog.post/3l2aaaaaaaaa{}",
					['a', 'b', 'c', 'd'][i]
				),
				value: json!({
					"$type": "com.example.blog.post",
					"title": format!("Post {i}"),
					"content": "A longer body of text that reads like an article. ".repeat(4),
					"createdAt": "2026-11-30T00:00:00.000Z",
					"draft": false,
					"cover": {"$type": "blob", "ref": {"$link": "bafkreiabc"}, "mimeType": "image/png", "size": 1}
				}),
			})
			.collect()
	}

	#[test]
	fn suggests_a_spec() {
		let (spec, unsupported) = suggest_collection("com.example.blog.post", &recs());
		assert!(unsupported.is_none());
		assert_eq!(spec.time.field.as_deref(), Some("createdAt"));
		assert_eq!(spec.card.title.as_deref(), Some("title"));
		assert_eq!(spec.card.text.as_deref(), Some("content"));
		assert_eq!(spec.card.image.as_deref(), Some("cover"));
		assert_eq!(spec.visibility.as_ref().unwrap()[0].field, "draft");
		let report = check_collection(&spec, &recs(), None);
		assert!(!report.failed(), "{:?}", report.checks);
		assert_eq!(report.shown.len(), 4);
	}

	#[test]
	fn reference_only_records() {
		let recs: Vec<SampleRecord> = (0..3)
			.map(|i| SampleRecord {
				uri: format!("at://did:plc:a/com.example.like/3l2aaaaaaaaa{}", ['a', 'b', 'c'][i]),
				value: json!({"subject": {"uri": format!("at://did:plc:b/com.example.bookmark/{i}"), "cid": "x"}}),
			})
			.collect();
		assert!(matches!(generic_support(&recs), Some(Unsupported::Reference(_))));
		let (spec, unsupported) = suggest_collection("com.example.like", &recs);
		assert!(unsupported.is_none());
		let r = &spec.refs.unwrap()[0];
		assert_eq!((r.name.as_str(), r.collection.as_str()), ("bookmark", "com.example.bookmark"));
	}

	#[test]
	fn datetimes() {
		assert!(is_rfc3339("2026-11-30T00:00:00Z"));
		assert!(is_rfc3339("2026-11-30T00:00:00.123+08:00"));
		assert!(!is_rfc3339("2026-11-30"));
		assert!(!is_rfc3339("2026-11-30T00:00:00"));
	}
}
