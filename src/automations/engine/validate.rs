//! Validation of automation records: first the lexicon (`app.atpage.automation`: shapes,
//! lengths, ranges), then the rules a lexicon cannot express (known trigger
//! and step types, structure limits, unique ids and names, the write
//! denylist, trigger sanity, URL and secret placement, template references).
//! The same function backs the editor (live errors) and the runner.

use std::collections::HashSet;

use serde_json::Value;

use super::conditions::OPERATORS;
use super::limits::{DEPTH, READS_PER_RUN, STEPS_PER_AUTOMATION};
use super::regex::compile_linear_regex;
use super::template::{
	ROOTS, is_https_origin, literal_origin, placeholders, secret_name, strings_of,
};
use super::time::{is_valid_time_zone, parse_time_of_day};
use super::types::{
	Assertion, Automation, Header, Step, Trigger, is_notification_reason, t, walk_steps,
};
use crate::core::time::parse_datetime_ms;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
	pub path: String,
	pub message: String,
}

impl std::fmt::Display for ValidationIssue {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}: {}", self.path, self.message)
	}
}

/// Collections whose new records are so frequent that watching every account needs a gate.
pub const HIGH_VOLUME_COLLECTIONS: [&str; 4] =
	["app.bsky.feed.post", "app.bsky.feed.like", "app.bsky.feed.repost", "app.bsky.graph.follow"];

/// Every `app.atpage.*` collection (for the exact-case check).
pub const ATPAGE_NSIDS: [&str; 16] = [
	"app.atpage.clientProfile",
	"app.atpage.pointsSettlement",
	"app.atpage.pointsEvidence",
	"app.atpage.pinBid",
	"app.atpage.pinFlag",
	"app.atpage.badgeClaim",
	"app.atpage.feedPrefs",
	"app.atpage.feedApp",
	"app.atpage.entitlement",
	"app.atpage.page",
	"app.atpage.pageItem",
	"app.atpage.pageReview",
	"app.atpage.pageFollow",
	"app.atpage.automation",
	"app.atpage.automationRunner",
	"app.atpage.hook",
];

const DENIED_EXACT: [&str; 15] = [
	"app.atpage.pinbid",
	"app.atpage.clientprofile",
	"app.atpage.pointssettlement",
	"app.atpage.pointsevidence",
	"app.atpage.entitlement",
	"app.atpage.badgeclaim",
	"app.atpage.pinflag",
	"app.atpage.automation",
	"app.atpage.automationrunner",
	"app.atpage.hook",
	"app.atpage.feedprefs",
	"app.atpage.feedapp",
	// The atpage profile page (its style and links show on `/:handle`).
	"one.atpage.page",
	"app.bsky.actor.profile",
	"app.bsky.labeler.service",
];

/// The `actors` automations may use: `follows` and `any` are off (they
/// stream many accounts' records).
pub const ENABLED_ACTORS: [&str; 2] = ["self", "dids"];
pub const ALL_ACTORS: [&str; 4] = ["self", "follows", "dids", "any"];

/// Collections automations never write: spends and points records,
/// automations themselves, the account's own settings and identity, chat.
pub fn is_denied_collection(nsid: &str) -> bool {
	let n = nsid.to_lowercase();
	DENIED_EXACT.contains(&n.as_str())
		|| n.starts_with("chat.bsky.")
		|| n.starts_with("com.atproto.")
}

/// The exact name of an `app.atpage.*` collection spelled in another case.
pub fn miscased_atpage_collection(nsid: &str) -> Option<&'static str> {
	let lower = nsid.to_lowercase();
	ATPAGE_NSIDS.iter().find(|n| n.to_lowercase() == lower && **n != nsid).copied()
}

/// The collection segment of an AT-URI template, when it is literal.
pub fn literal_uri_collection(uri: &str) -> Option<&str> {
	let rest = uri.strip_prefix("at://")?;
	let (_, after) = rest.split_once('/')?;
	let c = after.split('/').next()?;
	(!c.is_empty() && !c.contains("{{")).then_some(c)
}

fn is_ident(s: &str) -> bool {
	let b = s.as_bytes();
	!b.is_empty()
		&& b.len() <= 32
		&& (b[0].is_ascii_alphabetic() || b[0] == b'_')
		&& b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// NSID syntax (`app.bsky.feed.post`).
pub fn is_nsid(s: &str) -> bool {
	let parts: Vec<&str> = s.split('.').collect();
	s.len() <= 317
		&& parts.len() >= 3
		&& parts.iter().all(|p| {
			!p.is_empty()
				&& p.len() <= 63
				&& p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
		})
		&& parts[0].as_bytes()[0].is_ascii_alphabetic()
		&& parts.last().is_some_and(|n| {
			n.as_bytes()[0].is_ascii_alphabetic() && n.bytes().all(|c| c.is_ascii_alphanumeric())
		})
}

fn is_language(s: &str) -> bool {
	let mut parts = s.split('-');
	let first = parts.next().unwrap_or_default();
	(matches!(first, "i" | "x")
		|| (2..=3).contains(&first.len()) && first.bytes().all(|c| c.is_ascii_alphabetic()))
		&& parts
			.all(|p| !p.is_empty() && p.len() <= 8 && p.bytes().all(|c| c.is_ascii_alphanumeric()))
}

fn is_uri(s: &str) -> bool {
	url::Url::parse(s).is_ok() && !s.contains(char::is_whitespace)
}

/// Grapheme count, approximated by code points (stricter).
fn graphemes(s: &str) -> usize {
	s.chars().count()
}

struct Issues(Vec<ValidationIssue>);

impl Issues {
	fn add(&mut self, path: impl Into<String>, message: impl Into<String>) {
		self.0.push(ValidationIssue { path: path.into(), message: message.into() });
	}

	/// Lexicon string limits: UTF-8 bytes `min..=max`, and graphemes.
	fn text(&mut self, path: &str, s: &str, min: usize, max: usize, max_graphemes: Option<usize>) {
		if s.len() < min {
			self.add(
				path,
				if min == 1 {
					"must not be empty".to_string()
				} else {
					format!("at least {min} bytes")
				},
			);
		} else if s.len() > max {
			self.add(path, format!("at most {max} bytes"));
		} else if let Some(g) = max_graphemes
			&& graphemes(s) > g
		{
			self.add(path, format!("at most {g} characters"));
		}
	}

	fn opt(&mut self, path: &str, s: Option<&str>, max: usize, max_graphemes: Option<usize>) {
		if let Some(s) = s {
			self.text(path, s, 0, max, max_graphemes);
		}
	}

	fn count(&mut self, path: &str, n: usize, min: usize, max: usize) {
		if n < min {
			self.add(path, format!("needs at least {min}"));
		} else if n > max {
			self.add(path, format!("at most {max}"));
		}
	}

	fn int(&mut self, path: &str, v: Option<i64>, min: i64, max: i64) {
		if let Some(v) = v
			&& !(min..=max).contains(&v)
		{
			self.add(path, format!("must be between {min} and {max}"));
		}
	}

	fn known(&mut self, path: &str, v: Option<&str>, allowed: &[&str]) {
		if let Some(v) = v
			&& !allowed.contains(&v)
		{
			self.add(path, format!("unknown value '{v}'"));
		}
	}
}

/// Unknown trigger and step `$type`s in the raw record (an open union: such
/// a record is valid for the lexicon but never runs here).
fn unknown_types(value: &Value, issues: &mut Issues) {
	if let Some(tt) = value.get("trigger").and_then(|t| t.get("$type")).and_then(Value::as_str)
		&& !t::TRIGGERS.contains(&tt)
	{
		issues.add("$.trigger", format!("unsupported trigger {tt}"));
	}
	fn steps(list: Option<&Value>, issues: &mut Issues) {
		for s in list.and_then(Value::as_array).into_iter().flatten() {
			let ty = s.get("$type").and_then(Value::as_str);
			if !ty.is_some_and(|ty| t::STEPS.contains(&ty)) {
				let id = s.get("id").and_then(Value::as_str).unwrap_or("?");
				issues.add(
					format!("$.steps({id})"),
					format!("unsupported step {}", ty.unwrap_or("(none)")),
				);
				continue;
			}
			for key in ["then", "else", "steps"] {
				steps(s.get(key), issues);
			}
		}
	}
	steps(value.get("steps"), issues);
}

fn lexicon_assertion(i: &mut Issues, path: &str, a: &Assertion) {
	i.text(&format!("{path}.field"), &a.field, 1, 256, None);
	i.opt(&format!("{path}.value"), a.value.as_deref(), 1024, None);
}

fn lexicon_headers(i: &mut Issues, path: &str, hs: Option<&Vec<Header>>) {
	let hs = hs.map(Vec::as_slice).unwrap_or(&[]);
	i.count(&format!("{path}.headers"), hs.len(), 0, 10);
	for (k, h) in hs.iter().enumerate() {
		i.text(&format!("{path}.headers[{k}].name"), &h.name, 1, 64, None);
		i.text(&format!("{path}.headers[{k}].value"), &h.value, 0, 1024, None);
	}
}

fn lexicon_steps(i: &mut Issues, base: &str, steps: &[Step], min: usize) {
	i.count(base, steps.len(), min, 25);
	for (k, step) in steps.iter().enumerate() {
		let p = format!("{base}[{k}]");
		let p = p.as_str();
		i.text(&format!("{p}.id"), step.id(), 1, 32, None);
		i.opt(&format!("{p}.comment"), step.comment(), 2560, Some(256));
		let name = |i: &mut Issues, n: &str| i.text(&format!("{p}.name"), n, 1, 32, None);
		match step {
			Step::Condition(s) => {
				i.count(&format!("{p}.assertions"), s.assertions.len(), 1, 10);
				for (j, a) in s.assertions.iter().enumerate() {
					lexicon_assertion(i, &format!("{p}.assertions[{j}]"), a);
				}
				if let Some(l) = &s.then {
					lexicon_steps(i, &format!("{p}.then"), l, 0);
				}
				if let Some(l) = &s.else_ {
					lexicon_steps(i, &format!("{p}.else"), l, 0);
				}
			}
			Step::GetRecord(s) => {
				name(i, &s.name);
				i.text(&format!("{p}.uri"), &s.uri, 1, 1024, None);
			}
			Step::GetProfile(s) => {
				name(i, &s.name);
				i.text(&format!("{p}.actor"), &s.actor, 1, 512, None);
			}
			Step::SearchRecords(s) => {
				name(i, &s.name);
				i.opt(&format!("{p}.repo"), s.repo.as_deref(), 512, None);
				i.opt(&format!("{p}.collection"), s.collection.as_deref(), 317, None);
				i.opt(&format!("{p}.subject"), s.subject.as_deref(), 1024, None);
				i.opt(&format!("{p}.backlinkSource"), s.backlink_source.as_deref(), 512, None);
				i.opt(&format!("{p}.query"), s.query.as_deref(), 1024, None);
				let w = s.where_.as_deref().unwrap_or(&[]);
				i.count(&format!("{p}.where"), w.len(), 0, 3);
				for (j, a) in w.iter().enumerate() {
					lexicon_assertion(i, &format!("{p}.where[{j}]"), a);
				}
				i.int(&format!("{p}.limit"), s.limit, 1, 25);
			}
			Step::FetchUrl(s) => {
				name(i, &s.name);
				i.text(&format!("{p}.url"), &s.url, 1, 2048, None);
				lexicon_headers(i, p, s.headers.as_ref());
				i.opt(&format!("{p}.body"), s.body.as_deref(), 10_000, None);
			}
			Step::SetVariable(s) => {
				name(i, &s.name);
				i.text(&format!("{p}.value"), &s.value, 0, 2048, None);
			}
			Step::ForEach(s) => {
				i.text(&format!("{p}.path"), &s.path, 1, 256, None);
				if let Some(a) = &s.as_ {
					i.text(&format!("{p}.as"), a, 1, 32, None);
				}
				i.int(&format!("{p}.maxItems"), s.max_items, 1, 25);
				lexicon_steps(i, &format!("{p}.steps"), &s.steps, 1);
			}
			Step::CreateRecord(s) => {
				if let Some(n) = &s.name {
					name(i, n);
				}
				if !is_nsid(&s.collection) {
					i.add(format!("{p}.collection"), "not a collection name (NSID)");
				}
			}
			Step::UpdateRecord(s) => {
				if let Some(n) = &s.name {
					name(i, n);
				}
				i.text(&format!("{p}.uri"), &s.uri, 1, 1024, None);
			}
			Step::DeleteRecord(s) => i.text(&format!("{p}.uri"), &s.uri, 1, 1024, None),
			Step::Post(s) => {
				if let Some(n) = &s.name {
					name(i, n);
				}
				i.text(&format!("{p}.text"), &s.text, 1, 3000, None);
				let langs = s.langs.as_deref().unwrap_or(&[]);
				i.count(&format!("{p}.langs"), langs.len(), 0, 3);
				if let Some(l) = langs.iter().find(|l| !is_language(l)) {
					i.add(format!("{p}.langs"), format!("'{l}' is not a language code"));
				}
				i.opt(&format!("{p}.replyTo"), s.reply_to.as_deref(), 1024, None);
				i.opt(&format!("{p}.quote"), s.quote.as_deref(), 1024, None);
				i.opt(&format!("{p}.embedLink"), s.embed_link.as_deref(), 2048, None);
			}
			Step::Webhook(s) => {
				if let Some(n) = &s.name {
					name(i, n);
				}
				i.text(&format!("{p}.url"), &s.url, 1, 2048, None);
				lexicon_headers(i, p, s.headers.as_ref());
				i.opt(&format!("{p}.body"), s.body.as_deref(), 10_000, None);
			}
			Step::Hook(s) => {
				if let Some(n) = &s.name {
					name(i, n);
				}
				i.text(&format!("{p}.hook"), &s.hook, 1, 64, None);
				if let Some(e) = &s.endpoint {
					i.text(&format!("{p}.endpoint"), e, 0, 512, None);
					if !is_uri(e) {
						i.add(format!("{p}.endpoint"), "not a URI");
					}
				}
				if s.input.as_ref().is_some_and(|v| !v.is_object()) {
					i.add(format!("{p}.input"), "must be a JSON object");
				}
			}
			Step::Notify(s) => {
				i.text(&format!("{p}.title"), &s.title, 1, 1000, Some(100));
				i.opt(&format!("{p}.body"), s.body.as_deref(), 3000, Some(300));
				i.opt(&format!("{p}.link"), s.link.as_deref(), 1024, None);
			}
			Step::Stop(s) => i.opt(&format!("{p}.reason"), s.reason.as_deref(), 1000, Some(100)),
		}
	}
}

fn lexicon(a: &Automation, i: &mut Issues) {
	i.text("$.name", &a.name, 1, 640, Some(64));
	i.opt("$.description", a.description.as_deref(), 3000, Some(300));
	match &a.trigger {
		Trigger::Record(r) => {
			if !is_nsid(&r.collection) {
				i.add("$.trigger.collection", "not a collection name (NSID)");
			}
			i.count("$.trigger.operations", r.operations.len(), 1, 2);
			let dids = r.dids.as_deref().unwrap_or(&[]);
			i.count("$.trigger.dids", dids.len(), 0, 10);
			if let Some(d) = dids.iter().find(|d| !crate::core::lexicon::is_did(d)) {
				i.add("$.trigger.dids", format!("'{d}' is not a DID"));
			}
		}
		Trigger::Schedule(s) => {
			i.int("$.trigger.everyMinutes", Some(s.every_minutes), 15, 10080);
			i.opt("$.trigger.timeOfDay", s.time_of_day.as_deref(), 5, None);
			i.opt("$.trigger.timeZone", s.time_zone.as_deref(), 64, None);
		}
		Trigger::Notification(n) => {
			i.count("$.trigger.reasons", n.reasons.len(), 1, 20);
			for r in &n.reasons {
				i.text("$.trigger.reasons", r, 1, 64, None);
			}
		}
		Trigger::Manual(_) => {}
	}
	lexicon_steps(i, "$.steps", &a.steps, 1);
	let tags = a.tags.as_deref().unwrap_or(&[]);
	i.count("$.tags", tags.len(), 0, 8);
	for tag in tags {
		i.text("$.tags", tag, 1, 640, Some(64));
	}
	if parse_datetime_ms(&a.created_at).is_none() {
		i.add("$.createdAt", "not a datetime");
	}
	if a.updated_at.as_deref().is_some_and(|u| parse_datetime_ms(u).is_none()) {
		i.add("$.updatedAt", "not a datetime");
	}
}

#[derive(Debug, Clone, Default)]
pub struct ValidateOptions {
	/// The `actors` allowed (default [`ENABLED_ACTORS`]).
	pub all_actors: bool,
}

/// Validates a record: the automation, or every issue found. `rkey`, when
/// known, must be a TID.
pub fn validate_record(
	value: &Value,
	rkey: Option<&str>,
	opts: &ValidateOptions,
) -> Result<Automation, Vec<ValidationIssue>> {
	if let Some(k) = rkey
		&& !crate::core::lexicon::is_tid(k)
	{
		return Err(vec![ValidationIssue {
			path: "$".into(),
			message: format!("record key {k} is not a TID"),
		}]);
	}
	validate_automation(value, opts)
}

/// Validates a record's value: the automation, or every issue found.
pub fn validate_automation(
	value: &Value,
	opts: &ValidateOptions,
) -> Result<Automation, Vec<ValidationIssue>> {
	let mut issues = Issues(Vec::new());
	if !value.is_object() {
		issues.add("$", "must be a JSON object");
		return Err(issues.0);
	}
	unknown_types(value, &mut issues);
	if !issues.0.is_empty() {
		return Err(issues.0);
	}
	let a: Automation = match serde_json::from_value(value.clone()) {
		Ok(a) => a,
		Err(e) => {
			issues.add("$", e.to_string());
			return Err(issues.0);
		}
	};
	lexicon(&a, &mut issues);
	if !issues.0.is_empty() {
		return Err(issues.0);
	}
	engine(&a, opts, &mut issues);
	if issues.0.is_empty() { Ok(a) } else { Err(issues.0) }
}

/// The first step is a gate (condition without branches) reading only the event.
pub fn has_leading_event_gate(steps: &[Step]) -> bool {
	matches!(steps.first(), Some(Step::Condition(c))
		if c.then.as_ref().is_none_or(Vec::is_empty)
			&& c.else_.as_ref().is_none_or(Vec::is_empty)
			&& !c.assertions.is_empty()
			&& c.assertions.iter().all(|x| x.field.starts_with("event.") && !x.value.as_deref().unwrap_or("").contains("{{steps.")))
}

fn engine(a: &Automation, opts: &ValidateOptions, i: &mut Issues) {
	let mut has_event = false;
	match &a.trigger {
		Trigger::Record(r) => {
			has_event = true;
			let ops = &r.operations;
			if ops.iter().collect::<HashSet<_>>().len() != ops.len() {
				i.add("$.trigger.operations", "an operation is listed twice");
			}
			if ops.iter().any(|o| !matches!(o.as_str(), "create" | "update" | "delete")) {
				i.add("$.trigger.operations", "unknown operation");
			}
			if ops.iter().any(|o| o == "delete") && ops.len() > 1 {
				i.add(
					"$.trigger.operations",
					"'delete' cannot be combined with 'create' or 'update'",
				);
			}
			let actors = r.actors();
			let enabled: &[&str] = if opts.all_actors { &ALL_ACTORS } else { &ENABLED_ACTORS };
			if !ALL_ACTORS.contains(&actors) {
				i.add("$.trigger.actors", format!("unknown actors '{actors}'"));
			} else if !enabled.contains(&actors) {
				i.add("$.trigger.actors", format!("watching '{actors}' is not available"));
			}
			if actors == "dids" && r.dids.as_ref().is_none_or(Vec::is_empty) {
				i.add("$.trigger.dids", "list at least one account");
			}
			if actors == "any"
				&& HIGH_VOLUME_COLLECTIONS.contains(&r.collection.as_str())
				&& !has_leading_event_gate(&a.steps)
			{
				i.add(
					"$.steps[0]",
					format!(
						"watching {} of every account needs a first condition step (without 'then') on event fields",
						r.collection
					),
				);
			}
		}
		Trigger::Notification(n) => {
			has_event = true;
			if n.reasons.iter().collect::<HashSet<_>>().len() != n.reasons.len() {
				i.add("$.trigger.reasons", "a reason is listed twice");
			}
			for r in &n.reasons {
				if !is_notification_reason(r) {
					i.add(
						"$.trigger.reasons",
						format!(
							"'{r}' is not a notification reason (lowercase letters, digits and -)"
						),
					);
				}
			}
		}
		Trigger::Schedule(s) => {
			if let Some(tod) = &s.time_of_day {
				if parse_time_of_day(tod).is_none() {
					i.add(
						"$.trigger.timeOfDay",
						format!("'{tod}' is not a time of day (HH:MM, 24-hour)"),
					);
				} else if s.every_minutes % 1440 != 0 {
					i.add("$.trigger.timeOfDay", "a time of day needs a period of whole days");
				}
			}
			if let Some(z) = &s.time_zone
				&& !is_valid_time_zone(z)
			{
				i.add(
					"$.trigger.timeZone",
					format!("'{z}' is not a known time zone (e.g. Asia/Shanghai)"),
				);
			}
		}
		Trigger::Manual(_) => {}
	}

	let all = walk_steps(&a.steps);
	if all.len() > STEPS_PER_AUTOMATION {
		i.add("$.steps", format!("{} steps; at most {STEPS_PER_AUTOMATION} in total", all.len()));
	}
	if all.iter().any(|(_, d)| *d > DEPTH) {
		i.add("$.steps", format!("steps nest at most {DEPTH} levels deep"));
	}
	let mut ids = HashSet::new();
	let mut names = HashSet::new();
	for (step, _) in &all {
		if !ids.insert(step.id()) {
			i.add(
				format!("$.steps({})", step.id()),
				format!("step id '{}' is used twice", step.id()),
			);
		}
		if let Some(n) = step.output_name() {
			if !is_ident(n) {
				i.add(
					format!("$.steps({}).name", step.id()),
					format!("'{n}' is not a valid name (letters, digits, _)"),
				);
			}
			if !names.insert(n) {
				i.add(
					format!("$.steps({}).name", step.id()),
					format!("output name '{n}' is used twice"),
				);
			}
		}
	}
	let mut scope =
		Scope { outputs: HashSet::new(), vars: HashSet::new(), locals: HashSet::new(), has_event };
	check_steps(&a.steps, "$.steps", &mut scope, i);
}

#[derive(Clone)]
struct Scope {
	outputs: HashSet<String>,
	vars: HashSet<String>,
	locals: HashSet<String>,
	has_event: bool,
}

struct Field {
	path: String,
	value: String,
	secrets: bool,
}

/// The templated strings of a step (its own fields, not its children's).
fn templated_fields(step: &Step, path: &str) -> Vec<Field> {
	let mut out = Vec::new();
	let mut f = |name: &str, value: Option<&str>, secrets: bool| {
		if let Some(v) = value {
			out.push(Field { path: format!("{path}.{name}"), value: v.to_string(), secrets });
		}
	};
	match step {
		Step::Condition(s) => {
			for (k, a) in s.assertions.iter().enumerate() {
				f(&format!("assertions[{k}].value"), a.value.as_deref(), false);
			}
		}
		Step::GetRecord(s) => f("uri", Some(&s.uri), false),
		Step::GetProfile(s) => f("actor", Some(&s.actor), false),
		Step::SearchRecords(s) => {
			f("repo", s.repo.as_deref(), false);
			f("subject", s.subject.as_deref(), false);
			f("query", s.query.as_deref(), false);
			for (k, a) in s.where_.iter().flatten().enumerate() {
				f(&format!("where[{k}].value"), a.value.as_deref(), false);
			}
		}
		Step::FetchUrl(s) => {
			let allow = s.response_format.as_deref() != Some("linkMeta");
			f("url", Some(&s.url), allow);
			for (k, h) in s.headers.iter().flatten().enumerate() {
				f(&format!("headers[{k}].value"), Some(&h.value), allow);
			}
			f("body", s.body.as_deref(), false);
		}
		Step::SetVariable(s) => f("value", Some(&s.value), false),
		Step::ForEach(_) | Step::Stop(_) => {}
		Step::CreateRecord(s) => {
			for v in strings_of(&s.record) {
				f("record", Some(v), false);
			}
		}
		Step::UpdateRecord(s) => {
			f("uri", Some(&s.uri), false);
			for v in strings_of(&s.patch) {
				f("patch", Some(v), false);
			}
		}
		Step::DeleteRecord(s) => f("uri", Some(&s.uri), false),
		Step::Post(s) => {
			f("text", Some(&s.text), false);
			f("replyTo", s.reply_to.as_deref(), false);
			f("quote", s.quote.as_deref(), false);
			f("embedLink", s.embed_link.as_deref(), false);
		}
		Step::Webhook(s) => {
			f("url", Some(&s.url), true);
			for (k, h) in s.headers.iter().flatten().enumerate() {
				f(&format!("headers[{k}].value"), Some(&h.value), true);
			}
			f("body", s.body.as_deref(), false);
		}
		Step::Hook(s) => {
			if let Some(input) = &s.input {
				for v in strings_of(input) {
					f("input", Some(v), false);
				}
			}
		}
		Step::Notify(s) => {
			f("title", Some(&s.title), false);
			f("body", s.body.as_deref(), false);
			f("link", s.link.as_deref(), false);
		}
	}
	out
}

fn check_ref(r: &str, path: &str, scope: &Scope, i: &mut Issues, secrets: bool) {
	if r.starts_with("secret:") {
		match secret_name(r) {
			None => i.add(path, format!("bad secret placeholder {{{{{r}}}}}")),
			Some(n) if !secrets => i.add(
				path,
				format!("{{{{secret:{n}}}}} is only allowed in request URLs and headers"),
			),
			_ => {}
		}
		return;
	}
	let mut parts = r.split('.');
	let root = parts.next().unwrap_or_default();
	let second = parts.next().unwrap_or_default();
	if scope.locals.contains(root) {
		return;
	}
	if !ROOTS.contains(&root) {
		i.add(path, format!("{{{{{r}}}}}: unknown name '{root}'"));
		return;
	}
	if root == "event" && !scope.has_event {
		i.add(path, format!("{{{{{r}}}}}: this trigger has no event"));
	}
	if root == "steps" && !scope.outputs.contains(second) {
		i.add(path, format!("{{{{{r}}}}}: no earlier step named '{second}'"));
	}
	if root == "vars" && !scope.vars.contains(second) {
		i.add(path, format!("{{{{{r}}}}}: no earlier variable '{second}'"));
	}
}

fn check_steps(steps: &[Step], base: &str, scope: &mut Scope, i: &mut Issues) {
	for (k, step) in steps.iter().enumerate() {
		let path = format!("{base}[{k}]");
		for f in templated_fields(step, &path) {
			for r in placeholders(&f.value) {
				check_ref(&r, &f.path, scope, i, f.secrets);
			}
		}
		if let Step::Condition(c) = step {
			for (j, a) in c.assertions.iter().enumerate() {
				let p = format!("{path}.assertions[{j}].field");
				if a.field.starts_with("secret:") {
					i.add(p, "a condition cannot read a secret");
				} else {
					check_ref(&a.field, &p, scope, i, false);
				}
			}
		}
		check_step(step, &path, i);
		match step {
			Step::Condition(c) => {
				let before = scope.clone();
				let mut branch = |list: Option<&Vec<Step>>, key: &str| -> Option<Scope> {
					let list = list?;
					let mut inner = before.clone();
					check_steps(list, &format!("{path}.{key}"), &mut inner, i);
					Some(inner)
				};
				let then_scope = branch(c.then.as_ref(), "then");
				let else_scope = branch(c.else_.as_ref(), "else");
				for b in [then_scope, else_scope].into_iter().flatten() {
					scope.outputs.extend(b.outputs);
					scope.vars.extend(b.vars);
				}
			}
			Step::ForEach(f) => {
				check_ref(&f.path, &format!("{path}.path"), scope, i, false);
				let as_ = f.as_.as_deref().unwrap_or("item");
				if !is_ident(as_) || ROOTS.contains(&as_) {
					i.add(format!("{path}.as"), format!("'{as_}' cannot be a loop variable name"));
				}
				let mut inner = scope.clone();
				inner.locals.insert(as_.to_string());
				inner.locals.insert(format!("{as_}Index"));
				check_steps(&f.steps, &format!("{path}.steps"), &mut inner, i);
				scope.outputs.extend(inner.outputs);
				scope.vars.extend(inner.vars);
			}
			Step::SetVariable(v) => {
				if !is_ident(&v.name) {
					i.add(
						format!("{path}.name"),
						format!("'{}' is not a valid name (letters, digits, _)", v.name),
					);
				}
				scope.vars.insert(v.name.clone());
			}
			_ => {}
		}
		if let Some(n) = step.output_name() {
			scope.outputs.insert(n.to_string());
		}
	}
}

fn uses_secret(s: &str) -> bool {
	placeholders(s).iter().any(|p| p.starts_with("secret:"))
}

fn check_url_step(path: &str, url: &str, headers: Option<&Vec<Header>>, i: &mut Issues) {
	let trimmed = url.trim();
	let single = trimmed.starts_with("{{")
		&& trimmed.ends_with("}}")
		&& !trimmed[2..trimmed.len() - 2].contains(['{', '}']);
	if !single && literal_origin(url).is_none() {
		i.add(
			format!("{path}.url"),
			"must start with a literal https://host/ (or be a single placeholder)",
		);
	}
	let in_headers = headers.into_iter().flatten().any(|h| uses_secret(&h.value));
	if (uses_secret(url) || in_headers) && literal_origin(url).is_none() {
		i.add(
			format!("{path}.url"),
			"a request carrying secrets needs a literal https://host/ in its URL",
		);
	}
}

fn check_write_target(path: &str, collection: &str, i: &mut Issues) {
	if is_denied_collection(collection) {
		i.add(path, format!("automations cannot write {collection}"));
	} else if let Some(exact) = miscased_atpage_collection(collection) {
		i.add(path, format!("write {exact} with its exact name"));
	}
}

fn check_step(step: &Step, path: &str, i: &mut Issues) {
	let (assertions, key): (&[Assertion], &str) = match step {
		Step::Condition(c) => (&c.assertions, "assertions"),
		Step::SearchRecords(s) => (s.where_.as_deref().unwrap_or(&[]), "where"),
		_ => (&[], ""),
	};
	for (k, x) in assertions.iter().enumerate() {
		let op = x.operator.as_deref().unwrap_or("eq");
		if !OPERATORS.contains(&op) {
			i.add(format!("{path}.{key}[{k}].operator"), format!("unknown operator '{op}'"));
		}
		if op == "matches"
			&& let Some(v) = &x.value
		{
			if v.contains("{{") {
				i.add(
					format!("{path}.{key}[{k}].value"),
					"a regular expression cannot contain placeholders",
				);
			} else if compile_linear_regex(v, true).is_none() {
				i.add(
					format!("{path}.{key}[{k}].value"),
					"invalid or unsafe regular expression (or longer than 200 characters)",
				);
			}
		}
	}
	match step {
		Step::Condition(c) => {
			i.known(&format!("{path}.match"), c.match_.as_deref(), &["all", "any"])
		}
		Step::SearchRecords(s) => {
			let limit = s.limit.unwrap_or(10);
			match s.source.as_str() {
				"repo"
					if s.repo.as_deref().is_none_or(str::is_empty)
						|| s.collection.as_deref().is_none_or(str::is_empty) =>
				{
					i.add(path, "'repo' search needs repo and collection")
				}
				"backlinks"
					if s.subject.as_deref().is_none_or(str::is_empty)
						|| s.backlink_source.as_deref().is_none_or(str::is_empty) =>
				{
					i.add(path, "'backlinks' search needs subject and backlinkSource")
				}
				"backlinks" if limit >= READS_PER_RUN as i64 => i.add(
					format!("{path}.limit"),
					format!(
						"'backlinks' search limit must be at most {} (each found record counts as a read)",
						READS_PER_RUN - 1
					),
				),
				"posts" if s.query.as_deref().is_none_or(str::is_empty) => {
					i.add(path, "'posts' search needs a query")
				}
				"repo" | "backlinks" | "posts" => {}
				other => i.add(path, format!("unknown search source '{other}'")),
			}
		}
		Step::FetchUrl(s) => {
			check_url_step(path, &s.url, s.headers.as_ref(), i);
			i.known(&format!("{path}.method"), s.method.as_deref(), &["GET", "POST"]);
			i.known(
				&format!("{path}.responseFormat"),
				s.response_format.as_deref(),
				&["json", "text", "linkMeta"],
			);
		}
		Step::Webhook(s) => {
			check_url_step(path, &s.url, s.headers.as_ref(), i);
			i.known(&format!("{path}.method"), s.method.as_deref(), &["POST", "PUT"]);
			i.known(&format!("{path}.bodyFormat"), s.body_format.as_deref(), &["json", "text"]);
		}
		Step::CreateRecord(s) => {
			check_write_target(&format!("{path}.collection"), &s.collection, i);
			if !s.record.is_object() {
				i.add(format!("{path}.record"), "must be a JSON object");
			}
		}
		Step::UpdateRecord(s) => {
			if let Some(c) = literal_uri_collection(&s.uri) {
				check_write_target(&format!("{path}.uri"), c, i);
			}
			if !s.patch.is_object() {
				i.add(format!("{path}.patch"), "must be a JSON object");
			}
		}
		Step::DeleteRecord(s) => {
			if let Some(c) = literal_uri_collection(&s.uri) {
				check_write_target(&format!("{path}.uri"), c, i);
			}
		}
		Step::Hook(s) => {
			if s.endpoint.as_deref().is_some_and(|e| !is_https_origin(e)) {
				i.add(
					format!("{path}.endpoint"),
					"must be an https origin (https://host, no path or query)",
				);
			}
			// This app has no hook client.
			i.add(path, "hook steps are not supported in this app");
		}
		_ => {}
	}
}

#[cfg(test)]
mod tests;
