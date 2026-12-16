//! `/page/:name/:rkey`: a topic page, assembled in the browser from public
//! records (viewable signed out). The owner and editors add entries, label,
//! hide and reorder them; anyone signed in can follow the page.

use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::hooks::use_params_map;

use crate::core::lexicon::{PageLabel, ViewPrefs};
use crate::core::page::PageEntry;
use crate::feed::card::time_ago;
use crate::feed::text::blob_thumb_url;
use crate::pagekit::load::{LoadedPage, load_page};
use crate::pagekit::positions::{Positioned, plan_move_within};
use crate::pagekit::resolve::{Collect, resolve_input, subject_value};
use crate::pagekit::writes::{
	ItemInput, ReviewInput, StrongRef, add_item, delete_item, follow_page, follows, owner_decides,
	unfollow_page, update_item, write_reviews,
};
use crate::pagekit::{label_color, page_share_url, page_tags, page_uri};
use crate::pages::nav::Nav;
use crate::pages::subject::{LinkView, SubjectBody};
use crate::resources::auth::{ProfileRes, current_session, session};
use crate::xrpc::{identity, now_ms, split_at_uri};

/// Shared state of the page screen.
#[derive(Clone, Copy)]
struct Ctx {
	page: RwSignal<Option<Arc<LoadedPage>>>,
	error: RwSignal<Option<String>>,
	busy: RwSignal<bool>,
	reload: Callback<()>,
}

impl Ctx {
	/// Runs a write, then reloads the page (or shows the error).
	fn act<F>(&self, f: F)
	where
		F: std::future::Future<Output = Result<(), String>> + 'static,
	{
		let c = *self;
		c.busy.set(true);
		c.error.set(None);
		spawn_local(async move {
			let res = f.await;
			c.busy.set(false);
			match res {
				Ok(()) => c.reload.run(()),
				Err(e) => c.error.set(Some(e)),
			}
		});
	}
}

fn name_of(profiles: &std::collections::HashMap<String, ProfileRes>, did: &str) -> String {
	profiles.get(did).map(|p| p.name()).unwrap_or_else(|| did.to_string())
}

fn handle_or_did(profiles: &std::collections::HashMap<String, ProfileRes>, did: &str) -> String {
	profiles
		.get(did)
		.map(|p| p.handle.clone())
		.filter(|h| h != "handle.invalid")
		.unwrap_or_else(|| did.to_string())
}

#[component]
pub fn TopicPage() -> impl IntoView {
	let params = use_params_map();
	let auth = session();
	let page = RwSignal::new(None::<Arc<LoadedPage>>);
	let error = RwSignal::new(None::<String>);
	let load_error = RwSignal::new(None::<String>);
	let busy = RwSignal::new(false);
	let loading = RwSignal::new(true);
	let view_prefs = RwSignal::new(None::<ViewPrefs>);
	let following = RwSignal::new(None::<bool>);
	let generation = StoredValue::new(0u64);

	let load = move || {
		let name = params.with_untracked(|p| p.get("name")).unwrap_or_default();
		let rkey = params.with_untracked(|p| p.get("rkey")).unwrap_or_default();
		let viewer = auth.get_untracked().did;
		let view = view_prefs.get_untracked();
		generation.update_value(|g| *g += 1);
		let generation_now = generation.get_value();
		loading.set(true);
		spawn_local(async move {
			let res = async {
				let did = identity::resolve_actor(&name).await?;
				load_page(
					&page_uri(&did, &rkey),
					(!viewer.is_empty()).then_some(viewer.as_str()),
					view,
					None,
				)
				.await
			}
			.await;
			if generation.try_get_value() != Some(generation_now) {
				return;
			}
			loading.set(false);
			match res {
				Ok(p) => {
					load_error.set(None);
					let uri = p.uri.clone();
					let curator = p.is_curator(&viewer);
					page.set(Some(Arc::new(p)));
					if !viewer.is_empty() && !curator && following.get_untracked().is_none() {
						let f = follows(&viewer)
							.await
							.map(|f| f.iter().any(|(s, _)| *s == uri))
							.unwrap_or(false);
						following.set(Some(f));
					}
				}
				Err(e) => load_error.set(Some(e.to_string())),
			}
		});
	};
	let ctx = Ctx { page, error, busy, reload: Callback::new(move |_| load()) };
	Effect::new(move |_| {
		params.track();
		auth.with(|a| a.did.clone());
		load();
	});

	// the "Add entry" form, opened from the header row
	let add_open = RwSignal::new(false);
	let header = move || {
		page.get().map(|p| {
			let viewer = auth.get().did;
			let owner = p.owner().to_string();
			let owner_name = name_of(&p.profiles, &owner);
			let owner_link = crate::helper::base::href(&format!("/{}", handle_or_did(&p.profiles, &owner)));
			let cover = p.value.get("cover").and_then(|c| blob_thumb_url(&owner, c));
			let description = p.page.description.clone().unwrap_or_default();
			let tags = page_tags(&p.value);
			let editors = p
				.assembly
				.editors
				.iter()
				.map(|d| (name_of(&p.profiles, d), crate::helper::base::href(&format!("/{}", handle_or_did(&p.profiles, d)))))
				.collect::<Vec<_>>();
			let mode = p.assembly.mode.clone();
			let is_owner = viewer == owner;
			let can_follow = !viewer.is_empty() && !p.is_curator(&viewer);
			let can_add = p.is_curator(&viewer);
			let share = page_share_url(&handle_or_did(&p.profiles, &owner), p.rkey());
			let edit_href = crate::helper::base::href(&format!("/page-edit?uri={}", crate::feed::text::js_encode(&p.uri)));
			let uri = p.uri.clone();
			let notices = {
				let mut n = Vec::new();
				if mode == "open" {
					n.push("This page takes suggestions from anyone; this app shows the entries of its owner and editors only.".to_string());
				}
				if p.gathered.truncated {
					n.push("Some older entries may be missing (a collector has many records).".into());
				}
				if !p.gathered.unreachable.is_empty() {
					n.push(format!("{} editor repo(s) could not be read.", p.gathered.unreachable.len()));
				}
				n
			};
			view! {
				<header class="flex flex-col gap-2">
					{cover.map(|c| view! { <img class="w-full max-h-56 object-cover rounded" src=c /> })}
					<h1 class="text-2xl font-bold break-words">{p.page.title.clone()}</h1>
					<div class="flex flex-wrap gap-x-2 gap-y-1 items-center">
						<span class="text-sm opacity-80 mr-1">
							"by "<a class="link" href=owner_link>{owner_name}</a>
							{(!editors.is_empty()).then(|| view! {
								<span>" · editors: "</span>
								{editors.into_iter().map(|(n, h)| view! { <a class="link mr-1" href=h>{n}</a> }).collect_view()}
							})}
						</span>
						{is_owner.then(|| view! { <a class="btn btn-xs btn-ghost" href=edit_href>"Edit"</a> })}
						{can_follow.then(|| {
							let uri = uri.clone();
							view! {
								<button
									class="btn btn-xs btn-ghost"
									disabled=move || busy.get() || following.get().is_none()
									on:click=move |_| {
										let uri = uri.clone();
										let on = following.get_untracked() == Some(true);
										let a = current_session();
										busy.set(true);
										spawn_local(async move {
											let r = if on {
												unfollow_page(&a, &uri).await
											} else {
												follow_page(&a, &uri).await.map(|_| ())
											};
											busy.set(false);
											match r {
												Ok(()) => following.set(Some(!on)),
												Err(e) => error.set(Some(e.to_string())),
											}
										});
									}
								>
									{move || if following.get() == Some(true) { "Following ✓" } else { "Follow" }}
								</button>
							}
						})}
						<button
							class="btn btn-xs btn-ghost"
							on:click=move |_| {
								let _ = window().navigator().clipboard().write_text(&share);
							}
						>
							"Copy link"
						</button>
						{can_add.then(|| view! {
							<button
								class="btn btn-xs btn-ghost"
								class=("btn-active", move || add_open.get())
								on:click=move |_| add_open.update(|o| *o = !*o)
							>
								"Add entry"
							</button>
						})}
					</div>
					{(!description.is_empty()).then(|| view! { <p class="whitespace-pre-line break-words">{description}</p> })}
					{(!tags.is_empty()).then(|| view! {
						<div class="flex flex-wrap gap-1">
							{tags.into_iter().map(|t| view! { <span class="badge badge-ghost badge-sm">{format!("#{t}")}</span> }).collect_view()}
						</div>
					})}
					{notices.into_iter().map(|n| view! { <div class="alert alert-info text-sm">{n}</div> }).collect_view()}
				</header>
			}
		})
	};

	let view_bar = move || {
		page.get().map(|p| {
			let v = p.assembly.view.clone();
			let has_labels = !p.page.labels.is_empty();
			let set = move |f: fn(&mut ViewPrefs, String), value: String| {
				view_prefs.update(|vp| f(vp.get_or_insert_with(ViewPrefs::default), value));
				load();
			};
			let select = move |label: &'static str,
			                   current: String,
			                   options: Vec<(&'static str, &'static str)>,
			                   f: fn(&mut ViewPrefs, String)| {
				view! {
					<label class="flex items-center gap-1 text-xs">
						{label}
						<select
							class="select select-xs select-bordered"
							on:change=move |ev| set(f, event_target_value(&ev))
						>
							{options
								.into_iter()
								.map(|(v, l)| view! { <option value=v selected=current == v>{l}</option> })
								.collect_view()}
						</select>
					</label>
				}
			};
			let mut group_opts = vec![("none", "none")];
			if has_labels {
				group_opts.push(("label", "label"));
			}
			view! {
				<div class="flex flex-wrap gap-3 items-center">
					{select("Group", v.group_by.clone(), group_opts, |vp, x| vp.group_by = Some(x))}
					{select(
						"Sort",
						v.sort.clone(),
						vec![("collectedAt", "collected"), ("subjectTime", "published"), ("manual", "manual")],
						|vp, x| vp.sort = Some(x),
					)}
					{(v.sort != "manual").then(|| select(
						"Order",
						v.direction.clone(),
						vec![("desc", "newest first"), ("asc", "oldest first")],
						|vp, x| vp.direction = Some(x),
					))}
					<Show when=move || view_prefs.with(Option::is_some)>
						<button class="btn btn-xs btn-ghost" on:click=move |_| { view_prefs.set(None); load(); }>"Page default"</button>
					</Show>
				</div>
			}
		})
	};

	let body = move || {
		page.get().map(|p| {
			if p.owner_hidden {
				return view! { <div class="alert">"The owner of this page asks to be shown only to signed-in people. Sign in to view it."</div> }.into_any();
			}
			let viewer = auth.get().did;
			let curator = p.is_curator(&viewer);
			let layout = p.page.layout.clone().unwrap_or_else(|| "list".into());
			let manual = p.assembly.view.sort == "manual";
			let grouped = p.assembly.view.group_by == "label";
			let full: Vec<Positioned> = p
				.assembly
				.entries
				.iter()
				.map(|e| Positioned { uri: e.uri.clone(), cid: e.cid.clone(), position: e.position.clone() })
				.collect();
			let full = Arc::new(full);
			let groups = p
				.assembly
				.groups
				.iter()
				.map(|g| {
					let label = g.label.as_ref().and_then(|id| p.page.labels.iter().find(|l| &l.id == id).cloned());
					let entries: Vec<PageEntry> =
						g.entries.iter().filter_map(|i| p.assembly.entries.get(*i as usize).cloned()).collect();
					(label, entries)
				})
				.collect::<Vec<_>>();
			let empty = p.assembly.entries.is_empty();
			let board = layout == "board";
			let container = if board { "flex gap-3 overflow-x-auto pb-2 items-start" } else { "flex flex-col gap-4" };
			let group_class = if board { "flex flex-col gap-2 w-80 shrink-0" } else { "flex flex-col gap-2" };
			let views = groups
				.into_iter()
				.map(|(label, entries)| {
					let siblings: Vec<Positioned> = entries
						.iter()
						.map(|e| Positioned { uri: e.uri.clone(), cid: e.cid.clone(), position: e.position.clone() })
						.collect();
					let siblings = Arc::new(siblings);
					let heading = (grouped || board).then(|| match &label {
						Some(l) => view! {
							<h2 class="font-semibold flex items-center gap-2">
								<span class="w-3 h-3 rounded-full inline-block" style=format!("background:{}", label_color(l.color.as_deref()))></span>
								{l.name.clone()}
							</h2>
						}
						.into_any(),
						None => view! { <h2 class="font-semibold opacity-70">{if grouped { "Other" } else { "Entries" }}</h2> }.into_any(),
					});
					let n = entries.len();
					let mut last_day = String::new();
					let cards = entries
						.into_iter()
						.enumerate()
						.map(|(i, e)| {
							let day = e.sort_at.get(..10).unwrap_or_default().to_string();
							let day_heading = (layout == "timeline" && day != last_day).then(|| {
								last_day = day.clone();
								let note = p
									.value
									.get("dateNotes")
									.and_then(|d| d.as_array())
									.and_then(|a| a.iter().find(|n| n.get("date").and_then(|x| x.as_str()) == Some(&day)))
									.and_then(|n| n.get("description").and_then(|x| x.as_str()))
									.map(str::to_string);
								view! {
									<div class="mt-2">
										<div class="text-sm font-bold">{day.clone()}</div>
										{note.map(|n| view! { <p class="text-sm opacity-80 whitespace-pre-line">{n}</p> })}
									</div>
								}
							});
							let mv = manual.then(|| (full.clone(), siblings.clone(), i, n));
							view! {
								{day_heading}
								<EntryCard ctx=ctx page=p.clone() entry=e curator=curator viewer=viewer.clone() qa=layout == "qa" mv=mv />
							}
						})
						.collect_view();
					view! { <section class=group_class>{heading}{cards}</section> }
				})
				.collect_view();
			view! {
				<div class=container>{views}</div>
				{empty.then(|| view! { <p class="opacity-70 text-sm">"No entries yet."</p> })}
				{(curator && !p.hidden.is_empty()).then(|| view! { <HiddenList ctx=ctx page=p.clone() /> })}
			}
			.into_any()
		})
	};

	let can_add = move || page.with(|p| p.as_ref().is_some_and(|p| p.is_curator(&auth.get().did)));

	view! {
		<Title text=move || page.with(|p| p.as_ref().map(|p| format!("{} · atpage", p.page.title)).unwrap_or_else(|| "Page · atpage".into())) />
		<Nav active="/pages" />
		<div class="flex flex-col gap-4 p-2 mx-auto max-w-2xl w-full">
			{move || load_error.get().map(|e| view! { <div class="alert alert-error">{format!("This page could not be loaded: {e}")}</div> })}
			{header}
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			<Show when=can_add>
				<AddEntry ctx=ctx open=add_open />
			</Show>
			{view_bar}
			<Show when=move || loading.get()>
				<span class="loading loading-dots self-center"></span>
			</Show>
			{body}
		</div>
	}
}

/// Checkboxes for a page's labels.
#[component]
fn LabelPicker(labels: Vec<PageLabel>, selected: RwSignal<Vec<String>>) -> impl IntoView {
	(!labels.is_empty()).then(|| {
		view! {
			<div class="flex flex-wrap gap-2">
				{labels
					.into_iter()
					.map(|l| {
						let id = l.id.clone();
						let id2 = l.id.clone();
						view! {
							<label class="flex items-center gap-1 text-sm">
								<input
									type="checkbox"
									class="checkbox checkbox-xs"
									prop:checked=move || selected.with(|s| s.contains(&id))
									on:change=move |ev| {
										let on = event_target_checked(&ev);
										selected.update(|s| {
											s.retain(|x| *x != id2);
											if on {
												s.push(id2.clone());
											}
										});
									}
								/>
								<span class="w-2 h-2 rounded-full inline-block" style=format!("background:{}", label_color(l.color.as_deref()))></span>
								{l.name}
							</label>
						}
					})
					.collect_view()}
			</div>
		}
	})
}

type Move = Option<(Arc<Vec<Positioned>>, Arc<Vec<Positioned>>, usize, usize)>;

#[component]
fn EntryCard(
	ctx: Ctx,
	page: Arc<LoadedPage>,
	entry: PageEntry,
	curator: bool,
	viewer: String,
	qa: bool,
	mv: Move,
) -> impl IntoView {
	let subject = page.subjects.get(&entry.subject_key).cloned();
	let credited = entry.original_collector.clone().unwrap_or_else(|| entry.collector.clone());
	let collector_name = name_of(&page.profiles, &credited);
	let collector_href =
		crate::helper::base::href(&format!("/{}", handle_or_did(&page.profiles, &credited)));
	let when = time_ago(&entry.collected_at, now_ms());
	let labels: Vec<PageLabel> = entry
		.labels
		.iter()
		.filter_map(|id| page.page.labels.iter().find(|l| &l.id == id).cloned())
		.collect();
	let item = StrongRef { uri: entry.uri.clone(), cid: entry.cid.clone() };
	let own = split_at_uri(&entry.uri).is_some_and(|(d, _, _)| d == viewer);
	let od = owner_decides(&page.uri, page.owner(), &page.gathered.reviews, &item, &viewer);
	let can_hide = curator && entry.collector != page.owner() && !od.decision;
	let can_label = curator && !od.labels && !page.page.labels.is_empty();
	let can_move = curator && !od.position && mv.is_some();
	let editing = RwSignal::new(false);
	let relabeling = RwSignal::new(false);
	let page_uri = page.uri.clone();
	let reviews = page.gathered.reviews.clone();

	let review = {
		let page_uri = page_uri.clone();
		let item = item.clone();
		let reviews = reviews.clone();
		move |decision: &str, labels: Option<Vec<String>>, position: Option<String>| {
			let input = ReviewInput {
				page: page_uri.clone(),
				item: item.clone(),
				decision: decision.into(),
				labels,
				position,
			};
			let reviews = reviews.clone();
			ctx.act(async move {
				write_reviews(&current_session(), &[input], &reviews)
					.await
					.map_err(|e| e.to_string())
			});
		}
	};
	let review_hide = review.clone();
	let review_labels = review.clone();

	let (first, last) = mv.as_ref().map_or((true, true), |(_, _, i, n)| (*i == 0, i + 1 == *n));
	let move_by = {
		let page_uri = page_uri.clone();
		let reviews = reviews.clone();
		move |delta: isize| {
			let Some((full, siblings, i, n)) = mv.clone() else { return };
			let to = i as isize + delta;
			if to < 0 || to as usize >= n {
				return;
			}
			let writes = match plan_move_within(&full, &siblings, i, to as usize) {
				Ok(w) => w,
				Err(e) => {
					ctx.error.set(Some(e));
					return;
				}
			};
			let inputs: Vec<ReviewInput> = writes
				.into_iter()
				.map(|w| ReviewInput {
					page: page_uri.clone(),
					item: StrongRef { uri: w.uri, cid: w.cid },
					decision: "none".into(),
					labels: None,
					position: Some(w.position),
				})
				.collect();
			let reviews = reviews.clone();
			ctx.act(async move {
				write_reviews(&current_session(), &inputs, &reviews)
					.await
					.map_err(|e| e.to_string())
			});
		}
	};
	let move_up = move_by.clone();

	let current_item = page.gathered.items.iter().find(|i| i.uri == entry.uri).cloned();
	let delete_uri = entry.uri.clone();
	let all_labels = page.page.labels.clone();
	let all_labels2 = page.page.labels.clone();
	let entry_labels = entry.labels.clone();

	view! {
		<article class="card card-border bg-base-100 p-3 flex flex-col gap-2 break-words">
			{entry.title.clone().map(|t| {
				let class = if qa { "font-bold text-lg" } else { "font-bold" };
				view! { <h3 class=class>{t}</h3> }
			})}
			{match subject {
				Some(s) => view! { <SubjectBody s=s /> }.into_any(),
				None => view! { <p class="text-sm opacity-60">"Loading…"</p> }.into_any(),
			}}
			{entry.note.clone().map(|n| view! { <p class="text-sm whitespace-pre-line border-l-2 border-base-300 pl-2">{n}</p> })}
			{(!labels.is_empty()).then(|| view! {
				<div class="flex flex-wrap gap-1">
					{labels.into_iter().map(|l| view! {
						<span class="badge badge-sm text-white" style=format!("background:{}", label_color(l.color.as_deref()))>{l.name}</span>
					}).collect_view()}
				</div>
			})}
			// no opacity here: it would trap the menu's z-index under the next card
			<footer class="flex flex-wrap items-center gap-2 text-xs">
				<span class="opacity-80">"collected by "<a class="link" href=collector_href>{collector_name}</a>" · "{when}</span>
				<span class="flex-1"></span>
				{can_move.then(|| view! {
					<button class="btn btn-xs btn-ghost" title="Move up" disabled=move || first || ctx.busy.get() on:click=move |_| move_up(-1)>"▲"</button>
					<button class="btn btn-xs btn-ghost" title="Move down" disabled=move || last || ctx.busy.get() on:click=move |_| move_by(1)>"▼"</button>
				})}
				{can_label.then(|| view! { <button class="btn btn-xs btn-ghost" on:click=move |_| relabeling.update(|x| *x = !*x)>"Labels"</button> })}
				{(own || can_hide).then(|| view! {
					// A focus dropdown: it closes when focus leaves it; items blur to close it.
					<div class="dropdown dropdown-end">
						<div tabindex="0" role="button" class="btn btn-xs btn-ghost px-1" title="More" aria-label="More">"⋯"</div>
						<ul tabindex="-1" class="dropdown-content menu menu-sm bg-base-100 rounded-box shadow border border-base-300 z-50 w-32 p-1 mt-1">
							{can_hide.then(|| view! {
								<li>
									<button
										class="text-error"
										disabled=move || ctx.busy.get()
										on:click=move |_| {
											blur_active();
											if window().confirm_with_message("Hide this entry from the page?").unwrap_or(false) {
												review_hide("hide", None, None);
											}
										}
									>
										"Hide"
									</button>
								</li>
							})}
							{own.then(|| view! {
							<li>
								<button on:click=move |_| {
									blur_active();
									editing.update(|x| *x = !*x);
								}>
									{move || if editing.get() { "Close editor" } else { "Edit" }}
								</button>
							</li>
							<li>
								<button
									class="text-error"
									disabled=move || ctx.busy.get()
									on:click=move |_| {
										blur_active();
										if window().confirm_with_message("Delete your entry?").unwrap_or(false) {
											let uri = delete_uri.clone();
											ctx.act(async move { delete_item(&current_session(), &uri).await.map_err(|e| e.to_string()) });
										}
									}
								>
									"Delete"
								</button>
							</li>
							})}
						</ul>
					</div>
				})}
			</footer>
			<Show when=move || relabeling.get()>
				{
					let selected = RwSignal::new(entry_labels.clone());
					let review_labels = review_labels.clone();
					view! {
						<div class="flex flex-col gap-2 border-t border-base-300 pt-2">
							<LabelPicker labels=all_labels.clone() selected=selected />
							<button
								class="btn btn-xs btn-primary self-start"
								disabled=move || ctx.busy.get()
								on:click=move |_| review_labels("none", Some(selected.get_untracked()), None)
							>
								"Save labels"
							</button>
						</div>
					}
				}
			</Show>
			<Show when=move || editing.get()>
				{current_item.clone().map(|cur| view! { <EditEntry ctx=ctx current=cur labels=all_labels2.clone() editing=editing /> })}
			</Show>
		</article>
	}
}

/// Drops focus, which closes a focus dropdown.
fn blur_active() {
	use wasm_bindgen::JsCast;
	if let Some(el) =
		document().active_element().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
	{
		let _ = el.blur();
	}
}

/// Edits one's own entry: title, note, labels.
#[component]
fn EditEntry(
	ctx: Ctx,
	current: crate::core::feed::RawRecord,
	labels: Vec<PageLabel>,
	editing: RwSignal<bool>,
) -> impl IntoView {
	let v = &current.value;
	let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
	let title = RwSignal::new(get("title"));
	let note = RwSignal::new(get("note"));
	let selected = RwSignal::new(
		v.get("labels")
			.and_then(|l| l.as_array())
			.map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>())
			.unwrap_or_default(),
	);
	let save = move |_| {
		let cur = current.clone();
		let input = ItemInput {
			page: cur.value.get("page").and_then(|x| x.as_str()).unwrap_or_default().into(),
			subject: cur.value.get("subject").cloned().unwrap_or_default(),
			labels: selected.get_untracked(),
			title: title.get_untracked(),
			note: note.get_untracked(),
		};
		ctx.act(async move {
			update_item(&current_session(), &cur, &input)
				.await
				.map(|_| ())
				.map_err(|e| e.to_string())
		});
	};
	view! {
		<div class="flex flex-col gap-2 border-t border-base-300 pt-2">
			<EntryFields title=title note=note />
			<LabelPicker labels=labels selected=selected />
			<div class="flex gap-2">
				<button class="btn btn-xs btn-primary" disabled=move || ctx.busy.get() on:click=save>"Save entry"</button>
				<button class="btn btn-xs btn-ghost" on:click=move |_| editing.set(false)>"Cancel"</button>
			</div>
		</div>
	}
}

#[component]
fn EntryFields(title: RwSignal<String>, note: RwSignal<String>) -> impl IntoView {
	view! {
		<input
			class="input input-sm input-bordered w-full"
			placeholder="Heading (optional; the question on a Q&A page)"
			maxlength="300"
			prop:value=move || title.get()
			on:input=move |ev| title.set(event_target_value(&ev))
		/>
		<textarea
			class="textarea textarea-bordered w-full text-sm"
			placeholder="Your note (optional)"
			maxlength="1000"
			prop:value=move || note.get()
			on:input=move |ev| note.set(event_target_value(&ev))
		></textarea>
	}
}

/// Adds an entry: a pasted link or at:// URI.
#[component]
fn AddEntry(ctx: Ctx, open: RwSignal<bool>) -> impl IntoView {
	let input = RwSignal::new(String::new());
	let found = RwSignal::new(None::<Collect>);
	let title = RwSignal::new(String::new());
	let note = RwSignal::new(String::new());
	let selected = RwSignal::new(Vec::<String>::new());
	let reset = move || {
		input.set(String::new());
		found.set(None);
		title.set(String::new());
		note.set(String::new());
		selected.set(Vec::new());
	};
	let look_up = move |_| {
		let text = input.get_untracked();
		ctx.busy.set(true);
		ctx.error.set(None);
		spawn_local(async move {
			match resolve_input(&text).await {
				Ok(c) => found.set(Some(c)),
				Err(e) => ctx.error.set(Some(e.to_string())),
			}
			ctx.busy.set(false);
		});
	};
	let add = move |_| {
		let Some(c) = found.get_untracked() else { return };
		let Some(p) = ctx.page.get_untracked() else { return };
		let (t, n, l) = (title.get_untracked(), note.get_untracked(), selected.get_untracked());
		reset();
		open.set(false);
		ctx.act(async move {
			let a = current_session();
			let subject = subject_value(&a, &c).await;
			let input = ItemInput { page: p.uri.clone(), subject, labels: l, title: t, note: n };
			add_item(&a, &input).await.map(|_| ()).map_err(|e| e.to_string())
		});
	};
	let preview = move || {
		found.get().map(|c| match c {
			Collect::Record { r, collection } => view! {
				<div class="text-sm">
					<span class="badge badge-sm badge-ghost mr-1">{collection}</span>
					<span class="break-all">{r.uri}</span>
				</div>
			}
			.into_any(),
			Collect::Link(l) => view! {
				<LinkView uri=l.uri title=l.title description=l.description site_name=l.site_name thumb=l.image />
			}
			.into_any(),
		})
	};
	let labels =
		move || ctx.page.with(|p| p.as_ref().map(|p| p.page.labels.clone()).unwrap_or_default());
	view! {
		<Show when=move || open.get()>
			<div class="card card-border p-3 flex flex-col gap-2">
				<div class="flex gap-2">
					<input
						class="input input-sm input-bordered flex-1"
						placeholder="Paste a Bluesky post link, any web link, or an at:// URI"
						prop:value=move || input.get()
						on:input=move |ev| {
							input.set(event_target_value(&ev));
							found.set(None);
						}
					/>
					<button class="btn btn-sm" disabled=move || ctx.busy.get() on:click=look_up>"Look up"</button>
				</div>
				{preview}
				<Show when=move || found.with(Option::is_some)>
					<EntryFields title=title note=note />
					{move || view! { <LabelPicker labels=labels() selected=selected /> }}
				</Show>
				<div class="flex gap-2 items-center">
					<Show when=move || found.with(Option::is_some)>
						<button class="btn btn-sm btn-primary" disabled=move || ctx.busy.get() on:click=add>"Add"</button>
					</Show>
					<button class="btn btn-sm btn-ghost" on:click=move |_| { reset(); open.set(false); }>"Cancel"</button>
				</div>
			</div>
		</Show>
	}
}

/// Entries hidden by reviews, for the owner and editors.
#[component]
fn HiddenList(ctx: Ctx, page: Arc<LoadedPage>) -> impl IntoView {
	let rows = page
		.hidden
		.iter()
		.map(|h| {
			let subject = h.item.value.get("subject");
			let what = subject
				.and_then(|s| s.get("uri").or_else(|| s.get("ref").and_then(|r| r.get("uri"))))
				.and_then(|u| u.as_str())
				.unwrap_or_default()
				.to_string();
			let who = name_of(&page.profiles, &h.collector);
			let input = ReviewInput {
				page: page.uri.clone(),
				item: StrongRef { uri: h.item.uri.clone(), cid: h.item.cid.clone() },
				decision: "accept".into(),
				labels: None,
				position: None,
			};
			let reviews = page.gathered.reviews.clone();
			view! {
				<li class="flex items-center gap-2 text-sm">
					<span class="flex-1 min-w-0 truncate">{what}" · "{who}</span>
					<button
						class="btn btn-xs"
						disabled=move || ctx.busy.get()
						on:click=move |_| {
							let input = input.clone();
							let reviews = reviews.clone();
							ctx.act(async move { write_reviews(&current_session(), &[input], &reviews).await.map_err(|e| e.to_string()) });
						}
					>
						"Restore"
					</button>
				</li>
			}
		})
		.collect_view();
	view! {
		<details class="mt-4">
			<summary class="cursor-pointer text-sm opacity-80">{format!("Hidden entries ({})", page.hidden.len())}</summary>
			<ul class="flex flex-col gap-1 mt-2">{rows}</ul>
		</details>
	}
}
