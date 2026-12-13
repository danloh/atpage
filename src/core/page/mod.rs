//! Topic pages (Phase 13): assembles what a page shows from public records
//! in several repos (`docs/pages.md`).
//!
//! Input: the `app.atpage.page` record, the `app.atpage.pageItem` and
//! `app.atpage.pageReview` records gathered for it, and per-viewer facts the
//! client computes with upstream moderation (hidden items or subjects) and
//! the AppView (subject times). Output: the entries that count, deduplicated,
//! labeled, sorted and grouped, plus every other item with the reason it is
//! not shown. Pure and deterministic like the rest of the crate.
//!
//! Who counts (`collaboration.mode`, see [`page_assemble`]):
//! - the owner's entries always;
//! - current editors' entries unless the applying review hides them;
//! - anyone else's on an open page with `review: post` unless hidden, and
//!   otherwise only once accepted.
//!
//! For each entry the owner's latest review applies, else the latest by a
//! current editor. A review names the exact entry version (strongRef), so
//! an edited entry is unreviewed again.

mod assemble;
mod url;

pub use assemble::{
    page_assemble, EntryGroup, PageAssembleRequest, PageAssembly, PageEntry, RejectedEntry,
    ResolvedView, SubjectTime, MAX_PAGE_ENTRIES, MAX_PAGE_INPUT_RECORDS,
};
pub use url::canonical_url;

#[cfg(test)]
mod tests;
