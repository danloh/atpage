//! The "N new" counter while the Feed is open: Jetstream `create` commits newer than the subscription,
//! in the shown collections, from the viewer and their follows (or the viewer
//! only, for Mine), counted once per document and only when core would show
//! the record.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use leptos::prelude::*;

use super::catalog::CollectionSpec;
use super::gather::Scope;
use super::refs::accepts_record;
use crate::core::feed::{FetchedPage, PageInput, RawRecord, SourceInput, page};
use crate::core::lexicon::is_tid;
use crate::xrpc::jetstream::{LiveEvent, LiveOptions, LiveStream, MAX_WANTED_DIDS};
use crate::xrpc::now_ms;

/// Whether core would show `record` as a Feed item right now.
pub fn would_show(
	spec: &CollectionSpec,
	did: &str,
	rkey: &str,
	cid: &str,
	record: &serde_json::Value,
) -> bool {
	if !accepts_record(spec, record, None) {
		return false;
	}
	let rule = spec.rule();
	let collection = rule.nsid.clone();
	let input = PageInput {
		collections: vec![rule],
		now_ms: now_ms(),
		cursor: None,
		limit: 1,
		sources: vec![SourceInput {
			did: did.to_string(),
			collection: collection.clone(),
			pages: vec![FetchedPage {
				cursor: None,
				next: None,
				records: vec![RawRecord {
					uri: format!("at://{did}/{collection}/{rkey}"),
					cid: cid.to_string(),
					value: record.clone(),
				}],
			}],
		}],
	};
	page(&input).is_ok_and(|o| !o.items.is_empty())
}

struct Filter {
	/// `None`: any account (too many follows to send).
	dids: Option<BTreeSet<String>>,
	specs: BTreeMap<String, CollectionSpec>,
	seen: HashSet<String>,
}

/// A running counter; stop it when the view goes away or its inputs change.
pub struct LiveCount {
	pub count: ReadSignal<usize>,
	stream: LiveStream,
}

impl LiveCount {
	pub fn stop(&self) {
		self.stream.stop();
	}
}

/// Starts counting. `follows` is the viewer's follow list (unused for Mine).
pub fn start(
	viewer: &str,
	scope: Scope,
	follows: &[String],
	specs: &[CollectionSpec],
) -> LiveCount {
	let (count, set_count) = signal(0usize);
	let mut dids: BTreeSet<String> = BTreeSet::from([viewer.to_string()]);
	if scope == Scope::Following {
		dids.extend(follows.iter().cloned());
	}
	let specs: BTreeMap<String, CollectionSpec> =
		specs.iter().map(|s| (s.nsid.clone(), s.clone())).collect();
	let options = LiveOptions {
		wanted_collections: specs.keys().cloned().collect(),
		wanted_dids: if dids.len() <= MAX_WANTED_DIDS {
			dids.iter().cloned().collect()
		} else {
			Vec::new()
		},
	};
	// No cursor: the stream starts at its live tip, so every commit is newer
	// than the subscription (comparing with this device's clock would drop
	// events when the clock runs fast); reconnect replays are counted once
	// through `seen`.
	let filter = Rc::new(RefCell::new(Filter { dids: Some(dids), specs, seen: HashSet::new() }));
	let stream = LiveStream::start(None, options, 0, move |ev| {
		let LiveEvent::Commit(c) = ev else { return };
		let mut f = filter.borrow_mut();
		if c.operation != "create" {
			return;
		}
		if f.dids.as_ref().is_some_and(|d| !d.contains(&c.did)) {
			return;
		}
		let (Some(spec), Some(record)) = (f.specs.get(&c.collection), c.record.as_ref()) else {
			return;
		};
		if !would_show(spec, &c.did, &c.rkey, c.cid.as_deref().unwrap_or(""), record) {
			return;
		}
		// One per document: Leaflet writes one document to two collections.
		let key = if is_tid(&c.rkey) { format!("{}/{}", c.did, c.rkey) } else { c.uri.clone() };
		if f.seen.insert(key) {
			set_count.update(|n| *n += 1);
		}
	});
	LiveCount { count, stream }
}
