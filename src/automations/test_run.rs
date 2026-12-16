//! "Test in dry run" in the editor: runs an unsaved automation once, writing
//! nothing, on the newest matching record or notification.

use super::effects::{WebEffects, list_notifications};
use super::engine::matching::notification_event;
use super::engine::run::{RunInput, RunResult, RunSource, run_automation};
use super::engine::types::{Automation, SourceEvent, Trigger};
use crate::resources::auth::current_session;
use crate::xrpc::{identity, now_ms, repo};

/// The newest record a record trigger could fire on (self and the first listed accounts).
async fn newest_record(collection: &str, dids: &[String]) -> Result<Option<SourceEvent>, String> {
	let mut best: Option<SourceEvent> = None;
	for did in dids.iter().take(5) {
		let Ok(pds) = identity::pds_for(did).await else { continue };
		let Ok(out) = repo::list_records(&pds, did, collection, 1, None, false).await else {
			continue;
		};
		let Some(r) = out.records.into_iter().next() else { continue };
		let Some((_, col, rkey)) = crate::xrpc::split_at_uri(&r.uri) else { continue };
		let ev = SourceEvent {
			did: did.clone(),
			collection: col.to_string(),
			rkey: rkey.to_string(),
			uri: r.uri.clone(),
			cid: Some(r.cid.clone()),
			operation: "create".into(),
			record: Some(r.value),
			time_us: now_ms() * 1000,
			reason: None,
			reason_subject: None,
		};
		if best.as_ref().is_none_or(|b| ev.rkey > b.rkey) {
			best = Some(ev);
		}
	}
	Ok(best)
}

/// What the test runs on: the event (if the trigger has one) and a line
/// saying which, or an error when there is nothing to test on.
async fn test_source(
	a: &Automation,
	self_did: &str,
) -> Result<(Option<SourceEvent>, String), String> {
	match &a.trigger {
		Trigger::Record(t) => {
			let dids: Vec<String> = match t.actors() {
				"dids" => t.dids.clone().unwrap_or_default(),
				_ => vec![self_did.to_string()],
			};
			match newest_record(&t.collection, &dids).await? {
				Some(ev) => {
					let line = format!("On the newest record: {}", ev.uri);
					Ok((Some(ev), line))
				}
				None => Err(format!("No {} record found to test on.", t.collection)),
			}
		}
		Trigger::Notification(t) => {
			let (list, _) =
				list_notifications(&t.reasons, None, 25).await.map_err(|e| e.to_string())?;
			match list.iter().filter_map(notification_event).find(|e| e.did != self_did) {
				Some(ev) => {
					let line = format!(
						"On the newest notification ({}): {}",
						ev.reason.clone().unwrap_or_default(),
						ev.uri
					);
					Ok((Some(ev), line))
				}
				None => Err("No matching notification found to test on.".into()),
			}
		}
		_ => Ok((None, "As if it ran now.".into())),
	}
}

/// Runs `a` once in dry run; secrets come from this device.
pub async fn dry_run(
	a: &Automation,
	secrets: &super::state::Secrets,
) -> Result<(String, RunResult), String> {
	let did = current_session().did;
	if did.is_empty() {
		return Err("Sign in first.".into());
	}
	let (event, line) = test_source(a, &did).await?;
	let time_us = event.as_ref().map(|e| e.time_us).unwrap_or(now_ms() * 1000);
	let key = format!("test:{}", crate::pagekit::next_tid());
	let effects = WebEffects { did: did.clone() };
	let uri = format!("at://{did}/{}/test", super::engine::types::AUTOMATION);
	let run_id = crate::pagekit::next_tid();
	let secret = |name: &str, host: &str| secrets.for_host(name, host);
	let mut input = RunInput::new(a, &uri, &did, &effects, RunSource { key, time_us, event });
	input.now_ms = now_ms();
	input.run_id = &run_id;
	input.dry_run = true;
	input.secret_for_host = Some(&secret);
	Ok((line, run_automation(&input).await))
}
