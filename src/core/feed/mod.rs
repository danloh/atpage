//! AtFeed: ordering and paging of the cross-app feed.
//!
//! Two entry points, both pure (time comes in as `now_ms`):
//!
//! - [`page`] builds one page of app records (Leaflet documents, blog entries,
//!   …) from followed accounts' repos. The data layer (`atpage-sync` natively,
//!   `atp-data-web` on the web) only does I/O: it asks [`page_plan`] where each
//!   source starts, fetches `listRecords` pages, and calls [`page`] until it
//!   returns no `needs`. Core turns records into items (time key, visibility,
//!   announcement), merges, and owns the opaque page cursor, so both backends
//!   page identically.
//! - [`merge`] is the generic k-way merge of already ordered sources. The UI
//!   uses it to interleave the signed-in user's Following timeline (which
//!   needs the user's session, so it is loaded in TS) with app items.
//!
//! **Order:** newest first by sort time, ties by AT-URI descending. Sort time =
//! the collection's time field (RFC 3339), else the record key's TID
//! timestamp; either is capped at `now_ms`, so a record dated in the future
//! cannot stay at the top. A record with neither is skipped.
//!
//! **Merge rule:** an item is emitted only while every source that may still
//! have more items has at least one buffered item, so an unfetched record
//! can never be newer than an emitted one (assuming each source delivers its
//! records roughly newest first, as `listRecords` does by record key).
//! Collections whose keys are not time-ordered (`unorderedKeys`, e.g. content
//! hashes) are read through per repo, up to a page cap, before any of their
//! records is merged.

mod cursor;
mod index;
mod key;
mod merge;
mod page;

pub use index::{
    cursor_after, head_start, head_starts, index_page, record_key, record_keys, HeadStartsInput,
    IndexPageInput, IndexPageOutput, KnownSource, RecordKeysInput, SortKey,
};
pub(crate) use key::split_uri;
pub use key::{get_field, tid_cursor_at, tid_timestamp_ms, tid_upper_bound};
pub use merge::{merge, MergeEntry, MergeInput, MergeOutput, MergeSource, MergedItem};
pub use page::{
    page, page_plan, CollectionRule, FeedItem, FetchedPage, PageInput, PageOutput, PlanInput,
    RawRecord, SourceInput, SourceNeed, SourceRef, SourceStart, TimeRule, VisibilityRule,
    UNORDERED_MAX_PAGES,
};

use std::fmt;

/// Largest page or merge size accepted.
pub const MAX_LIMIT: u32 = 100;

/// Invalid input to an AtFeed call (bad cursor, limit, missing rule).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn check_limit(limit: u32) -> Result<usize, Error> {
    if (1..=MAX_LIMIT).contains(&limit) {
        Ok(limit as usize)
    } else {
        Err(Error(format!("limit must be 1..={MAX_LIMIT}")))
    }
}

#[cfg(test)]
mod tests;
