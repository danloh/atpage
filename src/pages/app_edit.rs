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
use serde_json::Value;

use crate::feed::card::{RefMap, card_view, preview_items};
use crate::feed::catalog::{AppEntry, CollectionSpec, MAX_REFS, RefSpec, VisibilitySpec};
use crate::feed::check::{
	Level, SampleRecord, check_collection, prune_refs, sample_ref_uris, suggest_collection,
	with_ref_card,
};
use crate::feed::custom::{
	AppTemplate, MAX_CUSTOM_COLLECTIONS, create_custom_app, custom_app_id, custom_app_record,
	delete_custom_app, developer_templates, is_custom_key, parse_custom_app, parse_custom_draft,
	slugify, templates_from_input, update_custom_app,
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

/// A validation error without the record key it starts with
/// (`"draft.name: required"` → `"name: required"`): the page names the app.
fn unprefixed(key: &str, e: String) -> String {
	match e.strip_prefix(key).and_then(|r| r.strip_prefix('.')) {
		Some(rest) => rest.to_string(),
		None => e,
	}
}

fn blank_app() -> AppEntry {
	AppEntry {
		id: custom_app_id("draft"),
		name: String::new(),
		homepage: String::new(),
		description: None,
		description_i18n: None,
		default_enabled: false,
		collections: vec![CollectionSpec::default()],
	}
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
	// Back from JSON with an unfinished app: say what saving would refuse.
	let show_problems = RwSignal::new(false);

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
		show_problems.set(false);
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
		// Back to the form even when unfinished; saving checks everything.
		match parse_custom_draft(&k, &v) {
			Ok(mut app) => {
				show_problems.set(parse_custom_app(&k, &v).is_err());
				if app.collections.is_empty() {
					app.collections.push(CollectionSpec::default());
				}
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
				.set(Some("App id: lowercase letters, digits and dashes (-), at most 48, not starting or ending with a dash.".into()));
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
					// Turn the new app on, from settings just read: this page
					// may be the first one opened, and toggling on the defaults
					// would turn every other app off. Unread, leave them alone.
					if prior.is_none()
						&& let Ok(c) = feedmod::prefs::sync(Some(&a), &a.did).await
					{
						st.prefs_record.set(c.record);
						let dir = st.dir.get_untracked();
						let next = dir.with_app_enabled(&st.prefs(), &custom_app_id(&k), true);
						let _ = st.save_prefs(next).await;
					}
					go_apps();
				}
				Err(e) => ctx.error.set(Some(unprefixed(&k, e))),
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
				"), so it works in atpage.app too, and others can import it. Fields marked "
				<span class="text-error">"*"</span> " are required."
			</p>
			{move || {
				ctx.error
					.get()
					.map(|e| view! { <div class="alert alert-error whitespace-pre-line">{e}</div> })
			}}
			{move || {
				let app = show_problems.get().then(|| ctx.draft.get())?;
				let record = custom_app_record(&app, &now_iso(), None);
				let why = parse_custom_app("draft", &record).err().map(|e| unprefixed("draft", e))?;
				Some(
					view! { <div class="alert alert-warning">"Not ready to save yet: "{why}</div> },
				)
			}}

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
						"Add another collection"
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
			<label class="label">{label_text("Name *")}</label>
			<input
				class="input input-bordered w-full"
				maxlength="64"
				prop:value=move || d.with(|d| d.name.clone())
				on:input=move |ev| d.update(|d| d.name = event_target_value(&ev))
			/>
			<label class="label">{label_text("App id *")}</label>
			<p class="text-xs opacity-60">
				"Lowercase letters, digits and dashes (-). It names the record in your repo and can't be changed later."
			</p>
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
			<label class="label">{label_text("Homepage (https) *")}</label>
			<input
				class="input input-bordered w-full"
				placeholder="https://example.com"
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

/// A label; a trailing `" *"` marks a required field.
fn label_text(label: &'static str) -> impl IntoView {
	match label.strip_suffix(" *") {
		Some(l) => view! {
			{l}
			" "
			<span class="text-error">"*"</span>
		}
		.into_any(),
		None => label.into_any(),
	}
}

/// Under a collection (NSID) input: where to read its schema (new tab).
fn schema_link(nsid: impl Fn() -> String + Send + Sync + Copy + 'static) -> impl IntoView {
	move || {
		let n = nsid();
		let n = n.trim();
		(!n.is_empty()).then(|| {
			let href = format!(
				"https://lexicon.garden/search?q={}",
				js_sys::encode_uri_component(n).as_string().unwrap_or_default()
			);
			let label = format!("Schema of {n} on lexicon.garden ↗");
			view! {
				<a
					class="link text-xs opacity-70 w-fit"
					href=href
					target="_blank"
					rel="noopener noreferrer"
				>
					{label}
				</a>
			}
		})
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
		<label class="label text-xs">{label_text(label)}</label>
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
				"Collection (NSID) *",
				"com.example.post",
				|c| Some(c.nsid.clone()),
				|c, v| c.nsid = v.unwrap_or_default(),
			)}
			{schema_link(move || nsid.get())}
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
				"Link (placeholders: {did} {collection} {rkey} {uri}, or a reference's, e.g. {@list.uri})",
				"https://example.com/{did}/{rkey}",
				|c| c.link.clone(),
				|c, v| c.link = v,
			)}
			<p class="text-xs opacity-60">
				"The card needs a title, a text or an image (at least one)."
			</p>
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
			<FilterList ctx=ctx i=i at=RulesAt::Collection />
			<RefList ctx=ctx i=i />
			{checks}
			{preview}
		</div>
	}
}

/// Filters a record must pass (as the validator allows: 1–5 per list).
const MAX_FILTERS: usize = 5;

/// Which filter list a `FilterList` edits: the collection's own, or the
/// one of its reference `j` (applied to the referenced records).
#[derive(Clone, Copy)]
enum RulesAt {
	Collection,
	Ref(usize),
}

impl RulesAt {
	fn get(self, c: &CollectionSpec) -> Vec<VisibilitySpec> {
		match self {
			Self::Collection => c.visibility().to_vec(),
			Self::Ref(j) => c.refs().get(j).and_then(|r| r.visibility.clone()).unwrap_or_default(),
		}
	}

	/// Edits the list; an emptied list is dropped (the record has no `[]`).
	fn edit(self, c: &mut CollectionSpec, f: impl FnOnce(&mut Vec<VisibilitySpec>)) {
		let slot = match self {
			Self::Collection => &mut c.visibility,
			Self::Ref(j) => match c.refs.as_mut().and_then(|r| r.get_mut(j)) {
				Some(r) => &mut r.visibility,
				None => return,
			},
		};
		let mut list = slot.take().unwrap_or_default();
		f(&mut list);
		*slot = (!list.is_empty()).then_some(list);
	}
}

/// `"a, b"` ⇄ `["a", "b"]`.
fn split_values(s: &str) -> Vec<String> {
	s.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_string).collect()
}

/// The filter list `at` of collection `i`, one filter per box: a record is
/// shown only when its field holds one of the shown values.
#[component]
fn FilterList(ctx: Ctx, i: usize, at: RulesAt) -> impl IntoView {
	let n = Memo::new(move |_| ctx.col(i, |c| at.get(c).len()).unwrap_or(0));
	let cell = move |k: usize, f: fn(&VisibilitySpec) -> String| {
		move || ctx.col(i, |c| at.get(c).get(k).map(f)).flatten().unwrap_or_default()
	};
	let set = move |k: usize, f: Box<dyn FnOnce(&mut VisibilitySpec)>| {
		ctx.set_col(i, |c| {
			at.edit(c, |l| {
				if let Some(v) = l.get_mut(k) {
					f(v)
				}
			})
		});
	};
	let remove = move |k: usize| {
		ctx.set_col(i, |c| {
			at.edit(c, |l| {
				if k < l.len() {
					l.remove(k);
				}
			})
		})
	};
	let item = move |k: usize| {
		view! {
			<div class="rounded-box border border-base-300 p-2 flex flex-col gap-1">
				<div class="flex items-center">
					<span class="text-xs font-semibold flex-1">{format!("Filter {}", k + 1)}</span>
					<button
						class="btn btn-xs btn-ghost text-error"
						title="Remove this filter"
						on:click=move |_| remove(k)
					>
						"✕"
					</button>
				</div>
				<label class="flex flex-col gap-0.5">
					<span class="text-xs opacity-70">{label_text("Field *")}</span>
					<input
						class="input input-xs input-bordered w-full font-mono"
						placeholder="draft"
						prop:value=cell(k, |v| v.field.clone())
						on:input=move |ev| {
							let s = event_target_value(&ev).trim().to_string();
							set(k, Box::new(move |v| v.field = s));
						}
					/>
				</label>
				<label class="flex flex-col gap-0.5">
					<span class="text-xs opacity-70">
						{label_text("Shown values (comma-separated) *")}
					</span>
					// Parsed on change: a comma typed mid-list must not vanish.
					<input
						class="input input-xs input-bordered w-full font-mono"
						placeholder="false, no"
						prop:value=cell(k, |v| v.public.join(", "))
						on:change=move |ev| {
							let list = split_values(&event_target_value(&ev));
							set(k, Box::new(move |v| v.public = list));
						}
					/>
				</label>
				<label class="flex flex-col gap-0.5">
					<span class="text-xs opacity-70">"If the field is missing, take it as"</span>
					<input
						class="input input-xs input-bordered w-full font-mono"
						placeholder="false"
						prop:value=cell(k, |v| v.default.clone())
						on:input=move |ev| {
							let s = event_target_value(&ev);
							set(k, Box::new(move |v| v.default = s));
						}
					/>
				</label>
			</div>
		}
	};
	let add = move |_| {
		ctx.set_col(i, |c| {
			at.edit(c, |l| {
				l.push(VisibilitySpec {
					field: String::new(),
					public: Vec::new(),
					default: String::new(),
				})
			})
		})
	};
	let (title, help) = match at {
		RulesAt::Collection => {
			("Filters", "Show a record only when its field holds one of the shown values.")
		}
		RulesAt::Ref(_) => ("Filters on the referenced record", ""),
	};
	view! {
		<div class="flex flex-col gap-1">
			<div class="flex items-center gap-2">
				<h4 class="text-xs font-semibold flex-1">{title}</h4>
				<Show when=move || { n.get() < MAX_FILTERS }>
					<button class="btn btn-xs btn-ghost" on:click=add>
						"+ Add filter"
					</button>
				</Show>
			</div>
			{(!help.is_empty()).then(|| view! { <p class="text-xs opacity-60">{help}</p> })}
			{move || (0..n.get()).map(item).collect_view()}
		</div>
	}
}

/// The references of collection `i`, one per box: records it points to,
/// whose fields the card can show as `@name.path`.
#[component]
fn RefList(ctx: Ctx, i: usize) -> impl IntoView {
	let n = Memo::new(move |_| ctx.col(i, |c| c.refs().len()).unwrap_or(0));
	let cell = move |j: usize, f: fn(&RefSpec) -> String| {
		move || ctx.col(i, |c| c.refs().get(j).map(f)).flatten().unwrap_or_default()
	};
	let set = move |j: usize, f: Box<dyn FnOnce(&mut RefSpec)>| {
		ctx.set_col(i, |c| {
			if let Some(r) = c.refs.as_mut().and_then(|l| l.get_mut(j)) {
				f(r)
			}
		});
	};
	let text = move |j: usize,
	                 label: &'static str,
	                 placeholder: &'static str,
	                 get: fn(&RefSpec) -> String,
	                 put: fn(&mut RefSpec, String)| {
		view! {
			<label class="flex flex-col gap-0.5">
				<span class="text-xs opacity-70">{label_text(label)}</span>
				<input
					class="input input-xs input-bordered w-full font-mono"
					placeholder=placeholder
					prop:value=cell(j, get)
					on:input=move |ev| {
						let s = event_target_value(&ev).trim().to_string();
						set(j, Box::new(move |r| put(r, s)));
					}
				/>
			</label>
		}
	};
	let remove = move |j: usize| {
		ctx.set_col(i, |c| {
			let mut l = c.refs.take().unwrap_or_default();
			if j < l.len() {
				l.remove(j);
			}
			c.refs = (!l.is_empty()).then_some(l);
		})
	};
	let item = move |j: usize| {
		view! {
			<div class="rounded-box border border-base-300 p-2 flex flex-col gap-1">
				<div class="flex items-center">
					<span class="text-xs font-semibold flex-1">
						{format!("Reference {}", j + 1)}
					</span>
					<button
						class="btn btn-xs btn-ghost text-error"
						title="Remove this reference"
						on:click=move |_| remove(j)
					>
						"✕"
					</button>
				</div>
				{text(
					j,
					"Name (used as @name in the card) *",
					"book",
					|r| r.name.clone(),
					|r, s| r.name = s,
				)}
				{text(
					j,
					"Field holding the link *",
					"subject",
					|r| r.field.clone(),
					|r, s| r.field = s,
				)}
				{text(
					j,
					"Collection of the referenced record (NSID) *",
					"com.example.book",
					|r| r.collection.clone(),
					|r, s| r.collection = s,
				)}
				{schema_link(move || {
					ctx.col(i, |c| c.refs().get(j).map(|r| r.collection.clone()))
						.flatten()
						.unwrap_or_default()
				})}
				<label class="flex items-center gap-1 text-xs">
					<input
						type="checkbox"
						class="checkbox checkbox-xs"
						prop:checked=move || {
							ctx.col(i, |c| c.refs().get(j).and_then(|r| r.same_repo))
								.flatten()
								.unwrap_or(false)
						}
						on:change=move |ev| {
							let on = event_target_checked(&ev);
							set(j, Box::new(move |r| r.same_repo = on.then_some(true)));
						}
					/>
					"Only from the same account"
				</label>
				<div class="pl-2 border-l border-base-300">
					<FilterList ctx=ctx i=i at=RulesAt::Ref(j) />
				</div>
			</div>
		}
	};
	let add = move |_| {
		ctx.set_col(i, |c| {
			c.refs.get_or_insert_with(Vec::new).push(RefSpec {
				name: String::new(),
				field: String::new(),
				collection: String::new(),
				same_repo: None,
				visibility: None,
			})
		})
	};
	view! {
		<div class="flex flex-col gap-1">
			<div class="flex items-center gap-2">
				<h4 class="text-xs font-semibold flex-1">"References"</h4>
				<Show when=move || { n.get() < MAX_REFS }>
					<button class="btn btn-xs btn-ghost" on:click=add>
						"+ Add reference"
					</button>
				</Show>
			</div>
			<p class="text-xs opacity-60">
				"A record this one points to (an at:// link or strong ref in the field). The card shows its fields as "
				<code>"@name.path"</code> ", e.g. " <code>"@book.title"</code> "."
			</p>
			{move || (0..n.get()).map(item).collect_view()}
		</div>
	}
}
