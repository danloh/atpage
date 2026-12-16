//! The automation interpreter.
//!
//! Runs a validated automation's steps for one source (a record event, a
//! schedule slot or a manual run). It does no I/O itself: every read, write
//! and call goes through the injected [`Effects`], and time comes in as
//! `now_ms`, so the same code runs in the runner, the editor's dry run and
//! tests.
//!
//! - A gate (condition without branches) that does not hold ends the run
//!   quietly (`gated`); a stop step ends it (`stopped`).
//! - In dry run, steps that change anything are logged with what they would
//!   have sent; reads happen; `fetchUrl` is not sent either.
//! - Writes use deterministic record keys. A create finding its key taken
//!   ends the run as `duplicate`, unless the device resumes its own failed
//!   attempt (`resume`).
//! - A device secret goes only to the hosts it was handed out for, and logs
//!   never contain secret values.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::LocalBoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::conditions::evaluate_all;
use super::limits::{
	CALLS_PER_RUN, MAX_REQUEST_BODY_BYTES, READS_PER_RUN, STEPS_PER_RUN, UsageKind, WRITES_PER_RUN,
};
use super::rkey::deterministic_rkey;
use super::template::{
	RenderOptions, TemplateContext, TemplateError, is_https_url, literal_origin, lookup,
	render_json, render_text, render_url, render_value, strings_and_keys_of, url_host,
};
use super::time::{automation_time_zone, local_date};
use super::types::{Automation, Header, SourceEvent, Step, StrongRef};
use super::validate::is_denied_collection;
use crate::core::time::format_datetime_ms;
use crate::feed::text::js_encode;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FoundRecord {
	pub uri: String,
	pub cid: String,
	pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpRequest {
	pub url: String,
	pub method: String,
	pub headers: BTreeMap<String, String>,
	pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpResponse {
	pub status: u16,
	pub body: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SearchRequest {
	Repo { repo: String, collection: String, limit: usize },
	Backlinks { subject: String, backlink_source: String, limit: usize },
	Posts { query: String, limit: usize },
}

impl SearchRequest {
	pub fn limit(&self) -> usize {
		match self {
			SearchRequest::Repo { limit, .. }
			| SearchRequest::Backlinks { limit, .. }
			| SearchRequest::Posts { limit, .. } => *limit,
		}
	}

	fn to_json(&self) -> Value {
		match self {
			SearchRequest::Repo { repo, collection, limit } => {
				json!({"source": "repo", "repo": repo, "collection": collection, "limit": limit})
			}
			SearchRequest::Backlinks { subject, backlink_source, limit } => {
				json!({"source": "backlinks", "subject": subject, "backlinkSource": backlink_source, "limit": limit})
			}
			SearchRequest::Posts { query, limit } => {
				json!({"source": "posts", "query": query, "limit": limit})
			}
		}
	}
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostRequest {
	pub rkey: String,
	pub text: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub langs: Option<Vec<String>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub reply_to: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub quote: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub embed_link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NotifyRequest {
	pub title: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub body: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EffectError {
	/// A create found its record key taken: this source was already handled.
	Duplicate { uri: String, existing: Option<StrongRef> },
	/// `permanent`: running the same source again would fail the same way.
	Failed { message: String, permanent: bool },
}

impl EffectError {
	pub fn permanent(m: impl Into<String>) -> Self {
		EffectError::Failed { message: m.into(), permanent: true }
	}
	pub fn transient(m: impl Into<String>) -> Self {
		EffectError::Failed { message: m.into(), permanent: false }
	}
}

pub type EffectResult<T> = Result<T, EffectError>;

/// What a run may do outside the interpreter.
#[allow(async_fn_in_trait)]
pub trait Effects {
	async fn get_record(&self, uri: &str) -> EffectResult<FoundRecord>;
	async fn get_profile(&self, actor: &str) -> EffectResult<Value>;
	async fn search(&self, req: &SearchRequest) -> EffectResult<Vec<FoundRecord>>;
	/// `format`: `json`, `text` or `linkMeta`.
	async fn fetch_url(&self, req: &HttpRequest, format: &str) -> EffectResult<HttpResponse>;
	async fn create_record(
		&self,
		collection: &str,
		rkey: &str,
		record: &Map<String, Value>,
	) -> EffectResult<StrongRef>;
	async fn update_record(
		&self,
		uri: &str,
		patch: &Map<String, Value>,
		swap: bool,
	) -> EffectResult<StrongRef>;
	async fn delete_record(&self, uri: &str) -> EffectResult<()>;
	async fn post(&self, req: &PostRequest) -> EffectResult<StrongRef>;
	async fn webhook(&self, req: &HttpRequest, idempotency_key: &str)
	-> EffectResult<HttpResponse>;
	async fn notify(&self, req: &NotifyRequest) -> EffectResult<()>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunSource {
	/// `uri@cid`, `schedule:<slot>`, `manual:<id>`: part of every record key.
	pub key: String,
	/// Microseconds.
	pub time_us: i64,
	pub event: Option<SourceEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretLookup {
	Found(String),
	Missing,
	HostDenied,
}

/// The outcome of a write, for the runner's self-write guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
	Failed,
	/// `cid` (absent for deletes) and the operation.
	Done {
		cid: Option<String>,
		op: &'static str,
	},
}

pub type SecretFn<'a> = dyn Fn(&str, &str) -> SecretLookup + 'a;
pub type WriteResultFn<'a> = dyn Fn(&str, WriteOutcome) + 'a;
type MaskFn<'a> = dyn Fn(&str, Option<&str>) -> Result<Option<String>, TemplateError> + 'a;

pub struct RunInput<'a, E: Effects> {
	pub automation: &'a Automation,
	/// AT-URI of the automation record.
	pub uri: &'a str,
	pub self_did: &'a str,
	pub now_ms: i64,
	pub run_id: &'a str,
	pub source: RunSource,
	pub dry_run: bool,
	/// This device already ran this source and it failed part-way.
	pub resume: bool,
	pub effects: &'a E,
	pub secret_for_host: Option<&'a SecretFn<'a>>,
	/// Before each write: why it is not allowed (rate cap), or `None`.
	pub before_write: Option<&'a dyn Fn() -> Option<String>>,
	/// With a record's URI right before it is written or deleted.
	pub on_write: Option<&'a dyn Fn(&str)>,
	pub on_write_result: Option<&'a WriteResultFn<'a>>,
	/// Before each read and outbound call: why it is not allowed, or `None`.
	pub before_use: Option<&'a dyn Fn(UsageKind) -> Option<String>>,
}

impl<'a, E: Effects> RunInput<'a, E> {
	pub fn new(
		automation: &'a Automation,
		uri: &'a str,
		self_did: &'a str,
		effects: &'a E,
		source: RunSource,
	) -> Self {
		RunInput {
			automation,
			uri,
			self_did,
			now_ms: 0,
			run_id: "",
			source,
			dry_run: automation.dry_run(),
			resume: false,
			effects,
			secret_for_host: None,
			before_write: None,
			on_write: None,
			on_write_result: None,
			before_use: None,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepStatus {
	Ok,
	True,
	False,
	Skipped,
	DryRun,
	Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepLog {
	/// Step id with loop indices (`collect[2]`).
	pub id: String,
	#[serde(rename = "type")]
	pub type_: String,
	pub status: StepStatus,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub detail: Option<Value>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunStatus {
	Ok,
	Gated,
	Stopped,
	Duplicate,
	Limited,
	Failed,
}

impl RunStatus {
	pub fn as_str(self) -> &'static str {
		match self {
			RunStatus::Ok => "ok",
			RunStatus::Gated => "gated",
			RunStatus::Stopped => "stopped",
			RunStatus::Duplicate => "duplicate",
			RunStatus::Limited => "limited",
			RunStatus::Failed => "failed",
		}
	}
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
	pub status: RunStatus,
	pub steps: Vec<StepLog>,
	/// URIs written (or, in dry run, that would have been).
	pub wrote: Vec<String>,
	pub error: Option<String>,
	/// Failed runs: the error would come back on every retry.
	pub permanent: bool,
}

/// How a run ends early.
enum Stop {
	Halt(RunStatus, Option<String>),
	Fail { message: String, permanent: bool },
}

/// How a step ends early.
enum StepErr {
	Stop(Stop),
	Dup { uri: String, existing: Option<StrongRef> },
}

impl From<TemplateError> for StepErr {
	fn from(e: TemplateError) -> Self {
		StepErr::Stop(Stop::Fail { message: e.0, permanent: true })
	}
}

impl From<EffectError> for StepErr {
	fn from(e: EffectError) -> Self {
		match e {
			EffectError::Duplicate { uri, existing } => StepErr::Dup { uri, existing },
			EffectError::Failed { message, permanent } => {
				StepErr::Stop(Stop::Fail { message, permanent })
			}
		}
	}
}

impl From<Stop> for StepErr {
	fn from(s: Stop) -> Self {
		StepErr::Stop(s)
	}
}

fn permanent(m: impl Into<String>) -> StepErr {
	StepErr::Stop(Stop::Fail { message: m.into(), permanent: true })
}

const MAX_DETAIL_CHARS: usize = 2000;
/// Shortest secret checked against public writes and other destinations.
const MIN_PUBLIC_SECRET_LEN: usize = 6;

/// Keeps log entries small.
pub fn clip(v: Value) -> Value {
	let s = match &v {
		Value::String(s) => s.clone(),
		other => other.to_string(),
	};
	if s.chars().count() <= MAX_DETAIL_CHARS {
		return v;
	}
	Value::String(format!("{}…", s.chars().take(MAX_DETAIL_CHARS).collect::<String>()))
}

/// A host as compared for secrets (`Host`, `host:443` → `host`).
fn host_key(host: &str) -> String {
	url_host(&format!("https://{host}")).unwrap_or_else(|| host.to_lowercase())
}

fn parse_at_uri(uri: &str) -> Option<(&str, &str, &str)> {
	let (did, collection, rkey) = crate::xrpc::split_at_uri(uri)?;
	let ok_did = did.starts_with("did:")
		&& did
			.split(':')
			.nth(1)
			.is_some_and(|m| !m.is_empty() && m.bytes().all(|c| c.is_ascii_lowercase()))
		&& did.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:%-".contains(&c));
	let ok_col = collection.bytes().all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c));
	let ok_rkey = rkey.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:~-".contains(&c));
	(ok_did && ok_col && ok_rkey).then_some((did, collection, rkey))
}

fn as_object(v: Value, what: &str) -> Result<Map<String, Value>, TemplateError> {
	match v {
		Value::Object(o) => Ok(o),
		_ => Err(TemplateError(format!("{what} must be a JSON object"))),
	}
}

/// A secret as it can appear in text: as is, URL-encoded, or escaped in a JSON string.
fn forms_of(v: &str) -> Vec<String> {
	let quoted = Value::String(v.to_string()).to_string();
	let mut out = vec![v.to_string(), js_encode(v), quoted[1..quoted.len() - 1].to_string()];
	out.sort();
	out.dedup();
	out
}

type Used = RefCell<BTreeMap<String, BTreeSet<String>>>;

struct Exec<'a, E: Effects> {
	input: &'a RunInput<'a, E>,
	used: &'a Used,
	mask: &'a MaskFn<'a>,
	logs: RefCell<Vec<StepLog>>,
	wrote: RefCell<Vec<String>>,
	counts: RefCell<BTreeMap<&'static str, usize>>,
	fresh: Cell<bool>,
	dup_message: RefCell<Option<String>>,
	now: String,
	automation_rkey: String,
}

impl<'a, E: Effects> Exec<'a, E> {
	fn secret_forms(&self, min_len: usize) -> Vec<String> {
		self.used.borrow().keys().filter(|v| v.len() >= min_len).flat_map(|v| forms_of(v)).collect()
	}

	fn scrub(&self, text: &str) -> String {
		let mut out = text.to_string();
		for form in self.secret_forms(1) {
			if !form.is_empty() {
				out = out.replace(&form, "•••");
			}
		}
		out
	}

	fn scrub_value(&self, v: Value) -> Value {
		match v {
			Value::String(s) => Value::String(self.scrub(&s)),
			Value::Array(a) => Value::Array(a.into_iter().map(|x| self.scrub_value(x)).collect()),
			Value::Object(o) => Value::Object(
				o.into_iter().map(|(k, x)| (self.scrub(&k), self.scrub_value(x))).collect(),
			),
			other => other,
		}
	}

	fn assert_no_leaked_secret(&self, v: &Value) -> Result<(), StepErr> {
		let forms = self.secret_forms(MIN_PUBLIC_SECRET_LEN);
		if forms.is_empty() {
			return Ok(());
		}
		if strings_and_keys_of(v).iter().any(|s| forms.iter().any(|f| s.contains(f.as_str()))) {
			return Err(permanent("refused to write a public record containing a device secret"));
		}
		Ok(())
	}

	/// Refuses to send `v` to `host` (`None`: a destination no secret is ever
	/// sent to) when it carries a secret this run got for another host.
	fn assert_secrets_stay_with(&self, host: Option<&str>, v: &Value) -> Result<(), StepErr> {
		let used = self.used.borrow();
		if used.is_empty() {
			return Ok(());
		}
		let strings = strings_and_keys_of(v);
		for (value, hosts) in used.iter() {
			if value.len() < MIN_PUBLIC_SECRET_LEN || host.is_some_and(|h| hosts.contains(h)) {
				continue;
			}
			let forms = forms_of(value);
			if strings.iter().any(|s| forms.iter().any(|f| s.contains(f.as_str()))) {
				return Err(permanent(format!(
					"refused to send a device secret to {}",
					host.unwrap_or("a destination that never gets secrets")
				)));
			}
		}
		Ok(())
	}

	fn assert_body_size(&self, body: Option<&str>) -> Result<(), StepErr> {
		if body.is_some_and(|b| b.len() > MAX_REQUEST_BODY_BYTES) {
			return Err(permanent(format!("request body exceeds {MAX_REQUEST_BODY_BYTES} bytes")));
		}
		Ok(())
	}

	fn count(&self, kind: &'static str, max: usize) -> Result<(), Stop> {
		let n = {
			let mut c = self.counts.borrow_mut();
			let n = c.entry(kind).or_default();
			*n += 1;
			*n
		};
		if n > max {
			return Err(Stop::Halt(
				RunStatus::Limited,
				Some(format!("more than {max} {kind} in one run")),
			));
		}
		let usage = match kind {
			"reads" => Some(UsageKind::Reads),
			"calls" => Some(UsageKind::Calls),
			_ => None,
		};
		if let (Some(k), Some(f)) = (usage, self.input.before_use)
			&& let Some(why) = f(k)
		{
			return Err(Stop::Halt(RunStatus::Limited, Some(why)));
		}
		Ok(())
	}

	fn rkey_for(&self, step_key: &str) -> String {
		deterministic_rkey(
			&self.automation_rkey,
			&self.input.source.key,
			step_key,
			self.input.source.time_us,
		)
	}

	fn headers_of(
		&self,
		hs: Option<&Vec<Header>>,
		c: &TemplateContext,
		content_type: Option<&str>,
		secret_host: Option<&str>,
	) -> Result<BTreeMap<String, String>, TemplateError> {
		let mut out = BTreeMap::new();
		if let Some(ct) = content_type {
			out.insert("content-type".to_string(), ct.to_string());
		}
		for h in hs.into_iter().flatten() {
			let v = render_text(&h.value, c, RenderOptions { secrets: true, secret_host })?;
			out.insert(h.name.to_lowercase(), v);
		}
		Ok(out)
	}

	fn own_uri(&self, uri: &str) -> Result<(), TemplateError> {
		match parse_at_uri(uri) {
			Some((did, collection, _)) if did == self.input.self_did => {
				if is_denied_collection(collection) {
					Err(TemplateError(format!("automations cannot write {collection}")))
				} else {
					Ok(())
				}
			}
			_ => Err(TemplateError(format!("not a record in your repo: {uri}"))),
		}
	}

	fn set_log(&self, ix: usize, f: impl FnOnce(&mut StepLog)) {
		if let Some(l) = self.logs.borrow_mut().get_mut(ix) {
			f(l);
		}
	}

	fn wrote_result(&self, uri: &str, outcome: WriteOutcome) {
		if let Some(f) = self.input.on_write_result {
			f(uri, outcome);
		}
	}

	fn will_write(&self, uri: &str) {
		if let Some(f) = self.input.on_write {
			f(uri);
		}
	}

	fn run_steps<'s>(
		&'s self,
		steps: &'s [Step],
		c: &'s mut TemplateContext<'a>,
		suffix: String,
		has_following: bool,
	) -> LocalBoxFuture<'s, Result<(), Stop>> {
		Box::pin(async move {
			for (i, step) in steps.iter().enumerate() {
				self.run_step(step, c, suffix.clone(), has_following || i + 1 < steps.len())
					.await?;
			}
			Ok(())
		})
	}

	fn run_step<'s>(
		&'s self,
		step: &'s Step,
		c: &'s mut TemplateContext<'a>,
		suffix: String,
		has_following: bool,
	) -> LocalBoxFuture<'s, Result<(), Stop>> {
		Box::pin(async move {
			self.count("steps", STEPS_PER_RUN)?;
			let id = format!("{}{suffix}", step.id());
			let ix = {
				let mut logs = self.logs.borrow_mut();
				logs.push(StepLog {
					id: id.clone(),
					type_: step.short().into(),
					status: StepStatus::Ok,
					detail: None,
					error: None,
				});
				logs.len() - 1
			};
			if step.is_write() {
				self.count("writes", WRITES_PER_RUN)?;
				let why = if self.input.dry_run {
					None
				} else {
					self.input.before_write.and_then(|f| f())
				};
				if let Some(why) = why {
					return Err(Stop::Halt(RunStatus::Limited, Some(why)));
				}
			}
			match self.step_body(step, c, &id, ix, &suffix, has_following).await {
				Ok(()) => Ok(()),
				Err(StepErr::Stop(Stop::Halt(s, m))) => Err(Stop::Halt(s, m)),
				Err(StepErr::Dup { uri, existing }) => {
					let message = self.scrub(&format!("already written: {uri}"));
					self.set_log(ix, |l| {
						l.status = StepStatus::Skipped;
						l.error = Some(message.clone());
					});
					self.dup_message.borrow_mut().get_or_insert(message.clone());
					// Another run already handled this source; only a retry of
					// this device's own failed attempt goes on.
					if !self.input.resume || !has_following {
						return Err(Stop::Halt(RunStatus::Duplicate, Some(message)));
					}
					if let Some(name) = step.output_name() {
						let mut found = existing;
						if found.is_none() {
							self.count("reads", READS_PER_RUN)?;
							if let Ok(r) = self.input.effects.get_record(&uri).await {
								found = Some(StrongRef { uri: r.uri, cid: r.cid });
							}
						}
						let found = found.unwrap_or(StrongRef { uri, cid: String::new() });
						c.steps
							.insert(name.to_string(), json!({"uri": found.uri, "cid": found.cid}));
					}
					Ok(())
				}
				Err(StepErr::Stop(Stop::Fail { message, permanent })) => {
					let message = self.scrub(&message);
					self.set_log(ix, |l| {
						l.status = StepStatus::Failed;
						l.error = Some(message.clone());
					});
					Err(Stop::Fail { message, permanent })
				}
			}
		})
	}

	async fn step_body(
		&self,
		step: &Step,
		c: &mut TemplateContext<'a>,
		id: &str,
		ix: usize,
		suffix: &str,
		has_following: bool,
	) -> Result<(), StepErr> {
		let input = self.input;
		let effects = input.effects;
		let dry = input.dry_run && step.is_side_effect();
		let plain = RenderOptions::default();
		let store = |c: &mut TemplateContext<'a>, name: Option<&str>, v: Value| {
			if let Some(n) = name {
				c.steps.insert(n.to_string(), v);
			}
		};
		let detail = |v: Value| self.set_log(ix, |l| l.detail = Some(v));
		let dry_run_log = || self.set_log(ix, |l| l.status = StepStatus::DryRun);

		match step {
			Step::Condition(s) => {
				let holds = evaluate_all(&s.assertions, s.match_.as_deref(), c)?;
				self.set_log(ix, |l| {
					l.status = if holds { StepStatus::True } else { StepStatus::False }
				});
				let then = s.then.as_deref().unwrap_or(&[]);
				let else_ = s.else_.as_deref().unwrap_or(&[]);
				if then.is_empty() && else_.is_empty() {
					if !holds {
						return Err(Stop::Halt(RunStatus::Gated, None).into());
					}
				} else {
					let branch = if holds { then } else { else_ };
					if !branch.is_empty() {
						self.run_steps(branch, c, suffix.to_string(), has_following).await?;
					}
				}
				Ok(())
			}
			Step::GetRecord(s) => {
				self.count("reads", READS_PER_RUN)?;
				let uri = render_text(&s.uri, c, plain)?;
				self.assert_secrets_stay_with(None, &json!({"uri": uri}))?;
				let out = effects.get_record(&uri).await?;
				store(c, Some(&s.name), serde_json::to_value(out).unwrap_or_default());
				detail(json!({"uri": uri}));
				Ok(())
			}
			Step::GetProfile(s) => {
				self.count("reads", READS_PER_RUN)?;
				let actor = render_text(&s.actor, c, plain)?;
				self.assert_secrets_stay_with(None, &json!({"actor": actor}))?;
				let p = effects.get_profile(&actor).await?;
				store(c, Some(&s.name), p);
				detail(json!({"actor": actor}));
				Ok(())
			}
			Step::SearchRecords(s) => {
				self.count("reads", READS_PER_RUN)?;
				let limit = s.limit.unwrap_or(10).clamp(1, 25) as usize;
				let req = match s.source.as_str() {
					"repo" => SearchRequest::Repo {
						repo: render_text(s.repo.as_deref().unwrap_or(""), c, plain)?,
						collection: s.collection.clone().unwrap_or_default(),
						limit,
					},
					"backlinks" => SearchRequest::Backlinks {
						subject: render_text(s.subject.as_deref().unwrap_or(""), c, plain)?,
						backlink_source: s.backlink_source.clone().unwrap_or_default(),
						limit,
					},
					_ => SearchRequest::Posts {
						query: render_text(s.query.as_deref().unwrap_or(""), c, plain)?,
						limit,
					},
				};
				self.assert_secrets_stay_with(None, &req.to_json())?;
				if matches!(req, SearchRequest::Backlinks { .. }) {
					for _ in 0..limit {
						self.count("reads", READS_PER_RUN)?;
					}
				}
				let found = effects.search(&req).await?;
				let mut items = Vec::new();
				for item in found {
					let keep = match s.where_.as_deref().filter(|w| !w.is_empty()) {
						None => true,
						Some(w) => {
							let saved = c.locals.clone();
							c.locals.insert("uri".into(), json!(item.uri));
							c.locals.insert("cid".into(), json!(item.cid));
							c.locals.insert("value".into(), item.value.clone());
							let r = evaluate_all(w, Some("all"), c);
							c.locals = saved;
							r?
						}
					};
					if keep {
						items.push(item);
					}
				}
				let n = items.len();
				items.truncate(limit);
				store(c, Some(&s.name), json!({"items": items}));
				let mut d = req.to_json();
				d["found"] = json!(n);
				detail(d);
				Ok(())
			}
			Step::FetchUrl(s) => {
				let method = s.method.as_deref().unwrap_or("GET");
				let format = s.response_format.as_deref().unwrap_or("json");
				let allow = format != "linkMeta";
				let secret_host = literal_origin(&s.url).map(|h| h.to_lowercase());
				let opts = RenderOptions { secrets: allow, secret_host: secret_host.as_deref() };
				let url = render_url(&s.url, c, opts)?;
				let headers = if allow {
					self.headers_of(s.headers.as_ref(), c, None, secret_host.as_deref())?
				} else {
					BTreeMap::new()
				};
				let body = match (&s.body, method) {
					(Some(b), "POST") => Some(render_text(b, c, plain)?),
					_ => None,
				};
				if allow {
					self.assert_body_size(body.as_deref())?;
				}
				let host = url_host(&url).map(|h| host_key(&h));
				if allow {
					self.assert_secrets_stay_with(
						host.as_deref(),
						&json!({"url": url, "headers": headers, "body": body}),
					)?;
				} else {
					self.assert_secrets_stay_with(None, &json!({"url": url}))?;
				}
				let shown = {
					let saved = c.secret;
					c.secret = Some(self.mask);
					let r = render_url(&s.url, c, opts);
					c.secret = saved;
					r?
				};
				detail(json!({"method": method, "url": shown}));
				// Never sent in dry run, not even a GET.
				if input.dry_run {
					dry_run_log();
					store(c, Some(&s.name), json!({"status": 0, "body": null}));
					return Ok(());
				}
				self.count("calls", CALLS_PER_RUN)?;
				let req = HttpRequest {
					url,
					method: method.to_string(),
					headers,
					body: if allow { body } else { None },
				};
				let res = effects.fetch_url(&req, format).await?;
				store(c, Some(&s.name), json!({"status": res.status, "body": res.body}));
				detail(json!({"method": method, "url": shown, "status": res.status}));
				Ok(())
			}
			Step::SetVariable(s) => {
				let v = render_text(&s.value, c, plain)?;
				c.vars.insert(s.name.clone(), Value::String(v.clone()));
				detail(json!({ s.name.clone(): clip(Value::String(v)) }));
				Ok(())
			}
			Step::ForEach(s) => {
				let list = match lookup(c, &s.path) {
					Some(Value::Array(a)) if !a.is_empty() => a,
					_ => {
						self.set_log(ix, |l| {
							l.status = StepStatus::Skipped;
							l.detail = Some(json!("nothing to loop over"));
						});
						return Ok(());
					}
				};
				let max = s.max_items.unwrap_or(10).clamp(1, 25) as usize;
				let items: Vec<Value> = list.into_iter().take(max).collect();
				detail(json!({"items": items.len()}));
				let as_ = s.as_.clone().unwrap_or_else(|| "item".into());
				let index_key = format!("{as_}Index");
				let saved = (c.locals.get(&as_).cloned(), c.locals.get(&index_key).cloned());
				let n = items.len();
				for (i, item) in items.into_iter().enumerate() {
					c.locals.insert(as_.clone(), item);
					c.locals.insert(index_key.clone(), json!(i));
					self.run_steps(
						&s.steps,
						c,
						format!("{suffix}[{i}]"),
						has_following || i + 1 < n,
					)
					.await?;
				}
				for (k, v) in [(as_, saved.0), (index_key, saved.1)] {
					match v {
						Some(v) => c.locals.insert(k, v),
						None => c.locals.remove(&k),
					};
				}
				Ok(())
			}
			Step::CreateRecord(s) => {
				let rkey = self.rkey_for(id);
				let record = as_object(render_value(&s.record, c, plain)?, "record")?;
				if is_denied_collection(&s.collection) {
					return Err(TemplateError(format!(
						"automations cannot write {}",
						s.collection
					))
					.into());
				}
				let mut body = record;
				let created = body.get("createdAt").and_then(Value::as_str).map(str::to_string);
				body.insert("$type".into(), json!(s.collection));
				body.insert("createdAt".into(), json!(created.unwrap_or_else(|| self.now.clone())));
				self.assert_no_leaked_secret(&Value::Object(body.clone()))?;
				let uri = format!("at://{}/{}/{rkey}", input.self_did, s.collection);
				detail(json!({"uri": uri, "record": clip(Value::Object(body.clone()))}));
				if dry {
					dry_run_log();
					self.wrote.borrow_mut().push(uri.clone());
					store(c, s.name.as_deref(), json!({"uri": uri, "cid": ""}));
					return Ok(());
				}
				self.will_write(&uri);
				let out = match effects.create_record(&s.collection, &rkey, &body).await {
					Ok(o) => o,
					Err(e) => {
						self.wrote_result(&uri, WriteOutcome::Failed);
						return Err(e.into());
					}
				};
				self.wrote_result(
					&out.uri,
					WriteOutcome::Done { cid: Some(out.cid.clone()), op: "create" },
				);
				self.fresh.set(true);
				self.wrote.borrow_mut().push(out.uri.clone());
				store(c, s.name.as_deref(), json!({"uri": out.uri, "cid": out.cid}));
				Ok(())
			}
			Step::UpdateRecord(s) => {
				let uri = render_text(&s.uri, c, plain)?;
				self.own_uri(&uri)?;
				self.assert_no_leaked_secret(&json!(uri))?;
				let mut patch = as_object(render_value(&s.patch, c, plain)?, "patch")?;
				patch.remove("$type");
				self.assert_no_leaked_secret(&Value::Object(patch.clone()))?;
				detail(json!({"uri": uri, "patch": clip(Value::Object(patch.clone()))}));
				if dry {
					dry_run_log();
					self.wrote.borrow_mut().push(uri.clone());
					store(c, s.name.as_deref(), json!({"uri": uri, "cid": ""}));
					return Ok(());
				}
				self.will_write(&uri);
				let out = match effects.update_record(&uri, &patch, s.swap.unwrap_or(true)).await {
					Ok(o) => o,
					Err(e) => {
						self.wrote_result(&uri, WriteOutcome::Failed);
						return Err(e.into());
					}
				};
				self.wrote_result(
					&out.uri,
					WriteOutcome::Done { cid: Some(out.cid.clone()), op: "update" },
				);
				self.fresh.set(true);
				self.wrote.borrow_mut().push(out.uri.clone());
				store(c, s.name.as_deref(), json!({"uri": out.uri, "cid": out.cid}));
				Ok(())
			}
			Step::DeleteRecord(s) => {
				let uri = render_text(&s.uri, c, plain)?;
				self.own_uri(&uri)?;
				self.assert_no_leaked_secret(&json!(uri))?;
				detail(json!({"uri": uri}));
				if dry {
					dry_run_log();
					return Ok(());
				}
				self.will_write(&uri);
				if let Err(e) = effects.delete_record(&uri).await {
					self.wrote_result(&uri, WriteOutcome::Failed);
					return Err(e.into());
				}
				self.wrote_result(&uri, WriteOutcome::Done { cid: None, op: "delete" });
				self.fresh.set(true);
				Ok(())
			}
			Step::Post(s) => {
				let rkey = self.rkey_for(id);
				let opt = |v: &Option<String>,
				           c: &TemplateContext|
				 -> Result<Option<String>, TemplateError> {
					Ok(match v {
						Some(t) => Some(render_text(t, c, plain)?).filter(|x| !x.is_empty()),
						None => None,
					})
				};
				let req = PostRequest {
					rkey: rkey.clone(),
					text: render_text(&s.text, c, plain)?,
					langs: s.langs.clone(),
					reply_to: opt(&s.reply_to, c)?,
					quote: opt(&s.quote, c)?,
					embed_link: opt(&s.embed_link, c)?,
				};
				if req.embed_link.as_deref().is_some_and(|l| !is_https_url(l)) {
					return Err(TemplateError("embedLink is not an https URL".into()).into());
				}
				let req_json = serde_json::to_value(&req).unwrap_or_default();
				self.assert_no_leaked_secret(&req_json)?;
				let uri = format!("at://{}/app.bsky.feed.post/{rkey}", input.self_did);
				let mut d = req_json;
				d["uri"] = json!(uri);
				detail(d);
				if dry {
					dry_run_log();
					self.wrote.borrow_mut().push(uri.clone());
					store(c, s.name.as_deref(), json!({"uri": uri, "cid": ""}));
					return Ok(());
				}
				self.will_write(&uri);
				let out = match effects.post(&req).await {
					Ok(o) => o,
					Err(e) => {
						self.wrote_result(&uri, WriteOutcome::Failed);
						return Err(e.into());
					}
				};
				self.wrote_result(
					&out.uri,
					WriteOutcome::Done { cid: Some(out.cid.clone()), op: "create" },
				);
				self.fresh.set(true);
				self.wrote.borrow_mut().push(out.uri.clone());
				store(c, s.name.as_deref(), json!({"uri": out.uri, "cid": out.cid}));
				Ok(())
			}
			Step::Webhook(s) => {
				let method = s.method.as_deref().unwrap_or("POST");
				let format = s.body_format.as_deref().unwrap_or("json");
				let body = match &s.body {
					None => json!({
						"automation": input.uri,
						"run": input.run_id,
						"event": input.source.event.as_ref().map(|e| serde_json::to_value(e).unwrap_or_default()),
					})
					.to_string(),
					Some(b) if format == "json" => render_json(b, c, plain)?.to_string(),
					Some(b) => render_text(b, c, plain)?,
				};
				self.assert_body_size(Some(&body))?;
				let secret_host = literal_origin(&s.url).map(|h| h.to_lowercase());
				let opts = RenderOptions { secrets: true, secret_host: secret_host.as_deref() };
				let url = render_url(&s.url, c, opts)?;
				let content_type =
					if format == "json" { "application/json" } else { "text/plain; charset=utf-8" };
				let headers = self.headers_of(
					s.headers.as_ref(),
					c,
					Some(content_type),
					secret_host.as_deref(),
				)?;
				let host = url_host(&url).map(|h| host_key(&h));
				self.assert_secrets_stay_with(
					host.as_deref(),
					&json!({"url": url, "headers": headers, "body": body}),
				)?;
				let shown = {
					let saved = c.secret;
					c.secret = Some(self.mask);
					let r = render_url(&s.url, c, opts);
					c.secret = saved;
					r?
				};
				detail(json!({"method": method, "url": shown, "body": clip(json!(body))}));
				if dry {
					dry_run_log();
					store(c, s.name.as_deref(), json!({"status": 0, "body": null}));
					return Ok(());
				}
				self.count("calls", CALLS_PER_RUN)?;
				let req = HttpRequest {
					url,
					method: method.to_string(),
					headers,
					body: Some(body.clone()),
				};
				let res = effects.webhook(&req, &self.rkey_for(id)).await?;
				self.fresh.set(true);
				detail(
					json!({"method": method, "url": shown, "body": clip(json!(body)), "status": res.status}),
				);
				store(c, s.name.as_deref(), json!({"status": res.status, "body": res.body}));
				Ok(())
			}
			Step::Hook(_) => Err(permanent("hook steps are not supported in this app")),
			Step::Notify(s) => {
				let req = NotifyRequest {
					title: render_text(&s.title, c, plain)?,
					body: match &s.body {
						Some(b) => Some(render_text(b, c, plain)?),
						None => None,
					},
					link: match &s.link {
						Some(l) => Some(render_text(l, c, plain)?).filter(|x| !x.is_empty()),
						None => None,
					},
				};
				if let Some(link) = &req.link {
					let host = url::Url::parse(link)
						.ok()
						.and_then(|_| url_host(link))
						.map(|h| host_key(&h));
					self.assert_secrets_stay_with(host.as_deref(), &json!({"link": link}))?;
				}
				detail(serde_json::to_value(&req).unwrap_or_default());
				if dry {
					dry_run_log();
					return Ok(());
				}
				effects.notify(&req).await?;
				self.fresh.set(true);
				Ok(())
			}
			Step::Stop(s) => {
				if let Some(r) = &s.reason {
					detail(json!(r));
				}
				Err(Stop::Halt(RunStatus::Stopped, s.reason.clone()).into())
			}
		}
	}
}

/// Runs an automation for one source.
pub async fn run_automation<E: Effects>(input: &RunInput<'_, E>) -> RunResult {
	let used: Used = RefCell::new(BTreeMap::new());
	let remember = |value: &str, host: Option<&str>| {
		if value.is_empty() {
			return;
		}
		let mut u = used.borrow_mut();
		let hosts = u.entry(value.to_string()).or_default();
		if let Some(h) = host {
			hosts.insert(host_key(h));
		}
	};
	let secret_fn = |name: &str, host: Option<&str>| -> Result<Option<String>, TemplateError> {
		let Some(lookup) = input.secret_for_host else { return Ok(None) };
		let Some(host) = host else {
			return Err(TemplateError(format!("secret {name} requires a literal target host")));
		};
		match lookup(name, host) {
			SecretLookup::Found(v) => {
				remember(&v, Some(host));
				Ok(Some(v))
			}
			SecretLookup::HostDenied => Err(TemplateError(format!(
				"secret {name} is not authorized for {host} (allow it in the automation editor)"
			))),
			SecretLookup::Missing => Ok(None),
		}
	};
	let mask = |_: &str, _: Option<&str>| -> Result<Option<String>, TemplateError> {
		Ok(Some("•••".into()))
	};

	let now = format_datetime_ms(input.now_ms);
	let mut ctx = TemplateContext {
		self_did: input.self_did.to_string(),
		now: now.clone(),
		today: Some(local_date(input.now_ms, automation_time_zone(&input.automation.trigger))),
		event: input.source.event.as_ref().map(|e| serde_json::to_value(e).unwrap_or_default()),
		automation: Some(json!({"uri": input.uri, "name": input.automation.name})),
		secret: Some(&secret_fn),
		..Default::default()
	};
	let exec = Exec {
		input,
		used: &used,
		mask: &mask,
		logs: RefCell::new(Vec::new()),
		wrote: RefCell::new(Vec::new()),
		counts: RefCell::new(BTreeMap::new()),
		fresh: Cell::new(false),
		dup_message: RefCell::new(None),
		now,
		automation_rkey: input.uri.rsplit('/').next().unwrap_or_default().to_string(),
	};
	let outcome = exec.run_steps(&input.automation.steps, &mut ctx, String::new(), false).await;
	drop(ctx);

	let mut steps = exec.logs.take();
	if !used.borrow().is_empty() {
		for l in &mut steps {
			l.detail = l.detail.take().map(|d| exec.scrub_value(d));
			l.error = l.error.take().map(|e| exec.scrub(&e));
		}
	}
	let wrote = exec.wrote.take();
	let result = |status, error: Option<String>, permanent| RunResult {
		status,
		steps: Vec::new(),
		wrote: Vec::new(),
		error,
		permanent,
	};
	let mut r = match outcome {
		Ok(()) => match exec.dup_message.take() {
			Some(m) if !exec.fresh.get() => {
				result(RunStatus::Duplicate, Some(exec.scrub(&m)), false)
			}
			_ => result(RunStatus::Ok, None, false),
		},
		Err(Stop::Halt(status, m)) => {
			result(status, m.filter(|m| m != status.as_str()).map(|m| exec.scrub(&m)), false)
		}
		Err(Stop::Fail { message, permanent }) => {
			result(RunStatus::Failed, Some(exec.scrub(&message)), permanent)
		}
	};
	r.steps = steps;
	r.wrote = wrote;
	r
}

/// The `now` a run started at, as ISO text (for logs).
pub fn iso(ms: i64) -> String {
	format_datetime_ms(ms)
}

#[cfg(test)]
mod tests;
