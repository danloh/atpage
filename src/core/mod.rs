//! Pure, deterministic compute core: Feed paging/merge (`feed`) and topic
//! page assembly (`page`), with the helpers they need.
//!
//! Rules for everything in this module (keep them, so results stay identical
//! for every client that reads the same records):
//! - no I/O and no clock reads (time is always passed in as UTC epoch milliseconds);
//! - integer arithmetic only (no floats);
//! - ordered collections only (`BTreeMap` / sorted `Vec`), never `HashMap` iteration;
//! - sorts go through [`sort::StableSort`], never the standard slice sorts.

#![allow(dead_code, unused_imports)]

pub mod encoding;
pub mod feed;
pub mod lexicon;
pub mod page;
pub mod sort;
pub mod time;

/// Largest clock skew tolerated for record times (10 minutes).
pub const MAX_CLOCK_SKEW_MS: i64 = 10 * 60 * 1000;
