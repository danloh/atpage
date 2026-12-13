//! AtFeed pages from the data layer's index of cached records.
//!
//! [`page`](super::page) is handed `listRecords` pages and keeps every
//! source's position in its cursor, so each feed page re-reads every source.
//! [`index_page`] instead takes what the data layer already knows of each
//! source, kept in its cache across pages and sessions:
//!
//! - `records`: every record of the source with a key at or above `floor`
//!   (the data layer may also pass records above the cursor: they are
//!   skipped; records below `floor` are ignored);
//! - `floor`: how far down the source is known (`None`: nothing is, so it
//!   blocks every item until it delivers);
//! - `exhausted`: nothing exists below `floor`.
//!
//! The merge is [`page`](super::page)'s: an item is emitted only when no
//! source that may hold more could hold something newer, so a source whose
//! floor lies above an item must deliver first (`needs`). The data layer then
//! reads the next `listRecords` page of those sources only, extends what it
//! knows, and calls again.
//!
//! The data layer passes records from an index, newest first, up to some
//! number: `cutoff` is the oldest key it passed when it stopped early (`None`:
//! it passed everything it holds). Below the cutoff nothing is known of any
//! source, so a source known further down counts as known down to the cutoff
//! only, and blocking there means "read more from the index" (`more`), not
//! "read the PDS". A source with no passed records whose floor is at or below
//! the cutoff (or that is exhausted) cannot change the page and need not be
//! passed at all.
//!
//! The cursor holds only the last item shown (`after`).
//!
//! Keys are [`record_key`]: the collection's time field, else the record
//! key's TID, raw (the data layer indexes them); comparisons cap them at
//! `now_ms`, as [`page`](super::page) does.

use crate::core::sort::StableSort;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::cursor::{self, PageCursor};
use super::key::{get_field, sort_ms, split_uri, tid_upper_bound, Key};
use super::merge::merge_keys;
use super::page::{announcement, decode_opt, is_visible};
use super::{check_limit, CollectionRule, Error, FeedItem, RawRecord, SourceRef};
use crate::core::lexicon::is_tid;
use crate::core::time::format_datetime_ms;

/// A sort key: time (epoch ms), then AT-URI; greater = newer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SortKey {
    pub ms: i64,
    pub uri: String,
}

/// A record's raw sort key under `rule` (not capped at now): the time field
/// if it parses, else the record key's TID. `None` when the record does not
/// belong to the rule's collection, is excluded by `tidKeys`, or has no
/// usable time; such records are never shown and do not move a floor.
pub fn record_key(rule: &CollectionRule, record: &RawRecord) -> Option<SortKey> {
    let (_, collection, rkey) = split_uri(&record.uri)?;
    if collection != rule.nsid || (rule.tid_keys && !is_tid(rkey)) {
        return None;
    }
    let time = rule
        .time
        .field
        .as_deref()
        .and_then(|f| get_field(&record.value, f))
        .and_then(Value::as_str);
    Some(SortKey {
        ms: sort_ms(time, &record.uri, i64::MAX)?,
        uri: record.uri.clone(),
    })
}

/// [`record_key`] of many records under one rule (the web data layer's index).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordKeysInput {
    pub rule: CollectionRule,
    pub records: Vec<RawRecord>,
}

/// One key (or `None`) per input record, in order.
pub fn record_keys(input: &RecordKeysInput) -> Result<Vec<Option<SortKey>>, Error> {
    Ok(input
        .records
        .iter()
        .map(|r| record_key(&input.rule, r))
        .collect())
}

/// Where a source's head read starts: [`tid_upper_bound`] for `tidKeys`
/// collections (skipping other apps' non-TID keys), else the newest record.
pub fn head_start(rule: &CollectionRule, now_ms: i64) -> Option<String> {
    rule.tid_keys.then(|| tid_upper_bound(now_ms))
}

/// [`head_start`] of each collection (the web data layer).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadStartsInput {
    pub collections: Vec<CollectionRule>,
    pub now_ms: i64,
}

pub fn head_starts(input: &HeadStartsInput) -> Result<Vec<Option<String>>, Error> {
    Ok(input
        .collections
        .iter()
        .map(|r| head_start(r, input.now_ms))
        .collect())
}

/// The last item a cursor shows (`None`: the first page). Validates it.
pub fn cursor_after(cursor: Option<&str>) -> Result<Option<SortKey>, Error> {
    Ok(decode_opt(cursor)?
        .after
        .map(|(ms, uri)| SortKey { ms, uri }))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownSource {
    pub did: String,
    pub collection: String,
    /// Every record with a key at or above `floor` (more is fine).
    pub records: Vec<RawRecord>,
    /// How far down the source is known; `None` = nothing is.
    #[serde(default)]
    pub floor: Option<SortKey>,
    /// Nothing exists below `floor`.
    #[serde(default)]
    pub exhausted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexPageInput {
    pub collections: Vec<CollectionRule>,
    pub now_ms: i64,
    /// Cursor of the previous page (`None` = first page).
    #[serde(default)]
    pub cursor: Option<String>,
    pub limit: u32,
    pub sources: Vec<KnownSource>,
    /// The oldest key passed when the index stopped early (see the module
    /// docs); `None` = every indexed record was passed.
    #[serde(default)]
    pub cutoff: Option<SortKey>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexPageOutput {
    pub items: Vec<FeedItem>,
    /// Sources that must be read further down (their next `listRecords`
    /// page) before the page can go on.
    pub needs: Vec<SourceRef>,
    /// The index must pass more records (below the cutoff) before the page
    /// can go on.
    pub more: bool,
    /// Cursor for the next page; `None` = end of the feed.
    pub cursor: Option<String>,
}

struct Entry<'a> {
    key: Key,
    record: &'a RawRecord,
    rkey: &'a str,
    announcement: Option<String>,
}

/// Builds one page from what the data layer knows (see the module docs).
pub fn index_page(input: &IndexPageInput) -> Result<IndexPageOutput, Error> {
    let limit = check_limit(input.limit)?;
    let cur = decode_opt(input.cursor.as_deref())?;
    let after = cur.after.clone().map(|(ms, uri)| Key { ms, uri });
    let rules: BTreeMap<&str, &CollectionRule> = input
        .collections
        .iter()
        .map(|r| (r.nsid.as_str(), r))
        .collect();
    let raw = |k: &SortKey| Key {
        ms: k.ms,
        uri: k.uri.clone(),
    };
    let cap = |k: Key| Key {
        ms: k.ms.min(input.now_ms),
        uri: k.uri,
    };

    let capped_cutoff = input.cutoff.as_ref().map(|c| cap(raw(c)));
    let mut refs: Vec<SourceRef> = Vec::new();
    let mut clipped: Vec<bool> = Vec::new();
    let mut entries: Vec<Vec<Entry>> = Vec::new();
    let mut floors: Vec<Option<Key>> = Vec::new();
    let mut exhausted: Vec<bool> = Vec::new();
    let mut seen_refs: BTreeSet<SourceRef> = BTreeSet::new();
    for s in &input.sources {
        let Some(rule) = rules.get(s.collection.as_str()) else {
            return Err(Error(format!("no collection rule for {}", s.collection)));
        };
        let r = SourceRef {
            did: s.did.clone(),
            collection: s.collection.clone(),
        };
        if !seen_refs.insert(r.clone()) {
            return Err(Error(format!("{} passed twice", r.did)));
        }
        let raw_floor = s.floor.as_ref().map(raw);
        // Only a non-future floor guarantees every unfetched record (raw key <
        // raw_floor) also has a capped key below `floor`. If every fetched
        // record was future-dated (`raw_floor.ms > now_ms`), an unfetched
        // record could still cap to `(now_ms, higher_uri)`, so it neither
        // clips at `cutoff` nor caps the merge floor.
        let floor = raw_floor.as_ref().filter(|f| f.ms <= input.now_ms).cloned();
        // Known below the capped cutoff, but its records there were not passed.
        let clip = capped_cutoff
            .as_ref()
            .filter(|c| floor.as_ref().is_some_and(|f| f < *c))
            .cloned();
        let mut list = Vec::new();
        for rec in &s.records {
            let Some((did, _, rkey)) = split_uri(&rec.uri) else {
                continue;
            };
            // A PDS can only vouch for its own repo's records.
            if did != s.did {
                continue;
            }
            let Some(rk) = record_key(rule, rec).map(|k| raw(&k)) else {
                continue;
            };
            if raw_floor.as_ref().is_some_and(|f| &rk < f) {
                continue;
            }
            let key = cap(rk);
            if capped_cutoff.as_ref().is_some_and(|c| &key < c)
                || !is_visible(rule, &rec.value)
                || after.as_ref().is_some_and(|a| &key >= a)
            {
                continue;
            }
            list.push(Entry {
                key,
                record: rec,
                rkey,
                announcement: announcement(rule, &rec.value, did),
            });
        }
        if rule.unordered_keys && floor.is_none() && !s.exhausted {
            // Not read through: any unknown record may be the newest.
            list.clear();
        }
        // Newest first; the same URI twice is merged away below.
        list.stable_sort_by(|a, b| b.key.cmp(&a.key));
        list.dedup_by(|a, b| a.key == b.key);
        refs.push(r);
        clipped.push(clip.is_some());
        exhausted.push(s.exhausted && clip.is_none());
        floors.push(clip.or(floor));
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
    let more = m.needs.iter().any(|&s| clipped[s]);
    let needs = m
        .needs
        .iter()
        .filter(|&&s| !clipped[s])
        .map(|&s| refs[s].clone())
        .collect();
    let last = m
        .emitted
        .last()
        .map(|&(s, i)| {
            let k = &entries[s][i].key;
            (k.ms, k.uri.clone())
        })
        .or(cur.after);
    let cursor = (!m.done || capped_cutoff.is_some()).then(|| {
        cursor::encode(&PageCursor {
            after: last,
            src: BTreeMap::new(),
        })
    });
    Ok(IndexPageOutput {
        items,
        needs,
        more,
        cursor,
    })
}
