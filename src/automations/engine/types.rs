//! Automation record shapes as the engine reads them, mirroring atpage-app's
//! `engine/types.ts` and the `app.atpage.automation` lexicon. Records are
//! always checked with [`super::validate::validate_automation`] before they
//! are run.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const AUTOMATION: &str = "app.atpage.automation";

/// Full `$type` names of triggers and steps.
pub mod t {
	pub const RECORD_TRIGGER: &str = "app.atpage.automation#recordTrigger";
	pub const SCHEDULE_TRIGGER: &str = "app.atpage.automation#scheduleTrigger";
	pub const MANUAL_TRIGGER: &str = "app.atpage.automation#manualTrigger";
	pub const NOTIFICATION_TRIGGER: &str = "app.atpage.automation#notificationTrigger";
	pub const CONDITION: &str = "app.atpage.automation#condition";
	pub const GET_RECORD: &str = "app.atpage.automation#getRecord";
	pub const GET_PROFILE: &str = "app.atpage.automation#getProfile";
	pub const SEARCH_RECORDS: &str = "app.atpage.automation#searchRecords";
	pub const FETCH_URL: &str = "app.atpage.automation#fetchUrl";
	pub const SET_VARIABLE: &str = "app.atpage.automation#setVariable";
	pub const FOR_EACH: &str = "app.atpage.automation#forEach";
	pub const CREATE_RECORD: &str = "app.atpage.automation#createRecord";
	pub const UPDATE_RECORD: &str = "app.atpage.automation#updateRecord";
	pub const DELETE_RECORD: &str = "app.atpage.automation#deleteRecord";
	pub const POST: &str = "app.atpage.automation#post";
	pub const WEBHOOK: &str = "app.atpage.automation#webhook";
	pub const HOOK: &str = "app.atpage.automation#hook";
	pub const NOTIFY: &str = "app.atpage.automation#notify";
	pub const STOP: &str = "app.atpage.automation#stop";

	pub const TRIGGERS: [&str; 4] = [RECORD_TRIGGER, SCHEDULE_TRIGGER, MANUAL_TRIGGER, NOTIFICATION_TRIGGER];
	pub const STEPS: [&str; 15] = [
		CONDITION,
		GET_RECORD,
		GET_PROFILE,
		SEARCH_RECORDS,
		FETCH_URL,
		SET_VARIABLE,
		FOR_EACH,
		CREATE_RECORD,
		UPDATE_RECORD,
		DELETE_RECORD,
		POST,
		WEBHOOK,
		HOOK,
		NOTIFY,
		STOP,
	];
}

/// Bluesky's notification reasons (2026-12); any reason of the right shape is accepted.
pub const KNOWN_NOTIFICATION_REASONS: [&str; 13] = [
	"reply",
	"mention",
	"quote",
	"like",
	"repost",
	"follow",
	"like-via-repost",
	"repost-via-repost",
	"subscribed-post",
	"starterpack-joined",
	"verified",
	"unverified",
	"contact-match",
];

/// Lowercase letters, digits and dashes, starting with a letter.
pub fn is_notification_reason(s: &str) -> bool {
	let b = s.as_bytes();
	!b.is_empty()
		&& b[0].is_ascii_lowercase()
		&& b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrongRef {
	pub uri: String,
	pub cid: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordTrigger {
	pub collection: String,
	pub operations: Vec<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub actors: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub dids: Option<Vec<String>>,
}

impl RecordTrigger {
	pub fn actors(&self) -> &str {
		self.actors.as_deref().unwrap_or("self")
	}
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleTrigger {
	pub every_minutes: i64,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub time_of_day: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub time_zone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ManualTrigger {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationTrigger {
	pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum Trigger {
	#[serde(rename = "app.atpage.automation#recordTrigger")]
	Record(RecordTrigger),
	#[serde(rename = "app.atpage.automation#scheduleTrigger")]
	Schedule(ScheduleTrigger),
	#[serde(rename = "app.atpage.automation#manualTrigger")]
	Manual(ManualTrigger),
	#[serde(rename = "app.atpage.automation#notificationTrigger")]
	Notification(NotificationTrigger),
}

impl Trigger {
	/// Runs on events (a record or a notification), not on time or by hand.
	pub fn is_event(&self) -> bool {
		matches!(self, Trigger::Record(_) | Trigger::Notification(_))
	}
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assertion {
	pub field: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub operator: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub value: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub case_sensitive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Header {
	pub name: String,
	pub value: String,
}

macro_rules! step_struct {
	($name:ident { $($body:tt)* }) => {
		#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
		#[serde(rename_all = "camelCase")]
		pub struct $name {
			pub id: String,
			#[serde(default, skip_serializing_if = "Option::is_none")]
			pub comment: Option<String>,
			$($body)*
		}
	};
}

step_struct!(ConditionStep {
	#[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
	pub match_: Option<String>,
	pub assertions: Vec<Assertion>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub then: Option<Vec<Step>>,
	#[serde(default, rename = "else", skip_serializing_if = "Option::is_none")]
	pub else_: Option<Vec<Step>>,
});

step_struct!(GetRecordStep {
	pub name: String,
	pub uri: String,
});

step_struct!(GetProfileStep {
	pub name: String,
	pub actor: String,
});

step_struct!(SearchRecordsStep {
	pub name: String,
	pub source: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub repo: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub collection: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub subject: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub backlink_source: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub query: Option<String>,
	#[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
	pub where_: Option<Vec<Assertion>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub limit: Option<i64>,
});

step_struct!(FetchUrlStep {
	pub name: String,
	pub url: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub method: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub headers: Option<Vec<Header>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub response_format: Option<String>,
});

step_struct!(SetVariableStep {
	pub name: String,
	pub value: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub preserve_on_duplicate: Option<bool>,
});

step_struct!(ForEachStep {
	pub path: String,
	#[serde(default, rename = "as", skip_serializing_if = "Option::is_none")]
	pub as_: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_items: Option<i64>,
	pub steps: Vec<Step>,
});

step_struct!(CreateRecordStep {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	pub collection: String,
	pub record: Value,
});

step_struct!(UpdateRecordStep {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	pub uri: String,
	pub patch: Value,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub swap: Option<bool>,
});

step_struct!(DeleteRecordStep {
	pub uri: String,
});

step_struct!(PostStep {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	pub text: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub langs: Option<Vec<String>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reply_to: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub quote: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub embed_link: Option<String>,
});

step_struct!(WebhookStep {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	pub url: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub method: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub headers: Option<Vec<Header>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body_format: Option<String>,
});

step_struct!(HookStep {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	pub hook: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub endpoint: Option<String>,
	#[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
	pub ref_: Option<StrongRef>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub input: Option<Value>,
});

step_struct!(NotifyStep {
	pub title: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub link: Option<String>,
});

step_struct!(StopStep {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<String>,
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum Step {
	#[serde(rename = "app.atpage.automation#condition")]
	Condition(ConditionStep),
	#[serde(rename = "app.atpage.automation#getRecord")]
	GetRecord(GetRecordStep),
	#[serde(rename = "app.atpage.automation#getProfile")]
	GetProfile(GetProfileStep),
	#[serde(rename = "app.atpage.automation#searchRecords")]
	SearchRecords(SearchRecordsStep),
	#[serde(rename = "app.atpage.automation#fetchUrl")]
	FetchUrl(FetchUrlStep),
	#[serde(rename = "app.atpage.automation#setVariable")]
	SetVariable(SetVariableStep),
	#[serde(rename = "app.atpage.automation#forEach")]
	ForEach(ForEachStep),
	#[serde(rename = "app.atpage.automation#createRecord")]
	CreateRecord(CreateRecordStep),
	#[serde(rename = "app.atpage.automation#updateRecord")]
	UpdateRecord(UpdateRecordStep),
	#[serde(rename = "app.atpage.automation#deleteRecord")]
	DeleteRecord(DeleteRecordStep),
	#[serde(rename = "app.atpage.automation#post")]
	Post(PostStep),
	#[serde(rename = "app.atpage.automation#webhook")]
	Webhook(WebhookStep),
	#[serde(rename = "app.atpage.automation#hook")]
	Hook(HookStep),
	#[serde(rename = "app.atpage.automation#notify")]
	Notify(NotifyStep),
	#[serde(rename = "app.atpage.automation#stop")]
	Stop(StopStep),
}

impl Step {
	pub fn type_name(&self) -> &'static str {
		match self {
			Step::Condition(_) => t::CONDITION,
			Step::GetRecord(_) => t::GET_RECORD,
			Step::GetProfile(_) => t::GET_PROFILE,
			Step::SearchRecords(_) => t::SEARCH_RECORDS,
			Step::FetchUrl(_) => t::FETCH_URL,
			Step::SetVariable(_) => t::SET_VARIABLE,
			Step::ForEach(_) => t::FOR_EACH,
			Step::CreateRecord(_) => t::CREATE_RECORD,
			Step::UpdateRecord(_) => t::UPDATE_RECORD,
			Step::DeleteRecord(_) => t::DELETE_RECORD,
			Step::Post(_) => t::POST,
			Step::Webhook(_) => t::WEBHOOK,
			Step::Hook(_) => t::HOOK,
			Step::Notify(_) => t::NOTIFY,
			Step::Stop(_) => t::STOP,
		}
	}

	/// `condition`, `getRecord`, …
	pub fn short(&self) -> &'static str {
		short(self.type_name())
	}

	pub fn id(&self) -> &str {
		match self {
			Step::Condition(s) => &s.id,
			Step::GetRecord(s) => &s.id,
			Step::GetProfile(s) => &s.id,
			Step::SearchRecords(s) => &s.id,
			Step::FetchUrl(s) => &s.id,
			Step::SetVariable(s) => &s.id,
			Step::ForEach(s) => &s.id,
			Step::CreateRecord(s) => &s.id,
			Step::UpdateRecord(s) => &s.id,
			Step::DeleteRecord(s) => &s.id,
			Step::Post(s) => &s.id,
			Step::Webhook(s) => &s.id,
			Step::Hook(s) => &s.id,
			Step::Notify(s) => &s.id,
			Step::Stop(s) => &s.id,
		}
	}

	pub fn comment(&self) -> Option<&str> {
		match self {
			Step::Condition(s) => s.comment.as_deref(),
			Step::GetRecord(s) => s.comment.as_deref(),
			Step::GetProfile(s) => s.comment.as_deref(),
			Step::SearchRecords(s) => s.comment.as_deref(),
			Step::FetchUrl(s) => s.comment.as_deref(),
			Step::SetVariable(s) => s.comment.as_deref(),
			Step::ForEach(s) => s.comment.as_deref(),
			Step::CreateRecord(s) => s.comment.as_deref(),
			Step::UpdateRecord(s) => s.comment.as_deref(),
			Step::DeleteRecord(s) => s.comment.as_deref(),
			Step::Post(s) => s.comment.as_deref(),
			Step::Webhook(s) => s.comment.as_deref(),
			Step::Hook(s) => s.comment.as_deref(),
			Step::Notify(s) => s.comment.as_deref(),
			Step::Stop(s) => s.comment.as_deref(),
		}
	}

	/// The name its output is stored under (`steps.<name>`), for output steps.
	pub fn output_name(&self) -> Option<&str> {
		match self {
			Step::GetRecord(s) => Some(&s.name),
			Step::GetProfile(s) => Some(&s.name),
			Step::SearchRecords(s) => Some(&s.name),
			Step::FetchUrl(s) => Some(&s.name),
			Step::CreateRecord(s) => s.name.as_deref(),
			Step::UpdateRecord(s) => s.name.as_deref(),
			Step::Post(s) => s.name.as_deref(),
			Step::Webhook(s) => s.name.as_deref(),
			Step::Hook(s) => s.name.as_deref(),
			_ => None,
		}
	}

	/// Changes something outside the device (skipped in dry run).
	pub fn is_side_effect(&self) -> bool {
		matches!(
			self,
			Step::CreateRecord(_)
				| Step::UpdateRecord(_)
				| Step::DeleteRecord(_)
				| Step::Post(_)
				| Step::Webhook(_)
				| Step::Hook(_)
				| Step::Notify(_)
		)
	}

	/// Writes to the owner's repo (rate-capped).
	pub fn is_write(&self) -> bool {
		matches!(self, Step::CreateRecord(_) | Step::UpdateRecord(_) | Step::DeleteRecord(_) | Step::Post(_))
	}

	/// Branches and loop bodies.
	pub fn children(&self) -> Vec<&[Step]> {
		match self {
			Step::Condition(s) => vec![s.then.as_deref().unwrap_or(&[]), s.else_.as_deref().unwrap_or(&[])],
			Step::ForEach(s) => vec![&s.steps],
			_ => vec![],
		}
	}
}

pub fn short(type_name: &str) -> &str {
	type_name.split_once('#').map_or(type_name, |(_, s)| s)
}

/// Every step of a tree, depth first, with its nesting depth (top level = 1).
pub fn walk_steps(steps: &[Step]) -> Vec<(&Step, usize)> {
	fn go<'a>(steps: &'a [Step], depth: usize, out: &mut Vec<(&'a Step, usize)>) {
		for s in steps {
			out.push((s, depth));
			for list in s.children() {
				go(list, depth + 1, out);
			}
		}
	}
	let mut out = Vec::new();
	go(steps, 1, &mut out);
	out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Automation {
	#[serde(rename = "$type", default, skip_serializing_if = "Option::is_none")]
	pub type_: Option<String>,
	pub name: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub description: Option<String>,
	pub trigger: Trigger,
	pub steps: Vec<Step>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub enabled: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub dry_run: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub dedupe_by_source: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub discoverable: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub fork_of: Option<StrongRef>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub fork_root: Option<StrongRef>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub tags: Option<Vec<String>>,
	pub created_at: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub updated_at: Option<String>,
}

impl Automation {
	pub fn enabled(&self) -> bool {
		self.enabled != Some(false)
	}
	pub fn dry_run(&self) -> bool {
		self.dry_run == Some(true)
	}
}

/// A record event that starts a run: a Jetstream commit, or a notification
/// of the owner's account (then the notifying record, with `reason` set).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceEvent {
	pub did: String,
	pub collection: String,
	pub rkey: String,
	pub uri: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cid: Option<String>,
	pub operation: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub record: Option<Value>,
	/// Microseconds.
	pub time_us: i64,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason_subject: Option<String>,
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	#[test]
	fn round_trip() {
		let v = json!({
			"$type": AUTOMATION,
			"name": "x",
			"trigger": {"$type": t::RECORD_TRIGGER, "collection": "app.bsky.feed.post", "operations": ["create"]},
			"steps": [
				{"$type": t::CONDITION, "id": "c", "assertions": [{"field": "event.did"}],
				 "then": [{"$type": t::STOP, "id": "s"}]},
				{"$type": t::NOTIFY, "id": "n", "title": "hi"}
			],
			"createdAt": "2026-12-01T00:00:00.000Z"
		});
		let a: Automation = serde_json::from_value(v.clone()).unwrap();
		assert_eq!(walk_steps(&a.steps).len(), 3);
		assert_eq!(serde_json::to_value(&a).unwrap(), v);
		assert_eq!(a.steps[1].short(), "notify");
	}
}
