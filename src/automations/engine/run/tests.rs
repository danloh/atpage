use std::cell::RefCell;

use futures::executor::block_on;
use serde_json::{Value, json};

use super::*;
use crate::automations::engine::types::t;

#[derive(Default)]
struct Mock {
	created: RefCell<Vec<(String, String, Value)>>,
	notified: RefCell<Vec<NotifyRequest>>,
	hooks: RefCell<Vec<HttpRequest>>,
	/// Record keys that already exist.
	taken: RefCell<Vec<String>>,
	fail_notify: bool,
}

impl Effects for Mock {
	async fn get_record(&self, uri: &str) -> EffectResult<FoundRecord> {
		Ok(FoundRecord {
			uri: uri.into(),
			cid: "c1".into(),
			value: json!({"text": "liked post", "embed": {"external": {"uri": "https://l.example/x", "title": "L"}}}),
		})
	}
	async fn get_profile(&self, actor: &str) -> EffectResult<Value> {
		Ok(json!({"did": actor, "handle": "alice.test"}))
	}
	async fn search(&self, _req: &SearchRequest) -> EffectResult<Vec<FoundRecord>> {
		Ok(vec![
			FoundRecord {
				uri: "at://did:plc:me/app.atpage.page/1".into(),
				cid: "a".into(),
				value: json!({"title": "Other"}),
			},
			FoundRecord {
				uri: "at://did:plc:me/app.atpage.page/2".into(),
				cid: "b".into(),
				value: json!({"title": "Today I learned"}),
			},
		])
	}
	async fn fetch_url(&self, req: &HttpRequest, _f: &str) -> EffectResult<HttpResponse> {
		self.hooks.borrow_mut().push(req.clone());
		Ok(HttpResponse { status: 200, body: json!([{"date": "2026-12-02", "name": "Day"}]) })
	}
	async fn create_record(
		&self,
		collection: &str,
		rkey: &str,
		record: &Map<String, Value>,
	) -> EffectResult<StrongRef> {
		let uri = format!("at://did:plc:me/{collection}/{rkey}");
		if self.taken.borrow().contains(&rkey.to_string()) {
			return Err(EffectError::Duplicate { uri, existing: None });
		}
		self.created.borrow_mut().push((
			collection.into(),
			rkey.into(),
			Value::Object(record.clone()),
		));
		Ok(StrongRef { uri, cid: "new".into() })
	}
	async fn update_record(
		&self,
		uri: &str,
		_p: &Map<String, Value>,
		_s: bool,
	) -> EffectResult<StrongRef> {
		Ok(StrongRef { uri: uri.into(), cid: "u".into() })
	}
	async fn delete_record(&self, _uri: &str) -> EffectResult<()> {
		Ok(())
	}
	async fn post(&self, req: &PostRequest) -> EffectResult<StrongRef> {
		self.create_record("app.bsky.feed.post", &req.rkey, &Map::new()).await
	}
	async fn webhook(&self, req: &HttpRequest, _k: &str) -> EffectResult<HttpResponse> {
		self.hooks.borrow_mut().push(req.clone());
		Ok(HttpResponse { status: 204, body: Value::Null })
	}
	async fn notify(&self, req: &NotifyRequest) -> EffectResult<()> {
		if self.fail_notify {
			return Err(EffectError::transient("offline"));
		}
		self.notified.borrow_mut().push(req.clone());
		Ok(())
	}
}

fn automation(trigger: Value, steps: Value) -> Automation {
	let v = json!({"name": "t", "trigger": trigger, "steps": steps, "createdAt": "2026-12-01T00:00:00.000Z"});
	crate::automations::engine::validate::validate_automation(&v, &Default::default())
		.unwrap_or_else(|e| panic!("{e:?}"))
}

fn post_event(text: &str) -> SourceEvent {
	SourceEvent {
		did: "did:plc:me".into(),
		collection: "app.bsky.feed.post".into(),
		rkey: "3post".into(),
		uri: "at://did:plc:me/app.bsky.feed.post/3post".into(),
		cid: Some("cidp".into()),
		operation: "create".into(),
		record: Some(json!({"text": text})),
		time_us: 1_764_633_600_000_000,
		reason: None,
		reason_subject: None,
	}
}

const URI: &str = "at://did:plc:me/app.atpage.automation/3auto";
const MINE: &str = r#"{"$type": "app.atpage.automation#recordTrigger", "collection": "app.bsky.feed.post", "operations": ["create"]}"#;

fn run<'a>(
	a: &'a Automation,
	m: &'a Mock,
	event: Option<SourceEvent>,
	f: impl FnOnce(&mut RunInput<'a, Mock>),
) -> RunResult {
	let source = RunSource { key: "k@c".into(), time_us: 1_764_633_600_000_000, event };
	let mut input = RunInput::new(a, URI, "did:plc:me", m, source);
	input.now_ms = 1_764_633_600_000;
	input.run_id = "r1";
	f(&mut input);
	block_on(run_automation(&input))
}

#[test]
fn til_to_page() {
	let a = automation(
		serde_json::from_str(MINE).unwrap(),
		json!([
			{"$type": t::CONDITION, "id": "isTil", "assertions": [
				{"field": "event.record.text", "operator": "matches", "value": "(^|\\s)#til\\b"},
				{"field": "event.record.reply", "operator": "notExists"}]},
			{"$type": t::SET_VARIABLE, "id": "pageTitle", "name": "pageTitle", "value": "Today I learned"},
			{"$type": t::SEARCH_RECORDS, "id": "pages", "name": "pages", "source": "repo", "repo": "{{self}}",
			 "collection": "app.atpage.page", "where": [{"field": "value.title", "operator": "eq", "value": "{{vars.pageTitle}}"}], "limit": 25},
			{"$type": t::CONDITION, "id": "hasPage", "assertions": [{"field": "steps.pages.items.0.uri", "operator": "exists"}]},
			{"$type": t::CREATE_RECORD, "id": "collect", "collection": "app.atpage.pageItem", "record": {
				"page": "{{steps.pages.items.0.uri}}",
				"subject": {"$type": "app.atpage.pageItem#recordSubject", "ref": {"uri": "{{event.uri}}", "cid": "{{event.cid}}"}}}}
		]),
	);
	let m = Mock::default();
	let r = run(&a, &m, Some(post_event("learned #til today")), |_| {});
	assert_eq!(r.status, RunStatus::Ok, "{r:?}");
	let created = m.created.borrow();
	assert_eq!(created.len(), 1);
	assert_eq!(created[0].2["page"], "at://did:plc:me/app.atpage.page/2");
	assert_eq!(created[0].2["$type"], "app.atpage.pageItem");
	assert_eq!(created[0].2["subject"]["ref"]["cid"], "cidp");

	// Not a #til post: gated, nothing written.
	let m = Mock::default();
	let r = run(&a, &m, Some(post_event("#tilde")), |_| {});
	assert_eq!(r.status, RunStatus::Gated);
	assert!(m.created.borrow().is_empty());

	// Dry run: logged, not written.
	let m = Mock::default();
	let r = run(&a, &m, Some(post_event("#til")), |i| i.dry_run = true);
	assert_eq!(r.status, RunStatus::Ok);
	assert!(m.created.borrow().is_empty());
	assert_eq!(r.steps.last().unwrap().status, StepStatus::DryRun);
	assert_eq!(r.wrote.len(), 1);
}

#[test]
fn duplicates_and_resume() {
	let a = automation(
		serde_json::from_str(MINE).unwrap(),
		json!([
			{"$type": t::CREATE_RECORD, "id": "like", "collection": "app.bsky.feed.like",
			 "record": {"subject": {"uri": "{{event.uri}}", "cid": "{{event.cid}}"}}},
			{"$type": t::NOTIFY, "id": "n", "title": "liked"}
		]),
	);
	let m = Mock::default();
	let first = run(&a, &m, Some(post_event("x")), |_| {});
	assert_eq!(first.status, RunStatus::Ok);
	let rkey = m.created.borrow()[0].1.clone();
	// Same source, same key: a second device's run ends as duplicate before notifying.
	let m2 = Mock { taken: RefCell::new(vec![rkey.clone()]), ..Default::default() };
	let r = run(&a, &m2, Some(post_event("x")), |_| {});
	assert_eq!(r.status, RunStatus::Duplicate);
	assert!(m2.notified.borrow().is_empty());
	// A retry of this device's own attempt goes on past the write.
	let m3 = Mock { taken: RefCell::new(vec![rkey]), ..Default::default() };
	let r = run(&a, &m3, Some(post_event("x")), |i| i.resume = true);
	assert_eq!(r.status, RunStatus::Ok);
	assert_eq!(m3.notified.borrow().len(), 1);
}

#[test]
fn failures() {
	let a = automation(
		serde_json::from_str(MINE).unwrap(),
		json!([{"$type": t::NOTIFY, "id": "n", "title": "{{event.record.text}}"}]),
	);
	let m = Mock { fail_notify: true, ..Default::default() };
	let r = run(&a, &m, Some(post_event("x")), |_| {});
	assert_eq!(r.status, RunStatus::Failed);
	assert!(!r.permanent);
	assert_eq!(r.steps[0].status, StepStatus::Failed);

	let a = automation(
		serde_json::from_str(MINE).unwrap(),
		json!([{"$type": t::UPDATE_RECORD, "id": "u", "uri": "at://did:plc:other/app.bsky.feed.post/1", "patch": {}}]),
	);
	let r = run(&a, &Mock::default(), Some(post_event("x")), |_| {});
	assert_eq!(r.status, RunStatus::Failed);
	assert!(r.permanent);
}

#[test]
fn limits() {
	let a = automation(
		serde_json::from_str(MINE).unwrap(),
		json!([{"$type": t::CREATE_RECORD, "id": "c", "collection": "app.bsky.feed.like", "record": {"x": 1}}]),
	);
	let deny = || Some("more than 10 writes in 1 min".to_string());
	let r = run(&a, &Mock::default(), Some(post_event("x")), |i| i.before_write = Some(&deny));
	assert_eq!(r.status, RunStatus::Limited);
	assert_eq!(r.error.as_deref(), Some("more than 10 writes in 1 min"));
}

#[test]
fn secrets() {
	let a = automation(
		serde_json::from_str(MINE).unwrap(),
		json!([
			{"$type": t::WEBHOOK, "id": "w", "name": "w", "url": "https://hook.example/x/{{secret:TOKEN}}",
			 "headers": [{"name": "Authorization", "value": "Bearer {{secret:TOKEN}}"}]},
			{"$type": t::CREATE_RECORD, "id": "c", "collection": "app.bsky.feed.like", "record": {"note": "{{steps.w.body}}"}}
		]),
	);
	let lookup = |name: &str, host: &str| {
		if name == "TOKEN" && host == "hook.example" {
			SecretLookup::Found("s3cr3t-value".into())
		} else {
			SecretLookup::HostDenied
		}
	};
	let m = Mock::default();
	let r = run(&a, &m, Some(post_event("x")), |i| i.secret_for_host = Some(&lookup));
	assert_eq!(r.status, RunStatus::Ok, "{r:?}");
	let sent = &m.hooks.borrow()[0];
	assert_eq!(sent.url, "https://hook.example/x/s3cr3t-value");
	assert_eq!(sent.headers["authorization"], "Bearer s3cr3t-value");
	let log = serde_json::to_string(&r.steps).unwrap();
	assert!(!log.contains("s3cr3t-value"), "{log}");

	// A secret echoed into a public record is refused.
	let echo = automation(
		serde_json::from_str(MINE).unwrap(),
		json!([
			{"$type": t::WEBHOOK, "id": "w", "url": "https://hook.example/{{secret:TOKEN}}"},
			{"$type": t::CREATE_RECORD, "id": "c", "collection": "app.bsky.feed.like", "record": {"note": "x{{event.record.text}}"}}
		]),
	);
	let r = run(&echo, &Mock::default(), Some(post_event("s3cr3t-value")), |i| {
		i.secret_for_host = Some(&lookup)
	});
	assert_eq!(r.status, RunStatus::Failed);
	assert!(r.permanent);
	assert!(!r.error.unwrap().contains("s3cr3t"));
}

#[test]
fn loops_and_schedule() {
	let a = automation(
		json!({"$type": t::SCHEDULE_TRIGGER, "everyMinutes": 1440, "timeOfDay": "09:00"}),
		json!([
			{"$type": t::FETCH_URL, "id": "h", "name": "holidays", "url": "https://date.example/{{today}}"},
			{"$type": t::CONDITION, "id": "isToday", "assertions": [{"field": "steps.holidays.body.0.date", "operator": "eq", "value": "{{today}}"}]},
			{"$type": t::FOR_EACH, "id": "each", "path": "steps.holidays.body", "as": "day",
			 "steps": [{"$type": t::POST, "id": "p", "text": "Today is {{day.name}} ({{dayIndex}})"}]}
		]),
	);
	let nine = crate::core::time::parse_datetime_ms("2026-12-02T09:30:00Z").unwrap();
	let m = Mock::default();
	let r = run(&a, &m, None, |i| i.now_ms = nine);
	assert_eq!(r.status, RunStatus::Ok, "{r:?}");
	assert_eq!(m.hooks.borrow()[0].url, "https://date.example/2026-12-02");
	assert_eq!(
		r.steps.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
		["h", "isToday", "each", "p[0]"]
	);
	assert_eq!(m.created.borrow()[0].0, "app.bsky.feed.post");
	// Dry run sends no fetch at all.
	let m = Mock::default();
	let r = run(&a, &m, None, |i| {
		i.now_ms = nine;
		i.dry_run = true
	});
	assert!(m.hooks.borrow().is_empty());
	assert_eq!(r.status, RunStatus::Gated);
}
