//! `/apps/edit[?key=<rkey>]`: create or edit a custom app
//! (`app.atpage.feedApp` in the user's repo): which collections it reads and
//! how a card shows a record. "Fill from records" guesses the fields from
//! sample records; templates published by the app's developer (or any
//! account) can be imported; every collection is checked against samples
//! and previewed before saving.

use std::collections::HashMap;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{Value, json};

use crate::feed::card::{RefMap, card_view, preview_items};
use crate::feed::catalog::{AppEntry, CollectionSpec};
use crate::feed::check::{
	Level, SampleRecord, check_collection, prune_refs, sample_ref_uris, suggest_collection,
	with_ref_card,
};
use crate::feed::custom::{
	AppTemplate, MAX_CUSTOM_COLLECTIONS, create_custom_app, custom_app_id, custom_app_record,
	delete_custom_app, developer_templates, is_custom_key, parse_custom_app, slugify,
	templates_from_input, update_custom_app,
};
use crate::feed::gather::records_by_uri;
use crate::feed::lexicon::{fetch_lexicon, merge_suggestions, suggest_from_lexicon};
use crate::feed::sample::sample_collection;
use crate::feed::starters::starters;
use crate::feed::{self as feedmod};
use crate::pages::feed::Card;
use crate::pages::nav::Nav;
use crate::resources::auth::{current_session, use_auth};
use crate::xrpc::now_ms;

fn now_iso() -> String {
	chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn opt(s: String) -> Option<String> {
	let t = s.trim();
	(!t.is_empty()).then(|| t.to_string())
}

fn blank_app() -> AppEntry {
	AppEntry {
		id: custom_app_id("draft"),
		name: String::new(),
		homepage: "https://".into(),
		description: None,
		description_i18n: None,
		default_enabled: false,
		collections: vec![CollectionSpec::default()],
	}
}

/// The parts of a collection edited as JSON: filters, references, announcement.
fn advanced_json(c: &CollectionSpec) -> String {
	let mut o = serde_json::Map::new();
	if let Some(v) = &c.visibility {
		o.insert("visibility".into(), json!(v));
	}
	if let Some(r) = &c.refs {
		o.insert("refs".into(), json!(r));
	}
	if let Some(a) = &c.announcement {
		o.insert("announcement".into(), json!(a));
	}
	if o.is_empty() {
		String::new()
	} else {
		serde_json::to_string_pretty(&Value::Object(o)).unwrap_or_default()
	}
}

fn apply_advanced(c: &mut CollectionSpec, text: &str) -> Result<(), String> {
	if text.trim().is_empty() {
		c.visibility = None;
		c.refs = None;
		c.announcement = None;
		return Ok(());
	}
	let v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
	let o = v.as_object().ok_or("expected an object")?;
	if let Some(k) =
		o.keys().find(|k| !["visibility", "refs", "announcement"].contains(&k.as_str()))
	{
		return Err(format!("unknown field \"{k}\""));
	}
	let get = |k: &str| o.get(k).cloned().filter(|v| !v.is_null());
	c.visibility = get("visibility")
		.map(serde_json::from_value)
		.transpose()
		.map_err(|e| format!("visibility: {e}"))?;
	c.refs =
		get("refs").map(serde_json::from_value).transpose().map_err(|e| format!("refs: {e}"))?;
	c.announcement = get("announcement").and_then(|v| v.as_str().map(str::to_string));
	Ok(())
}

#[derive(Clone, Copy)]
struct Ctx {
	draft: RwSignal<AppEntry>,
	samples: RwSignal<HashMap<String, Vec<SampleRecord>>>,
	refs: RwSignal<HashMap<String, Option<Value>>>,
	sample_note: RwSignal<HashMap<String, String>>,
	templates: RwSignal<Vec<AppTemplate>>,
	error: RwSignal<Option<String>>,
	busy: RwSignal<bool>,
	/// The rule each collection was last tested with, by NSID (see `rule_key`).
	tested: RwSignal<HashMap<String, String>>,
	/// NSIDs whose lexicon says the generic card can't show them (no records to tell).
	lexicon_unsupported: RwSignal<HashMap<String, String>>,
}

/// A collection's rule, to compare with the one tested.
fn rule_key(c: &CollectionSpec) -> String {
	serde_json::to_string(c).unwrap_or_default()
}

impl Ctx {
	#[track_caller]
	fn col<T>(&self, i: usize, f: impl FnOnce(&CollectionSpec) -> T) -> Option<T> {
		// `try_`: also called after awaits, when the page may be gone.
		self.draft.try_with(|d| d.collections.get(i).map(f)).flatten()
	}

	/// As `col`, without tracking (event handlers, async code).
	fn col_now<T>(&self, i: usize, f: impl FnOnce(&CollectionSpec) -> T) -> Option<T> {
		self.draft.try_with_untracked(|d| d.collections.get(i).map(f)).flatten()
	}

	fn set_col(&self, i: usize, f: impl FnOnce(&mut CollectionSpec)) {
		self.draft.update(|d| {
			if let Some(c) = d.collections.get_mut(i) {
				f(c)
			}
		});
	}

	/// Reads sample records of collection `i` (and the records they
	/// reference). `suggest` ("Fill from records"): also reads the app's
	/// lexicon, sets the fields from both (records win), completes the card
	/// from referenced records and drops references nothing uses.
	fn sample(&self, i: usize, account: Option<String>, suggest: bool) {
		let Some(nsid) = self.col_now(i, |c| c.nsid.trim().to_string()) else { return };
		if !crate::feed::catalog::is_nsid(&nsid) {
			self.error.set(Some(format!("\"{nsid}\" is not a collection name (NSID)")));
			return;
		}
		let me = current_session().did;
		let s = *self;
		s.busy.set(true);
		s.error.set(None);
		spawn_local(async move {
			let lexicon = async { if suggest { fetch_lexicon(&nsid).await } else { None } };
			let (sample, lexicon) =
				futures::join!(sample_collection(&nsid, &me, account.as_deref()), lexicon);
			let lexicon = lexicon.and_then(|doc| suggest_from_lexicon(&nsid, &doc));
			let sample = match sample {
				Ok(sample) => sample,
				// No records to read, but the lexicon can still fill the fields.
				Err(_) if lexicon.is_some() => Default::default(),
				Err(e) => {
					s.error.set(Some(e.to_string()));
					s.busy.set(false);
					return;
				}
			};
			if suggest && sample.records.is_empty() && lexicon.is_none() {
				s.error.set(Some(format!(
					"No records of {nsid} found, and its app publishes no lexicon. Name an account that has some, or check the NSID."
				)));
				s.busy.set(false);
				return;
			}
			let mut note = match sample.network_repos {
				Some(n) => format!(
					"{} records from {} of {n} accounts",
					sample.records.len(),
					sample.repos.len()
				),
				None => {
					format!(
						"{} records from {} account(s)",
						sample.records.len(),
						sample.repos.len()
					)
				}
			};
			if suggest && let Some(l) = &lexicon {
				note.push_str(" · fields also from the app's lexicon");
				if let Some(d) = &l.description {
					note.push_str(&format!(" (\"{d}\")"));
				}
			}
			s.sample_note.update(|m| {
				m.insert(nsid.clone(), note);
			});
			if suggest {
				// Records say what is filled; the lexicon fills the gaps (or
				// everything, before anyone wrote a record).
				let from_records = (!sample.records.is_empty())
					.then(|| suggest_collection(&nsid, &sample.records).0);
				let spec = match (from_records, &lexicon) {
					(Some(r), Some(l)) => merge_suggestions(&r, &l.spec),
					(Some(r), None) => r,
					(None, Some(l)) => l.spec.clone(),
					(None, None) => unreachable!("checked above"),
				};
				s.set_col(i, |c| {
					let link = c.link.take();
					*c = CollectionSpec { link: link.or(spec.link.clone()), ..spec };
				});
			}
			let spec = s.col_now(i, Clone::clone).unwrap_or_default();
			let uris = sample_ref_uris(&spec, &sample.records, 30);
			let got = if uris.is_empty() { HashMap::new() } else { records_by_uri(uris).await };
			if suggest && !spec.refs().is_empty() {
				// The card is completed from what records point at; suggested
				// references that add nothing are dropped.
				let mut spec = spec.clone();
				for r in spec.refs().to_vec() {
					let targets: Vec<SampleRecord> = got
						.iter()
						.filter_map(|(uri, v)| {
							let v = v.clone()?;
							crate::xrpc::split_at_uri(uri)
								.is_some_and(|(_, c, _)| c == r.collection)
								.then(|| SampleRecord { uri: uri.clone(), value: v })
						})
						.collect();
					spec = with_ref_card(&spec, &r.name, &targets);
				}
				let spec = prune_refs(&spec);
				s.set_col(i, |c| *c = spec);
			}
			s.refs.update(|m| m.extend(got));
			s.samples.update(|m| {
				m.insert(nsid.clone(), sample.records);
			});
			// Only records can test a rule; a lexicon alone can still say "unsupported".
			let lexicon_says =
				lexicon.as_ref().and_then(|l| l.unsupported.as_ref().map(|u| u.describe()));
			s.lexicon_unsupported.update(|m| {
				match lexicon_says {
					Some(u) => m.insert(nsid.clone(), u),
					None => m.remove(&nsid),
				};
			});
			s.mark_tested(i);
			s.busy.set(false);
		});
	}

	/// Collection `i`'s current rule counts as tested.
	fn mark_tested(&self, i: usize) {
		if let Some((nsid, rule)) = self.col_now(i, |c| (c.nsid.clone(), rule_key(c))) {
			self.tested.update(|m| {
				m.insert(nsid, rule);
			});
		}
	}

	/// Why the draft cannot be saved yet: a collection whose rule changed
	/// since it was tested, or that the generic card cannot show.
	fn save_blocker(&self) -> Option<String> {
		let d = self.draft.get();
		let tested = self.tested.get();
		let samples = self.samples.get();
		let refs = self.refs.get();
		let lexicon = self.lexicon_unsupported.get();
		for c in &d.collections {
			if tested.get(&c.nsid) != Some(&rule_key(c)) {
				return Some(format!(
					"Test {} with real records before saving (\"Test\" or \"Fill from records\").",
					if c.nsid.is_empty() { "each collection" } else { c.nsid.as_str() }
				));
			}
			let recs = samples.get(&c.nsid).cloned().unwrap_or_default();
			let why = if recs.is_empty() {
				lexicon.get(&c.nsid).cloned()
			} else {
				check_collection(c, &recs, Some(&RefMap(&refs))).unsupported.map(|u| u.describe())
			};
			if let Some(why) = why {
				return Some(format!(
					"{} can't be saved: the generic card can't show its records ({why}).",
					c.nsid
				));
			}
		}
		None
	}

	fn use_template(&self, t: &AppTemplate) {
		let id = self.draft.with_untracked(|d| d.id.clone());
		self.draft.set(AppEntry { id, ..t.app.clone() });
		self.templates.set(Vec::new());
		for i in 0..t.app.collections.len() {
			self.sample(i, None, false);
		}
	}
}

#[component]
pub fn AppEditPage() -> impl IntoView {
	use_auth("/apps/edit");
	let st = feedmod::state();
	let query = use_query_map();
	let navigate = StoredValue::new_local(use_navigate());
	let go_apps = move || {
		navigate.try_with_value(|n| n("/apps", NavigateOptions::default()));
	};
	let key = query.with_untracked(|q| q.get("key")).filter(|k| is_custom_key(k));
	let editing = key.is_some();
	let ctx = Ctx {
		draft: RwSignal::new(blank_app()),
		samples: RwSignal::new(HashMap::new()),
		refs: RwSignal::new(HashMap::new()),
		sample_note: RwSignal::new(HashMap::new()),
		templates: RwSignal::new(Vec::new()),
		error: RwSignal::new(None),
		busy: RwSignal::new(false),
		tested: RwSignal::new(HashMap::new()),
		lexicon_unsupported: RwSignal::new(HashMap::new()),
	};
	let rkey = RwSignal::new(key.clone().unwrap_or_default());
	let rkey_touched = RwSignal::new(editing);
	// Where the record stands in the repo: (createdAt, cid).
	let existing = RwSignal::new(None::<(String, String)>);
	let json_mode = RwSignal::new(false);
	let json_text = RwSignal::new(String::new());
	let import_input = RwSignal::new(String::new());
	let notice = RwSignal::new(None::<String>);

	// Load the record being edited.
	if let Some(key) = key.clone() {
		Effect::new(move |_| {
			let did = crate::resources::auth::session_did().get();
			if did.is_empty() {
				return;
			}
			let key = key.clone();
			spawn_local(async move {
				st.reload_custom(&did).await;
				let entry = st.custom.get_untracked().entries.into_iter().find(|e| e.rkey == key);
				match entry {
					Some(e) => {
						existing.set(Some((
							e.created_at().unwrap_or_default().to_string(),
							e.cid.clone(),
						)));
						match e.app {
							Ok(app) => {
								let n = app.collections.len();
								ctx.draft.set(app);
								for i in 0..n {
									// A saved app's rules count as tested.
									ctx.mark_tested(i);
									ctx.sample(i, None, false);
								}
							}
							Err(why) => {
								ctx.error.set(Some(format!(
									"This record cannot be used: {why}. Fix it as JSON."
								)));
								json_text.set(
									serde_json::to_string_pretty(&e.value).unwrap_or_default(),
								);
								json_mode.set(true);
							}
						}
					}
					None => ctx.error.set(Some(format!("No custom app \"{key}\" in your repo."))),
				}
			});
		});
	}

	let n_cols = Memo::new(move |_| ctx.draft.with(|d| d.collections.len()));
	let effective_rkey = move || {
		if rkey_touched.get() { rkey.get() } else { slugify(&ctx.draft.with(|d| d.name.clone())) }
	};

	let to_json = move || {
		let app = ctx.draft.get_untracked();
		let created = existing.get_untracked().map(|(c, _)| c).unwrap_or_else(now_iso);
		json_text.set(
			serde_json::to_string_pretty(&custom_app_record(&app, &created, None))
				.unwrap_or_default(),
		);
		json_mode.set(true);
	};
	let from_json = move || -> bool {
		let v: Value = match serde_json::from_str(&json_text.get_untracked()) {
			Ok(v) => v,
			Err(e) => {
				ctx.error.set(Some(format!("not JSON: {e}")));
				return false;
			}
		};
		let k =
			Some(effective_rkey()).filter(|k| is_custom_key(k)).unwrap_or_else(|| "draft".into());
		match parse_custom_app(&k, &v) {
			Ok(app) => {
				ctx.draft.set(app);
				ctx.error.set(None);
				json_mode.set(false);
				true
			}
			Err(e) => {
				ctx.error.set(Some(e));
				false
			}
		}
	};

	let save = move |_| {
		if json_mode.get_untracked() && !from_json() {
			return;
		}
		if let Some(why) = ctx.save_blocker() {
			ctx.error.set(Some(why));
			return;
		}
		let a = current_session();
		let k = effective_rkey();
		if !is_custom_key(&k) {
			ctx.error
				.set(Some("Key: lowercase letters, digits and inner dashes, at most 48.".into()));
			return;
		}
		let app = AppEntry { id: custom_app_id(&k), ..ctx.draft.get_untracked() };
		ctx.busy.set(true);
		ctx.error.set(None);
		let prior = existing.get_untracked();
		spawn_local(async move {
			let res = match &prior {
				Some((created, cid)) => update_custom_app(&a, &k, &app, created, cid).await,
				None => create_custom_app(&a, &k, &app).await,
			};
			match res {
				Ok(_) => {
					st.reload_custom(&a.did).await;
					if prior.is_none() {
						let dir = st.dir.get_untracked();
						let next = dir.with_app_enabled(&st.prefs(), &custom_app_id(&k), true);
						let _ = st.save_prefs(next).await;
					}
					go_apps();
				}
				Err(e) => ctx.error.set(Some(e)),
			}
			ctx.busy.set(false);
		});
	};

	let remove = move |_| {
		let k = effective_rkey();
		if !window()
			.confirm_with_message(&format!("Delete the custom app \"{k}\"?"))
			.unwrap_or(false)
		{
			return;
		}
		let a = current_session();
		spawn_local(async move {
			match delete_custom_app(&a, &k).await {
				Ok(()) => {
					st.reload_custom(&a.did).await;
					go_apps();
				}
				Err(e) => ctx.error.set(Some(e.to_string())),
			}
		});
	};

	let import = move |_| {
		let input = import_input.get_untracked();
		if input.trim().is_empty() {
			return;
		}
		ctx.busy.set(true);
		ctx.error.set(None);
		spawn_local(async move {
			match templates_from_input(&input).await {
				Ok(t) if t.is_empty() => {
					ctx.error.set(Some("No usable app definitions there.".into()))
				}
				Ok(t) => ctx.templates.set(t),
				Err(e) => ctx.error.set(Some(e.to_string())),
			}
			ctx.busy.set(false);
		});
	};

	let templates_view = move || {
		let list = ctx.templates.get();
		(!list.is_empty()).then(|| {
			let items = list
				.into_iter()
				.map(|t| {
					let nsids = t
						.app
						.collections
						.iter()
						.map(|c| c.nsid.clone())
						.collect::<Vec<_>>()
						.join(", ");
					let name = t.app.name.clone();
					let uri = t.uri.clone();
					view! {
						<li class="flex items-center gap-2">
							<div class="flex-1 min-w-0">
								<div class="font-semibold">{name}</div>
								<div class="text-xs opacity-60 break-all">{nsids}" · "{uri}</div>
							</div>
							<button class="btn btn-xs" on:click=move |_| ctx.use_template(&t)>
								"Use"
							</button>
						</li>
					}
				})
				.collect_view();
			view! {
				<div class="card card-border p-2">
					<div class="flex items-center">
						<h3 class="font-semibold flex-1">"Templates"</h3>
						<button
							class="btn btn-xs btn-ghost"
							on:click=move |_| ctx.templates.set(Vec::new())
						>
							"✕"
						</button>
					</div>
					<ul class="flex flex-col gap-2">{items}</ul>
				</div>
			}
		})
	};

	view! {
		<Title text="Custom app · atpage" />
		<Nav active="/apps" />
		<div class="flex flex-col gap-3 p-2 mx-auto max-w-2xl w-full">
			<div class="flex items-center gap-2">
				<h1 class="text-xl font-bold flex-1">
					{if editing { "Edit custom app" } else { "New custom app" }}
				</h1>
				<a class="btn btn-sm btn-ghost" href=crate::helper::base::href("/apps")>
					"Cancel"
				</a>
			</div>
			<p class="text-sm opacity-70">
				"Show records of any atproto app in your Feed. The definition is saved in your repo ("
				<code>"app.atpage.feedApp"</code>
				"), so it works in atpage.app too, and others can import it."
			</p>
			{move || {
				ctx.error
					.get()
					.map(|e| view! { <div class="alert alert-error whitespace-pre-line">{e}</div> })
			}}
			{move || notice.get().map(|e| view! { <div class="alert alert-info">{e}</div> })}

			<Show when=move || !editing>
				<div class="flex gap-2">
					<input
						class="input input-sm input-bordered flex-1"
						placeholder="Import from a handle, DID or at:// link"
						prop:value=move || import_input.get()
						on:input=move |ev| import_input.set(event_target_value(&ev))
					/>
					<button class="btn btn-sm" disabled=move || ctx.busy.get() on:click=import>
						"Import"
					</button>
				</div>
			</Show>
			{templates_view}

			<div class="flex justify-end gap-2">
				<Show
					when=move || json_mode.get()
					fallback=move || {
						view! {
							<button class="btn btn-xs btn-ghost" on:click=move |_| to_json()>
								"Edit as JSON"
							</button>
						}
					}
				>
					<button
						class="btn btn-xs btn-ghost"
						on:click=move |_| {
							from_json();
						}
					>
						"Back to the form"
					</button>
				</Show>
			</div>

			<Show
				when=move || !json_mode.get()
				fallback=move || {
					view! {
						<textarea
							class="textarea textarea-bordered font-mono text-xs w-full h-96"
							prop:value=move || json_text.get()
							on:input=move |ev| json_text.set(event_target_value(&ev))
						/>
					}
				}
			>
				<Show when=move || !editing>
					<StartFrom ctx=ctx rkey_touched=rkey_touched />
				</Show>
				<AppForm ctx=ctx rkey=rkey rkey_touched=rkey_touched editing=editing />
				{move || {
					(0..n_cols.get())
						.map(|i| view! { <CollectionEditor ctx=ctx i=i /> })
						.collect_view()
				}}
				<Show when=move || { n_cols.get() < MAX_CUSTOM_COLLECTIONS }>
					<button
						class="btn btn-sm btn-outline"
						on:click=move |_| {
							ctx.draft.update(|d| d.collections.push(CollectionSpec::default()))
						}
					>
						"Add a collection"
					</button>
				</Show>
			</Show>

			{move || {
				ctx.save_blocker().map(|why| view! { <p class="text-sm text-warning">{why}</p> })
			}}
			<div class="action-bar">
				<button
					class="btn btn-sm btn-primary"
					disabled=move || ctx.busy.get() || ctx.save_blocker().is_some()
					on:click=save
				>
					{move || if ctx.busy.get() { "Working…" } else { "Save" }}
				</button>
				<Show when=move || editing>
					<span class="flex-1" />
					<button class="btn btn-sm btn-ghost text-error" on:click=remove>
						"Delete"
					</button>
				</Show>
			</div>
		</div>
	}
}

/// "Start from": a record shape for the first collection, or a complete
/// example app (which replaces the whole draft).
#[component]
fn StartFrom(ctx: Ctx, rkey_touched: RwSignal<bool>) -> impl IntoView {
	let current = RwSignal::new("blank");
	let hint = move || starters().into_iter().find(|t| t.id == current.get()).map(|t| t.hint);
	let choose = move |ev: leptos::ev::Event| {
		let v = event_target_value(&ev);
		let all = starters();
		let Some(next) = all.iter().find(|t| t.id == v) else { return };
		let leaving_example =
			all.iter().any(|t| t.id == current.get_untracked() && t.app.is_some());
		current.set(next.id);
		ctx.samples.set(HashMap::new());
		ctx.sample_note.set(HashMap::new());
		match &next.app {
			// An example replaces the whole draft.
			Some(a) => {
				ctx.draft.set(AppEntry {
					name: a.name.into(),
					homepage: a.homepage.into(),
					description: Some(a.description.into()),
					collections: vec![next.collection.clone()],
					..blank_app()
				});
				rkey_touched.set(false);
			}
			// Leaving an example: start over with the shape only.
			None if leaving_example => {
				ctx.draft
					.set(AppEntry { collections: vec![next.collection.clone()], ..blank_app() });
				rkey_touched.set(false);
			}
			None => ctx.set_col(0, |c| {
				let nsid = std::mem::take(&mut c.nsid);
				*c = CollectionSpec { nsid, ..next.collection.clone() };
			}),
		}
	};
	view! {
		<fieldset class="fieldset">
			<label class="label">"Start from"</label>
			<select class="select select-bordered w-full" on:change=choose>
				{starters()
					.into_iter()
					.map(|t| {
						view! {
							<option value=t.id selected=move || current.get() == t.id>
								{t.label}
							</option>
						}
					})
					.collect_view()}
			</select>
			<p class="text-xs opacity-70">{hint}</p>
		</fieldset>
	}
}

#[component]
fn AppForm(
	ctx: Ctx,
	rkey: RwSignal<String>,
	rkey_touched: RwSignal<bool>,
	editing: bool,
) -> impl IntoView {
	let d = ctx.draft;
	view! {
		<fieldset class="fieldset">
			<label class="label">"Name"</label>
			<input
				class="input input-bordered w-full"
				maxlength="64"
				prop:value=move || d.with(|d| d.name.clone())
				on:input=move |ev| d.update(|d| d.name = event_target_value(&ev))
			/>
			<label class="label">"Key (in your repo; cannot be changed later)"</label>
			<input
				class="input input-bordered w-full font-mono"
				disabled=editing
				prop:value=move || {
					if rkey_touched.get() {
						rkey.get()
					} else {
						slugify(&d.with(|d| d.name.clone()))
					}
				}
				on:input=move |ev| {
					rkey_touched.set(true);
					rkey.set(event_target_value(&ev));
				}
			/>
			<label class="label">"Homepage (https)"</label>
			<input
				class="input input-bordered w-full"
				prop:value=move || d.with(|d| d.homepage.clone())
				on:input=move |ev| d.update(|d| d.homepage = event_target_value(&ev))
			/>
			<label class="label">"Description"</label>
			<input
				class="input input-bordered w-full"
				prop:value=move || d.with(|d| d.description.clone().unwrap_or_default())
				on:input=move |ev| d.update(|d| d.description = opt(event_target_value(&ev)))
			/>
		</fieldset>
	}
}

/// A text input bound to one optional field of collection `i`.
fn col_input(
	ctx: Ctx,
	i: usize,
	label: &'static str,
	placeholder: &'static str,
	get: fn(&CollectionSpec) -> Option<String>,
	set: fn(&mut CollectionSpec, Option<String>),
) -> impl IntoView {
	view! {
		<label class="label text-xs">{label}</label>
		<input
			class="input input-sm input-bordered w-full font-mono"
			placeholder=placeholder
			prop:value=move || ctx.col(i, get).flatten().unwrap_or_default()
			on:input=move |ev| ctx.set_col(i, |c| set(c, opt(event_target_value(&ev))))
		/>
	}
}

#[component]
fn CollectionEditor(ctx: Ctx, i: usize) -> impl IntoView {
	let nsid = Memo::new(move |_| ctx.col(i, |c| c.nsid.clone()).unwrap_or_default());
	let advanced = RwSignal::new(ctx.col_now(i, advanced_json).unwrap_or_default());
	let advanced_error = RwSignal::new(None::<String>);
	// Keep the JSON box in step when the spec changes elsewhere (fill, template).
	Effect::new(move |_| {
		let text = ctx.col(i, advanced_json).unwrap_or_default();
		advanced.set(text);
		advanced_error.set(None);
	});
	let account = RwSignal::new(String::new());

	let report = Memo::new(move |_| {
		let spec = ctx.col(i, Clone::clone)?;
		let recs = ctx.samples.with(|m| m.get(&spec.nsid).cloned())?;
		let refs = ctx.refs.get();
		let lookup = RefMap(&refs);
		Some(check_collection(&spec, &recs, Some(&lookup)))
	});

	let preview = move || {
		let spec = ctx.col(i, Clone::clone)?;
		let recs = report.get()?.shown;
		let app = ctx.draft.get();
		let refs = ctx.refs.get();
		let lookup = RefMap(&refs);
		let items = preview_items(&spec, &recs, now_ms(), 3);
		let cards = items
			.iter()
			.map(|it| card_view(it, Some(&app), Some(&spec), &lookup, &HashMap::new()))
			.collect::<Vec<_>>();
		let profiles = RwSignal::new(HashMap::new());
		Some(view! {
			<div class="flex flex-col gap-2">
				<h4 class="text-sm font-semibold">"Preview"</h4>
				{cards.into_iter().map(|c| view! { <Card c=c profiles=profiles /> }).collect_view()}
			</div>
		})
	};

	let checks = move || {
		report.get().map(|r| {
			let unsupported = r.unsupported.as_ref().map(|u| u.describe());
			let items = r
				.checks
				.into_iter()
				.map(|c| {
					let (mark, class) = match c.level {
						Level::Ok => ("✓", "text-success"),
						Level::Warn => ("!", "text-warning"),
						Level::Fail => ("✕", "text-error"),
					};
					view! {
						<li>
							<span class=class>{mark}</span>
							" "
							{c.text}
						</li>
					}
				})
				.collect_view();
			view! {
				<ul class="text-xs flex flex-col gap-0.5">{items}</ul>
				{unsupported.map(|u| view! { <p class="text-xs text-warning">{u}</p> })}
			}
		})
	};

	let find_templates = move |_| {
		let n = nsid.get_untracked();
		ctx.busy.set(true);
		spawn_local(async move {
			let t = developer_templates(&n).await;
			if t.is_empty() {
				ctx.error
					.set(Some(format!("The developer of {n} has published no app definition.")));
			} else {
				ctx.error.set(None);
				ctx.templates.set(t);
			}
			ctx.busy.set(false);
		});
	};

	view! {
		<div class="card card-border p-3 flex flex-col gap-2">
			<div class="flex items-center gap-2">
				<h3 class="font-semibold flex-1">{format!("Collection {}", i + 1)}</h3>
				<Show when=move || { ctx.draft.with(|d| d.collections.len()) > 1 }>
					<button
						class="btn btn-xs btn-ghost text-error"
						on:click=move |_| {
							ctx.draft
								.update(|d| {
									if i < d.collections.len() {
										d.collections.remove(i);
									}
								})
						}
					>
						"Remove"
					</button>
				</Show>
			</div>
			{col_input(
				ctx,
				i,
				"Collection (NSID)",
				"com.example.post",
				|c| Some(c.nsid.clone()),
				|c, v| c.nsid = v.unwrap_or_default(),
			)}
			<div class="flex flex-wrap gap-2 items-center">
				<button
					class="btn btn-xs btn-primary"
					disabled=move || ctx.busy.get()
					on:click=move |_| ctx.sample(i, opt(account.get_untracked()), true)
				>
					"Fill from records"
				</button>
				<button
					class="btn btn-xs"
					disabled=move || ctx.busy.get()
					on:click=move |_| ctx.sample(i, opt(account.get_untracked()), false)
				>
					"Test"
				</button>
				<button
					class="btn btn-xs btn-ghost"
					disabled=move || ctx.busy.get()
					on:click=find_templates
				>
					"Developer's templates"
				</button>
				<input
					class="input input-xs input-bordered flex-1 min-w-32"
					placeholder="sample account (optional)"
					prop:value=move || account.get()
					on:input=move |ev| account.set(event_target_value(&ev))
				/>
			</div>
			<p class="text-xs opacity-60">
				{move || ctx.sample_note.with(|m| m.get(&nsid.get()).cloned())}
			</p>
			{col_input(
				ctx,
				i,
				"Time field (empty: the record key's time)",
				"createdAt",
				|c| c.time.field.clone(),
				|c, v| c.time.field = v,
			)}
			{col_input(
				ctx,
				i,
				"Link ({did} and {rkey} are filled in)",
				"https://example.com/{did}/{rkey}",
				|c| c.link.clone(),
				|c, v| c.link = v,
			)}
			<div class="grid grid-cols-1 sm:grid-cols-2 gap-x-2">
				<div>
					{col_input(
						ctx,
						i,
						"Card title",
						"title",
						|c| c.card.title.clone(),
						|c, v| c.card.title = v,
					)}
				</div>
				<div>
					{col_input(
						ctx,
						i,
						"Card text",
						"text",
						|c| c.card.text.clone(),
						|c, v| c.card.text = v,
					)}
				</div>
				<div>
					{col_input(
						ctx,
						i,
						"Card image (blob)",
						"image",
						|c| c.card.image.clone(),
						|c, v| c.card.image = v,
					)}
				</div>
				<div>
					{col_input(
						ctx,
						i,
						"Image alt text",
						"image.alt",
						|c| c.card.image_alt.clone(),
						|c, v| c.card.image_alt = v,
					)}
				</div>
				<div>
					{col_input(
						ctx,
						i,
						"Shared link (when no link above)",
						"url",
						|c| c.card.external_url.clone(),
						|c, v| c.card.external_url = v,
					)}
				</div>
				<div>
					<label class="label text-xs">"Text format"</label>
					<select
						class="select select-sm select-bordered w-full"
						prop:value=move || {
							ctx.col(i, |c| c.card.text_format.clone())
								.flatten()
								.unwrap_or_else(|| "plain".into())
						}
						on:change=move |ev| {
							let v = event_target_value(&ev);
							ctx.set_col(i, |c| c.card.text_format = (v == "markdown").then_some(v));
						}
					>
						<option value="plain">"plain"</option>
						<option value="markdown">"markdown"</option>
					</select>
				</div>
			</div>
			<div class="flex flex-wrap gap-4 text-sm">
				<label class="flex items-center gap-1">
					<input
						type="checkbox"
						class="checkbox checkbox-xs"
						prop:checked=move || ctx.col(i, |c| c.tid_keys()).unwrap_or(false)
						on:change=move |ev| {
							let on = event_target_checked(&ev);
							ctx.set_col(i, |c| c.tid_keys = on.then_some(true));
						}
					/>
					"Only TID record keys"
				</label>
				<label class="flex items-center gap-1">
					<input
						type="checkbox"
						class="checkbox checkbox-xs"
						prop:checked=move || ctx.col(i, |c| c.unordered_keys()).unwrap_or(false)
						on:change=move |ev| {
							let on = event_target_checked(&ev);
							ctx.set_col(i, |c| c.unordered_keys = on.then_some(true));
						}
					/>
					"Keys are not time-ordered"
				</label>
			</div>
			<details>
				<summary class="text-xs cursor-pointer">
					"Filters, references, announcement (JSON)"
				</summary>
				<textarea
					class="textarea textarea-bordered font-mono text-xs w-full h-32"
					placeholder="{\"visibility\": [{\"field\": \"draft\", \"public\": [\"false\"], \"default\": \"false\"}]}"
					prop:value=move || advanced.get()
					on:input=move |ev| advanced.set(event_target_value(&ev))
					on:change=move |_| {
						let text = advanced.get_untracked();
						let mut err = None;
						ctx.set_col(
							i,
							|c| {
								if let Err(e) = apply_advanced(c, &text) {
									err = Some(e);
								}
							},
						);
						advanced_error.set(err);
					}
				/>
				{move || {
					advanced_error.get().map(|e| view! { <p class="text-xs text-error">{e}</p> })
				}}
			</details>
			{checks}
			{preview}
		</div>
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn advanced_round_trip() {
		let mut c = CollectionSpec::default();
		apply_advanced(&mut c, r#"{"visibility":[{"field":"draft","public":["false"],"default":"false"}],"announcement":"postRef"}"#)
			.unwrap();
		assert_eq!(c.visibility().len(), 1);
		assert_eq!(c.announcement.as_deref(), Some("postRef"));
		let text = advanced_json(&c);
		let mut d = CollectionSpec::default();
		apply_advanced(&mut d, &text).unwrap();
		assert_eq!(c, d);
		assert!(apply_advanced(&mut d, r#"{"nope":1}"#).is_err());
		apply_advanced(&mut d, "").unwrap();
		assert!(d.visibility.is_none());
	}
}
