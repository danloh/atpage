//! "Import an automation" on a new automation: a handle or DID lists that
//! account's discoverable automations, an `at://` link or an automation page
//! link (`…/automation?uri=…`, atpage.app's `/x/automation?uri=…` too) names
//! one, whatever its `discoverable`. Only automations this version can run are
//! offered; the chosen one becomes a copy in the form (`import_draft`).

use serde_json::Value;

use super::engine::matching::duplicate_automation;
use super::engine::types::{AUTOMATION, Automation, StrongRef};
use super::engine::validate::{ValidateOptions, validate_automation};
use super::records::{get_automation, list_automations};
use crate::xrpc::{XrpcError, identity, repo};

/// An automation that can be imported.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportCandidate {
	pub uri: String,
	pub cid: String,
	/// The owner's DID.
	pub owner: String,
	pub automation: Automation,
}

/// What an import box names.
#[derive(Debug, PartialEq)]
pub enum ImportTarget {
	/// A handle or DID: the account's automations.
	Account(String),
	/// One automation: its repo (handle or DID) and record key.
	Record { repo: String, rkey: String },
}

fn percent_decode(s: &str) -> String {
	let b = s.as_bytes();
	let mut out = Vec::with_capacity(b.len());
	let mut i = 0;
	let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
	while i < b.len() {
		if b[i] == b'%'
			&& i + 2 < b.len()
			&& let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
		{
			out.push(h << 4 | l);
			i += 3;
			continue;
		}
		out.push(if b[i] == b'+' { b' ' } else { b[i] });
		i += 1;
	}
	String::from_utf8_lossy(&out).into_owned()
}

fn record_target(at_uri: &str) -> Option<ImportTarget> {
	let rest = at_uri.strip_prefix("at://")?;
	let mut parts = rest.split('/');
	match (parts.next(), parts.next(), parts.next(), parts.next()) {
		(Some(repo), Some(AUTOMATION), Some(rkey), None)
			if !repo.is_empty() && !rkey.is_empty() =>
		{
			Some(ImportTarget::Record { repo: repo.to_string(), rkey: rkey.to_string() })
		}
		_ => None,
	}
}

/// What `input` names; `None` for anything else (other collections, other links).
pub fn parse_import_input(input: &str) -> Option<ImportTarget> {
	let x = input.trim().trim_start_matches('@');
	if x.is_empty() {
		return None;
	}
	if x.starts_with("at://") {
		return record_target(x);
	}
	if x.starts_with("https://") || x.starts_with("http://") {
		// An automation page: `…/automation?uri=<at-uri>`.
		let (path, query) = x.split_once('?')?;
		if !path.trim_end_matches('/').ends_with("/automation") {
			return None;
		}
		let query = query.split('#').next().unwrap_or_default();
		let uri = query.split('&').find_map(|kv| kv.strip_prefix("uri="))?;
		return record_target(&percent_decode(uri));
	}
	if x.contains(['/', ':']) && !x.starts_with("did:") {
		return None;
	}
	Some(ImportTarget::Account(x.to_string()))
}

fn candidate(r: repo::Record) -> Option<ImportCandidate> {
	let automation = validate_automation(&r.value, &ValidateOptions::default()).ok()?;
	let owner = crate::xrpc::split_at_uri(&r.uri)?.0.to_string();
	Some(ImportCandidate { uri: r.uri, cid: r.cid, owner, automation })
}

/// From an account's records, those it lists publicly and this version can run.
pub fn listed_candidates(records: Vec<repo::Record>) -> Vec<ImportCandidate> {
	records
		.into_iter()
		.filter(|r| r.value.get("discoverable").and_then(Value::as_bool) != Some(false))
		.filter_map(candidate)
		.collect()
}

/// The automations `input` names (moderation is up to the caller).
pub async fn automations_from_input(input: &str) -> Result<Vec<ImportCandidate>, XrpcError> {
	match parse_import_input(input) {
		None => Ok(Vec::new()),
		Some(ImportTarget::Record { repo, rkey }) => {
			let did = identity::resolve_actor(&repo).await?;
			let rec = get_automation(&format!("at://{did}/{AUTOMATION}/{rkey}")).await?;
			Ok(candidate(rec).into_iter().collect())
		}
		Some(ImportTarget::Account(actor)) => {
			let did = identity::resolve_actor(&actor).await?;
			Ok(listed_candidates(list_automations(&did).await?))
		}
	}
}

/// The form's draft for an imported automation: a copy (lineage, turned off,
/// dry run, variables not marked `preserveOnDuplicate` emptied); one of
/// `me`'s own keeps the lineage it has.
pub fn import_draft(c: &ImportCandidate, me: &str, now_iso: &str) -> Value {
	let copy = if c.owner == me {
		let mut a = c.automation.clone();
		a.enabled = Some(false);
		a.dry_run = Some(true);
		a.created_at = now_iso.to_string();
		a.updated_at = None;
		a
	} else {
		duplicate_automation(
			&c.automation,
			&StrongRef { uri: c.uri.clone(), cid: c.cid.clone() },
			now_iso,
		)
	};
	serde_json::to_value(&copy).unwrap_or_default()
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	const FRIEND: &str = "did:plc:friend";

	/// A runnable automation (the manual-trigger fixture, listed publicly).
	fn value() -> Value {
		let f: Value =
			serde_json::from_str(include_str!("engine/fixtures/valid/automation.manual.json"))
				.unwrap();
		let mut v = f["record"].clone();
		v.as_object_mut().unwrap().remove("discoverable");
		v
	}

	fn rec(rkey: &str, v: Value) -> repo::Record {
		repo::Record {
			uri: format!("at://{FRIEND}/{AUTOMATION}/{rkey}"),
			cid: "c".into(),
			value: v,
		}
	}

	#[test]
	fn parses_inputs() {
		let acct = |s: &str| Some(ImportTarget::Account(s.into()));
		assert_eq!(parse_import_input(" @friend.test "), acct("friend.test"));
		assert_eq!(parse_import_input(FRIEND), acct(FRIEND));
		let one = Some(ImportTarget::Record { repo: FRIEND.into(), rkey: "3l2a".into() });
		let uri = format!("at://{FRIEND}/{AUTOMATION}/3l2a");
		assert_eq!(parse_import_input(&uri), one);
		let enc = uri.replace(':', "%3A").replace('/', "%2F");
		assert_eq!(parse_import_input(&format!("https://atpage.app/x/automation?uri={enc}")), one);
		assert_eq!(
			parse_import_input(&format!("https://example.org/automation?x=1&uri={uri}#top")),
			one
		);
		assert_eq!(
			parse_import_input(&format!("at://friend.test/{AUTOMATION}/3l2a")),
			Some(ImportTarget::Record { repo: "friend.test".into(), rkey: "3l2a".into() })
		);
		for other in [
			"",
			"at://did:plc:friend/app.bsky.feed.post/1",
			"https://example.com/x",
			"https://atpage.app/x/page?uri=x",
			"mailto:a@b.c",
		] {
			assert_eq!(parse_import_input(other), None, "{other}");
		}
	}

	#[test]
	fn lists_discoverable_runnable_ones() {
		let mut hidden = value();
		hidden["discoverable"] = json!(false);
		let mut broken = value();
		broken["steps"] = json!([]);
		let got = listed_candidates(vec![rec("a", value()), rec("b", hidden), rec("c", broken)]);
		assert_eq!(got.iter().map(|c| c.uri.as_str()).collect::<Vec<_>>(), [rec("a", value()).uri]);
		assert_eq!(got[0].owner, FRIEND);
	}

	#[test]
	fn drafts_a_copy() {
		let c = candidate(rec("a", value())).unwrap();
		let now = "2026-12-18T00:00:00.000Z";
		let d = import_draft(&c, "did:plc:me", now);
		assert_eq!(d["enabled"], json!(false));
		assert_eq!(d["dryRun"], json!(true));
		assert_eq!(d["forkOf"], json!({"uri": c.uri, "cid": "c"}));
		assert_eq!(d["forkRoot"], json!({"uri": c.uri, "cid": "c"}));
		assert_eq!(d["createdAt"], json!(now));
		let own = import_draft(&c, FRIEND, now);
		assert!(own.get("forkOf").is_none() && own.get("forkRoot").is_none());
		assert_eq!((own["enabled"].clone(), own["dryRun"].clone()), (json!(false), json!(true)));
	}
}
