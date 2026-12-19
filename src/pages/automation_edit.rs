//! `/automation-edit` (`?uri=` to edit, `?template=` to start from a
//! template): the trigger form, the steps editor (add, reorder, nest), Edit as
//! JSON, live validation, secrets on this device, and Test in dry run. A new
//! automation can start from someone's published one ("Import an
//! automation", `automations::import`).
//!
//! The draft is the record JSON itself; the form edits it in place. Inputs
//! read the draft once when drawn and are redrawn only when its shape changes
//! (steps added, moved or removed, the trigger type changed, JSON applied).

use std::collections::BTreeSet;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{Map, Value, json};

use crate::automations::describe::{
	permissions, plaintext_secrets, secret_hosts, summary, trigger_text,
};
use crate::automations::engine::conditions::OPERATORS;
use crate::automations::engine::run::RunResult;
use crate::automations::engine::time::device_time_zone;
use crate::automations::engine::types::{KNOWN_NOTIFICATION_REASONS, short, t};
use crate::automations::engine::validate::{ValidateOptions, validate_automation};
use crate::automations::import::{ImportCandidate, automations_from_input, import_draft};
use crate::automations::records::{create_automation, get_automation, prepare, update_automation};
use crate::automations::state::store;
use crate::automations::templates::template;
use crate::automations::{automation_path, runner, test_run};
use crate::pages::automation_ui::{StepLogs, permissions_view, status_badge};
use crate::pages::nav::Nav;
use crate::resources::auth::{current_session, use_auth};
use crate::xrpc::{identity, repo, split_at_uri};

/// The red `*` after a required field's label.
fn required_mark() -> impl IntoView {
	view! {
		" "
		<span class="text-error">"*"</span>
	}
}

#[derive(Clone, Copy)]
struct Ed {
	draft: RwSignal<Value>,
	/// Bumped when the draft's shape changes (inputs are redrawn).
	shape: RwSignal<u64>,
}

impl Ed {
	fn reshape(&self) {
		self.shape.update(|v| *v += 1);
	}

	fn read(&self, ptr: &str) -> Value {
		self.draft.with_untracked(|d| d.pointer(ptr).cloned().unwrap_or(Value::Null))
	}

	fn read_str(&self, ptr: &str) -> String {
		match self.read(ptr) {
			Value::String(s) => s,
			Value::Null => String::new(),
			other => other.to_string(),
		}
	}

	/// Sets (or with `None` removes) `key` of the object at `obj`.
	fn set(&self, obj: &str, key: &str, v: Option<Value>) {
		self.draft.update(|d| {
			if let Some(o) = d.pointer_mut(obj).and_then(Value::as_object_mut) {
				match v {
					Some(v) => {
						o.insert(key.to_string(), v);
					}
					None => {
						o.remove(key);
					}
				}
			}
		});
	}

	fn array_len(&self, ptr: &str) -> usize {
		self.draft
			.with_untracked(|d| d.pointer(ptr).and_then(Value::as_array).map(Vec::len).unwrap_or(0))
	}

	/// Changes the array at `obj/key` (created if missing) and redraws.
	fn edit_array(&self, obj: &str, key: &str, f: impl FnOnce(&mut Vec<Value>)) {
		self.draft.update(|d| {
			if let Some(o) = d.pointer_mut(obj).and_then(Value::as_object_mut) {
				let a = o.entry(key.to_string()).or_insert_with(|| json!([]));
				if !a.is_array() {
					*a = json!([]);
				}
				if let Some(a) = a.as_array_mut() {
					f(a);
				}
				if o.get(key).and_then(Value::as_array).is_some_and(Vec::is_empty) && key != "steps"
				{
					o.remove(key);
				}
			}
		});
		self.reshape();
	}
}

// ---- Steps: fields per type ----

#[derive(Clone, Copy, PartialEq)]
enum Kind {
	Text,
	Area,
	Num,
	Bool,
	Select(&'static [&'static str]),
	Json,
	Langs,
	Headers,
	Assertions,
	Steps,
}

#[derive(Clone, Copy)]
struct F {
	key: &'static str,
	label: &'static str,
	kind: Kind,
	required: bool,
}

const fn f(key: &'static str, label: &'static str, kind: Kind, required: bool) -> F {
	F { key, label, kind, required }
}

const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE"];

fn fields(type_name: &str) -> Vec<F> {
	use Kind::*;
	match type_name {
		t::CONDITION => vec![
			f("match", "Match", Select(&["all", "any"]), false),
			f("assertions", "Checks", Assertions, true),
			f("then", "Then", Steps, false),
			f("else", "Otherwise", Steps, false),
		],
		t::GET_RECORD => vec![f("name", "Name", Text, true), f("uri", "Record AT-URI", Text, true)],
		t::GET_PROFILE => {
			vec![f("name", "Name", Text, true), f("actor", "Account (handle or DID)", Text, true)]
		}
		t::SEARCH_RECORDS => vec![
			f("name", "Name", Text, true),
			// `backlinks` needs a backlink index this app does not have.
			f("source", "Source", Select(&["repo", "posts"]), true),
			f("repo", "Repo (DID)", Text, false),
			f("collection", "Collection", Text, false),
			f("query", "Query (posts)", Text, false),
			f("where", "Where", Assertions, false),
			f("limit", "Limit", Num, false),
		],
		t::FETCH_URL => vec![
			f("name", "Name", Text, true),
			f("url", "URL (https)", Text, true),
			f("method", "Method", Select(METHODS), false),
			f("headers", "Headers", Headers, false),
			f("body", "Body", Area, false),
			f("responseFormat", "Response", Select(&["json", "text", "linkMeta"]), false),
		],
		t::SET_VARIABLE => vec![
			f("name", "Name", Text, true),
			f("value", "Value", Area, true),
			f("preserveOnDuplicate", "Keep when copied", Bool, false),
		],
		t::FOR_EACH => vec![
			f("path", "List (a path, e.g. steps.found.items)", Text, true),
			f("as", "Item name", Text, false),
			f("maxItems", "At most", Num, false),
			f("steps", "Steps", Steps, true),
		],
		t::CREATE_RECORD => vec![
			f("name", "Name", Text, false),
			f("collection", "Collection", Text, true),
			f("record", "Record (JSON)", Json, true),
		],
		t::UPDATE_RECORD => vec![
			f("name", "Name", Text, false),
			f("uri", "Record AT-URI", Text, true),
			f("patch", "Patch (JSON)", Json, true),
			f("swap", "Only if unchanged", Bool, false),
		],
		t::DELETE_RECORD => vec![f("uri", "Record AT-URI", Text, true)],
		t::POST => vec![
			f("name", "Name", Text, false),
			f("text", "Text", Area, true),
			f("langs", "Languages (comma separated)", Langs, false),
			f("replyTo", "Reply to (post AT-URI)", Text, false),
			f("quote", "Quote (post AT-URI)", Text, false),
			f("embedLink", "Link card (URL)", Text, false),
		],
		t::WEBHOOK => vec![
			f("name", "Name", Text, false),
			f("url", "URL (https)", Text, true),
			f("method", "Method", Select(METHODS), false),
			f("headers", "Headers", Headers, false),
			f("body", "Body", Area, false),
			f("bodyFormat", "Body format", Select(&["json", "text"]), false),
		],
		t::NOTIFY => vec![
			f("title", "Title", Text, true),
			f("body", "Body", Area, false),
			f("link", "Link (post, page or https URL)", Text, false),
		],
		t::STOP => vec![f("reason", "Reason", Text, false)],
		_ => vec![],
	}
}

/// The step types the editor adds (no `#hook`).
/// The steps the "+ Add a step" picker offers, by what they do.
const ADDABLE: [(&str, &[&str]); 5] = [
	("Check and control", &[t::CONDITION, t::FOR_EACH, t::SET_VARIABLE, t::STOP]),
	("Read", &[t::GET_RECORD, t::GET_PROFILE, t::SEARCH_RECORDS, t::FETCH_URL]),
	("Write to your repo", &[t::CREATE_RECORD, t::UPDATE_RECORD, t::DELETE_RECORD]),
	("Publish", &[t::POST]),
	("Send and notify", &[t::WEBHOOK, t::NOTIFY]),
];

fn used_ids(v: &Value, out: &mut BTreeSet<String>) {
	match v {
		Value::Object(o) => {
			if o.get("$type").and_then(Value::as_str).is_some_and(|t| t.contains("#"))
				&& let Some(id) = o.get("id").and_then(Value::as_str)
			{
				out.insert(id.to_string());
			}
			o.values().for_each(|x| used_ids(x, out));
		}
		Value::Array(a) => a.iter().for_each(|x| used_ids(x, out)),
		_ => {}
	}
}

fn new_step(type_name: &str, draft: &Value) -> Value {
	let mut ids = BTreeSet::new();
	used_ids(draft, &mut ids);
	let base = short(type_name);
	let id = (1..).map(|n| format!("{base}{n}")).find(|c| !ids.contains(c)).unwrap_or_default();
	let mut o = Map::new();
	o.insert("$type".into(), json!(type_name));
	o.insert("id".into(), json!(id));
	for fl in fields(type_name).into_iter().filter(|x| x.required) {
		let v = match fl.kind {
			Kind::Assertions => {
				json!([{ "field": "event.record.text", "operator": "contains", "value": "" }])
			}
			Kind::Steps => json!([]),
			Kind::Json => json!({}),
			Kind::Select(opts) => json!(opts[0]),
			_ if fl.key == "name" => json!(id),
			_ => json!(""),
		};
		o.insert(fl.key.into(), v);
	}
	Value::Object(o)
}

const INPUT: &str = "input input-sm input-bordered w-full";
const AREA: &str = "textarea textarea-bordered textarea-sm w-full font-mono";

fn field_view(ed: Ed, obj: String, fl: F, depth: usize) -> AnyView {
	let ptr = format!("{obj}/{}", fl.key);
	let label = view! {
		<span class="text-xs">
			<span class="opacity-70">{fl.label}</span>
			{fl.required.then(required_mark)}
		</span>
	};
	let required = fl.required;
	match fl.kind {
		Kind::Text | Kind::Area => {
			let init = ed.read_str(&ptr);
			let (o, key) = (obj.clone(), fl.key);
			let on_input = move |ev: leptos::ev::Event| {
				let v = event_target_value(&ev);
				ed.set(&o, key, if v.is_empty() && !required { None } else { Some(json!(v)) });
			};
			let input = if fl.kind == Kind::Text {
				view! { <input class=INPUT prop:value=init on:input=on_input /> }.into_any()
			} else {
				view! { <textarea class=AREA rows="3" prop:value=init on:input=on_input /> }
					.into_any()
			};
			view! { <label class="block">{label}{input}</label> }.into_any()
		}
		Kind::Num => {
			let init = ed.read_str(&ptr);
			let (o, key) = (obj.clone(), fl.key);
			view! {
				<label class="block">
					{label}
					<input
						type="number"
						class=INPUT
						prop:value=init
						on:input=move |ev| {
							let v = event_target_value(&ev);
							ed.set(&o, key, v.trim().parse::<i64>().ok().map(|n| json!(n)));
						}
					/>
				</label>
			}
			.into_any()
		}
		Kind::Bool => {
			let init = ed.read(&ptr) == json!(true);
			let (o, key) = (obj.clone(), fl.key);
			view! {
				<label class="flex items-center gap-2 text-sm">
					<input
						type="checkbox"
						class="checkbox checkbox-sm"
						prop:checked=init
						on:change=move |ev| {
							ed.set(&o, key, event_target_checked(&ev).then_some(json!(true)))
						}
					/>
					{fl.label}
				</label>
			}
			.into_any()
		}
		Kind::Select(opts) => {
			let init = ed.read_str(&ptr);
			let (o, key) = (obj.clone(), fl.key);
			view! {
				<label class="block">
					{label}
					<select
						class="select select-sm select-bordered w-full"
						on:change=move |ev| {
							let v = event_target_value(&ev);
							ed.set(&o, key, if v.is_empty() { None } else { Some(json!(v)) });
						}
					>
						{(!required)
							.then(|| {
								view! {
									<option value="" selected=init.is_empty()>
										"(default)"
									</option>
								}
							})}
						{opts
							.iter()
							.map(|x| {
								view! {
									<option value=*x selected=init == *x>
										{*x}
									</option>
								}
							})
							.collect_view()}
					</select>
				</label>
			}
			.into_any()
		}
		Kind::Json => {
			let init = serde_json::to_string_pretty(&ed.read(&ptr)).unwrap_or_default();
			let bad = RwSignal::new(false);
			let (o, key) = (obj.clone(), fl.key);
			view! {
				<label class="block">
					{label}
					<textarea
						class=AREA
						class:textarea-error=move || bad.get()
						rows="5"
						prop:value=init
						on:input=move |ev| {
							match serde_json::from_str::<Value>(&event_target_value(&ev)) {
								Ok(v) => {
									bad.set(false);
									ed.set(&o, key, Some(v));
								}
								Err(_) => bad.set(true),
							}
						}
					/> <Show when=move || bad.get()>
						<span class="text-xs text-error">"Not valid JSON (not applied)."</span>
					</Show>
				</label>
			}
			.into_any()
		}
		Kind::Langs => {
			let init = ed
				.read(&ptr)
				.as_array()
				.map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
				.unwrap_or_default();
			let (o, key) = (obj.clone(), fl.key);
			view! {
				<label class="block">
					{label}
					<input
						class=INPUT
						prop:value=init
						on:input=move |ev| {
							let list: Vec<String> = event_target_value(&ev)
								.split(',')
								.map(|s| s.trim().to_string())
								.filter(|s| !s.is_empty())
								.collect();
							ed.set(&o, key, (!list.is_empty()).then(|| json!(list)));
						}
					/>
				</label>
			}
			.into_any()
		}
		Kind::Headers => {
			rows_view(ed, obj, fl, &[("name", "Header", None), ("value", "Value", None)], None)
		}
		Kind::Assertions => rows_view(
			ed,
			obj,
			fl,
			&[
				("field", "Field", None),
				("operator", "Operator", Some(&OPERATORS)),
				("value", "Value", None),
			],
			Some("caseSensitive"),
		),
		Kind::Steps => view! {
			<div class="border-l-2 border-base-300 pl-2 space-y-2">
				<span class="text-xs opacity-70">{fl.label}</span>
				{step_list(ed, obj, fl.key, depth + 1)}
			</div>
		}
		.into_any(),
	}
}

/// A list of small objects (headers, checks), one row each.
fn rows_view(
	ed: Ed,
	obj: String,
	fl: F,
	cols: &'static [(&'static str, &'static str, Option<&'static [&'static str]>)],
	flag: Option<&'static str>,
) -> AnyView {
	let ptr = format!("{obj}/{}", fl.key);
	let n = ed.array_len(&ptr);
	let rows = (0..n)
		.map(|i| {
			let row = format!("{ptr}/{i}");
			let cells = cols
				.iter()
				.map(|(key, label, opts)| {
					let init = ed.read_str(&format!("{row}/{key}"));
					let r = row.clone();
					let key = *key;
					match opts {
						None => view! {
							<input
								class="input input-xs input-bordered flex-1 min-w-24"
								placeholder=*label
								prop:value=init
								on:input=move |ev| {
									ed.set(&r, key, Some(json!(event_target_value(&ev))))
								}
							/>
						}
						.into_any(),
						Some(opts) => view! {
							<select
								class="select select-xs select-bordered"
								on:change=move |ev| {
									ed.set(&r, key, Some(json!(event_target_value(&ev))))
								}
							>
								{opts
									.iter()
									.map(|x| {
										view! {
											<option value=*x selected=init == *x>
												{*x}
											</option>
										}
									})
									.collect_view()}
							</select>
						}
						.into_any(),
					}
				})
				.collect_view();
			let flag_view = flag.map(|fk| {
				let init = ed.read(&format!("{row}/{fk}")) == json!(true);
				let r = row.clone();
				view! {
					<label class="text-xs flex items-center gap-1" title="Case sensitive">
						<input
							type="checkbox"
							class="checkbox checkbox-xs"
							prop:checked=init
							on:change=move |ev| {
								ed.set(&r, fk, event_target_checked(&ev).then_some(json!(true)))
							}
						/>
						"Aa"
					</label>
				}
			});
			let (o, key) = (obj.clone(), fl.key);
			view! {
				<div class="flex flex-wrap gap-1 items-center">
					{cells} {flag_view}
					<button
						class="btn btn-xs btn-ghost"
						on:click=move |_| {
							ed.edit_array(
								&o,
								key,
								|a| {
									if i < a.len() {
										a.remove(i);
									}
								},
							)
						}
					>
						"✕"
					</button>
				</div>
			}
		})
		.collect_view();
	let (o, key) = (obj.clone(), fl.key);
	let blank: Value = Value::Object(
		cols.iter()
			.map(|(k, _, opts)| (k.to_string(), json!(opts.map(|o| o[0]).unwrap_or(""))))
			.collect(),
	);
	view! {
		<div class="space-y-1">
			<span class="text-xs">
				<span class="opacity-70">{fl.label}</span>
				{fl.required.then(required_mark)}
			</span>
			{rows}
			<button
				class="btn btn-xs"
				on:click=move |_| ed.edit_array(&o, key, |a| a.push(blank.clone()))
			>
				"+ Add"
			</button>
		</div>
	}
	.into_any()
}

fn step_card(
	ed: Ed,
	list_obj: String,
	list_key: &'static str,
	i: usize,
	n: usize,
	depth: usize,
) -> AnyView {
	let ptr = format!("{list_obj}/{list_key}/{i}");
	let type_name = ed.read_str(&format!("{ptr}/$type"));
	let id = ed.read_str(&format!("{ptr}/id"));
	let fl = fields(&type_name);
	let unsupported = type_name == t::HOOK;
	let last = i + 1 >= n;
	let (o1, o2, o3) = (list_obj.clone(), list_obj.clone(), list_obj.clone());
	let id_ptr = ptr.clone();
	let comment_init = ed.read_str(&format!("{ptr}/comment"));
	let cptr = ptr.clone();
	view! {
		<div class="card bg-base-100 border border-base-300 p-2 space-y-2">
			<div class="flex items-center gap-1">
				<span class="badge badge-sm">{short(&type_name).to_string()}</span>
				<input
					class="input input-xs input-bordered w-32 font-mono"
					title="Step id"
					prop:value=id
					on:input=move |ev| ed.set(&id_ptr, "id", Some(json!(event_target_value(&ev))))
				/>
				<span class="flex-1" />
				<button
					class="btn btn-xs btn-ghost"
					disabled=i == 0
					on:click=move |_| ed.edit_array(&o1, list_key, |a| a.swap(i, i - 1))
				>
					"↑"
				</button>
				<button
					class="btn btn-xs btn-ghost"
					disabled=last
					on:click=move |_| ed.edit_array(&o2, list_key, |a| a.swap(i, i + 1))
				>
					"↓"
				</button>
				<button
					class="btn btn-xs btn-ghost"
					title="Remove"
					on:click=move |_| {
						ed.edit_array(
							&o3,
							list_key,
							|a| {
								a.remove(i);
							},
						)
					}
				>
					"✕"
				</button>
			</div>
			{unsupported
				.then(|| {
					view! {
						<p class="text-sm text-warning">
							"Hook steps are not supported in this app; edit as JSON."
						</p>
					}
				})}
			{fl.into_iter().map(|x| field_view(ed, ptr.clone(), x, depth)).collect_view()}
			<input
				class="input input-xs input-bordered w-full"
				placeholder="Comment"
				prop:value=comment_init
				on:input=move |ev| {
					let v = event_target_value(&ev);
					ed.set(&cptr, "comment", (!v.is_empty()).then(|| json!(v)));
				}
			/>
		</div>
	}
	.into_any()
}

fn step_list(ed: Ed, obj: String, key: &'static str, depth: usize) -> AnyView {
	let list_ptr = format!("{obj}/{key}");
	let o = obj.clone();
	view! {
		<div class="space-y-2">
			{
				let obj = obj.clone();
				move || {
					ed.shape.track();
					let n = ed.array_len(&list_ptr);
					(0..n).map(|i| step_card(ed, obj.clone(), key, i, n, depth)).collect_view()
				}
			}
			<select
				class="select select-xs select-bordered"
				prop:value=""
				on:change=move |ev| {
					let ty = event_target_value(&ev);
					if ty.is_empty() {
						return;
					}
					event_target::<web_sys::HtmlSelectElement>(&ev).set_value("");
					let step = ed.draft.with_untracked(|d| new_step(&ty, d));
					ed.edit_array(&o, key, |a| a.push(step));
				}
			>
				<option value="" selected=true>
					{if depth > 1 { "+ Add a step here…" } else { "+ Add a step…" }}
				</option>
				{ADDABLE
					.iter()
					.map(|(group, types)| {
						view! {
							<optgroup label=*group>
								{types
									.iter()
									.map(|ty| view! { <option value=*ty>{short(ty)}</option> })
									.collect_view()}
							</optgroup>
						}
					})
					.collect_view()}
			</select>
		</div>
	}
	.into_any()
}

// ---- Trigger ----

fn new_trigger(ty: &str) -> Value {
	match ty {
		t::RECORD_TRIGGER => {
			json!({ "$type": ty, "collection": "app.bsky.feed.post", "operations": ["create"], "actors": "self" })
		}
		t::SCHEDULE_TRIGGER => {
			json!({ "$type": ty, "everyMinutes": 1440, "timeOfDay": "09:00", "timeZone": device_time_zone() })
		}
		t::NOTIFICATION_TRIGGER => json!({ "$type": ty, "reasons": ["reply", "mention"] }),
		_ => json!({ "$type": t::MANUAL_TRIGGER }),
	}
}

/// The DIDs of the accounts in `text`, in order. Entries may be split by new
/// lines, commas, semicolons or spaces: none can appear in a handle or a DID.
async fn resolve_dids(text: &str) -> Result<Vec<String>, String> {
	let mut out = Vec::new();
	let entries = text.split(|c: char| c == ',' || c == ';' || c.is_whitespace());
	for line in entries.map(|l| l.trim_start_matches('@')).filter(|l| !l.is_empty()) {
		out.push(identity::resolve_actor(line).await.map_err(|e| format!("{line}: {e}"))?);
	}
	crate::helper::utils::dedup_stable(&mut out);
	Ok(out)
}

fn trigger_view(
	ed: Ed,
	did_text: StoredValue<String>,
	error: RwSignal<Option<String>>,
) -> impl IntoView {
	move || {
		ed.shape.track();
		let ty = ed.read_str("/trigger/$type");
		let choose = move |ev: leptos::ev::Event| {
			let v = event_target_value(&ev);
			ed.draft.update(|d| d["trigger"] = new_trigger(&v));
			ed.reshape();
		};
		let options = [
			(t::RECORD_TRIGGER, "When a record is created, updated or deleted"),
			(t::NOTIFICATION_TRIGGER, "When I get a notification"),
			(t::SCHEDULE_TRIGGER, "On a schedule"),
			(t::MANUAL_TRIGGER, "Only when I run it"),
		];
		let select = view! {
			<select class="select select-sm select-bordered w-full" on:change=choose>
				{options
					.iter()
					.map(|(v, l)| {
						view! {
							<option value=*v selected=ty == *v>
								{*l}
							</option>
						}
					})
					.collect_view()}
			</select>
		};
		let form = match ty.as_str() {
			t::RECORD_TRIGGER => {
				let ops = ed.read("/trigger/operations");
				let has = |o: &str| ops.as_array().is_some_and(|a| a.iter().any(|x| x == o));
				let op_box = move |o: &'static str| {
					view! {
						<label class="flex items-center gap-1 text-sm">
							<input
								type="checkbox"
								class="checkbox checkbox-sm"
								prop:checked=has(o)
								on:change=move |ev| {
									let on = event_target_checked(&ev);
									ed.draft
										.update(|d| {
											let mut list: Vec<String> = d["trigger"]["operations"]
												.as_array()
												.map(|a| {
													a.iter()
														.filter_map(|x| x.as_str().map(str::to_string))
														.collect()
												})
												.unwrap_or_default();
											list.retain(|x| x != o);
											if on {
												list.push(o.to_string());
											}
											list.sort_by_key(|x| {
												["create", "update", "delete"].iter().position(|y| y == x)
											});
											d["trigger"]["operations"] = json!(list);
										});
								}
							/>
							{o}
						</label>
					}
				};
				let actors = ed.read_str("/trigger/actors");
				let dids = ed.read("/trigger/dids").as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")).unwrap_or_default();
				// What the box holds until it is resolved (not tracked: this
				// view only re-renders on reshape).
				did_text.set_value(dids.clone());
				let resolve = move |_| {
					let text = did_text.get_value();
					spawn_local(async move {
						match resolve_dids(&text).await {
							Ok(out) => {
								let _ = ed.draft.try_update(|d| d["trigger"]["dids"] = json!(out));
								let _ = error.try_set(None);
								ed.reshape();
							}
							Err(e) => {
								let _ = error.try_set(Some(e));
							}
						}
					});
				};
				view! {
					<label class="block">
						<span class="flex items-center gap-2 text-xs">
							<span>
								<span class="opacity-70">"Collection"</span>
								{required_mark()}
							</span>
							{move || {
								let n = ed
									.draft
									.with(|d| {
										d.pointer("/trigger/collection")
											.and_then(Value::as_str)
											.map(|c| c.trim().to_string())
									})
									.filter(|c| !c.is_empty())?;
								let href = format!(
									"https://lexicon.garden/search?q={}",
									js_sys::encode_uri_component(&n).as_string().unwrap_or_default(),
								);
								Some(
									view! {
										<a
											class="link opacity-70 hover:opacity-100 ml-auto"
											href=href
											target="_blank"
											rel="noopener noreferrer"
											title=format!("Schema of {n} on lexicon.garden")
										>
											"View schema ↗"
										</a>
									},
								)
							}}
						</span>
						<input
							class=INPUT
							list="collections"
							prop:value=ed.read_str("/trigger/collection")
							on:input=move |ev| {
								ed.set(
									"/trigger",
									"collection",
									Some(json!(event_target_value(&ev))),
								)
							}
						/>
						<datalist id="collections">
							<option value="app.bsky.feed.post" />
							<option value="app.bsky.feed.like" />
							<option value="app.bsky.feed.repost" />
							<option value="app.bsky.graph.follow" />
							<option value="app.atpage.pageItem" />
						</datalist>
					</label>
					<div class="flex gap-3">
						{op_box("create")}{op_box("update")}{op_box("delete")}
					</div>
					<label class="block">
						<span class="text-xs opacity-70">"By"</span>
						<select
							class="select select-sm select-bordered w-full"
							on:change=move |ev| {
								let v = event_target_value(&ev);
								ed.set("/trigger", "actors", Some(json!(v)));
								if v != "dids" {
									ed.set("/trigger", "dids", None);
								}
								ed.reshape();
							}
						>
							<option value="self" selected=actors != "dids">
								"Me"
							</option>
							<option value="dids" selected=actors == "dids">
								"These accounts"
							</option>
						</select>
					</label>
					{(actors == "dids")
						.then(|| {
							view! {
								<label class="block">
									<span class="text-xs opacity-70">"Accounts"</span>
									<textarea
										class=AREA
										rows="3"
										placeholder="alice.bsky.social\n@bob.example.com\ndid:plc:…"
										prop:value=dids
										on:input=move |ev| {
											did_text.set_value(event_target_value(&ev))
										}
										on:change=resolve
									/>
									<p class="text-xs opacity-60 mt-1">
										"Handles (with or without @) or DIDs, one per line or separated by commas or spaces. When you leave the box, each is looked up and saved as its DID, so the list shows DIDs afterwards; a handle that can't be found is reported here."
									</p>
								</label>
							}
						})}
				}
				.into_any()
			}
			t::SCHEDULE_TRIGGER => view! {
				<div class="grid grid-cols-3 gap-2">
					<label class="block">
						<span class="text-xs">
							<span class="opacity-70">"Every (minutes)"</span>
							{required_mark()}
						</span>
						<input
							type="number"
							class=INPUT
							prop:value=ed.read_str("/trigger/everyMinutes")
							on:input=move |ev| {
								ed.set(
									"/trigger",
									"everyMinutes",
									event_target_value(&ev)
										.trim()
										.parse::<i64>()
										.ok()
										.map(|n| json!(n)),
								)
							}
						/>
					</label>
					<label class="block">
						<span class="text-xs opacity-70">"At (HH:MM, daily)"</span>
						<input
							class=INPUT
							prop:value=ed.read_str("/trigger/timeOfDay")
							on:input=move |ev| {
								let v = event_target_value(&ev);
								ed.set("/trigger", "timeOfDay", (!v.is_empty()).then(|| json!(v)));
							}
						/>
					</label>
					<label class="block">
						<span class="text-xs opacity-70">"Time zone"</span>
						<input
							class=INPUT
							prop:value=ed.read_str("/trigger/timeZone")
							on:input=move |ev| {
								let v = event_target_value(&ev);
								ed.set("/trigger", "timeZone", (!v.is_empty()).then(|| json!(v)));
							}
						/>
					</label>
				</div>
			}
			.into_any(),
			t::NOTIFICATION_TRIGGER => {
				let reasons = ed.read("/trigger/reasons");
				let other: Vec<String> = reasons
					.as_array()
					.into_iter()
					.flatten()
					.filter_map(Value::as_str)
					.filter(|r| !KNOWN_NOTIFICATION_REASONS.contains(r))
					.map(str::to_string)
					.collect();
				view! {
					<div class="flex flex-wrap gap-3">
						{KNOWN_NOTIFICATION_REASONS
							.iter()
							.map(|r| {
								let r: &'static str = r;
								let on = reasons
									.as_array()
									.is_some_and(|a| a.iter().any(|x| x == r));
								view! {
									<label class="flex items-center gap-1 text-sm">
										<input
											type="checkbox"
											class="checkbox checkbox-sm"
											prop:checked=on
											on:change=move |ev| {
												let on = event_target_checked(&ev);
												ed.draft
													.update(|d| {
														let mut list: Vec<String> = d["trigger"]["reasons"]
															.as_array()
															.map(|a| {
																a.iter()
																	.filter_map(|x| x.as_str().map(str::to_string))
																	.collect()
															})
															.unwrap_or_default();
														list.retain(|x| x != r);
														if on {
															list.push(r.to_string());
														}
														d["trigger"]["reasons"] = json!(list);
													});
											}
										/>
										{r}
									</label>
								}
							})
							.collect_view()}
					</div>
					<label class="block">
						<span class="text-xs opacity-70">
							"Other reasons (comma separated, for kinds Bluesky adds later)"
						</span>
						<input
							class=INPUT
							placeholder="e.g. like-via-repost"
							prop:value=other.join(", ")
							on:change=move |ev| {
								let typed: Vec<String> = event_target_value(&ev)
									.split(',')
									.map(|r| r.trim().to_lowercase())
									.filter(|r| !r.is_empty())
									.collect();
								ed.draft
									.update(|d| {
										let mut list: Vec<String> = d["trigger"]["reasons"]
											.as_array()
											.map(|a| {
												a.iter()
													.filter_map(|x| x.as_str().map(str::to_string))
													.collect()
											})
											.unwrap_or_default();
										list.retain(|x| {
											KNOWN_NOTIFICATION_REASONS.contains(&x.as_str())
										});
										for r in typed {
											if !list.contains(&r) {
												list.push(r);
											}
										}
										d["trigger"]["reasons"] = json!(list);
									});
							}
						/>
					</label>
					<p class="text-xs opacity-60">
						"Checked every minute while atpage is open; your own posts are skipped."
					</p>
				}
				.into_any()
			}
			_ => view! { <p class="text-sm opacity-70">"Run it from the Automations screen with Run now."</p> }.into_any(),
		};
		view! {
			{select}
			{form}
		}
	}
}

// ---- The screen ----

const PLACEHOLDER_HELP: [(&str, &str); 12] = [
	("{{event.uri}}", "the record or notification that started the run"),
	("{{event.did}}", "who made it"),
	("{{event.rkey}}", "its record key"),
	("{{event.record.text}}", "a field of the record (any path: event.record.…)"),
	("{{event.reason}}", "a notification's reason (reply, mention…)"),
	("{{steps.NAME.…}}", "the output of an earlier step, by its name"),
	("{{item}}", "the current item inside a for-each step"),
	("{{vars.NAME}}", "a value a set-variable step stored"),
	("{{self}}", "your DID"),
	("{{now}}", "the current time (ISO 8601)"),
	("{{today}}", "today's date"),
	("{{secret:NAME}}", "a secret saved on this device, sent only to the hosts listed"),
];

fn blank() -> Value {
	json!({
		"$type": "app.atpage.automation",
		"name": "",
		"trigger": new_trigger(t::RECORD_TRIGGER),
		"steps": [],
		"dryRun": true,
	})
}

#[component]
pub fn AutomationEditPage() -> impl IntoView {
	let auth = use_auth("/automation-edit");
	let query = use_query_map();
	let uri = query.with_untracked(|q| q.get("uri"));
	let template_id = query.with_untracked(|q| q.get("template"));
	let editing = uri.is_some();
	let navigate = StoredValue::new_local(use_navigate());
	let go = move |path: String| {
		navigate.try_with_value(|n| n(&path, NavigateOptions::default()));
	};

	let ed = Ed { draft: RwSignal::new(blank()), shape: RwSignal::new(0) };
	let current = RwSignal::new(None::<repo::Record>);
	let loaded = RwSignal::new(!editing);
	let error = RwSignal::new(None::<String>);
	let busy = RwSignal::new(false);
	let json_mode = RwSignal::new(false);
	let json_text = RwSignal::new(String::new());
	let did_text = StoredValue::new(String::new());
	let fill = RwSignal::new(None::<&'static str>);
	let tested = RwSignal::new(None::<Result<(String, RunResult), String>>);
	let secret_inputs = RwSignal::new(std::collections::BTreeMap::<String, String>::new());
	let secrets_rev = RwSignal::new(0u32);
	let import_input = RwSignal::new(String::new());
	let importable = RwSignal::new(None::<Vec<ImportCandidate>>);
	// The automation whose permissions are being reviewed before importing.
	let picked = RwSignal::new(None::<ImportCandidate>);

	if let Some(id) = template_id.as_deref().and_then(template) {
		let mut v = id.automation.clone();
		v["dryRun"] = json!(true);
		ed.draft.set(v);
		fill.set(id.fill);
	}
	// What the form opened with: an import asks before replacing anything else.
	let initial = StoredValue::new(ed.draft.get_untracked());
	if let Some(uri) = uri.clone() {
		spawn_local(async move {
			let owner = split_at_uri(&uri).map(|(d, _, _)| d.to_string()).unwrap_or_default();
			if owner != current_session().did {
				let _ = error.try_set(Some("Only the owner can edit this automation.".into()));
				return;
			}
			match get_automation(&uri).await {
				Ok(r) => {
					let _ = ed.draft.try_set(r.value.clone());
					let _ = current.try_set(Some(r));
					let _ = loaded.try_set(true);
					let _ = ed.shape.try_update(|v| *v += 1);
				}
				Err(e) => {
					let _ = error.try_set(Some(e.to_string()));
				}
			}
		});
	}

	// Live validation of the record as it would be written.
	let checked = Memo::new(move |_| {
		let v = ed.draft.with(|d| prepare(d, None, editing));
		validate_automation(&v, &ValidateOptions::default())
			.map_err(|issues| issues.iter().map(|i| i.to_string()).collect::<Vec<_>>())
	});

	let open_json = move |_| {
		json_text
			.set(ed.draft.with_untracked(|d| serde_json::to_string_pretty(d).unwrap_or_default()));
		json_mode.set(true);
	};
	let apply_json = move |_| match serde_json::from_str::<Value>(&json_text.get_untracked()) {
		Ok(v) if v.is_object() => {
			ed.draft.set(v);
			ed.reshape();
			json_mode.set(false);
			error.set(None);
		}
		Ok(_) => error.set(Some("The JSON must be an object.".into())),
		Err(e) => error.set(Some(format!("JSON: {e}"))),
	};

	// Credentials typed in plain text would be published with the record.
	let leaks = Memo::new(move |_| {
		checked
			.with(|c| {
				c.as_ref().ok().map(|a| plaintext_secrets(a.description.as_deref(), &a.steps))
			})
			.unwrap_or_default()
	});

	let save = move |_| {
		if !leaks.with_untracked(Vec::is_empty) {
			let ok = web_sys::window()
				.and_then(|w| {
					w.confirm_with_message(
						"This automation seems to contain a plaintext secret, and automations are public records. Save anyway?",
					)
					.ok()
				})
				.unwrap_or(false);
			if !ok {
				return;
			}
		}
		let mut value = ed.draft.get_untracked();
		busy.set(true);
		error.set(None);
		spawn_local(async move {
			// Accounts typed but not resolved yet (the box resolves on change);
			// in JSON mode the box is not shown and the JSON decides.
			if !json_mode.get_untracked() && value["trigger"]["actors"] == "dids" {
				match resolve_dids(&did_text.get_value()).await {
					Ok(dids) => value["trigger"]["dids"] = json!(dids),
					Err(e) => {
						let _ = error.try_set(Some(e));
						let _ = busy.try_set(false);
						return;
					}
				}
			}
			let auth = current_session();
			let out = match current.get_untracked() {
				Some(cur) => update_automation(&auth, &cur, &value).await,
				None => create_automation(&auth, &value).await,
			};
			match out {
				Ok(w) => {
					if let Some(r) = runner::current() {
						r.reload().await;
					}
					go(automation_path(&w.uri));
				}
				Err(e) => {
					let _ = error.try_set(Some(e.to_string()));
					let _ = busy.try_set(false);
				}
			}
		});
	};

	// The automations the import box names, minus what moderation hides from
	// this viewer (as on their pages).
	let find_importable = move || {
		let input = import_input.get_untracked();
		if input.trim().is_empty() {
			return;
		}
		busy.set(true);
		error.set(None);
		importable.set(None);
		picked.set(None);
		spawn_local(async move {
			match automations_from_input(&input).await {
				Ok(found) => {
					let me = current_session().did;
					let others: Vec<String> =
						found.iter().filter(|c| c.owner != me).map(|c| c.uri.clone()).collect();
					let hidden = crate::feed::moderation::hidden_records(&others).await;
					let shown = found.into_iter().filter(|c| !hidden.contains(&c.uri)).collect();
					let _ = importable.try_set(Some(shown));
				}
				Err(e) => {
					let _ = error.try_set(Some(e.to_string()));
				}
			}
			let _ = busy.try_set(false);
		});
	};
	// After the permission review: the copy replaces the draft, asking first
	// when that loses edits (to what the screen opened with, or JSON being edited).
	let apply_import = move |_| {
		let Some(c) = picked.get_untracked() else { return };
		let edited = ed.draft.with_untracked(|d| initial.with_value(|i| d != i))
			|| (json_mode.get_untracked()
				&& json_text.get_untracked()
					!= ed
						.draft
						.with_untracked(|d| serde_json::to_string_pretty(d).unwrap_or_default()));
		if edited
			&& !window()
				.confirm_with_message(&format!(
					"Importing \u{201c}{}\u{201d} replaces everything in the form. Your changes will be lost.",
					c.automation.name
				))
				.unwrap_or(false)
		{
			return;
		}
		ed.draft.set(import_draft(&c, &current_session().did, &crate::pagekit::now_iso()));
		initial.set_value(ed.draft.get_untracked());
		ed.reshape();
		json_mode.set(false);
		tested.set(None);
		error.set(None);
		// A template's "to finish" note no longer applies.
		fill.set(None);
		importable.set(None);
		picked.set(None);
	};

	let import_view = move || {
		if editing {
			return None;
		}
		let list = move || {
			importable.get().map(|list| {
				if list.is_empty() {
					return view! { <p class="text-xs opacity-70">"No automations this version can run were found there."</p> }
					.into_any();
				}
				view! {
					<ul class="flex flex-col gap-2">
						{list
							.into_iter()
							.map(|c| {
								let name = c.automation.name.clone();
								let about = c
									.automation
									.description
									.clone()
									.filter(|d| !d.trim().is_empty())
									.unwrap_or_else(|| trigger_text(&c.automation.trigger));
								let uri = c.uri.clone();
								view! {
									<li class="flex items-center gap-2 bg-base-200 rounded p-2">
										<div class="flex-1 min-w-0">
											<div class="font-semibold text-sm">{name}</div>
											<div class="text-xs opacity-70 line-clamp-2">{about}</div>
											<div class="text-xs opacity-50 break-all">{uri}</div>
										</div>
										<button
											class="btn btn-xs btn-primary"
											disabled=move || busy.get()
											on:click=move |_| picked.set(Some(c.clone()))
										>
											"Use"
										</button>
									</li>
								}
							})
							.collect_view()}
					</ul>
				}
				.into_any()
			})
		};
		let review = move || {
			picked.get().map(|c| {
				view! {
					<div class="card card-border p-3 space-y-2">
						<h3 class="font-semibold">
							"\u{201c}"{c.automation.name.clone()}"\u{201d} may"
						</h3>
						{permissions_view(permissions(&c.automation))}
						<p class="text-xs opacity-70">
							"Its copy fills in the form turned off and in dry run, so you can check and test it. Nothing is saved until you save it."
						</p>
						<div class="flex gap-2">
							<button class="btn btn-sm btn-primary" on:click=apply_import>
								"Start from this automation"
							</button>
							<button class="btn btn-sm btn-ghost" on:click=move |_| picked.set(None)>
								"Cancel"
							</button>
						</div>
					</div>
				}
			})
		};
		Some(view! {
			<section class="card card-border p-3 space-y-2">
				<h2 class="font-semibold">"Import an automation (optional)"</h2>
				<p class="text-xs opacity-70">
					"A handle or DID (the automations that account lists publicly), or a link to one automation."
				</p>
				<div class="flex gap-2">
					<input
						class="input input-sm input-bordered flex-1"
						placeholder="Handle, DID or automation link"
						autocapitalize="none"
						prop:value=move || import_input.get()
						on:input=move |ev| import_input.set(event_target_value(&ev))
						on:keydown=move |ev| {
							if ev.key() == "Enter" {
								find_importable();
							}
						}
					/>
					<button
						class="btn btn-sm"
						disabled=move || busy.get() || import_input.with(|v| v.trim().is_empty())
						on:click=move |_| find_importable()
					>
						"Import"
					</button>
				</div>
				{list}
				{review}
			</section>
			<div class="divider text-xs opacity-70">"or fill in the form yourself"</div>
		})
	};

	let test = move |_| {
		let Ok(a) = checked.get_untracked() else { return };
		busy.set(true);
		tested.set(None);
		spawn_local(async move {
			let secrets =
				runner::current().map(|r| r.store().borrow().secrets.clone()).unwrap_or_default();
			let r = test_run::dry_run(&a, &secrets).await;
			let _ = tested.try_set(Some(r));
			let _ = busy.try_set(false);
		});
	};

	// The secrets in use: re-rendering on every keystroke elsewhere would
	// wipe values typed here and not saved yet.
	let used_secrets = Memo::new(move |_| {
		checked.with(|c| c.as_ref().ok().map(|a| secret_hosts(&a.steps))).unwrap_or_default()
	});
	let secrets_view = move || {
		secrets_rev.track();
		let used = used_secrets.get();
		if used.is_empty() {
			return None;
		}
		let store = runner::current().map(|r| r.store());
		let rows = used
			.into_iter()
			.map(|(name, hosts)| {
				let hosts: Vec<String> = hosts.into_iter().collect();
				let set = store.as_ref().is_some_and(|s| s.borrow().secrets.0.contains_key(&name));
				let (n1, n2) = (name.clone(), name.clone());
				let store = store.clone();
				let save_one = move |_| {
					let Some(s) = store.clone() else { return };
					let value =
						secret_inputs.with_untracked(|m| m.get(&n2).cloned()).unwrap_or_default();
					if value.is_empty() {
						return;
					}
					s.borrow_mut().secrets.set(&n2, Some(value), &hosts);
					store::save_secrets(&s);
					secret_inputs.update(|m| {
						m.remove(&n2);
					});
					secrets_rev.update(|v| *v += 1);
				};
				view! {
					<div class="flex flex-wrap items-center gap-2">
						<span class="font-mono text-sm">{name.clone()}</span>
						{if set {
							view! {
								<span class="badge badge-sm badge-success">
									"set on this device"
								</span>
							}
								.into_any()
						} else {
							view! { <span class="badge badge-sm badge-warning">"not set"</span> }
								.into_any()
						}}
						<input
							type="password"
							class="input input-xs input-bordered flex-1"
							placeholder="Value"
							prop:value=secret_inputs
								.with_untracked(|m| m.get(&name).cloned().unwrap_or_default())
							on:input=move |ev| {
								let v = event_target_value(&ev);
								secret_inputs
									.update(|m| {
										m.insert(n1.clone(), v);
									});
							}
						/>
						<button class="btn btn-xs" on:click=save_one>
							"Save"
						</button>
					</div>
				}
			})
			.collect_view();
		Some(view! {
			<section class="card bg-base-200 p-3 space-y-2">
				<h2 class="font-semibold">"Secrets on this device"</h2>
				<p class="text-xs opacity-70">
					"Secrets stay in this browser and are sent only to the hosts the automation names. They are never saved in the record."
				</p>
				{rows}
			</section>
		})
	};

	let top = move || {
		ed.shape.track();
		view! {
			<label class="block">
				<span class="text-xs">
					<span class="opacity-70">"Name"</span>
					{required_mark()}
				</span>
				<input
					class=INPUT
					prop:value=ed.read_str("/name")
					on:input=move |ev| ed.set("", "name", Some(json!(event_target_value(&ev))))
				/>
			</label>
			<label class="block">
				<span class="text-xs opacity-70">"Description"</span>
				<textarea
					class="textarea textarea-bordered textarea-sm w-full"
					rows="2"
					placeholder="Optional: what it does, in your own words."
					prop:value=ed.read_str("/description")
					on:input=move |ev| {
						let v = event_target_value(&ev);
						ed.set("", "description", (!v.is_empty()).then(|| json!(v)));
					}
				/>
			</label>
		}
	};

	// After the steps, as in the atpage app.
	let options = move || {
		ed.shape.track();
		let bool_box = move |key: &'static str, label: &'static str, default: bool| {
			let on =
				ed.draft.with_untracked(|d| d.get(key).and_then(Value::as_bool)).unwrap_or(default);
			view! {
				<label class="flex items-center gap-2 text-sm">
					<input
						type="checkbox"
						class="checkbox checkbox-sm"
						prop:checked=on
						on:change=move |ev| {
							let v = event_target_checked(&ev);
							ed.set("", key, if v == default { None } else { Some(json!(v)) });
						}
					/>
					{label}
				</label>
			}
		};
		view! {
			<section class="card bg-base-200 p-3 space-y-2">
				<h2 class="font-semibold">"Options"</h2>
				{bool_box("enabled", "On", true)}
				{bool_box("dryRun", "Dry run (log what would happen, change nothing)", false)}
				{bool_box("dedupeBySource", "Run at most once per record", true)}
				{bool_box(
					"discoverable",
					"List publicly (others can find and import it from your handle; Discover in atpage.app)",
					true,
				)}
			</section>
		}
	};

	let form = move || {
		if json_mode.get() {
			return view! {
				<section class="space-y-2">
					<textarea
						class="textarea textarea-bordered w-full font-mono text-xs"
						rows="24"
						prop:value=move || json_text.get()
						on:input=move |ev| json_text.set(event_target_value(&ev))
					/>
					<div class="flex gap-2">
						<button class="btn btn-sm btn-primary" on:click=apply_json>
							"Apply"
						</button>
						<button class="btn btn-sm btn-ghost" on:click=move |_| json_mode.set(false)>
							"Cancel"
						</button>
					</div>
				</section>
			}
			.into_any();
		}
		view! {
			<section class="space-y-2">{top}</section>
			<section class="card bg-base-200 p-3 space-y-2">
				<h2 class="font-semibold">"Trigger: the event that starts the run"</h2>
				<p class="text-xs opacity-70">
					"When the automation runs: when a record is created (e.g. you like a post), when you get a notification (e.g. a reply), on a schedule, or only when you start it."
				</p>
				{trigger_view(ed, did_text, error)}
			</section>
			<section class="space-y-2">
				<h2 class="font-semibold">"Steps"</h2>
				<p class="text-xs opacity-70">
					"What it does, from top to bottom; a step can use what the steps above it found."
				</p>
				<details class="text-xs bg-base-200 rounded p-2">
					<summary class="cursor-pointer opacity-80">
						"Placeholders you can use in fields"
					</summary>
					<dl class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 mt-2">
						{PLACEHOLDER_HELP
							.iter()
							.map(|(p, what)| {
								view! {
									<dt class="font-mono">{*p}</dt>
									<dd class="opacity-70">{*what}</dd>
								}
							})
							.collect_view()}
					</dl>
					<p class="opacity-60 mt-2">
						"Fetch and webhook steps work only with https hosts that allow browser requests (CORS), unless you set a CORS proxy on the Automations screen."
					</p>
				</details>
				{step_list(ed, String::new(), "steps", 1)}
			</section>
			{options}
		}
		.into_any()
	};

	let issues = move || match checked.get() {
		Ok(a) => view! { <div class="alert alert-success text-sm">{summary(&a)}</div> }.into_any(),
		Err(list) => view! {
			<div class="alert alert-warning text-sm block">
				<b>"To fix:"</b>
				<ul class="list-disc ml-5">
					{list.into_iter().map(|i| view! { <li>{i}</li> }).collect_view()}
				</ul>
			</div>
		}
		.into_any(),
	};

	let leaks_view = move || {
		let list = leaks.get();
		(!list.is_empty()).then(|| {
			view! {
				<div class="alert alert-error text-sm block">
					<b>
						"Possible plaintext secrets: automations are public records, anyone can read them."
					</b>
					<ul class="list-disc ml-5">
						{list
							.into_iter()
							.map(|w| {
								view! {
									<li>
										<span class="font-semibold">{w.place}</span>
										": "
										{w.reason}
									</li>
								}
							})
							.collect_view()}
					</ul>
					<p class="text-xs mt-1">
						"Save the value as a secret on this device and write {{secret:NAME}} in its place."
					</p>
				</div>
			}
		})
	};

	// A copy of someone else's automation: where it sends data, before it is turned on.
	let copied_risk = move || {
		let me = crate::resources::auth::session_did().get();
		let a = checked.get().ok()?;
		let from =
			a.fork_of.as_ref().and_then(|f| split_at_uri(&f.uri).map(|(d, _, _)| d.to_string()))?;
		if me.is_empty() || from == me {
			return None;
		}
		let p = permissions(&a);
		let mut hosts: Vec<String> = p.hosts.into_iter().collect();
		if p.any_host {
			hosts.push("addresses taken from the run".into());
		}
		let secrets: Vec<String> = p.secrets.into_keys().collect();
		if hosts.is_empty() && secrets.is_empty() {
			return None;
		}
		Some(view! {
			<div class="alert alert-warning text-sm block">
				<b>"Review before turning on"</b>
				{(!hosts.is_empty())
					.then(|| view! { <p>"Sends requests to: "{hosts.join(", ")}</p> })}
				{(!secrets.is_empty())
					.then(|| {
						view! { <p>"References device secrets: "{secrets.join(", ")}</p> }
					})}
				<p class="text-xs opacity-80">
					"This automation was copied from another account. Make sure you trust every destination and secret use before enabling it."
				</p>
			</div>
		})
	};

	let test_result = move || {
		tested.get().map(|r| match r {
			Ok((line, res)) => view! {
				<section class="card bg-base-200 p-3 space-y-2">
					<div>{status_badge(res.status, true)}</div>
					<p class="text-xs opacity-70 break-all">{line}</p>
					{res.error.map(|e| view! { <p class="text-error text-sm">{e}</p> })}
					<StepLogs steps=res.steps />
				</section>
			}
			.into_any(),
			Err(e) => view! { <div class="alert alert-warning text-sm">{e}</div> }.into_any(),
		})
	};

	view! {
		<Title text=if editing { "Edit automation" } else { "New automation" } />
		<Nav active="/automations" />
		<main class="w-full max-w-2xl mx-auto p-3 space-y-3">
			<div class="flex items-center gap-2">
				<h1 class="text-xl font-bold flex-1">
					{if editing { "Edit automation" } else { "New automation" }}
				</h1>
				<Show when=move || !json_mode.get()>
					<button class="btn btn-sm btn-ghost" on:click=open_json>
						"Edit as JSON"
					</button>
				</Show>
			</div>
			<p class="text-sm opacity-70">
				"An automation does something for you when something happens, for example saving a link whenever you like a post. It runs only while atpage is open in one of your browser tabs, and it is saved publicly in your account, so anyone can read it (never type passwords or tokens into it; use Secrets). New automations start in dry run: they only write down what they would do. Check that log on the automation\u{2019}s page, then turn dry run off."
			</p>
			{move || {
				error
					.get()
					.map(|e| view! { <div class="alert alert-error text-sm break-words">{e}</div> })
			}}
			<Show
				when=move || loaded.get()
				fallback=|| view! { <span class="loading loading-dots" /> }
			>
				{import_view}
				<p class="text-xs">
					<span class="opacity-70">"Fields marked "</span>
					<span class="text-error">"*"</span>
					<span class="opacity-70">" are required."</span>
				</p>
				{move || {
					fill.get().map(|f| view! { <div class="alert alert-info text-sm">{f}</div> })
				}}
				{copied_risk}
				{form}
				{secrets_view}
				{issues}
				<section class="space-y-2">
					<h2 class="font-semibold">"Test"</h2>
					<p class="text-xs opacity-70">
						"Runs the steps in dry run on the newest matching record (records and profiles are read; nothing is written, posted, sent or fetched from other sites)."
					</p>
					<button
						class="btn btn-sm"
						disabled=move || {
							busy.get() || json_mode.get() || checked.with(|c| c.is_err())
								|| auth.get().is_null()
						}
						on:click=test
					>
						"Test in dry run"
					</button>
					{test_result}
				</section>
				{leaks_view}
				<div class="action-bar">
					<button
						class="btn btn-sm btn-primary"
						disabled=move || {
							busy.get() || json_mode.get() || checked.with(|c| c.is_err())
								|| auth.get().is_null()
						}
						on:click=save
					>
						{if editing { "Save" } else { "Create automation" }}
					</button>
				</div>
			</Show>
		</main>
	}
}
