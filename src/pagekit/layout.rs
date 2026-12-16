//! How a page's entries are laid out (`app.atpage.page#layout`): a list, a
//! timeline (days with the owner's date notes), a Q&A (entries grouped into
//! questions by title) or a board (one column per label). Layout is a
//! rendering hint only: it never changes which entries count, but a
//! timeline is never grouped and a board always groups by label.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, NaiveDate};
use serde_json::Value;

use crate::core::lexicon::{Page, ViewPrefs};
use crate::core::page::PageEntry;

pub const LAYOUTS: [&str; 4] = ["list", "timeline", "qa", "board"];

/// The layout shown: the viewer's choice, else the page's; unknown values
/// are `list`, and so is a board without labels (it has no columns).
pub fn layout_of(page: &Page, chosen: Option<&str>) -> &'static str {
	let want = chosen.or(page.layout.as_deref()).unwrap_or("list");
	match LAYOUTS.iter().find(|l| **l == want) {
		Some(&"board") if page.labels.is_empty() => "list",
		Some(l) => l,
		None => "list",
	}
}

/// The view to assemble with for `layout`: a timeline is one line (never
/// grouped), a board always groups by label. `None` keeps the page's view.
pub fn layout_view(layout: &str, view: Option<ViewPrefs>) -> Option<ViewPrefs> {
	let group = match layout {
		"timeline" => "none",
		"board" => "label",
		_ => return view,
	};
	let mut v = view.unwrap_or_default();
	v.group_by = Some(group.into());
	Some(v)
}

// ---- Label filter ----

/// The viewer's label filter, without labels the page no longer has (a
/// filter of only those would hide every entry).
pub fn active_filter(filter: &HashSet<String>, page: &Page) -> HashSet<String> {
	page.labels.iter().filter(|l| filter.contains(&l.id)).map(|l| l.id.clone()).collect()
}

/// The entries of the label group `group` (`None`: unlabeled, or all when
/// ungrouped) the filter shows: with labels picked, a group of another label
/// is dropped, and an entry shows if it carries any picked label.
pub fn filtered(
	group: Option<&str>,
	entries: Vec<PageEntry>,
	filter: &HashSet<String>,
) -> Vec<PageEntry> {
	if filter.is_empty() {
		return entries;
	}
	if group.is_some_and(|g| !filter.contains(g)) {
		return Vec::new();
	}
	entries.into_iter().filter(|e| e.labels.iter().any(|l| filter.contains(l))).collect()
}

// ---- Timeline ----

/// `YYYY-MM-DD` that is a real date.
pub fn is_day(s: &str) -> bool {
	s.len() == 10 && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// The UTC day (`YYYY-MM-DD`) an entry is dated by (`sortAt` is UTC), or `""` if malformed.
pub fn day_of(sort_at: &str) -> &str {
	sort_at.get(..10).filter(|d| is_day(d)).unwrap_or("")
}

/// The page's date notes by day; malformed and repeated dates are skipped (first wins).
pub fn date_notes_of(page: &Value) -> HashMap<String, String> {
	let mut out = HashMap::new();
	for n in page.get("dateNotes").and_then(Value::as_array).into_iter().flatten() {
		let (Some(d), Some(text)) =
			(n.get("date").and_then(Value::as_str), n.get("description").and_then(Value::as_str))
		else {
			continue;
		};
		if is_day(d) && !text.is_empty() {
			out.entry(d.to_string()).or_insert_with(|| text.to_string());
		}
	}
	out
}

/// Entries spanning more than this many days get month headers in the timeline.
pub const MONTH_HEADERS_AFTER_DAYS: i64 = 90;

pub fn span_days(first: &str, last: &str) -> i64 {
	let p = |d: &str| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok();
	match (p(first), p(last)) {
		(Some(a), Some(b)) => (b - a).num_days().abs(),
		_ => 0,
	}
}

const MONTHS: [&str; 12] = [
	"January",
	"February",
	"March",
	"April",
	"May",
	"June",
	"July",
	"August",
	"September",
	"October",
	"November",
	"December",
];

/// `2026-12-16` → `Dec 16, 2026`.
pub fn format_day(day: &str) -> String {
	match NaiveDate::parse_from_str(day, "%Y-%m-%d") {
		Ok(d) => format!("{} {}, {}", &MONTHS[d.month0() as usize][..3], d.day(), d.year()),
		Err(_) => day.to_string(),
	}
}

/// `2026-12` → `December 2026`.
pub fn format_month(month: &str) -> String {
	match NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d") {
		Ok(d) => format!("{} {}", MONTHS[d.month0() as usize], d.year()),
		Err(_) => month.to_string(),
	}
}

/// One row of a timeline group.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineRow {
	Month(String),
	/// A day and how many entries follow under it.
	Day(String, usize),
	/// Index into the group's entries.
	Entry(usize),
}

/// The timeline's rows: a day header wherever the day changes (manual order
/// can revisit a day), month headers too when the entries span months.
pub fn timeline_rows(entries: &[PageEntry]) -> Vec<TimelineRow> {
	let days: Vec<&str> = entries.iter().map(|e| day_of(&e.sort_at)).collect();
	let valid: Vec<&str> = days.iter().copied().filter(|d| !d.is_empty()).collect();
	let months = match (valid.first(), valid.last()) {
		(Some(a), Some(b)) => span_days(a, b) > MONTH_HEADERS_AFTER_DAYS,
		_ => false,
	};
	let mut rows = Vec::new();
	let (mut last_day, mut last_month) = ("", "");
	for (i, day) in days.iter().enumerate() {
		if !day.is_empty() && *day != last_day {
			let month = &day[..7];
			if months && month != last_month {
				rows.push(TimelineRow::Month(month.to_string()));
			}
			let count = days[i..].iter().take_while(|d| *d == day).count();
			rows.push(TimelineRow::Day(day.to_string(), count));
			last_day = day;
			last_month = month;
		}
		rows.push(TimelineRow::Entry(i));
	}
	rows
}

// ---- Q&A ----

/// One question of the Q&A layout and the entries answering it.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
	/// Unique on the page: the label group's scope and the normalized title.
	pub key: String,
	pub title: String,
	pub entries: Vec<PageEntry>,
}

/// Titles match ignoring case, surrounding and repeated whitespace.
fn same_title_key(title: &str) -> String {
	title.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Groups `entries` (in order) into questions: entries whose titles match
/// share one, placed where its first entry is. Untitled entries are the
/// others, in order. `scope` keeps keys unique across label groups.
pub fn qa_questions(entries: &[PageEntry], scope: &str) -> (Vec<Question>, Vec<PageEntry>) {
	let mut out: Vec<Question> = Vec::new();
	let mut others = Vec::new();
	let mut by_title: HashMap<String, usize> = HashMap::new();
	for e in entries {
		let Some(title) = e.title.as_deref().filter(|t| !t.trim().is_empty()) else {
			others.push(e.clone());
			continue;
		};
		let k = same_title_key(title);
		match by_title.get(&k) {
			Some(&i) => out[i].entries.push(e.clone()),
			None => {
				by_title.insert(k.clone(), out.len());
				out.push(Question {
					key: format!("qa:{scope}:t:{k}"),
					title: title.trim().to_string(),
					entries: vec![e.clone()],
				});
			}
		}
	}
	(out, others)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn page(layout: Option<&str>, labels: bool) -> Page {
		let mut v =
			json!({"$type": "app.atpage.page", "title": "t", "createdAt": "2026-01-01T00:00:00Z"});
		if let Some(l) = layout {
			v["layout"] = json!(l);
		}
		if labels {
			v["labels"] = json!([{"id": "a", "name": "A"}]);
		}
		serde_json::from_value(v).unwrap()
	}

	fn entry(uri: &str, sort_at: &str, title: Option<&str>) -> PageEntry {
		labeled(uri, sort_at, title, &[])
	}

	fn labeled(uri: &str, sort_at: &str, title: Option<&str>, labels: &[&str]) -> PageEntry {
		serde_json::from_value(json!({
			"uri": uri, "cid": "c", "collector": "did:plc:x", "subject": {}, "subjectKey": uri,
			"labels": labels, "alsoCollected": [], "collectedAt": sort_at, "sortAt": sort_at, "title": title,
		}))
		.unwrap()
	}

	#[test]
	fn layouts() {
		assert_eq!(layout_of(&page(None, false), None), "list");
		assert_eq!(layout_of(&page(Some("timeline"), false), None), "timeline");
		assert_eq!(layout_of(&page(Some("cards"), false), None), "list");
		assert_eq!(layout_of(&page(Some("board"), false), None), "list");
		assert_eq!(layout_of(&page(Some("board"), true), None), "board");
		assert_eq!(layout_of(&page(Some("board"), true), Some("qa")), "qa");
		assert_eq!(layout_view("list", None), None);
		assert_eq!(layout_view("timeline", None).unwrap().group_by.as_deref(), Some("none"));
		let v = ViewPrefs { sort: Some("manual".into()), ..Default::default() };
		let b = layout_view("board", Some(v)).unwrap();
		assert_eq!((b.group_by.as_deref(), b.sort.as_deref()), (Some("label"), Some("manual")));
	}

	#[test]
	fn label_filter() {
		let t = "2026-01-01T00:00:00Z";
		let e = vec![
			labeled("a", t, None, &["a"]),
			labeled("b", t, None, &["b"]),
			labeled("ab", t, None, &["a", "b"]),
			labeled("none", t, None, &[]),
		];
		let uris = |v: Vec<PageEntry>| v.into_iter().map(|e| e.uri).collect::<Vec<_>>();
		let f = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
		assert_eq!(uris(filtered(None, e.clone(), &f(&[]))), ["a", "b", "ab", "none"]);
		assert_eq!(uris(filtered(None, e.clone(), &f(&["a"]))), ["a", "ab"]);
		assert_eq!(uris(filtered(None, e.clone(), &f(&["a", "b"]))), ["a", "b", "ab"]);
		assert!(filtered(Some("b"), e.clone(), &f(&["a"])).is_empty());
		assert_eq!(uris(filtered(Some("a"), e, &f(&["a"]))), ["a", "ab"]);
		let p = page(None, true);
		assert_eq!(active_filter(&f(&["a", "gone"]), &p), f(&["a"]));
	}

	#[test]
	fn notes_and_days() {
		let v = json!({"dateNotes": [
			{"date": "2026-02-01", "description": "first"},
			{"date": "2026-02-01", "description": "second"},
			{"date": "2026-02-30", "description": "bad day"},
			{"date": "2026-2-3", "description": "bad form"},
			{"date": "2026-03-01", "description": ""},
		]});
		let n = date_notes_of(&v);
		assert_eq!(n.len(), 1);
		assert_eq!(n["2026-02-01"], "first");
		assert_eq!(day_of("2026-02-01T10:00:00Z"), "2026-02-01");
		assert_eq!(day_of("bad"), "");
		assert_eq!(format_day("2026-12-06"), "Dec 6, 2026");
		assert_eq!(format_month("2026-12"), "December 2026");
	}

	#[test]
	fn timeline() {
		let e = [
			entry("a", "2026-01-01T00:00:00Z", None),
			entry("b", "2026-01-01T05:00:00Z", None),
			entry("c", "2026-01-02T00:00:00Z", None),
			entry("d", "2026-01-01T09:00:00Z", None),
		];
		use TimelineRow::*;
		assert_eq!(
			timeline_rows(&e),
			vec![
				Day("2026-01-01".into(), 2),
				Entry(0),
				Entry(1),
				Day("2026-01-02".into(), 1),
				Entry(2),
				Day("2026-01-01".into(), 1),
				Entry(3),
			]
		);
		let long =
			[entry("a", "2026-01-01T00:00:00Z", None), entry("b", "2026-06-01T00:00:00Z", None)];
		assert_eq!(timeline_rows(&long)[0], Month("2026-01".into()));
		assert_eq!(timeline_rows(&long)[3], Month("2026-06".into()));
	}

	#[test]
	fn questions() {
		let e = [
			entry("a", "2026-01-01T00:00:00Z", Some("Why  Rust?")),
			entry("b", "2026-01-01T00:00:00Z", None),
			entry("c", "2026-01-01T00:00:00Z", Some("How?")),
			entry("d", "2026-01-01T00:00:00Z", Some(" why rust? ")),
			entry("e", "2026-01-01T00:00:00Z", Some("  ")),
		];
		let (q, others) = qa_questions(&e, "");
		assert_eq!(q.len(), 2);
		assert_eq!(q[0].title, "Why  Rust?");
		assert_eq!(q[0].key, "qa::t:why rust?");
		assert_eq!(q[0].entries.iter().map(|e| e.uri.as_str()).collect::<Vec<_>>(), ["a", "d"]);
		assert_eq!(others.iter().map(|e| e.uri.as_str()).collect::<Vec<_>>(), ["b", "e"]);
	}
}
