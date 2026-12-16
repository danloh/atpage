//! Reading and writing `app.atpage.automation` records.

use serde_json::{Value, json};

use super::engine::types::AUTOMATION;
use super::engine::validate::{ValidateOptions, validate_record};
use crate::pagekit::{next_tid, now_iso};
use crate::resources::auth::AuthData;
use crate::xrpc::{XrpcError, identity, repo};

/// Every automation of `did` (newest first).
pub async fn list_automations(did: &str) -> Result<Vec<repo::Record>, XrpcError> {
	let pds = identity::pds_for(did).await?;
	let (records, _) = repo::list_all(&pds, did, AUTOMATION, 500).await?;
	Ok(records)
}

pub async fn get_automation(uri: &str) -> Result<repo::Record, XrpcError> {
	repo::get_record_by_uri(uri).await
}

/// The record as written: `$type`, timestamps, `discoverable` only when `false`.
pub fn prepare(value: &Value, created_at: Option<&str>, editing: bool) -> Value {
	let mut v = value.clone();
	if let Some(o) = v.as_object_mut() {
		o.insert("$type".into(), json!(AUTOMATION));
		let now = now_iso();
		let created = created_at
			.map(str::to_string)
			.or_else(|| o.get("createdAt").and_then(Value::as_str).map(str::to_string))
			.unwrap_or_else(|| now.clone());
		o.insert("createdAt".into(), json!(created));
		if editing {
			o.insert("updatedAt".into(), json!(now));
		} else {
			o.remove("updatedAt");
		}
		if o.get("discoverable") == Some(&json!(true)) {
			o.remove("discoverable");
		}
	}
	v
}

fn invalid(issues: Vec<super::engine::validate::ValidationIssue>) -> XrpcError {
	let text = issues.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("; ");
	XrpcError::local("InvalidInput", text)
}

/// Creates an automation (a new TID key); the record must validate.
pub async fn create_automation(
	auth: &AuthData,
	value: &Value,
) -> Result<repo::WriteOut, XrpcError> {
	let rkey = next_tid();
	let record = prepare(value, None, false);
	validate_record(&record, Some(&rkey), &ValidateOptions::default()).map_err(invalid)?;
	repo::create_record(auth, AUTOMATION, Some(&rkey), &record).await
}

/// Rewrites an automation; fails if it changed since `cid` was read.
pub async fn update_automation(
	auth: &AuthData,
	current: &repo::Record,
	value: &Value,
) -> Result<repo::WriteOut, XrpcError> {
	let rkey = current.uri.rsplit('/').next().unwrap_or_default();
	let created = current.value.get("createdAt").and_then(Value::as_str);
	let record = prepare(value, created, true);
	validate_record(&record, Some(rkey), &ValidateOptions::default()).map_err(invalid)?;
	let swap = (!current.cid.is_empty()).then_some(current.cid.as_str());
	repo::put_record(auth, AUTOMATION, rkey, &record, swap).await
}

/// Turns an automation on or off (records the edit time: older events stay unrun).
pub async fn set_enabled(
	auth: &AuthData,
	current: &repo::Record,
	on: bool,
) -> Result<repo::WriteOut, XrpcError> {
	let mut v = current.value.clone();
	v["enabled"] = json!(on);
	update_automation(auth, current, &v).await
}

pub async fn delete_automation(auth: &AuthData, uri: &str) -> Result<(), XrpcError> {
	let rkey = uri.rsplit('/').next().unwrap_or_default();
	repo::delete_record(auth, AUTOMATION, rkey).await
}
