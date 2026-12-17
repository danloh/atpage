//! The `app.atpage.automation` lexicon fixtures (`fixtures/`), checked by
//! both layers, plus engine rules.

use serde_json::{Value, json};

use super::*;

const VALID: [(&str, &str); 6] = [
	("automation.json", include_str!("../fixtures/valid/automation.json")),
	("automation.branch.json", include_str!("../fixtures/valid/automation.branch.json")),
	("automation.fork.json", include_str!("../fixtures/valid/automation.fork.json")),
	("automation.manual.json", include_str!("../fixtures/valid/automation.manual.json")),
	(
		"automation.notification.json",
		include_str!("../fixtures/valid/automation.notification.json"),
	),
	("automation.scheduleAt.json", include_str!("../fixtures/valid/automation.scheduleAt.json")),
];

const INVALID: [(&str, &str); 11] = [
	("anyPostsUngated", include_str!("../fixtures/invalid/automation.anyPostsUngated.json")),
	("deleteWithCreate", include_str!("../fixtures/invalid/automation.deleteWithCreate.json")),
	("duplicateStepId", include_str!("../fixtures/invalid/automation.duplicateStepId.json")),
	("noSteps", include_str!("../fixtures/invalid/automation.noSteps.json")),
	(
		"notificationBadReason",
		include_str!("../fixtures/invalid/automation.notificationBadReason.json"),
	),
	(
		"notificationNoReasons",
		include_str!("../fixtures/invalid/automation.notificationNoReasons.json"),
	),
	("scheduleTooOften", include_str!("../fixtures/invalid/automation.scheduleTooOften.json")),
	("stepWithoutId", include_str!("../fixtures/invalid/automation.stepWithoutId.json")),
	("threeOperations", include_str!("../fixtures/invalid/automation.threeOperations.json")),
	("writesSpendKind", include_str!("../fixtures/invalid/automation.writesSpendKind.json")),
	("wrongKey", include_str!("../fixtures/invalid/automation.wrongKey.json")),
];

const ALL: ValidateOptions = ValidateOptions { all_actors: true };

fn fixture(text: &str) -> (Value, Option<String>) {
	let f: Value = serde_json::from_str(text).unwrap();
	(f["record"].clone(), f.get("rkey").and_then(Value::as_str).map(str::to_string))
}

#[test]
fn valid_fixtures() {
	for (name, text) in VALID {
		let (record, rkey) = fixture(text);
		// This app has no hook client: a hook step is the only issue allowed.
		if let Err(e) = validate_record(&record, rkey.as_deref(), &ALL)
			&& e.iter().any(|i| !i.message.contains("hook steps are not supported"))
		{
			panic!("{name}: {e:?}");
		}
	}
}

#[test]
fn invalid_fixtures() {
	for (name, text) in INVALID {
		let (record, rkey) = fixture(text);
		assert!(
			validate_record(&record, rkey.as_deref(), &ALL).is_err(),
			"{name} should be refused"
		);
	}
}

#[test]
fn enabled_actors() {
	let (record, rkey) = fixture(VALID[0].1);
	let e = validate_record(&record, rkey.as_deref(), &ValidateOptions::default()).unwrap_err();
	assert!(e[0].message.contains("not available"), "{e:?}");
}

fn base(steps: Value) -> Value {
	json!({
		"name": "t",
		"trigger": {"$type": t::RECORD_TRIGGER, "collection": "app.bsky.feed.post", "operations": ["create"]},
		"steps": steps,
		"createdAt": "2026-12-01T00:00:00.000Z"
	})
}

fn issues(v: Value) -> Vec<String> {
	match validate_automation(&v, &ValidateOptions::default()) {
		Ok(_) => vec![],
		Err(e) => e.into_iter().map(|i| i.to_string()).collect(),
	}
}

#[test]
fn engine_rules() {
	assert!(
		issues(base(json!([{"$type": t::NOTIFY, "id": "n", "title": "{{event.record.text}}"}])))
			.is_empty()
	);
	let e = issues(base(json!([{"$type": t::NOTIFY, "id": "n", "title": "{{steps.x.y}}"}])));
	assert!(e[0].contains("no earlier step named 'x'"), "{e:?}");
	let e = issues(base(json!([{"$type": t::NOTIFY, "id": "n", "title": "{{secret:K}}"}])));
	assert!(e[0].contains("only allowed in request URLs"), "{e:?}");
	let e = issues(base(
		json!([{"$type": t::WEBHOOK, "id": "w", "url": "{{event.record.text}}/{{secret:K}}"}]),
	));
	assert!(e.iter().any(|m| m.contains("literal https://host/")), "{e:?}");
	assert!(
		issues(base(
			json!([{"$type": t::WEBHOOK, "id": "w", "url": "https://h.example/{{secret:K}}"}])
		))
		.is_empty()
	);
	let e = issues(base(
		json!([{"$type": t::CREATE_RECORD, "id": "c", "collection": "App.Atpage.PageItem", "record": {}}]),
	));
	assert!(e[0].contains("exact name"), "{e:?}");
	let e = issues(base(
		json!([{"$type": t::CREATE_RECORD, "id": "c", "collection": "app.bsky.actor.profile", "record": {}}]),
	));
	assert!(e[0].contains("cannot write"), "{e:?}");
	let e = issues(base(
		json!([{"$type": t::CONDITION, "id": "c", "assertions": [{"field": "event.x", "operator": "matches", "value": "(a+)+"}]}]),
	));
	assert!(e[0].contains("unsafe regular expression"), "{e:?}");
	let e = issues(base(json!([{"$type": "app.atpage.automation#teleport", "id": "x"}])));
	assert!(e[0].contains("unsupported step"), "{e:?}");
	let e = issues(base(json!([{"$type": t::HOOK, "id": "h", "hook": "x"}])));
	assert!(e[0].contains("not supported in this app"), "{e:?}");
	// Branches see what came before, not each other; both are visible after.
	let branchy = json!([
		{"$type": t::CONDITION, "id": "c", "assertions": [{"field": "event.did"}],
		 "then": [{"$type": t::SET_VARIABLE, "id": "a", "name": "a", "value": "1"}],
		 "else": [{"$type": t::NOTIFY, "id": "n", "title": "{{vars.a}}"}]},
		{"$type": t::NOTIFY, "id": "m", "title": "{{vars.a}}"}
	]);
	let e = issues(base(branchy));
	assert_eq!(e.len(), 1, "{e:?}");
	// Loop variables.
	let looped = json!([
		{"$type": t::SEARCH_RECORDS, "id": "s", "name": "found", "source": "repo", "repo": "{{self}}", "collection": "app.atpage.page"},
		{"$type": t::FOR_EACH, "id": "f", "path": "steps.found.items", "as": "p",
		 "steps": [{"$type": t::NOTIFY, "id": "n", "title": "{{p.value.title}} {{pIndex}}"}]}
	]);
	assert!(issues(base(looped)).is_empty());
	// Manual triggers have no event.
	let mut m = base(json!([{"$type": t::NOTIFY, "id": "n", "title": "{{event.uri}}"}]));
	m["trigger"] = json!({"$type": t::MANUAL_TRIGGER});
	assert!(issues(m)[0].contains("no event"));
}

#[test]
fn denied_collections_cover_profile_page_and_custom_apps() {
	for c in ["one.atpage.page", "One.Atpage.Page", "app.atpage.feedApp", "app.atpage.feedPrefs"] {
		assert!(is_denied_collection(c), "{c}");
	}
	assert!(!is_denied_collection("app.atpage.pageItem"));
}
