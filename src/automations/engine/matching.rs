//! Which events and times start which automations.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use super::limits::MAX_CATCH_UP_MS;
use super::time::schedule_slot_start;
use super::types::{
	Automation, ScheduleTrigger, SourceEvent, Step, StrongRef, Trigger, is_notification_reason,
};
use crate::core::time::parse_datetime_ms;

/// Whether `event` starts a run of `a` (trigger only; steps may still gate it).
pub fn matches_event(
	a: &Automation,
	event: &SourceEvent,
	self_did: &str,
	follows: &HashSet<String>,
) -> bool {
	match &a.trigger {
		Trigger::Notification(t) => {
			event.reason.as_ref().is_some_and(|r| t.reasons.contains(r)) && event.did != self_did
		}
		// A notification never starts a record trigger: its record also comes through the stream.
		Trigger::Record(t) if event.reason.is_none() => {
			if t.collection != event.collection || !t.operations.contains(&event.operation) {
				return false;
			}
			match t.actors() {
				"self" => event.did == self_did,
				"follows" => follows.contains(&event.did),
				"dids" => t.dids.as_ref().is_some_and(|d| d.contains(&event.did)),
				"any" => true,
				_ => false,
			}
		}
		_ => false,
	}
}

/// When the automation was created or last edited (ms).
pub fn automation_since(a: &Automation) -> i64 {
	let created = parse_datetime_ms(&a.created_at).unwrap_or(0);
	let updated = a.updated_at.as_deref().and_then(parse_datetime_ms).unwrap_or(created);
	created.max(updated)
}

/// Older than the automation (or its last edit), or than the catch-up window.
pub fn is_stale(a: &Automation, event: &SourceEvent, now_ms: i64) -> bool {
	let ms = event.time_us.div_euclid(1000);
	ms < automation_since(a) || ms < now_ms - MAX_CATCH_UP_MS
}

/// One run per record version.
pub fn event_source_key(e: &SourceEvent) -> String {
	if e.operation == "delete" {
		format!("{}@delete:{}", e.uri, e.time_us)
	} else {
		format!("{}@{}", e.uri, e.cid.as_deref().unwrap_or(""))
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamWants {
	/// Triggers on given accounts: one DID-filtered subscription `(collections, dids)`.
	pub filtered: Option<(Vec<String>, Vec<String>)>,
	/// Triggers on every account: collections streamed without a DID filter.
	pub any: Option<Vec<String>>,
}

/// The stream subscriptions for a set of automations.
pub fn stream_wants(
	automations: &[&Automation],
	self_did: &str,
	follows: &HashSet<String>,
	max_dids: usize,
) -> StreamWants {
	let triggers: Vec<_> = automations
		.iter()
		.filter_map(|a| match &a.trigger {
			Trigger::Record(t) => Some(t),
			_ => None,
		})
		.collect();
	let mut any_collections: BTreeSet<String> =
		triggers.iter().filter(|t| t.actors() == "any").map(|t| t.collection.clone()).collect();
	let dids_of = |ts: &[&&super::types::RecordTrigger]| {
		let mut dids: HashSet<String> = HashSet::new();
		for t in ts {
			match t.actors() {
				"self" => {
					dids.insert(self_did.to_string());
				}
				"dids" => dids.extend(t.dids.iter().flatten().cloned()),
				"follows" => dids.extend(follows.iter().cloned()),
				_ => {}
			}
		}
		dids
	};
	let mut filtered: Vec<_> = triggers
		.iter()
		.filter(|t| t.actors() != "any" && !any_collections.contains(&t.collection))
		.collect();
	if dids_of(&filtered).len() > max_dids {
		for t in &filtered {
			if t.actors() == "follows" {
				any_collections.insert(t.collection.clone());
			}
		}
		filtered.retain(|t| !any_collections.contains(&t.collection));
	}
	let dids = dids_of(&filtered);
	let collections: BTreeSet<String> = filtered.iter().map(|t| t.collection.clone()).collect();
	let mut ordered: Vec<String> = dids.into_iter().collect();
	ordered.sort_by(|a, b| (a != self_did).cmp(&(b != self_did)).then_with(|| a.cmp(b)));
	ordered.truncate(max_dids);
	StreamWants {
		filtered: (!collections.is_empty() && !ordered.is_empty())
			.then(|| (collections.into_iter().collect(), ordered)),
		any: (!any_collections.is_empty()).then(|| any_collections.into_iter().collect()),
	}
}

/// The event a notification (`app.bsky.notification.listNotifications`) stands for.
pub fn notification_event(n: &Value) -> Option<SourceEvent> {
	let reason = n.get("reason")?.as_str()?;
	if !is_notification_reason(reason) {
		return None;
	}
	let uri = n.get("uri")?.as_str()?;
	let (did_in_uri, collection, rkey) = crate::xrpc::split_at_uri(uri)?;
	let _ = did_in_uri;
	let ms = parse_datetime_ms(n.get("indexedAt")?.as_str()?)?;
	Some(SourceEvent {
		did: n.get("author")?.get("did")?.as_str()?.to_string(),
		collection: collection.to_string(),
		rkey: rkey.to_string(),
		uri: uri.to_string(),
		cid: n.get("cid").and_then(Value::as_str).map(str::to_string),
		operation: "create".into(),
		record: n.get("record").cloned(),
		time_us: ms * 1000,
		reason: Some(reason.to_string()),
		reason_subject: n
			.get("reasonSubject")
			.and_then(Value::as_str)
			.filter(|s| !s.is_empty())
			.map(str::to_string),
	})
}

/// The notification reasons the automations watch (sorted; empty: no polling).
pub fn notification_reasons(automations: &[&Automation]) -> Vec<String> {
	let mut out = BTreeSet::new();
	for a in automations {
		if let Trigger::Notification(t) = &a.trigger {
			out.extend(t.reasons.iter().cloned());
		}
	}
	out.into_iter().collect()
}

/// The schedule slot at `now_ms` (start of the current period, UTC ms).
pub fn schedule_slot(t: &ScheduleTrigger, now_ms: i64) -> i64 {
	schedule_slot_start(t.every_minutes, t.time_of_day.as_deref(), t.time_zone.as_deref(), now_ms)
}

/// Whether a run for the slot at `now_ms` is due, given the last slot run on this device.
pub fn schedule_due(t: &ScheduleTrigger, now_ms: i64, last_slot: Option<i64>) -> bool {
	last_slot.is_none_or(|last| schedule_slot(t, now_ms) > last)
}

/// The record for copying `a` into another repo: lineage set, turned off and
/// in dry run, variables not marked `preserveOnDuplicate` emptied.
pub fn duplicate_automation(a: &Automation, source: &StrongRef, now_iso: &str) -> Automation {
	fn empty_vars(steps: &mut [Step]) {
		for s in steps {
			match s {
				Step::SetVariable(v) if v.preserve_on_duplicate != Some(true) => v.value.clear(),
				Step::Condition(c) => {
					if let Some(t) = c.then.as_mut() {
						empty_vars(t);
					}
					if let Some(e) = c.else_.as_mut() {
						empty_vars(e);
					}
				}
				Step::ForEach(f) => empty_vars(&mut f.steps),
				_ => {}
			}
		}
	}
	let mut copy = a.clone();
	empty_vars(&mut copy.steps);
	copy.enabled = Some(false);
	copy.dry_run = Some(true);
	copy.fork_of = Some(source.clone());
	copy.fork_root = Some(a.fork_root.clone().unwrap_or_else(|| source.clone()));
	copy.created_at = now_iso.to_string();
	copy.updated_at = None;
	copy
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::automations::engine::types::{RecordTrigger, t};
	use serde_json::json;

	fn auto(trigger: Value) -> Automation {
		serde_json::from_value(json!({
			"name": "a", "trigger": trigger,
			"steps": [{"$type": t::STOP, "id": "s"}],
			"createdAt": "2026-12-01T00:00:00.000Z"
		}))
		.unwrap()
	}

	fn ev(did: &str, collection: &str) -> SourceEvent {
		SourceEvent {
			did: did.into(),
			collection: collection.into(),
			rkey: "k".into(),
			uri: format!("at://{did}/{collection}/k"),
			cid: Some("c".into()),
			operation: "create".into(),
			record: None,
			time_us: parse_datetime_ms("2026-12-02T00:00:00Z").unwrap() * 1000,
			reason: None,
			reason_subject: None,
		}
	}

	#[test]
	fn matching() {
		let none = HashSet::new();
		let mine = auto(
			json!({"$type": t::RECORD_TRIGGER, "collection": "app.bsky.feed.post", "operations": ["create"]}),
		);
		assert!(matches_event(&mine, &ev("did:plc:me", "app.bsky.feed.post"), "did:plc:me", &none));
		assert!(!matches_event(&mine, &ev("did:plc:x", "app.bsky.feed.post"), "did:plc:me", &none));
		let dids = auto(
			json!({"$type": t::RECORD_TRIGGER, "collection": "app.bsky.feed.post", "operations": ["create"], "actors": "dids", "dids": ["did:plc:x"]}),
		);
		assert!(matches_event(&dids, &ev("did:plc:x", "app.bsky.feed.post"), "did:plc:me", &none));
		let notif = auto(json!({"$type": t::NOTIFICATION_TRIGGER, "reasons": ["reply"]}));
		let mut n = ev("did:plc:x", "app.bsky.feed.post");
		assert!(!matches_event(&notif, &n, "did:plc:me", &none));
		n.reason = Some("reply".into());
		assert!(matches_event(&notif, &n, "did:plc:me", &none));
		assert!(!matches_event(&mine, &n, "did:plc:me", &none));
		let now = parse_datetime_ms("2026-12-02T01:00:00Z").unwrap();
		assert!(!is_stale(&mine, &n, now));
		assert!(is_stale(&mine, &n, now + 7 * 3_600_000));
	}

	#[test]
	fn wants() {
		let a = auto(
			json!({"$type": t::RECORD_TRIGGER, "collection": "app.bsky.feed.like", "operations": ["create"]}),
		);
		let b = auto(
			json!({"$type": t::RECORD_TRIGGER, "collection": "app.bsky.feed.post", "operations": ["create"], "actors": "dids", "dids": ["did:plc:b"]}),
		);
		let w = stream_wants(&[&a, &b], "did:plc:me", &HashSet::new(), 10_000);
		assert_eq!(
			w.filtered,
			Some((
				vec!["app.bsky.feed.like".into(), "app.bsky.feed.post".into()],
				vec!["did:plc:me".into(), "did:plc:b".into()]
			))
		);
		assert_eq!(w.any, None);
		let _ = RecordTrigger {
			collection: String::new(),
			operations: vec![],
			actors: None,
			dids: None,
		};
	}

	#[test]
	fn notifications() {
		let e = notification_event(&json!({
			"uri": "at://did:plc:x/app.bsky.feed.post/3k", "cid": "c", "author": {"did": "did:plc:x"},
			"reason": "reply", "reasonSubject": "at://did:plc:me/app.bsky.feed.post/1", "record": {"text": "hi"},
			"indexedAt": "2026-12-02T00:00:00.000Z"
		}))
		.unwrap();
		assert_eq!(e.collection, "app.bsky.feed.post");
		assert_eq!(e.reason.as_deref(), Some("reply"));
		assert!(notification_event(&json!({"uri": "x", "reason": "Bad", "author": {"did": "d"}, "indexedAt": "2026-12-02T00:00:00Z"})).is_none());
	}
}
