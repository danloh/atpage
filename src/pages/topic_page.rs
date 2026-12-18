//! `/page/:name/:rkey`: a topic page, assembled in the browser from public
//! records (viewable signed out). The owner and editors add entries, label,
//! hide and reorder them; anyone signed in can follow the page.

use std::collections::HashSet;
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::hooks::use_params_map;
use phosphor_leptos::{CARET_DOWN, CARET_UP, Icon};

use crate::core::lexicon::MAX_ITEM_LABELS;
use crate::core::lexicon::{PageLabel, ViewPrefs};
use crate::core::page::PageEntry;
use crate::feed::card::time_ago;
use crate::feed::text::blob_thumb_url;
use crate::pagekit::layout::{
	Question, TimelineRow, active_filter, date_notes_of, filtered, format_day, format_month,
	qa_questions, timeline_rows,
};
use crate::pagekit::load::{LoadedPage, load_page};
use crate::pagekit::positions::{Positioned, plan_move_within};
use crate::pagekit::resolve::{Collect, resolve_input, subject_value};
use crate::pagekit::writes::{
	ItemInput, MAX_DATE_NOTE, ReviewInput, StrongRef, add_item, add_page_labels, delete_item,
	follow_page, follows, owner_decides, save_date_note, unfollow_page, update_item, write_reviews,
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
	/// Q&A questions opened (their keys); kept across reloads.
	open_qa: RwSignal<HashSet<String>>,
	/// The timeline day whose note the owner is editing.
	note_day: RwSignal<Option<String>>,
	/// Header descriptions the viewer collapsed (`desc:l:<label id>`,
	/// `desc:d:<day>`); shown by default, kept across reloads.
	collapsed: RwSignal<HashSet<String>>,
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
	// The viewer's layout (`None`: the page's).
	let layout_pref = RwSignal::new(None::<String>);
	// The labels picked in the filter chips (none: every entry).
	let label_filter = RwSignal::new(HashSet::<String>::new());
	// The timeline's label descriptions panel is open (closed by default).
	let labels_open = RwSignal::new(false);
	let following = RwSignal::new(None::<bool>);
	let generation = StoredValue::new(0u64);

	let load = move || {
		let name = params.with_untracked(|p| p.get("name")).unwrap_or_default();
		let rkey = params.with_untracked(|p| p.get("rkey")).unwrap_or_default();
		let viewer = auth.get_untracked().did;
		let view = view_prefs.get_untracked();
		let layout = layout_pref.get_untracked();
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
					layout.as_deref(),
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
	// Layout, sort and grouping only reorder what is loaded: no reading again.
	let relayout = move || {
		let view = view_prefs.get_untracked();
		let layout = layout_pref.get_untracked();
		let next =
			page.with_untracked(|p| p.as_ref().and_then(|p| p.relayout(view, layout.as_deref())));
		match next {
			Some(Ok(p)) => page.set(Some(Arc::new(p))),
			Some(Err(e)) => error.set(Some(e.to_string())),
			None => load(),
		}
	};
	let ctx = Ctx {
		page,
		error,
		busy,
		reload: Callback::new(move |_| load()),
		open_qa: RwSignal::new(HashSet::new()),
		note_day: RwSignal::new(None),
		collapsed: RwSignal::new(HashSet::new()),
	};
	// Another page (or account) in the same view: start from a clean state,
	// so nothing of the last page (its follow button, filters, layout) stays.
	let page_key = Memo::new(move |_| params.with(|p| (p.get("name"), p.get("rkey"))));
	let viewer_did = crate::resources::auth::session_did();
	Effect::new(move |prev: Option<(Option<String>, Option<String>)>| {
		let key = page_key.get();
		viewer_did.track();
		following.set(None);
		if prev.is_some_and(|p| p != key) {
			page.set(None);
			error.set(None);
			load_error.set(None);
			view_prefs.set(None);
			layout_pref.set(None);
			label_filter.set(HashSet::new());
			labels_open.set(false);
			ctx.open_qa.set(HashSet::new());
			ctx.note_day.set(None);
			ctx.collapsed.set(HashSet::new());
		}
		load();
		key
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
					{cover
						.map(|c| {
							view! { <img class="w-full max-h-56 object-cover rounded" src=c /> }
						})} <h1 class="text-2xl font-bold break-words">{p.page.title.clone()}</h1>
					<div class="flex flex-wrap gap-x-2 gap-y-1 items-center">
						<span class="text-sm opacity-80 mr-1">
							"by "<a class="link" href=owner_link>
								{owner_name}
							</a>
							{(!editors.is_empty())
								.then(|| {
									view! {
										<span>" · editors: "</span>
										{editors
											.into_iter()
											.map(|(n, h)| {
												view! {
													<a class="link mr-1" href=h>
														{n}
													</a>
												}
											})
											.collect_view()}
									}
								})}
						</span>
						{is_owner
							.then(|| {
								view! {
									<a class="btn btn-xs btn-ghost" href=edit_href>
										"Edit"
									</a>
								}
							})}
						{can_follow
							.then(|| {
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
										{move || {
											if following.get() == Some(true) {
												"Following ✓"
											} else {
												"Follow"
											}
										}}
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
						{can_add
							.then(|| {
								view! {
									<button
										class=move || {
											if add_open.get() {
												"btn btn-xs btn-ghost btn-active"
											} else {
												"btn btn-xs btn-primary"
											}
										}
										on:click=move |_| add_open.update(|o| *o = !*o)
									>
										"Add entry"
									</button>
								}
							})}
					</div>
					{(!description.is_empty())
						.then(|| {
							view! { <p class="whitespace-pre-line break-words">{description}</p> }
						})}
					{(!tags.is_empty())
						.then(|| {
							view! {
								<div class="flex flex-wrap gap-1">
									{tags
										.into_iter()
										.map(|t| {
											view! {
												<span class="badge badge-ghost badge-sm">
													{format!("#{t}")}
												</span>
											}
										})
										.collect_view()}
								</div>
							}
						})}
					{notices
						.into_iter()
						.map(|n| view! { <div class="alert alert-info text-sm">{n}</div> })
						.collect_view()}
				</header>
			}
		})
	};

	let view_bar = move || {
		page.get().map(|p| {
			let v = p.assembly.view.clone();
			let layout = p.layout;
			let has_labels = !p.page.labels.is_empty();
			let set = move |f: fn(&mut ViewPrefs, String), value: String| {
				view_prefs.update(|vp| f(vp.get_or_insert_with(ViewPrefs::default), value));
				relayout();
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
								.map(|(v, l)| {
									view! {
										<option value=v selected=current == v>
											{l}
										</option>
									}
								})
								.collect_view()}
						</select>
					</label>
				}
			};
			let mut layouts = vec![("list", "list"), ("timeline", "timeline"), ("qa", "Q&A")];
			// A board needs label columns.
			if has_labels {
				layouts.push(("board", "board"));
			}
			let mut group_opts = vec![("none", "none")];
			if has_labels {
				group_opts.push(("label", "label"));
			}
			view! {
				<div class="flex flex-wrap gap-3 items-center">
					<label class="flex items-center gap-1 text-xs">
						"Layout"
						<select
							class="select select-xs select-bordered"
							on:change=move |ev| {
								let l = event_target_value(&ev);
								if l == "timeline" {
									view_prefs
										.update(|vp| {
											let vp = vp.get_or_insert_with(ViewPrefs::default);
											vp.sort = Some("subjectTime".into());
											vp.direction = Some("asc".into());
										});
								}
								layout_pref.set(Some(l));
								relayout();
							}
						>
							{layouts
								.into_iter()
								.map(|(v, l)| {
									view! {
										<option value=v selected=layout == v>
											{l}
										</option>
									}
								})
								.collect_view()}
						</select>
					</label>
					// A timeline is never grouped and a board always groups by label.
					{(layout != "timeline" && layout != "board")
						.then(|| select(
							"Group",
							v.group_by.clone(),
							group_opts,
							|vp, x| vp.group_by = Some(x),
						))}
					{select(
						"Sort",
						v.sort.clone(),
						vec![
							("collectedAt", "collected"),
							("subjectTime", "published"),
							("manual", "manual"),
						],
						|vp, x| vp.sort = Some(x),
					)}
					{(v.sort != "manual")
						.then(|| select(
							"Order",
							v.direction.clone(),
							vec![("desc", "newest first"), ("asc", "oldest first")],
							|vp, x| vp.direction = Some(x),
						))}
					<Show when=move || {
						view_prefs.with(Option::is_some) || layout_pref.with(Option::is_some)
					}>
						<button
							class="btn btn-xs btn-ghost"
							on:click=move |_| {
								view_prefs.set(None);
								layout_pref.set(None);
								relayout();
							}
						>
							"Page default"
						</button>
					</Show>
				</div>
			}
		})
	};

	let body = move || {
		page.get().map(|p| {
			if p.owner_hidden {
				return view! {
					<div class="alert">
						"The owner of this page asks to be shown only to signed-in people. Sign in to view it."
					</div>
				}
				.into_any();
			}
			let viewer = auth.get().did;
			let curator = p.is_curator(&viewer);
			let layout = p.layout;
			let grouped = p.assembly.view.group_by == "label";
			let filter = label_filter.with(|f| active_filter(f, &p.page));
			let groups = p
				.assembly
				.groups
				.iter()
				.map(|g| {
					let label = g
						.label
						.as_ref()
						.and_then(|id| p.page.labels.iter().find(|l| &l.id == id).cloned());
					let entries: Vec<PageEntry> = g
						.entries
						.iter()
						.filter_map(|i| p.assembly.entries.get(*i as usize).cloned())
						.collect();
					(label, filtered(g.label.as_deref(), entries, &filter))
				})
				.filter(|(_, e)| !e.is_empty())
				.collect::<Vec<_>>();
			let empty = p.assembly.entries.is_empty();
			let filtered_out = !empty && groups.is_empty();
			let r = Render {
				ctx,
				page: p.clone(),
				curator,
				viewer,
				manual: p.assembly.view.sort == "manual",
				full: positioned(&p.assembly.entries),
			};
			let content = match layout {
				"board" => board_view(&r, groups),
				"timeline" => timeline_view(&r, groups),
				"qa" => qa_view(&r, groups, grouped),
				_ => list_view(&r, groups, grouped),
			};
			view! {
				{content}
				{empty.then(|| view! { <p class="opacity-70 text-sm">"No entries yet."</p> })}
				{filtered_out
					.then(|| {
						view! { <p class="opacity-70 text-sm">"No entries with these labels."</p> }
					})}
				{(curator && !p.hidden.is_empty())
					.then(|| view! { <HiddenList ctx=ctx page=p.clone() /> })}
			}
			.into_any()
		})
	};

	let can_add = move || page.with(|p| p.as_ref().is_some_and(|p| p.is_curator(&auth.get().did)));

	view! {
		<Title text=move || {
			page.with(|p| {
				p.as_ref()
					.map(|p| format!("{} · atpage", p.page.title))
					.unwrap_or_else(|| "Page · atpage".into())
			})
		} />
		<Nav active="/pages" />
		<div class="flex flex-col gap-4 p-2 mx-auto max-w-2xl w-full">
			{move || {
				load_error
					.get()
					.map(|e| {
						view! {
							<div class="alert alert-error">
								{format!("This page could not be loaded: {e}")}
							</div>
						}
					})
			}} {header}
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			<Show when=can_add>
				<AddEntry ctx=ctx open=add_open />
			</Show> {view_bar}
			{move || {
				page.get()
					.map(|p| {
						let describe = p.layout == "timeline";
						let edit_href = (auth.get().did == p.owner())
							.then(|| {
								crate::helper::base::href(
									&format!(
										"/page-edit?uri={}",
										crate::feed::text::js_encode(&p.uri),
									),
								)
							});
						// Without label groups, the timeline offers the labels' descriptions under the chips.
						view! {
							<LabelChips
								labels=p.page.labels.clone()
								filter=label_filter
								describe=describe
								open=labels_open
								edit_href=edit_href
							/>
						}
					})
			}} <Show when=move || loading.get()>
				<span class="loading loading-dots self-center" />
			</Show> {body}
		</div>
	}
}

fn positioned(entries: &[PageEntry]) -> Arc<Vec<Positioned>> {
	Arc::new(
		entries
			.iter()
			.map(|e| Positioned {
				uri: e.uri.clone(),
				cid: e.cid.clone(),
				position: e.position.clone(),
			})
			.collect(),
	)
}

/// What every layout needs to render entry cards.
#[derive(Clone)]
struct Render {
	ctx: Ctx,
	page: Arc<LoadedPage>,
	curator: bool,
	viewer: String,
	/// Manual order: curators can move entries among their `siblings`.
	manual: bool,
	/// Every entry of the page, for position planning.
	full: Arc<Vec<Positioned>>,
}

impl Render {
	/// The card of `entries[i]`, which moves among `entries`. `variant` is
	/// the layout's card style; `group` the label whose header the card is
	/// listed under (its chip is left out).
	fn card(
		&self,
		entries: &[PageEntry],
		siblings: &Arc<Vec<Positioned>>,
		i: usize,
		variant: &'static str,
		group: Option<String>,
	) -> AnyView {
		let mv = self.manual.then(|| (self.full.clone(), siblings.clone(), i, entries.len()));
		view! {
			<EntryCard
				ctx=self.ctx
				page=self.page.clone()
				entry=entries[i].clone()
				curator=self.curator
				viewer=self.viewer.clone()
				variant=variant
				group=group
				mv=mv
			/>
		}
		.into_any()
	}
}

/// The number of entries under a header.
fn count_pill(n: usize) -> impl IntoView {
	view! { <span class="badge badge-sm badge-ghost font-semibold">{n}</span> }
}

/// A label group's header: a section title in a list (sticking under the
/// top while its entries scroll by, unless `sticky` is false), or the head
/// of a board column (`compact`).
fn group_header(
	collapsed: RwSignal<HashSet<String>>,
	label: Option<&PageLabel>,
	count: usize,
	compact: bool,
	sticky: bool,
) -> impl IntoView + use<> {
	let key = format!("desc:l:{}", label.map(|l| l.id.as_str()).unwrap_or_default());
	let color = label_color(label.and_then(|l| l.color.as_deref()));
	let name = label.map_or_else(|| "Unlabeled".to_string(), |l| l.name.clone());
	let description = label.and_then(|l| l.description.clone()).filter(|d| !d.is_empty());
	let class = match (compact, sticky) {
		(true, _) => "px-3 py-2 border-b border-base-300 flex flex-col gap-0.5 shrink-0",
		(false, true) => "pt-2 pb-1 border-b-2 flex flex-col gap-0.5 sticky top-0 z-10 bg-base-100",
		(false, false) => "pt-2 pb-1 border-b-2 flex flex-col gap-0.5",
	};
	view! {
		<div class=class style=(!compact).then(|| format!("border-color:{color}"))>
			<div class="flex items-center gap-2 min-h-7">
				<span class="w-3 h-3 rounded-full shrink-0" style=format!("background:{color}") />
				<h2 class=if compact {
					"font-semibold break-words min-w-0"
				} else {
					"text-lg font-bold break-words min-w-0"
				}>{name}</h2>
				{count_pill(count)}
				<span class="flex-1" />
				{description.is_some().then(|| collapse_button(collapsed, key.clone()))}
			</div>
			{description.map(|d| described(collapsed, key, d, "text-sm opacity-70"))}
		</div>
	}
}

/// Hides or shows the header description under `key` (in `collapsed`).
fn collapse_button(collapsed: RwSignal<HashSet<String>>, key: String) -> impl IntoView {
	let k = key.clone();
	let is_collapsed = move || collapsed.with(|c| c.contains(&k));
	let is_collapsed2 = is_collapsed.clone();
	let is_collapsed3 = is_collapsed.clone();
	view! {
		<button
			class="btn btn-xs btn-ghost btn-circle shrink-0"
			title=move || if is_collapsed() { "Show description" } else { "Hide description" }
			aria-label=move || if is_collapsed2() { "Show description" } else { "Hide description" }
			aria-expanded=move || (!is_collapsed3()).to_string()
			on:click=move |_| {
				collapsed
					.update(|c| {
						if !c.remove(&key) {
							c.insert(key.clone());
						}
					})
			}
		>
			{
				let k = key.clone();
				move || {
					let icon = if collapsed.with(|c| c.contains(&k)) {
						CARET_DOWN
					} else {
						CARET_UP
					};
					view! { <Icon icon=icon size="14px" /> }
				}
			}
		</button>
	}
}

/// A header description, unless the viewer collapsed it.
fn described(
	collapsed: RwSignal<HashSet<String>>,
	key: String,
	text: String,
	class: &'static str,
) -> impl IntoView {
	let class = format!("{class} whitespace-pre-line break-words");
	move || {
		(!collapsed.with(|c| c.contains(&key)))
			.then(|| view! { <p class=class.clone()>{text.clone()}</p> })
	}
}

/// List: the entries in one column, under label headers when grouped.
fn list_view(
	r: &Render,
	groups: Vec<(Option<PageLabel>, Vec<PageEntry>)>,
	grouped: bool,
) -> AnyView {
	let sections = groups
		.into_iter()
		.map(|(label, entries)| {
			let siblings = positioned(&entries);
			let group = grouped.then(|| label.as_ref().map(|l| l.id.clone())).flatten();
			let cards = (0..entries.len())
				.map(|i| r.card(&entries, &siblings, i, "list", group.clone()))
				.collect_view();
			view! {
				<section class="flex flex-col gap-2">
					{grouped
						.then(|| group_header(
							r.ctx.collapsed,
							label.as_ref(),
							entries.len(),
							false,
							true,
						))} {cards}
				</section>
			}
		})
		.collect_view();
	view! { <div class="flex flex-col gap-4">{sections}</div> }.into_any()
}

/// Left gutter of the timeline: the line runs through every row at 10px,
/// so it stays continuous between cards.
fn rail_line() -> impl IntoView {
	view! { <span class="absolute left-[9px] top-0 bottom-0 w-0.5 bg-base-300" aria-hidden="true" /> }
}

/// Timeline: one line of entries (never grouped) under day headers with the
/// owner's date notes, and month headers when the entries span months.
fn timeline_view(r: &Render, groups: Vec<(Option<PageLabel>, Vec<PageEntry>)>) -> AnyView {
	let notes = date_notes_of(&r.page.value);
	let is_owner = r.viewer == r.page.owner();
	let groups = groups
		.into_iter()
		.map(|(_, entries)| {
			let siblings = positioned(&entries);
			let rows = timeline_rows(&entries)
				.into_iter()
				.map(|row| match row {
					TimelineRow::Month(m) => view! { <h2 class="relative pl-7 pt-6 pb-1 text-xl font-bold">{rail_line()}{format_month(&m)}</h2> }
					.into_any(),
					TimelineRow::Day(day, count) => {
						let note = notes.get(&day).cloned();
						view! { <DayHeader r=r.clone() day=day count=count note=note is_owner=is_owner /> }.into_any()
					}
					TimelineRow::Entry(i) => {
						// The dot: the entry's first label's color (gray without one).
						let color = label_color(
							entries[i]
								.labels
								.first()
								.and_then(|id| r.page.page.labels.iter().find(|l| &l.id == id))
								.and_then(|l| l.color.as_deref()),
						);
						view! {
							// The card reaches left to the line, which serves as its left edge.
							<div class="relative pl-[11px] pb-3">
								{rail_line()} {r.card(&entries, &siblings, i, "timeline", None)}
								<span
									class="absolute left-[5px] top-5 w-3 h-3 rounded-full border-2 border-base-100"
									style=format!("background:{color}")
									aria-hidden="true"
								/>
							</div>
						}
						.into_any()
					}
				})
				.collect_view();
			view! { <div class="flex flex-col">{rows}</div> }
		})
		.collect_view();
	groups.into_any()
}

/// A day of the timeline: the date, its entry count and the owner's note on
/// it, which the owner adds, edits or removes here.
#[component]
fn DayHeader(
	r: Render,
	day: String,
	count: usize,
	note: Option<String>,
	is_owner: bool,
) -> impl IntoView {
	let ctx = r.ctx;
	let editing = {
		let day = day.clone();
		move || ctx.note_day.with(|d| d.as_deref() == Some(day.as_str()))
	};
	let text = RwSignal::new(note.clone().unwrap_or_default());
	let too_long = move || text.with(|t| t.chars().count() > MAX_DATE_NOTE);
	let save = {
		let day = day.clone();
		let page = r.page.clone();
		move |description: String| {
			let day = day.clone();
			let current = page.gathered.page.clone();
			ctx.act(async move {
				let res = save_date_note(&current_session(), &current, &day, &description)
					.await
					.map(|_| ())
					.map_err(|e| e.to_string());
				if res.is_ok() {
					ctx.note_day.set(None);
				}
				res
			});
		}
	};
	let save_remove = save.clone();
	let toggle = {
		let day = day.clone();
		let note = note.clone();
		move |_| {
			text.set(note.clone().unwrap_or_default());
			let open = ctx.note_day.with_untracked(|d| d.as_deref() == Some(day.as_str()));
			ctx.note_day.set((!open).then(|| day.clone()));
		}
	};
	let has_note = note.is_some();
	let editing2 = editing.clone();
	view! {
		// Sticks under the top while the day's entries scroll by.
		<div class="relative pl-7 pt-4 pb-2 sticky top-0 z-10 bg-base-100">
			{rail_line()}
			<span
				class="absolute left-[3px] top-[22px] w-3.5 h-3.5 rounded-full bg-primary border-2 border-base-100"
				aria-hidden="true"
			/> <div class="flex items-center gap-2 min-h-7">
				<h3 class="text-lg font-bold">{format_day(&day)}</h3>
				{count_pill(count)}
				<span class="flex-1" />
				{is_owner
					.then(|| {
						let active = editing.clone();
						let label = move || {
							if editing() {
								"Close the note editor"
							} else if has_note {
								"Edit the note on this day (shown with its entries; days follow UTC)"
							} else {
								"Add a note on this day (shown with its entries; days follow UTC)"
							}
						};
						let label2 = label.clone();
						view! {
							<button
								class="btn btn-xs btn-ghost btn-circle shrink-0 text-base"
								class=("btn-active", active)
								title=label
								aria-label=label2
								on:click=toggle
							>
								"✎"
							</button>
						}
					})}
				{has_note.then(|| collapse_button(ctx.collapsed, format!("desc:d:{day}")))}
			</div>
			<Show
				when=editing2
				fallback={
					let note = note.clone();
					let key = format!("desc:d:{day}");
					move || {
						note.clone()
							.map(|n| described(ctx.collapsed, key.clone(), n, "text-sm opacity-80"))
					}
				}
			>
				<div class="flex flex-col gap-2 pt-1">
					<textarea
						class="textarea textarea-bordered w-full text-sm"
						class=("textarea-error", too_long)
						placeholder="A note on this day"
						rows="3"
						prop:value=move || text.get()
						on:input=move |ev| text.set(event_target_value(&ev))
					/>
					<Show when=too_long>
						<p class="text-xs text-error">
							{format!("Notes can have up to {MAX_DATE_NOTE} characters.")}
						</p>
					</Show>
					<div class="flex gap-2">
						{
							let save = save.clone();
							view! {
								<button
									class="btn btn-xs btn-primary"
									disabled=move || {
										ctx.busy.get() || too_long()
											|| text.with(|t| t.trim().is_empty())
									}
									on:click=move |_| save(text.get_untracked())
								>
									"Save note"
								</button>
							}
						}
						{has_note
							.then(|| {
								let save = save_remove.clone();
								view! {
									<button
										class="btn btn-xs btn-ghost text-error"
										disabled=move || ctx.busy.get()
										on:click=move |_| save(String::new())
									>
										"Remove note"
									</button>
								}
							})}
					</div>
				</div>
			</Show>
		</div>
	}
}

/// Q&A: entries with the same title are one question (its answers, in the
/// page's order); untitled entries are no questions and follow as "Other
/// entries". A question opens to show its answers.
fn qa_view(r: &Render, groups: Vec<(Option<PageLabel>, Vec<PageEntry>)>, grouped: bool) -> AnyView {
	let ctx = r.ctx;
	let mut keys: Vec<String> = Vec::new();
	let sections = groups
		.into_iter()
		.map(|(label, entries)| {
			let scope = label.as_ref().map(|l| l.id.clone()).unwrap_or_default();
			let group = grouped.then(|| label.as_ref().map(|l| l.id.clone())).flatten();
			let (questions, others) = qa_questions(&entries, &scope);
			keys.extend(questions.iter().map(|q| q.key.clone()));
			let has_questions = !questions.is_empty();
			let questions = questions
				.into_iter()
				.map(|q| view! { <QaQuestion r=r.clone() q=q group=group.clone() /> })
				.collect_view();
			// Untitled entries move among themselves (questions keep their answers together).
			let siblings = positioned(&others);
			let others_view = (!others.is_empty()).then(|| {
				let cards = (0..others.len())
					.map(|i| r.card(&others, &siblings, i, "list", group.clone()))
					.collect_view();
				view! {
					{has_questions
						.then(|| {
							view! { <h3 class="pt-3 font-bold opacity-70">"Other entries"</h3> }
						})}
					{cards}
				}
			});
			view! {
				<section class="flex flex-col gap-3">
					// Open questions stick instead of the group headers.
					{grouped
						.then(|| group_header(
							r.ctx.collapsed,
							label.as_ref(),
							entries.len(),
							false,
							false,
						))} {questions} {others_view}
				</section>
			}
		})
		.collect_view();
	let keys = Arc::new(keys);
	let all_open = {
		let keys = keys.clone();
		move || ctx.open_qa.with(|o| keys.iter().all(|k| o.contains(k)))
	};
	let all_open2 = all_open.clone();
	view! {
		{(!keys.is_empty())
			.then(|| {
				view! {
					<div class="flex justify-end -mb-2">
						<button
							class="btn btn-xs btn-ghost"
							on:click=move |_| {
								let open = !all_open();
								ctx.open_qa
									.update(|o| {
										for k in keys.iter() {
											if open {
												o.insert(k.clone());
											} else {
												o.remove(k);
											}
										}
									});
							}
						>
							{move || if all_open2() { "Collapse all" } else { "Expand all" }}
						</button>
					</div>
				}
			})}
		<div class="flex flex-col gap-6">{sections}</div>
	}
	.into_any()
}

/// A small Q or A mark set into the card's left border (the line runs behind it).
fn qa_mark(text: &'static str, solid: bool) -> impl IntoView {
	let class = if solid {
		"absolute -left-[8px] top-[17px] w-3.5 h-3.5 rounded-sm flex items-center justify-center text-[9px] font-bold leading-none pointer-events-none bg-primary text-primary-content"
	} else {
		"absolute -left-[8px] top-[17px] w-3.5 h-3.5 rounded-sm flex items-center justify-center text-[9px] font-bold leading-none pointer-events-none border border-base-300 bg-base-100 text-base-content/70"
	};
	view! {
		<span class=class aria-hidden="true">
			{text}
		</span>
	}
}

#[component]
fn QaQuestion(r: Render, q: Question, group: Option<String>) -> impl IntoView {
	let ctx = r.ctx;
	let key = q.key.clone();
	let open = move || ctx.open_qa.with(|o| o.contains(&key));
	let toggle = {
		let key = q.key.clone();
		move |_| {
			ctx.open_qa.update(|o| {
				if !o.remove(&key) {
					o.insert(key.clone());
				}
			})
		}
	};
	let count = q.entries.len();
	let entries = Arc::new(q.entries);
	// An answer moves among its question's answers (the order shown here).
	let siblings = positioned(&entries);
	let open2 = open.clone();
	let open3 = open.clone();
	let open4 = open.clone();
	let answers = move || {
		open().then(|| {
			(0..entries.len())
				.map(|i| {
					view! {
						<div
							class="relative"
							class=("border-t", i > 0)
							class=("border-base-300", i > 0)
						>
							{r.card(&entries, &siblings, i, "qa", group.clone())}
							{qa_mark("A", false)}
						</div>
					}
				})
				.collect_view()
		})
	};
	view! {
		// No overflow clipping: the marks stick out of the card's border.
		<div class="rounded-box border border-base-300 bg-base-100">
			// An open question sticks under the top while its answers scroll by.
			<div class=move || {
				if open4() {
					"sticky top-0 z-10 rounded-t-box border-b border-base-300 bg-base-100"
				} else {
					"relative rounded-box"
				}
			}>
				<button
					class="w-full flex items-start gap-3 px-4 py-3 text-left rounded-[inherit] hover:bg-base-200 cursor-pointer"
					aria-expanded=move || open2().to_string()
					on:click=toggle
				>
					<span class="flex-1 min-w-0 text-lg font-bold leading-snug break-words">
						{q.title}
					</span>
					{(count > 1)
						.then(|| {
							view! {
								<span class="text-sm opacity-70 pt-0.5 shrink-0">
									{format!("{count} answers")}
								</span>
							}
						})}
					<span class="opacity-60 text-xs pt-1.5 shrink-0">
						{move || if open3() { "▲" } else { "▼" }}
					</span>
				</button>
				{qa_mark("Q", true)}
			</div>
			{answers}
		</div>
	}
}

/// Board: one column per label, scrolled sideways. A column almost fills the
/// board, so the next one peeks in at the edge (two side by side from `sm`); each column fits the
/// viewport and scrolls its own entries.
fn board_view(r: &Render, groups: Vec<(Option<PageLabel>, Vec<PageEntry>)>) -> AnyView {
	let width =
		if groups.len() > 1 { "w-[calc(100%-2rem)] sm:w-[calc(50%-0.375rem)]" } else { "w-full" };
	let columns = groups
		.into_iter()
		.map(|(label, entries)| {
			let siblings = positioned(&entries);
			let group = label.as_ref().map(|l| l.id.clone());
			let cards = (0..entries.len())
				.map(|i| r.card(&entries, &siblings, i, "board", group.clone()))
				.collect_view();
			view! {
				<div class=format!(
					"{width} min-w-[260px] max-h-[calc(100dvh-2rem)] shrink-0 flex flex-col rounded-box border border-base-300 bg-base-200/50 snap-start",
				)>
					{group_header(r.ctx.collapsed, label.as_ref(), entries.len(), true, false)}
					<div class="flex flex-col gap-2 p-2 min-h-0 overflow-y-auto overscroll-contain hover-scrollbar">
						{cards}
					</div>
				</div>
			}
		})
		.collect_view();
	let board = NodeRef::<leptos::html::Div>::new();
	// A mouse press that may become a drag: (pointer id, start x, start scrollLeft).
	let press = StoredValue::new(None::<(i32, i32, i32)>);
	// Moved past the threshold: the board follows the mouse (and snapping is off).
	let dragging = RwSignal::new(false);
	// The press that ended a drag must not click what is under the pointer.
	let swallow = StoredValue::new(false);
	let on_down = move |ev: web_sys::PointerEvent| {
		if ev.pointer_type() != "mouse" || ev.button() != 0 || on_text_or_control(ev.target()) {
			return;
		}
		let Some(el) = board.get_untracked() else { return };
		press.set_value(Some((ev.pointer_id(), ev.client_x(), el.scroll_left())));
		swallow.set_value(false);
	};
	let on_move = move |ev: web_sys::PointerEvent| {
		let (Some((id, x0, left0)), Some(el)) = (press.get_value(), board.get_untracked()) else {
			return;
		};
		let dx = ev.client_x() - x0;
		if !dragging.get_untracked() {
			if dx.abs() < DRAG_THRESHOLD {
				return;
			}
			dragging.set(true);
			// Moves and the release reach the board even outside it (or the window).
			let _ = el.set_pointer_capture(id);
		}
		ev.prevent_default();
		el.set_scroll_left(left0 - dx);
	};
	let on_up = move |_| {
		if dragging.get_untracked() {
			swallow.set_value(true);
		}
		press.set_value(None);
		dragging.set(false);
	};
	view! {
		<div
			node_ref=board
			class="flex gap-3 items-start overflow-x-auto overscroll-x-contain hover-scrollbar pb-1"
			class=("snap-x", move || !dragging.get())
			class=("select-none", move || dragging.get())
			class=("cursor-grabbing", move || dragging.get())
			on:pointerdown=on_down
			on:pointermove=on_move
			on:pointerup=on_up
			on:pointercancel=on_up
			on:lostpointercapture=on_up
			// Cards hold links and images: the browser's own drag of those would
			// swallow the moves (only when the press may start a board drag).
			on:dragstart=move |ev| {
				if press.with_value(Option::is_some) {
					ev.prevent_default();
				}
			}
			on:click:capture=move |ev| {
				if swallow.get_value() {
					swallow.set_value(false);
					ev.prevent_default();
					ev.stop_propagation();
				}
			}
		>
			{columns}
		</div>
	}
	.into_any()
}

/// Movement (px) before a press on the board becomes a drag; less stays a click.
const DRAG_THRESHOLD: i32 = 4;

/// Whether a press landed on text or a control: it is left to the browser
/// (text stays selectable, controls clickable), not dragged.
fn on_text_or_control(target: Option<web_sys::EventTarget>) -> bool {
	use wasm_bindgen::JsCast;
	let Some(el) = target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else {
		return false;
	};
	const CONTROLS: &str = "input, textarea, select, button, [contenteditable=\"true\"], [role=\"button\"], [role=\"menuitem\"], [role=\"checkbox\"], [role=\"switch\"]";
	if el.closest(CONTROLS).ok().flatten().is_some() {
		return true;
	}
	let mut child = el.first_child();
	while let Some(n) = child {
		if n.node_type() == web_sys::Node::TEXT_NODE
			&& n.text_content().is_some_and(|t| !t.trim().is_empty())
		{
			return true;
		}
		child = n.next_sibling();
	}
	false
}

/// The label filter: one chip per label, in the page's order, on one line
/// that scrolls sideways. A chip toggles its label in `filter`; with labels
/// picked, only entries carrying one of them show. With `describe`, a
/// button opens the labels' descriptions under the chips (`open`); the owner
/// (`edit_href`: the page editor) sees every label there, the others only
/// labels with a description.
#[component]
fn LabelChips(
	labels: Vec<PageLabel>,
	filter: RwSignal<HashSet<String>>,
	describe: bool,
	open: RwSignal<bool>,
	edit_href: Option<String>,
) -> impl IntoView {
	(!labels.is_empty()).then(|| {
		let described: Vec<PageLabel> = if describe {
			labels
				.iter()
				.filter(|l| {
					edit_href.is_some() || l.description.as_deref().is_some_and(|d| !d.is_empty())
				})
				.cloned()
				.collect()
		} else {
			Vec::new()
		};
		let ids: Vec<String> = labels.iter().map(|l| l.id.clone()).collect();
		let any_on = move || filter.with(|f| ids.iter().any(|id| f.contains(id)));
		let chips = labels
			.into_iter()
			.map(|l| {
				let id = l.id.clone();
				let on = move || filter.with(|f| f.contains(&id));
				let on2 = on.clone();
				let id = l.id.clone();
				let color = label_color(l.color.as_deref());
				view! {
					<button
						class=move || {
							if on() {
								"btn btn-xs btn-neutral shrink-0"
							} else {
								"btn btn-xs btn-outline shrink-0"
							}
						}
						aria-pressed=move || on2().to_string()
						title=l.description.clone()
						on:click=move |_| {
							filter
								.update(|f| {
									if !f.remove(&id) {
										f.insert(id.clone());
									}
								})
						}
					>
						<span
							class="w-2 h-2 rounded-full shrink-0"
							style=format!("background:{color}")
						/>
						{l.name}
					</button>
				}
			})
			.collect_view();
		view! {
			<div class="flex flex-col">
				<div class="flex gap-1 items-center">
					<div
						class="flex flex-1 min-w-0 gap-1 items-center overflow-x-auto pb-1 hover-scrollbar"
						role="group"
						aria-label="Filter by label"
					>
						{chips}
					</div>
					<Show when=any_on>
						<button
							class="btn btn-xs btn-ghost shrink-0"
							on:click=move |_| filter.set(HashSet::new())
						>
							"Clear"
						</button>
					</Show>
					{(!described.is_empty())
						.then(|| {
							let label = move || {
								if open.get() {
									"Hide label descriptions"
								} else {
									"Show label descriptions"
								}
							};
							view! {
								<button
									class="btn btn-xs btn-ghost btn-circle shrink-0"
									title=label
									aria-label=label
									aria-expanded=move || open.get().to_string()
									on:click=move |_| open.update(|o| *o = !*o)
								>
									{move || {
										view! {
											<Icon
												icon=if open.get() { CARET_UP } else { CARET_DOWN }
												size="14px"
											/>
										}
									}}
								</button>
							}
						})}
				</div>
				{(!described.is_empty())
					.then(|| {
						let rows = described
							.into_iter()
							.map(|l| {
								let color = label_color(l.color.as_deref());
								let text = l.description.clone().filter(|d| !d.is_empty());
								let none = text.is_none();
								view! {
									<li class="flex gap-2 items-start">
										<span
											class="w-2 h-2 rounded-full shrink-0 mt-1.5"
											style=format!("background:{color}")
										/>
										<p class="flex-1 min-w-0 text-sm whitespace-pre-line break-words">
											<span class="font-semibold">{l.name}</span>
											" "
											<span class="opacity-70" class=("italic", none)>
												{text.unwrap_or_else(|| "No description".into())}
											</span>
										</p>
									</li>
								}
							})
							.collect_view();
						let edit = edit_href
							.clone()
							.map(|h| {
								view! {
									<a class="link text-xs self-start" href=h>
										"Edit labels"
									</a>
								}
							});
						view! {
							<Show when=move || open.get()>
								<div class="flex flex-col gap-2 pt-1">
									<ul class="flex flex-col gap-2">{rows.clone()}</ul>
									{edit.clone()}
								</div>
							</Show>
						}
					})}
			</div>
		}
	})
}

/// Checkboxes for a page's labels; with `drafts` (the owner), also a field
/// to name new labels, created on the page when the entry is saved.
#[component]
pub fn LabelPicker(
	labels: Vec<PageLabel>,
	selected: RwSignal<Vec<String>>,
	#[prop(optional_no_strip)] drafts: Option<RwSignal<Vec<String>>>,
) -> impl IntoView {
	(!labels.is_empty() || drafts.is_some()).then(|| {
		let known = StoredValue::new(labels.clone());
		let count = move || selected.with(Vec::len) + drafts.map_or(0, |d| d.with(Vec::len));
		let full = move || count() >= MAX_ITEM_LABELS;
		let new_name = RwSignal::new(String::new());
		let add_draft = move || {
			let Some(d) = drafts else { return };
			let name: String = new_name.get_untracked().trim().chars().take(64).collect();
			if name.is_empty() || full() {
				return;
			}
			let same = |n: &str| n.trim().to_lowercase() == name.to_lowercase();
			// A label the page has already: pick it.
			if let Some(id) =
				known.with_value(|k| k.iter().find(|l| same(&l.name)).map(|l| l.id.clone()))
			{
				selected.update(|s| {
					if !s.contains(&id) {
						s.push(id);
					}
				});
			} else if !d.with_untracked(|d| d.iter().any(|x| same(x))) {
				d.update(|d| d.push(name));
			}
			new_name.set(String::new());
		};
		view! {
			<div class="flex flex-wrap gap-2 items-center">
				{labels
					.into_iter()
					.map(|l| {
						let id = l.id.clone();
						let id2 = l.id.clone();
						let id3 = l.id.clone();
						view! {
							<label class="flex items-center gap-1 text-sm">
								<input
									type="checkbox"
									class="checkbox checkbox-xs"
									prop:checked=move || selected.with(|s| s.contains(&id))
									disabled=move || full() && !selected.with(|s| s.contains(&id3))
									on:change=move |ev| {
										let on = event_target_checked(&ev);
										selected
											.update(|s| {
												s.retain(|x| *x != id2);
												if on {
													s.push(id2.clone());
												}
											});
									}
								/>
								<span
									class="w-2 h-2 rounded-full inline-block"
									style=format!("background:{}", label_color(l.color.as_deref()))
								/>
								{l.name}
							</label>
						}
					})
					.collect_view()}
				{drafts
					.map(|d| {
						view! {
							<For each=move || d.get() key=|n| n.clone() let:n>
								{
									let n2 = n.clone();
									view! {
										<span
											class="badge badge-sm badge-outline gap-1"
											title="New label"
										>
											{format!("+ {n}")}
											<button
												class="opacity-60 hover:opacity-100"
												title="Remove"
												on:click=move |_| d.update(|d| d.retain(|x| *x != n2))
											>
												"✕"
											</button>
										</span>
									}
								}
							</For>
							<span class="inline-flex gap-1">
								<input
									class="input input-xs input-bordered w-32"
									placeholder="New label"
									maxlength="64"
									prop:value=move || new_name.get()
									on:input=move |ev| new_name.set(event_target_value(&ev))
									on:keydown=move |ev| {
										if ev.key() == "Enter" {
											ev.prevent_default();
											add_draft();
										}
									}
								/>
								<button
									class="btn btn-xs"
									disabled=full
									on:click=move |_| add_draft()
								>
									"Add label"
								</button>
							</span>
						}
					})}
			</div>
		}
	})
}

/// An entry's label ids: those picked, plus the drafted new labels, which
/// are first added to the page (the owner's).
pub async fn picked_labels(
	page_uri: &str,
	selected: Vec<String>,
	drafts: Vec<String>,
) -> Result<Vec<String>, String> {
	let mut out = selected;
	if !drafts.is_empty() {
		let ids = add_page_labels(&current_session(), page_uri, &drafts)
			.await
			.map_err(|e| e.to_string())?;
		for id in ids {
			if !out.contains(&id) {
				out.push(id);
			}
		}
	}
	if out.len() > MAX_ITEM_LABELS {
		return Err(format!("An entry has at most {MAX_ITEM_LABELS} labels."));
	}
	Ok(out)
}

type Move = Option<(Arc<Vec<Positioned>>, Arc<Vec<Positioned>>, usize, usize)>;

#[component]
fn EntryCard(
	ctx: Ctx,
	page: Arc<LoadedPage>,
	entry: PageEntry,
	curator: bool,
	viewer: String,
	/// The layout's card style: `list` | `timeline` | `qa` | `board`.
	variant: &'static str,
	/// The label group the card is listed under, whose chip is left out.
	group: Option<String>,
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
		.filter(|id| group.as_ref() != Some(*id))
		.filter_map(|id| page.page.labels.iter().find(|l| &l.id == id).cloned())
		.collect();
	let qa = variant == "qa";
	let frame = match variant {
		// Answers sit flat inside the question's card, which shows the title.
		"qa" => "p-3 flex flex-col gap-2 break-words",
		// The rail's line is the card's left edge.
		"timeline" => {
			"card card-border bg-base-100 p-3 flex flex-col gap-2 break-words border-l-0 rounded-l-none"
		}
		_ => "card card-border bg-base-100 p-3 flex flex-col gap-2 break-words",
	};
	let item = StrongRef { uri: entry.uri.clone(), cid: entry.cid.clone() };
	let own = split_at_uri(&entry.uri).is_some_and(|(d, _, _)| d == viewer);
	let od = owner_decides(&page.uri, page.owner(), &page.gathered.reviews, &item, &viewer);
	let can_hide = curator && entry.collector != page.owner() && !od.decision;
	let is_owner = viewer == page.owner();
	// The owner may name new labels right there.
	let can_label = curator && !od.labels && (is_owner || !page.page.labels.is_empty());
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

	let (first, last) = mv.as_ref().map_or((true, true), |(_, _, i, n)| (*i == 0, i + 1 == *n));
	let (index, count) = mv.as_ref().map_or((0, 0), |(_, _, i, n)| (*i as isize, *n as isize));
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
	let move_top = move_by.clone();
	let move_bottom = move_by.clone();

	let current_item = page.gathered.items.iter().find(|i| i.uri == entry.uri).cloned();
	let delete_uri = entry.uri.clone();
	let all_labels = page.page.labels.clone();
	let all_labels2 = page.page.labels.clone();
	let entry_labels = entry.labels.clone();
	let entry_position = entry.position.clone();
	let (relabel_page, relabel_item, relabel_reviews) =
		(page_uri.clone(), item.clone(), reviews.clone());
	let edit_reviews = reviews.clone();

	view! {
		<article class=frame>
			{entry.title.clone().filter(|_| !qa).map(|t| view! { <h3 class="font-bold">{t}</h3> })}
			{match subject {
				Some(s) => view! { <SubjectBody s=s /> }.into_any(),
				None => view! { <p class="text-sm opacity-60">"Loading…"</p> }.into_any(),
			}}
			{entry
				.note
				.clone()
				.map(|n| {
					view! {
						<p class="text-sm whitespace-pre-line border-l-2 border-base-300 pl-2">
							{n}
						</p>
					}
				})}
			{(!labels.is_empty())
				.then(|| {
					view! {
						<div class="flex flex-wrap gap-1">
							{labels
								.into_iter()
								.map(|l| {
									view! {
										<span
											class="badge badge-sm text-white"
											style=format!(
												"background:{}",
												label_color(l.color.as_deref()),
											)
										>
											{l.name}
										</span>
									}
								})
								.collect_view()}
						</div>
					}
				})} // no opacity here: it would trap the menu's z-index under the next card
			<footer class="flex flex-wrap items-center gap-2 text-xs">
				<span class="opacity-80">
					"collected by "<a class="link" href=collector_href>
						{collector_name}
					</a>" · "{when}
				</span>
				<span class="flex-1" />
				{can_move
					.then(|| {
						view! {
							<button
								class="btn btn-xs btn-ghost"
								title="Move to top"
								disabled=move || first || ctx.busy.get()
								on:click=move |_| move_top(-index)
							>
								"⤒"
							</button>
							<button
								class="btn btn-xs btn-ghost"
								title="Move up"
								disabled=move || first || ctx.busy.get()
								on:click=move |_| move_up(-1)
							>
								<Icon icon=CARET_UP size="14px" />
							</button>
							<button
								class="btn btn-xs btn-ghost"
								title="Move down"
								disabled=move || last || ctx.busy.get()
								on:click=move |_| move_by(1)
							>
								<Icon icon=CARET_DOWN size="14px" />
							</button>
							<button
								class="btn btn-xs btn-ghost"
								title="Move to bottom"
								disabled=move || last || ctx.busy.get()
								on:click=move |_| move_bottom(count - 1 - index)
							>
								"⤓"
							</button>
						}
					})}
				{can_label
					.then(|| {
						view! {
							<button
								class="btn btn-xs btn-ghost"
								on:click=move |_| relabeling.update(|x| *x = !*x)
							>
								"Labels"
							</button>
						}
					})}
				{(own || can_hide)
					.then(|| {
						view! {
							// A focus dropdown: it closes when focus leaves it; items blur to close it.
							<div class="dropdown dropdown-end">
								<div
									tabindex="0"
									role="button"
									class="btn btn-xs btn-ghost px-1"
									title="More"
									aria-label="More"
								>
									"⋯"
								</div>
								<ul
									tabindex="-1"
									class="dropdown-content menu menu-sm bg-base-100 rounded-box shadow border border-base-300 z-50 w-32 p-1 mt-1"
								>
									{can_hide
										.then(|| {
											view! {
												<li>
													<button
														class="text-error"
														disabled=move || ctx.busy.get()
														on:click=move |_| {
															blur_active();
															if window()
																.confirm_with_message("Hide this entry from the page?")
																.unwrap_or(false)
															{
																review_hide("hide", None, None);
															}
														}
													>
														"Hide"
													</button>
												</li>
											}
										})}
									{own
										.then(|| {
											view! {
												<li>
													<button on:click=move |_| {
														blur_active();
														editing.update(|x| *x = !*x);
													}>
														{move || {
															if editing.get() { "Close editor" } else { "Edit" }
														}}
													</button>
												</li>
												<li>
													<button
														class="text-error"
														disabled=move || ctx.busy.get()
														on:click=move |_| {
															blur_active();
															if window()
																.confirm_with_message("Delete your entry?")
																.unwrap_or(false)
															{
																let uri = delete_uri.clone();
																ctx.act(async move {
																	delete_item(&current_session(), &uri)
																		.await
																		.map_err(|e| e.to_string())
																});
															}
														}
													>
														"Delete"
													</button>
												</li>
											}
										})}
								</ul>
							</div>
						}
					})}
			</footer>
			<Show when=move || {
				relabeling.get()
			}>
				{
					let selected = RwSignal::new(entry_labels.clone());
					let drafts = RwSignal::new(Vec::<String>::new());
					let (page_uri, item, reviews) = (
						relabel_page.clone(),
						relabel_item.clone(),
						relabel_reviews.clone(),
					);
					let save = move |_| {
						let (sel, dr) = (selected.get_untracked(), drafts.get_untracked());
						let (page_uri, item, reviews) = (
							page_uri.clone(),
							item.clone(),
							reviews.clone(),
						);
						ctx.act(async move {
							let labels = picked_labels(&page_uri, sel, dr).await?;
							let input = ReviewInput {
								page: page_uri,
								item,
								decision: "none".into(),
								labels: Some(labels),
								position: None,
							};
							write_reviews(&current_session(), &[input], &reviews)
								.await
								.map_err(|e| e.to_string())
						});
					};
					view! {
						<div class="flex flex-col gap-2 border-t border-base-300 pt-2">
							<LabelPicker
								labels=all_labels.clone()
								selected=selected
								drafts=is_owner.then_some(drafts)
							/>
							<button
								class="btn btn-xs btn-primary self-start"
								disabled=move || ctx.busy.get()
								on:click=save
							>
								"Save labels"
							</button>
						</div>
					}
				}
			</Show>
			<Show when=move || {
				editing.get()
			}>
				{current_item
					.clone()
					.map(|cur| {
						view! {
							<EditEntry
								ctx=ctx
								current=cur
								labels=all_labels2.clone()
								editing=editing
								owner=is_owner
								reviewer=curator
								position=entry_position.clone()
								reviews=edit_reviews.clone()
							/>
						}
					})}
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

/// Edits one's own entry: title, note, labels (the owner may add labels).
#[component]
fn EditEntry(
	ctx: Ctx,
	current: crate::core::feed::RawRecord,
	labels: Vec<PageLabel>,
	editing: RwSignal<bool>,
	owner: bool,
	/// The viewer reviews the page (owner or editor): the entry keeps its
	/// manual position across the edit.
	reviewer: bool,
	position: Option<String>,
	reviews: Vec<crate::core::feed::RawRecord>,
) -> impl IntoView {
	let v = &current.value;
	let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
	let title = RwSignal::new(get("title"));
	let note = RwSignal::new(get("note"));
	// Ids of labels the page no longer has are dropped (they would still
	// count towards the entry's limit).
	let selected = RwSignal::new(
		v.get("labels")
			.and_then(|l| l.as_array())
			.map(|a| {
				a.iter()
					.filter_map(|x| x.as_str().map(str::to_string))
					.filter(|id| labels.iter().any(|l| &l.id == id))
					.collect::<Vec<_>>()
			})
			.unwrap_or_default(),
	);
	let drafts = RwSignal::new(Vec::<String>::new());
	let save = move |_| {
		let cur = current.clone();
		let page_uri =
			cur.value.get("page").and_then(|x| x.as_str()).unwrap_or_default().to_string();
		let (sel, dr) = (selected.get_untracked(), drafts.get_untracked());
		let (t, n) = (title.get_untracked(), note.get_untracked());
		let (position, reviews) = (position.clone(), reviews.clone());
		ctx.act(async move {
			let labels = picked_labels(&page_uri, sel, dr).await?;
			let input = ItemInput {
				page: page_uri.clone(),
				subject: cur.value.get("subject").cloned().unwrap_or_default(),
				labels,
				title: t,
				note: n,
			};
			let a = current_session();
			let written = update_item(&a, &cur, &input).await.map_err(|e| e.to_string())?;
			// Reviews name an exact version, so the edit would leave the
			// entry's manual position behind: a reviewer keeps it in place.
			if let Some(p) = position.filter(|_| reviewer && written.cid != cur.cid) {
				let keep = ReviewInput {
					page: page_uri,
					item: StrongRef { uri: written.uri, cid: written.cid },
					decision: "none".into(),
					labels: None,
					position: Some(p),
				};
				if let Err(e) = write_reviews(&a, &[keep], &reviews).await {
					leptos::logging::warn!("[atpage] keeping the entry position failed: {e}");
				}
			}
			Ok(())
		});
	};
	view! {
		<div class="flex flex-col gap-2 border-t border-base-300 pt-2">
			<EntryFields title=title note=note />
			<LabelPicker labels=labels selected=selected drafts=owner.then_some(drafts) />
			<div class="flex gap-2">
				<button
					class="btn btn-xs btn-primary"
					disabled=move || ctx.busy.get()
					on:click=save
				>
					"Save entry"
				</button>
				<button class="btn btn-xs btn-ghost" on:click=move |_| editing.set(false)>
					"Cancel"
				</button>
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
		/>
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
	let drafts = RwSignal::new(Vec::<String>::new());
	let reset = move || {
		input.set(String::new());
		found.set(None);
		title.set(String::new());
		note.set(String::new());
		selected.set(Vec::new());
		drafts.set(Vec::new());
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
		let dr = drafts.get_untracked();
		reset();
		open.set(false);
		ctx.act(async move {
			let a = current_session();
			let labels = picked_labels(&p.uri, l, dr).await?;
			let subject = subject_value(&a, &c).await;
			let input = ItemInput { page: p.uri.clone(), subject, labels, title: t, note: n };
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
				<LinkView
					uri=l.uri
					title=l.title
					description=l.description
					site_name=l.site_name
					thumb=l.image
				/>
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
					<button class="btn btn-sm" disabled=move || ctx.busy.get() on:click=look_up>
						"Look up"
					</button>
				</div>
				{preview}
				<Show when=move || found.with(Option::is_some)>
					<EntryFields title=title note=note />
					{move || {
						let owner = ctx
							.page
							.with(|p| {
								p.as_ref().is_some_and(|p| p.owner() == current_session().did)
							});
						view! {
							<LabelPicker
								labels=labels()
								selected=selected
								drafts=owner.then_some(drafts)
							/>
						}
					}}
				</Show>
				<div class="flex gap-2 items-center">
					<Show when=move || found.with(Option::is_some)>
						<button
							class="btn btn-sm btn-primary"
							disabled=move || ctx.busy.get()
							on:click=add
						>
							"Add"
						</button>
					</Show>
					<button
						class="btn btn-sm btn-ghost"
						on:click=move |_| {
							reset();
							open.set(false);
						}
					>
						"Cancel"
					</button>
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
			// An editor's restore would change nothing where the owner decided.
			let by_owner = owner_decides(
				&page.uri,
				page.owner(),
				&reviews,
				&input.item,
				&current_session().did,
			)
			.decision;
			if by_owner {
				return view! {
					<li class="flex items-center gap-2 text-sm">
						<span class="flex-1 min-w-0 truncate">{what}" · "{who}</span>
						<span class="text-xs opacity-60">"Hidden by the owner"</span>
					</li>
				}
				.into_any();
			}
			view! {
				<li class="flex items-center gap-2 text-sm">
					<span class="flex-1 min-w-0 truncate">{what}" · "{who}</span>
					<button
						class="btn btn-xs"
						disabled=move || ctx.busy.get()
						on:click=move |_| {
							let input = input.clone();
							let reviews = reviews.clone();
							ctx.act(async move {
								write_reviews(&current_session(), &[input], &reviews)
									.await
									.map_err(|e| e.to_string())
							});
						}
					>
						"Restore"
					</button>
				</li>
			}
			.into_any()
		})
		.collect_view();
	view! {
		<details class="mt-4">
			<summary class="cursor-pointer text-sm opacity-80">
				{format!("Hidden entries ({})", page.hidden.len())}
			</summary>
			<ul class="flex flex-col gap-1 mt-2">{rows}</ul>
		</details>
	}
}
