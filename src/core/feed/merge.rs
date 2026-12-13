//! Generic k-way merge over ordered sources.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::key::{sort_ms, Key};
use super::{check_limit, Error};
use crate::core::time::format_datetime_ms;

/// One item of an ordered source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeEntry {
    pub uri: String,
    /// RFC 3339 time to sort by (e.g. a post's or repost's `indexedAt`, or an
    /// AtFeed item's `sortAt`). Missing or invalid: the URI's TID is used.
    #[serde(default)]
    pub time: Option<String>,
    /// URI of a post that announces this item; that post is hidden.
    #[serde(default)]
    pub announcement: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeSource {
    /// Buffered items, in the order the source delivered them.
    pub entries: Vec<MergeEntry>,
    /// No items beyond `entries` exist.
    pub exhausted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeInput {
    pub sources: Vec<MergeSource>,
    pub limit: u32,
    pub now_ms: i64,
    /// URIs never emitted (e.g. announcement posts of items shown earlier).
    #[serde(default)]
    pub hide: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedItem {
    /// Index into `MergeInput.sources`.
    pub source: u32,
    /// Index into that source's `entries`.
    pub index: u32,
    /// Canonical sort time (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
    pub sort_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeOutput {
    pub items: Vec<MergedItem>,
    /// Entries consumed per source (emitted, hidden, duplicate or without a
    /// time). Drop this prefix before the next call.
    pub taken: Vec<u32>,
    /// Sources that must deliver more entries before anything else can be
    /// emitted (empty when the limit was reached or all sources are done).
    pub needs: Vec<u32>,
    /// Every source is exhausted and fully consumed.
    pub done: bool,
}

/// Result of [`merge_keys`].
pub(crate) struct Merged {
    /// `(source, index)` in emission order.
    pub emitted: Vec<(usize, usize)>,
    pub taken: Vec<usize>,
    pub needs: Vec<usize>,
    pub done: bool,
}

/// Merges sources of optional keys (`None` = no usable time: consumed, never
/// emitted). Each source is consumed front to back.
///
/// `floors[s]`: how far source `s` has been read — the oldest key among
/// everything fetched from it, shown or not (nothing unfetched is newer). A
/// live source whose buffer ran out only blocks items older than its floor;
/// without a floor it blocks everything (it must deliver more first).
pub(crate) fn merge_keys(
    sources: &[Vec<Option<Key>>],
    exhausted: &[bool],
    floors: &[Option<Key>],
    limit: usize,
    hide: &BTreeSet<&str>,
) -> Merged {
    let mut pos = vec![0usize; sources.len()];
    let mut emitted = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut needs = Vec::new();

    while emitted.len() < limit {
        // Skip entries without a key: they can never be emitted.
        for (s, entries) in sources.iter().enumerate() {
            while pos[s] < entries.len() && entries[pos[s]].is_none() {
                pos[s] += 1;
            }
        }
        // Newest head; on equal keys the lower source index wins.
        let best = (0..sources.len())
            .filter_map(|s| sources[s].get(pos[s]).map(|k| (s, k.as_ref())))
            .fold(None::<(usize, &Key)>, |best, (s, k)| match (best, k) {
                (_, None) => best,
                (None, Some(k)) => Some((s, k)),
                (Some((_, b)), Some(k)) if k > b => Some((s, k)),
                (b, _) => b,
            });
        // Live sources with nothing buffered that might still hold something
        // newer than (or as new as) the candidate must deliver more first.
        needs = (0..sources.len())
            .filter(|&s| {
                !exhausted[s]
                    && pos[s] == sources[s].len()
                    && match (&floors[s], best) {
                        (Some(floor), Some((_, key))) => key < floor,
                        _ => true,
                    }
            })
            .collect();
        if !needs.is_empty() {
            break;
        }
        let Some((s, key)) = best else { break };
        let index = pos[s];
        pos[s] += 1;
        if hide.contains(key.uri.as_str()) || !seen.insert(key.uri.as_str()) {
            continue;
        }
        emitted.push((s, index));
    }
    if emitted.len() >= limit {
        needs.clear();
    }
    let done = (0..sources.len()).all(|s| exhausted[s] && pos[s] == sources[s].len());
    Merged {
        emitted,
        taken: pos,
        needs,
        done,
    }
}

/// Interleaves ordered sources newest first (see the module docs).
pub fn merge(input: &MergeInput) -> Result<MergeOutput, Error> {
    let limit = check_limit(input.limit)?;
    let keys: Vec<Vec<Option<Key>>> = input
        .sources
        .iter()
        .map(|src| {
            src.entries
                .iter()
                .map(|e| {
                    sort_ms(e.time.as_deref(), &e.uri, input.now_ms).map(|ms| Key {
                        ms,
                        uri: e.uri.clone(),
                    })
                })
                .collect()
        })
        .collect();
    let exhausted: Vec<bool> = input.sources.iter().map(|s| s.exhausted).collect();
    let hide: BTreeSet<&str> = input
        .hide
        .iter()
        .map(String::as_str)
        .chain(
            input
                .sources
                .iter()
                .flat_map(|s| &s.entries)
                .filter_map(|e| e.announcement.as_deref()),
        )
        .collect();

    // Ordered sources hand over everything they delivered: no floors.
    let floors = vec![None; keys.len()];
    let m = merge_keys(&keys, &exhausted, &floors, limit, &hide);
    let to_u32 = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    Ok(MergeOutput {
        items: m
            .emitted
            .iter()
            .map(|&(s, i)| MergedItem {
                source: to_u32(s),
                index: to_u32(i),
                sort_at: format_datetime_ms(keys[s][i].as_ref().map_or(0, |k| k.ms)),
            })
            .collect(),
        taken: m.taken.into_iter().map(to_u32).collect(),
        needs: m.needs.into_iter().map(to_u32).collect(),
        done: m.done,
    })
}
