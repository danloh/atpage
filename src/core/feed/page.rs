//! One page of app records from followed accounts' repos.
//!
//! A *source* is one collection in one repo (`at://did/collection`). The data
//! layer runs:
//!
//! 1. [`page_plan`] → per source: skip (done) or the `listRecords` cursor to
//!    start from (`None` = newest);
//! 2. fetch one page per source, call [`page`];
//! 3. while the output has `needs`, fetch the next page of those sources
//!    (appending to their `pages`) and call [`page`] again — up to a round
//!    limit of its choice; [`page`]'s output is a valid result after any call.
//!
//! Every planned source is passed to [`page`], including `done` ones (with no
//! pages) so they stay done in the next cursor; sources left out are dropped
//! from it (e.g. unfollowed accounts). A source with no pages, or whose last
//! page is empty or has no `next`, is exhausted: that is also how a source
//! that cannot be read (deactivated repo, PDS down) is passed.

use crate::core::sort::StableSort;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::cursor::{self, PageCursor, SourceState};
use super::key::{get_field, sort_ms, split_uri, tid_upper_bound, Key};
use super::merge::merge_keys;
use super::{check_limit, Error};
use crate::core::lexicon::is_tid;
use crate::core::time::format_datetime_ms;

/// Where a record's time comes from (catalog `time`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeRule {
    #[serde(default)]
    pub field: Option<String>,
}

/// Records whose `field` is not one of `public` are never shown. String
/// values compare as is, booleans as `"true"` / `"false"`; any other value
/// (object, array, number, null) is never public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisibilityRule {
    pub field: String,
    pub public: Vec<String>,
    /// Value assumed when the field is missing.
    pub default: String,
}

/// The ordering-relevant part of an app-directory collection entry. Accepts
/// the catalog's `CollectionSpec` JSON as is (display fields are ignored).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionRule {
    pub nsid: String,
    #[serde(default)]
    pub time: TimeRule,
    /// Record filters; a record is shown only if it passes all of them.
    /// Accepts one rule or a list (catalogs before 2026-11 used one).
    #[serde(default, deserialize_with = "one_or_many")]
    pub visibility: Vec<VisibilityRule>,
    /// Path to a strong ref of a Bluesky post announcing the record.
    #[serde(default)]
    pub announcement: Option<String>,
    /// Only records whose key is a TID. For shared collections where the
    /// app of interest uses TIDs and others do not (and non-TID keys would
    /// also break the "newest first by key" order `listRecords` relies on).
    #[serde(default)]
    pub tid_keys: bool,
    /// Record keys say nothing about time (content hashes): a repo's records
    /// are held back until the collection is read through, or
    /// [`UNORDERED_MAX_PAGES`] pages of it, and only then merged by time.
    #[serde(default)]
    pub unordered_keys: bool,
}

/// Pages read from an `unordered_keys` source before it counts as read
/// through (the data layers fetch 1 + 4 rounds per feed page).
pub const UNORDERED_MAX_PAGES: usize = 5;

/// A record as returned by `com.atproto.repo.listRecords`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawRecord {
    pub uri: String,
    pub cid: String,
    pub value: Value,
}

/// One `listRecords` page of a source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchedPage {
    /// Cursor the page was requested with (`None` = newest).
    #[serde(default)]
    pub cursor: Option<String>,
    /// Cursor the PDS returned for the following page.
    #[serde(default)]
    pub next: Option<String>,
    pub records: Vec<RawRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRef {
    pub did: String,
    pub collection: String,
}

impl SourceRef {
    fn id(&self) -> String {
        format!("at://{}/{}", self.did, self.collection)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInput {
    pub did: String,
    pub collection: String,
    /// Pages fetched so far for this page of the feed, in order.
    pub pages: Vec<FetchedPage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInput {
    pub collections: Vec<CollectionRule>,
    pub now_ms: i64,
    /// Cursor of the previous page (`None` = first page).
    #[serde(default)]
    pub cursor: Option<String>,
    pub limit: u32,
    pub sources: Vec<SourceInput>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedItem {
    pub uri: String,
    pub cid: String,
    pub did: String,
    pub collection: String,
    pub rkey: String,
    /// Canonical sort time (`YYYY-MM-DDTHH:MM:SS.mmmZ`), also the time to display.
    pub sort_at: String,
    /// Announcement post (same author) that the Feed hides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announcement: Option<String>,
    pub value: Value,
}

/// A source whose next `listRecords` page is needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceNeed {
    pub did: String,
    pub collection: String,
    pub cursor: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageOutput {
    pub items: Vec<FeedItem>,
    /// Fetch these pages and call again to fill the page (optional).
    pub needs: Vec<SourceNeed>,
    /// Cursor for the next page; `None` = end of the feed.
    pub cursor: Option<String>,
    /// Built from a sample of the sources (the data layer read only some of
    /// those it knew nothing of); never set by core.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanInput {
    #[serde(default)]
    pub cursor: Option<String>,
    pub sources: Vec<SourceRef>,
    /// Rules of the requested collections: `tidKeys` sources without a
    /// stored state start at [`tid_upper_bound`]`(now_ms)`.
    #[serde(default)]
    pub collections: Vec<CollectionRule>,
    #[serde(default)]
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStart {
    pub did: String,
    pub collection: String,
    /// Already fully read: do not fetch.
    pub done: bool,
    /// `listRecords` cursor to start from (`None` = newest).
    pub start: Option<String>,
}

pub(super) fn decode_opt(cursor: Option<&str>) -> Result<PageCursor, Error> {
    cursor.map_or_else(|| Ok(PageCursor::default()), cursor::decode)
}

/// Where each source starts for the page after `cursor`. Output is sorted by
/// `(did, collection)` and deduplicated.
pub fn page_plan(input: &PlanInput) -> Result<Vec<SourceStart>, Error> {
    let cur = decode_opt(input.cursor.as_deref())?;
    let refs: BTreeSet<&SourceRef> = input.sources.iter().collect();
    let tid_only: BTreeSet<&str> = input
        .collections
        .iter()
        .filter(|r| r.tid_keys)
        .map(|r| r.nsid.as_str())
        .collect();
    Ok(refs
        .into_iter()
        .map(|r| {
            let state = cur.src.get(&r.id());
            SourceStart {
                did: r.did.clone(),
                collection: r.collection.clone(),
                done: state == Some(&SourceState::Done),
                start: match state {
                    Some(SourceState::From(c)) => Some(c.clone()),
                    Some(SourceState::Done) => None,
                    None => input
                        .now_ms
                        .filter(|_| tid_only.contains(r.collection.as_str()))
                        .map(tid_upper_bound),
                },
            }
        })
        .collect())
}

/// A record turned into a feed entry (before merging).
struct Entry<'a> {
    key: Key,
    page: usize,
    record: &'a RawRecord,
    rkey: &'a str,
    announcement: Option<String>,
}

pub(super) fn is_visible(rule: &CollectionRule, value: &Value) -> bool {
    rule.visibility
        .iter()
        .all(|vis| match get_field(value, &vis.field) {
            None => vis.public.contains(&vis.default),
            Some(Value::String(s)) => vis.public.contains(s),
            Some(Value::Bool(b)) => vis
                .public
                .iter()
                .any(|p| p == if *b { "true" } else { "false" }),
            Some(_) => false,
        })
}

/// `visibility`: a single rule, a list of rules, or `null` (no filter).
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<VisibilityRule>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(VisibilityRule),
        Many(Vec<VisibilityRule>),
    }
    Ok(match Option::<OneOrMany>::deserialize(d)? {
        None => Vec::new(),
        Some(OneOrMany::One(v)) => vec![v],
        Some(OneOrMany::Many(v)) => v,
    })
}

/// The announcement post URI, only if it is a post by the record's author.
pub(super) fn announcement(rule: &CollectionRule, value: &Value, did: &str) -> Option<String> {
    let uri = get_field(value, rule.announcement.as_deref()?)?
        .get("uri")?
        .as_str()?;
    let (post_did, collection, _) = split_uri(uri)?;
    (post_did == did && collection == "app.bsky.feed.post").then(|| uri.to_owned())
}

/// Builds one page of the feed (see the module docs).
pub fn page(input: &PageInput) -> Result<PageOutput, Error> {
    let limit = check_limit(input.limit)?;
    let cur = decode_opt(input.cursor.as_deref())?;
    let after = cur.after.clone().map(|(ms, uri)| Key { ms, uri });
    let rules: BTreeMap<&str, &CollectionRule> = input
        .collections
        .iter()
        .map(|r| (r.nsid.as_str(), r))
        .collect();

    // One source per (did, collection); duplicates are merged page lists.
    let mut by_ref: BTreeMap<SourceRef, Vec<&FetchedPage>> = BTreeMap::new();
    for s in &input.sources {
        if !rules.contains_key(s.collection.as_str()) {
            return Err(Error(format!("no collection rule for {}", s.collection)));
        }
        let r = SourceRef {
            did: s.did.clone(),
            collection: s.collection.clone(),
        };
        by_ref.entry(r).or_default().extend(&s.pages);
    }

    let mut refs = Vec::new();
    let mut entries: Vec<Vec<Entry>> = Vec::new();
    let mut exhausted = Vec::new();
    let mut last_next: Vec<Option<&str>> = Vec::new();
    let mut floors: Vec<Option<Key>> = Vec::new();
    for (r, pages) in &by_ref {
        let rule = rules[r.collection.as_str()];
        let done = cur.src.get(&r.id()) == Some(&SourceState::Done);
        let mut list = Vec::new();
        // Oldest key among everything fetched (shown or not): nothing
        // unfetched from this source is newer.
        let mut floor: Option<Key> = None;
        if !done {
            for (p, pg) in pages.iter().enumerate() {
                for rec in &pg.records {
                    let Some((did, collection, rkey)) = split_uri(&rec.uri) else {
                        continue;
                    };
                    // A PDS can only vouch for its own repo's records; with
                    // `tid_keys`, other keys belong to other apps (and their
                    // order says nothing about time).
                    if did != r.did
                        || collection != r.collection
                        || (rule.tid_keys && !is_tid(rkey))
                    {
                        continue;
                    }
                    let time = rule
                        .time
                        .field
                        .as_deref()
                        .and_then(|f| get_field(&rec.value, f))
                        .and_then(Value::as_str);
                    let Some(ms) = sort_ms(time, &rec.uri, input.now_ms) else {
                        continue;
                    };
                    let key = Key {
                        ms,
                        uri: rec.uri.clone(),
                    };
                    if floor.as_ref().is_none_or(|f| &key < f) {
                        floor = Some(key.clone());
                    }
                    if !is_visible(rule, &rec.value) || after.as_ref().is_some_and(|a| &key >= a) {
                        continue;
                    }
                    list.push(Entry {
                        key,
                        page: p,
                        record: rec,
                        rkey,
                        announcement: announcement(rule, &rec.value, did),
                    });
                }
            }
        }
        // Newest first; equal keys (same URI twice) keep the earlier page first.
        list.stable_sort_by(|a, b| b.key.cmp(&a.key).then(a.page.cmp(&b.page)));
        let last = pages.last();
        let read_through = done
            || last.is_none_or(|pg| pg.next.is_none() || pg.records.is_empty())
            || (rule.unordered_keys && pages.len() >= UNORDERED_MAX_PAGES);
        if rule.unordered_keys && !read_through {
            // Any unfetched record may be the newest: show nothing yet, and
            // without a floor the merge asks for the next page.
            list.clear();
            floor = None;
        }
        floors.push(floor);
        exhausted.push(read_through);
        last_next.push(last.and_then(|pg| pg.next.as_deref()));
        refs.push(r);
        entries.push(list);
    }

    let keys: Vec<Vec<Option<Key>>> = entries
        .iter()
        .map(|l| l.iter().map(|e| Some(e.key.clone())).collect())
        .collect();
    let m = merge_keys(&keys, &exhausted, &floors, limit, &BTreeSet::new());

    let items: Vec<FeedItem> = m
        .emitted
        .iter()
        .map(|&(s, i)| {
            let e = &entries[s][i];
            FeedItem {
                uri: e.record.uri.clone(),
                cid: e.record.cid.clone(),
                did: refs[s].did.clone(),
                collection: refs[s].collection.clone(),
                rkey: e.rkey.to_owned(),
                sort_at: format_datetime_ms(e.key.ms),
                announcement: e.announcement.clone(),
                value: e.record.value.clone(),
            }
        })
        .collect();

    let needs = m
        .needs
        .iter()
        .filter_map(|&s| {
            Some(SourceNeed {
                did: refs[s].did.clone(),
                collection: refs[s].collection.clone(),
                cursor: last_next[s]?.to_owned(),
            })
        })
        .collect();

    let cursor = if m.done {
        None
    } else {
        let mut next = PageCursor {
            after: m
                .emitted
                .last()
                .map(|&(s, i)| {
                    let k = &entries[s][i].key;
                    (k.ms, k.uri.clone())
                })
                .or(cur.after),
            src: BTreeMap::new(),
        };
        for (s, r) in refs.iter().enumerate() {
            let rest = &entries[s][m.taken[s]..];
            let state = if rules[r.collection.as_str()].unordered_keys {
                // Key order is meaningless: done once everything read is
                // shown, otherwise read it all again (`after` skips what
                // was shown).
                (exhausted[s] && rest.is_empty()).then_some(SourceState::Done)
            } else if let Some(first_page) = rest.iter().map(|e| e.page).min() {
                // Refetch from the earliest page still holding unshown records.
                by_ref[*r][first_page].cursor.clone().map(SourceState::From)
            } else if exhausted[s] {
                Some(SourceState::Done)
            } else {
                last_next[s].map(|c| SourceState::From(c.to_owned()))
            };
            if let Some(state) = state {
                next.src.insert(r.id(), state);
            }
        }
        Some(cursor::encode(&next))
    };

    Ok(PageOutput {
        items,
        needs,
        cursor,
        partial: false,
    })
}
