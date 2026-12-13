//! Record types for the `app.atpage.*` lexicons used by the vendored core
//! (pages and their records). Vendored from atpage-core's `lexicon` module,
//! trimmed to what pages and feeds need.
//!
//! Two layers, both deterministic:
//! - **serde** mirrors the lexicon shape (unknown fields ignored, so records
//!   written by newer clients still parse);
//! - [`Validate::validate`] enforces everything that affects computed results.
//!   Records read from other accounts' repos were never checked by our write
//!   path, so readers must run it on every record.

mod defs;
mod page;

use std::fmt;

pub use defs::{is_did, StrongRef};
pub use page::{
    is_label_id, is_position, CollabMode, Collaboration, Decision, ItemSubject, LinkSubject, Page,
    PageFollow, PageItem, PageLabel, PageReview, RecordSubject, ReviewPolicy, ViewPrefs,
    MAX_ITEM_LABELS, MAX_PAGE_EDITORS, MAX_PAGE_LABELS,
};

/// Collection NSIDs.
pub mod nsid {
    pub const FEED_PREFS: &str = "app.atpage.feedPrefs";
    pub const FEED_APP: &str = "app.atpage.feedApp";
    pub const PAGE: &str = "app.atpage.page";
    pub const PAGE_ITEM: &str = "app.atpage.pageItem";
    pub const PAGE_REVIEW: &str = "app.atpage.pageReview";
    pub const PAGE_FOLLOW: &str = "app.atpage.pageFollow";
    pub const AUTOMATION: &str = "app.atpage.automation";
}

/// Why a record is not usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub String);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Invalid {}

/// Semantic validation of a parsed record; `rkey` is its record key.
pub trait Validate {
    fn validate(&self, rkey: &str) -> Result<(), Invalid>;
}

pub(crate) fn invalid<T>(msg: impl Into<String>) -> Result<T, Invalid> {
    Err(Invalid(msg.into()))
}

/// TID record key (13 chars, base32-sortable, first char `2-7a-j`).
pub fn is_tid(rkey: &str) -> bool {
    const ALPHABET: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";
    let b = rkey.as_bytes();
    b.len() == 13 && ALPHABET[..16].contains(&b[0]) && b.iter().all(|c| ALPHABET.contains(c))
}

pub(crate) fn check_tid(rkey: &str) -> Result<(), Invalid> {
    if is_tid(rkey) {
        Ok(())
    } else {
        invalid(format!("record key {rkey} is not a TID"))
    }
}

pub(crate) fn datetime(field: &str, s: &str) -> Result<i64, Invalid> {
    crate::core::time::parse_datetime_ms(s)
        .ok_or_else(|| Invalid(format!("{field} is not a datetime: {s}")))
}
