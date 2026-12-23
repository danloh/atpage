//! `/feed`: what the viewer and the accounts they follow publish in other
//! atproto apps (Following), the viewer's own records (Mine), or one other
//! account's records (a tab opened from a card's handle, kept in the URL as
//! `?h=handle` so it survives a reload).

use std::collections::{BTreeSet, HashMap, HashSet};

use leptos::html::Div;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_query_map};

use crate::feed::card::{CardView, label_warning, time_ago};
use crate::feed::gather::{FeedRequest, Scope, cards_for, feed_page};
use crate::feed::index::channel;
use crate::feed::live::{self, LiveCount};
use crate::feed::{self as feedmod};
use crate::pages::atpage::ShareBtn;
use crate::pages::nav::Nav;
use crate::resources::auth::{ProfileRes, use_auth};
use crate::xrpc::{graph, identity, now_ms};

/// Empty pages (every read went to sources with nothing new this far down)
/// read on at once, at most this many times per click.
const AUTO_CONTINUE: usize = 3;
/// A background fill reads in calls of a bounded size, this long apart...
const FILL_PAUSE_MS: u32 = 1_000;
/// ...and at most this many calls per feed and visit (the rest of the
/// sources come in as the live channel covers them, or on a later fill).
const FILL_MAX_CALLS: usize = 30;

/// The Feed's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
	Following,
	Mine,
	/// The account in `account`.
	Account,
}

#[component]
pub fn FeedPage() -> impl IntoView {
	// `?h=`: the account tab to open (a handle or DID).
	let initial = use_query_map()
		.with_untracked(|q| q.get("h"))
		.map(|h| h.trim().trim_start_matches('@').to_string())
		.filter(|h| !h.is_empty());
	let auth = use_auth(&match &initial {
		Some(h) => format!("/feed?h={}", js_sys::encode_uri_component(h)),
		None => "/feed".to_string(),
	});
	let st = feedmod::state();
	let tab_on = RwSignal::new(if initial.is_some() { Tab::Account } else { Tab::Following });
	// The account tab: (did, handle).
	let account = RwSignal::new(None::<(String, String)>);
	// `?h=` being resolved to a DID.
	let resolving = RwSignal::new(initial.is_some());
	let filter = RwSignal::new(BTreeSet::<String>::new());
	let cards = RwSignal::new(Vec::<CardView>::new());
	let cursor = RwSignal::new(None::<String>);
	let done = RwSignal::new(false);
	let loading = RwSignal::new(false);
	let error = RwSignal::new(None::<String>);
	let info = RwSignal::new(String::new());
	let profiles = RwSignal::new(HashMap::<String, ProfileRes>::new());
	let ready = RwSignal::new(false);
	let generation = StoredValue::new(0u64);
	let live = StoredValue::new_local(None::<LiveCount>);
	let live_count = RwSignal::new(None::<ReadSignal<usize>>);
	let add_target = RwSignal::new(None::<CardView>);
	let add = Callback::new(move |c: CardView| add_target.set(Some(c)));
	let open_account = Callback::new(move |(did, handle): (String, String)| {
		if did == auth.get_untracked().did {
			tab_on.set(Tab::Mine);
			return;
		}
		if account.with_untracked(|a| a.as_ref().map(|(d, _)| d) != Some(&did)) {
			account.set(Some((did, handle)));
		}
		tab_on.set(Tab::Account);
		if let Some(w) = web_sys::window() {
			w.scroll_to_with_x_and_y(0.0, 0.0);
		}
	});

	// Apps shown: the enabled ones, narrowed by the chips.
	let shown = Memo::new(move |_| {
		let enabled = st.prefs().enabled_apps;
		let f = filter.get();
		let narrowed: Vec<String> = enabled.iter().filter(|a| f.contains(*a)).cloned().collect();
		// A filter naming no enabled app (one turned off since): show them all.
		if narrowed.is_empty() { enabled } else { narrowed }
	});

	let stop_live = move || {
		live.update_value(|l| {
			if let Some(l) = l.take() {
				l.stop();
			}
		});
		live_count.set(None);
	};
	on_cleanup(move || {
		live.update_value(|l| {
			if let Some(l) = l.take() {
				l.stop();
			}
		})
	});

	// A partial first page's full version, read in the background: offered
	// through a pill (cards, cursor, how many are new), never swapped in
	// under the reader.
	let pending = RwSignal::new(None::<(Vec<CardView>, Option<String>, usize)>);
	// Cards come from this device's index while the network page loads.
	let updating = RwSignal::new(false);
	let filling = StoredValue::new(HashSet::<String>::new());

	let load = move |reset: bool, refresh: bool| {
		let a = auth.get_untracked();
		if a.is_null() {
			return;
		}
		if reset {
			generation.update_value(|g| *g += 1);
			cards.set(Vec::new());
			cursor.set(None);
			done.set(false);
			pending.set(None);
			updating.set(false);
			stop_live();
		} else if loading.get_untracked() || done.get_untracked() {
			return;
		}
		let generation_now = generation.get_value();
		let current = move || generation.try_get_value() == Some(generation_now);
		let ids = shown.get_untracked();
		let dir = st.dir.get_untracked();
		let specs = dir.collections_for(&ids);
		if specs.is_empty() {
			done.set(true);
			loading.set(false);
			info.set(String::new());
			return;
		}
		let tab_now = tab_on.get_untracked();
		let scope_now = if tab_now == Tab::Following { Scope::Following } else { Scope::Mine };
		// Whose records Mine reads: the viewer's, or the account tab's.
		let source = match (tab_now, account.get_untracked()) {
			(Tab::Account, Some((did, _))) => did,
			(Tab::Account, None) => return,
			_ => a.did.clone(),
		};
		let feed_key = format!("{source}|{scope_now:?}|{}", ids.join(","));
		let mut req = FeedRequest {
			cursor: if reset { None } else { cursor.get_untracked() },
			refresh,
			..FeedRequest::new(source.clone(), scope_now, specs.clone())
		};
		// The live channel keeps the viewer's Following sources current in the
		// index, for every enabled app (whatever the chips show).
		if reset && scope_now == Scope::Following {
			let all: Vec<String> =
				dir.collections_for(&st.prefs().enabled_apps).into_iter().map(|c| c.nsid).collect();
			let viewer = a.did.clone();
			spawn_local(async move { channel::ensure(&viewer, &all).await });
		}
		loading.set(true);
		error.set(None);
		let set: BTreeSet<String> = ids.iter().cloned().collect();
		spawn_local(async move {
			// Cold start: the index's first page at once (no network).
			if reset && !refresh {
				let cached =
					feed_page(&FeedRequest { cache_only: true, sample: None, ..req.clone() }).await;
				if let Some(p) = cached.ok().filter(|p| !p.items.is_empty()) {
					let c = cards_for(&dir, &set, p.items).await;
					if current() && loading.get_untracked() && cards.with_untracked(Vec::is_empty) {
						cards.set(c);
						updating.set(true);
					}
				}
			}
			let mut res = feed_page(&req).await;
			// A page's reads are bounded: one that found nothing to show goes on.
			let mut partial = false;
			for _ in 0..AUTO_CONTINUE {
				match &res {
					Ok(p) if p.items.is_empty() && p.cursor.is_some() && current() => {
						partial |= p.partial;
						req = FeedRequest { cursor: p.cursor.clone(), refresh: false, ..req };
						res = feed_page(&req).await;
					}
					_ => break,
				}
			}
			// The page may be gone (or reloaded) by now.
			if !current() {
				return;
			}
			let mut page = match res {
				Ok(p) => p,
				Err(e) => {
					error.set(Some(e.to_string()));
					loading.set(false);
					updating.set(false);
					return;
				}
			};
			page.partial |= partial;
			let new_cards = cards_for(&dir, &set, page.items).await;
			if !current() {
				return;
			}
			let mut missing: Vec<String> = Vec::new();
			profiles.with_untracked(|m| {
				for c in &new_cards {
					if !m.contains_key(&c.did) && !missing.contains(&c.did) {
						missing.push(c.did.clone());
					}
				}
			});
			if reset {
				cards.set(new_cards);
			} else {
				cards.update(|c| c.extend(new_cards));
			}
			updating.set(false);
			done.set(page.cursor.is_none());
			cursor.set(page.cursor);
			info.set(match (scope_now, page.failed) {
				(Scope::Mine, 0) => String::new(),
				(Scope::Mine, _) => "Some records could not be read.".into(),
				(_, 0) => format!("From {} accounts.", page.sources),
				(_, f) => format!("From {} accounts; {f} reads failed.", page.sources),
			});
			loading.set(false);
			// A sample: the rest of the sources in the background, a bounded
			// call at a time, then the full first page through the pill.
			if page.partial && !filling.with_value(|f| f.contains(&feed_key)) {
				filling.update_value(|f| {
					f.insert(feed_key.clone());
				});
				let (dir, set, key) = (dir.clone(), set.clone(), feed_key.clone());
				let full_req = FeedRequest {
					cursor: None,
					sample: None,
					refresh: false,
					background: true,
					..req.clone()
				};
				spawn_local(async move {
					let mut full = feed_page(&full_req).await;
					for _ in 1..FILL_MAX_CALLS {
						if !matches!(&full, Ok(p) if p.partial) || !current() {
							break;
						}
						gloo::timers::future::TimeoutFuture::new(FILL_PAUSE_MS).await;
						if !current() {
							break;
						}
						full = feed_page(&full_req).await;
					}
					let _ = filling.try_update_value(|f| f.remove(&key));
					if !current() {
						return;
					}
					let Ok(full) = full else { return };
					let full_cards = cards_for(&dir, &set, full.items).await;
					if !current() {
						return;
					}
					let shown: HashSet<String> =
						cards.with_untracked(|c| c.iter().map(|c| c.uri.clone()).collect());
					let count = full_cards.iter().filter(|c| !shown.contains(&c.uri)).count();
					if count > 0 {
						pending.set(Some((full_cards, full.cursor, count)));
					}
				});
			}
			if !missing.is_empty() {
				let got = graph::profiles(&missing).await;
				let _ = profiles.try_update(|m| m.extend(got));
			}
			if reset {
				// The saved source list spares reading follows: read them now,
				// after the first page is shown.
				let follows = match graph::cached_follows(&a.did) {
					_ if scope_now == Scope::Mine => Vec::new(),
					Some(f) => f,
					None if scope_now == Scope::Following => {
						graph::follows(&a.did, false).await.unwrap_or_default()
					}
					None => Vec::new(),
				};
				if !current() {
					return;
				}
				let lc = live::start(&source, scope_now, &follows, &specs);
				live_count.set(Some(lc.count));
				live.set_value(Some(lc));
			}
		});
	};
	// Shows the full first page the background fill found.
	let apply_pending = move |_| {
		let Some((c, next, _)) = pending.get_untracked() else { return };
		pending.set(None);
		cards.set(c);
		done.set(next.is_none());
		cursor.set(next);
		if let Some(w) = web_sys::window() {
			w.scroll_to_with_x_and_y(0.0, 0.0);
		}
	};

	if let Some(h) = initial {
		spawn_local(async move {
			match identity::resolve_actor(&h).await {
				Ok(did) => {
					// A DID in the URL: show its handle on the tab when known.
					let handle = if h.starts_with("did:") {
						identity::handle_for(&did).await.unwrap_or(h)
					} else {
						h
					};
					if did == auth.get_untracked().did {
						let _ = tab_on.try_set(Tab::Mine);
					} else {
						let _ = account.try_set(Some((did, handle)));
					}
				}
				Err(e) => {
					let _ = error.try_set(Some(format!("Could not find @{h}: {e}")));
					let _ = tab_on.try_set(Tab::Following);
				}
			}
			let _ = resolving.try_set(false);
		});
	}
	// The URL follows the account tab (replacing the history entry).
	let navigate = StoredValue::new_local(use_navigate());
	Effect::new(move |_| {
		// `?h=` only while the account tab is open.
		let on_account = tab_on.get() == Tab::Account;
		let handle = account.with(|a| a.as_ref().map(|(_, h)| h.clone())).filter(|_| on_account);
		if resolving.get() {
			return;
		}
		let search =
			handle.map(|h| format!("?h={}", js_sys::encode_uri_component(&h))).unwrap_or_default();
		let now = web_sys::window().and_then(|w| w.location().search().ok()).unwrap_or_default();
		if now != search {
			let opts = NavigateOptions { replace: true, scroll: false, ..Default::default() };
			navigate.try_with_value(|n| n(&format!("/feed{search}"), opts));
		}
	});

	// Settings and custom apps first, then the first page.
	Effect::new(move |_| {
		let did = crate::resources::auth::session_did().get();
		if did.is_empty() {
			return;
		}
		spawn_local(async move {
			st.load(&did, false).await;
			ready.set(true);
		});
	});
	Effect::new(move |_| {
		tab_on.track();
		account.track();
		shown.track();
		if ready.get() {
			load(true, false);
		}
	});

	let chip_apps = Signal::derive(move || {
		let dir = st.dir.get();
		st.prefs()
			.enabled_apps
			.into_iter()
			.filter_map(|id| dir.get_app(&id).map(|a| (id.clone(), a.name.clone())))
			.collect()
	});

	let tab = move |t: Tab, label: &'static str| {
		view! {
			<a
				role="tab"
				class=move || if tab_on.get() == t { "tab tab-active" } else { "tab" }
				on:click=move |_| tab_on.set(t)
			>
				{label}
			</a>
		}
	};
	let account_tab = move || {
		account.get().map(|(_, handle)| {
			let close = move |ev: leptos::ev::MouseEvent| {
				ev.stop_propagation();
				if tab_on.get_untracked() == Tab::Account {
					tab_on.set(Tab::Following);
				}
				account.set(None);
			};
			view! {
				<a
					role="tab"
					class=move || {
						if tab_on.get() == Tab::Account {
							"tab tab-active gap-1"
						} else {
							"tab gap-1"
						}
					}
					title=format!("@{handle}")
					on:click=move |_| tab_on.set(Tab::Account)
				>
					<span class="max-w-40 truncate">{format!("@{handle}")}</span>
					<span class="opacity-60 hover:opacity-100" title="Close" on:click=close>
						"✕"
					</span>
				</a>
			}
		})
	};

	view! {
		<Title text="Feed · atpage" />
		<Nav active="/feed" />
		<div class="flex flex-col gap-3 p-2 mx-auto max-w-2xl w-full">
			<div class="flex items-center gap-2">
				<div role="tablist" class="tabs tabs-box tabs-sm">
					{tab(Tab::Following, "Following")}
					{tab(Tab::Mine, "Mine")}
					{account_tab}
				</div>
				<span class="flex-1" />
				{move || {
					live_count
						.get()
						.map(|c| c.get())
						.filter(|n| *n > 0)
						.map(|n| {
							view! {
								<button
									class="btn btn-sm btn-primary rounded-full"
									on:click=move |_| load(true, true)
								>
									{format!("{n} new")}
								</button>
							}
						})
				}}
				<button
					class="btn btn-sm btn-ghost"
					title="Refresh"
					on:click=move |_| load(true, true)
				>
					"↻"
				</button>
			</div>
			<div class="flex gap-1 items-center">
				<AppChips apps=chip_apps filter=filter />
				<a
					href=crate::helper::base::href("/apps")
					class="btn btn-xs btn-ghost shrink-0 -ml-2 pb-1"
					title="Choose apps"
				>
					"Apps…"
				</a>
			</div>
			<Show when=move || ready.get() && shown.with(|s| s.is_empty())>
				<div class="alert">
					"No apps are on. " <a class="link" href=crate::helper::base::href("/apps")>
						"Choose the apps your Feed shows."
					</a>
				</div>
			</Show>
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			{move || {
				pending
					.with(|p| p.as_ref().map(|(_, _, n)| *n))
					.map(|n| {
						view! {
							<button
								class="btn btn-sm btn-primary rounded-full self-center"
								on:click=apply_pending
							>
								{format!("Show {n} more from everyone you follow")}
							</button>
						}
					})
			}}
			<Show when=move || updating.get()>
				<div class="text-xs opacity-60 self-center">"Updating…"</div>
			</Show>
			<For each=move || cards.get() key=|c| c.uri.clone() let:c>
				<Card c=c profiles=profiles filter=filter add=add on_handle=open_account />
			</For>
			<div class="flex flex-col items-center gap-1 py-4 text-sm opacity-70">
				<Show when=move || !ready.get() || loading.get() || resolving.get()>
					<span class="loading loading-dots" />
				</Show>
				<Show when=move || ready.get() && !loading.get() && !resolving.get() && !done.get()>
					<button class="btn btn-sm" on:click=move |_| load(false, false)>
						"Load more"
					</button>
				</Show>
				<Show when=move || {
					ready.get() && !loading.get() && done.get() && !shown.with(|s| s.is_empty())
				}>
					<span>
						{move || {
							if cards.with(|c| c.is_empty()) {
								"Nothing here yet."
							} else {
								"End of the Feed."
							}
						}}
					</span>
				</Show>
				<span>{move || info.get()}</span>
			</div>
			<crate::pages::add_to_page::AddToPage target=add_target />
		</div>
	}
}

/// The app filter: `All`, then one chip per app (id, name), on one line that
/// scrolls sideways. Chips toggle apps in `filter`; `All` empties it.
#[component]
pub fn AppChips(
	apps: Signal<Vec<(String, String)>>,
	filter: RwSignal<BTreeSet<String>>,
) -> impl IntoView {
	// `All` is on while no listed app is picked (a filter of other apps shows all).
	let all_on = move || filter.with(|f| apps.with(|a| !a.iter().any(|(id, _)| f.contains(id))));
	let chip_class = |on: bool| {
		if on {
			"btn btn-xs btn-primary rounded-full shrink-0 at-app-chip"
		} else {
			"btn btn-xs rounded-full shrink-0 app-chip at-app-chip"
		}
	};
	let row = NodeRef::<Div>::new();
	// Mouse drag: (pointer id, start x, start scrollLeft) while the button is down;
	// `dragged` once it moved past a few px, so the release is not a chip click.
	let drag = StoredValue::new(None::<(i32, i32, i32)>);
	let dragged = StoredValue::new(false);
	let on_down = move |ev: web_sys::PointerEvent| {
		if ev.pointer_type() != "mouse" || ev.button() != 0 {
			return;
		}
		let Some(el) = row.get_untracked() else { return };
		drag.set_value(Some((ev.pointer_id(), ev.client_x(), el.scroll_left())));
		dragged.set_value(false);
	};
	let on_move = move |ev: web_sys::PointerEvent| {
		let (Some((id, x0, left0)), Some(el)) = (drag.get_value(), row.get_untracked()) else {
			return;
		};
		let dx = ev.client_x() - x0;
		if !dragged.get_value() {
			if dx.abs() < 5 {
				return;
			}
			dragged.set_value(true);
			let _ = el.set_pointer_capture(id);
		}
		el.set_scroll_left(left0 - dx);
	};
	let on_up = move |_| drag.set_value(None);
	// Vertical wheel scrolls the row sideways, until it hits an end (then the page scrolls).
	let on_wheel = move |ev: web_sys::WheelEvent| {
		let Some(el) = row.get_untracked() else { return };
		let (dx, dy) = (ev.delta_x(), ev.delta_y());
		if dy == 0.0 || dx.abs() > dy.abs() {
			return;
		}
		let max = el.scroll_width() - el.client_width();
		let left = el.scroll_left();
		if max <= 0 || (dy < 0.0 && left <= 0) || (dy > 0.0 && left >= max) {
			return;
		}
		ev.prevent_default();
		// deltaMode 1 = lines
		let step = if ev.delta_mode() == 1 { dy * 16.0 } else { dy };
		el.set_scroll_left(left + step as i32);
	};
	view! {
		<div
			node_ref=row
			class="flex flex-1 min-w-0 gap-1.5 items-center overflow-x-auto pb-1 pr-6 select-none hover-scrollbar chip-fade at-app-chips"
			on:pointerdown=on_down
			on:pointermove=on_move
			on:pointerup=on_up
			on:pointercancel=on_up
			on:wheel=on_wheel
		>
			<button
				class=move || chip_class(all_on())
				on:click=move |_| {
					if !dragged.get_value() {
						filter.set(BTreeSet::new())
					}
				}
			>
				"All"
			</button>
			<For each=move || apps.get() key=|(id, name)| (id.clone(), name.clone()) let:app>
				{
					let (id, name) = app;
					let id2 = id.clone();
					let on = move || filter.with(|f| f.contains(&id2));
					view! {
						<button
							class=move || chip_class(on())
							on:click=move |_| {
								if !dragged.get_value() {
									filter
										.update(|f| {
											if !f.remove(&id) {
												f.insert(id.clone());
											}
										})
								}
							}
						>
							{name}
						</button>
					}
				}
			</For>
		</div>
	}
}

/// An app id as a class suffix: `leaflet`, `custom:my-app` → `custom-my-app`.
fn app_class(id: &str) -> String {
	id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect()
}

/// One Feed card.
#[component]
pub fn Card(
	c: CardView,
	profiles: RwSignal<HashMap<String, ProfileRes>>,
	#[prop(optional)] filter: Option<RwSignal<BTreeSet<String>>>,
	/// "Add to page" (signed-in Feed).
	#[prop(optional)]
	add: Option<Callback<CardView>>,
	/// Makes the handle a button that shows this account's records:
	/// `(did, handle)` (signed-in Feed).
	#[prop(optional)]
	on_handle: Option<Callback<(String, String)>>,
	/// A share menu for the card's link (public pages).
	#[prop(optional)]
	share: bool,
) -> impl IntoView {
	let did = c.did.clone();
	let did2 = did.clone();
	let profile = Signal::derive(move || profiles.with(|m| m.get(&did).cloned()));
	let name = move || profile.get().map(|p| p.name()).unwrap_or_else(|| did2.clone());
	let handle = move || profile.get().map(|p| format!("@{}", p.handle)).unwrap_or_default();
	let avatar = move || profile.get().and_then(|p| p.avatar);
	let bsky_href = format!("https://bsky.app/profile/{}", c.did);
	let did4 = c.did.clone();
	let handle_el = move || match (on_handle, profile.get()) {
		(Some(f), Some(p)) => {
			let (did, h) = (did4.clone(), p.handle.clone());
			view! {
				<button
					class="min-w-0 shrink-[3] opacity-60 truncate link link-hover at-hdl"
					title=format!("Show @{h}'s Feed")
					on:click=move |_| f.run((did.clone(), h.clone()))
				>
					{format!("@{}", p.handle)}
				</button>
			}
			.into_any()
		}
		_ => view! { <span class="min-w-0 shrink-[3] opacity-60 truncate at-hdl">{handle}</span> }
			.into_any(),
	};
	let did3 = c.did.clone();
	let profile_href = move || {
		crate::helper::base::href(&format!(
			"/{}",
			profile.get().map(|p| p.handle).unwrap_or_else(|| did3.clone())
		))
	};
	let when = time_ago(&c.time, now_ms());
	let app_chip = c.app_id.clone().zip(c.app_name.clone()).map(|(id, app_name)| match filter {
		Some(f) => view! {
			<button
				class="badge badge-ghost badge-sm shrink-0 whitespace-nowrap at-kind"
				title="Show only this app"
				on:click=move |_| f.set(BTreeSet::from([id.clone()]))
			>
				{app_name}
			</button>
		}
		.into_any(),
		None => view! {
			<span class="badge badge-ghost badge-sm shrink-0 whitespace-nowrap at-kind">
				{app_name}
			</span>
		}
		.into_any(),
	});
	// `at-*` classes are hooks for a page's custom CSS.
	let card_class = match &c.app_id {
		Some(id) => format!(
			"card card-border bg-base-100 w-full p-3 flex flex-col gap-2 break-words at-card at-card-{}",
			app_class(id)
		),
		None => "card card-border bg-base-100 w-full p-3 flex flex-col gap-2 break-words at-card"
			.to_string(),
	};
	view! {
		<article class=card_class>
			<header class="flex items-center gap-2 min-w-0 text-sm whitespace-nowrap at-meta">
				{move || {
					avatar()
						.map(|src| {
							view! {
								<a
									class="shrink-0"
									href=bsky_href.clone()
									target="_blank"
									rel="noopener noreferrer"
									title="Bluesky profile"
								>
									<img
										class="w-6 h-6 rounded-full at-ava"
										src=src
										loading="lazy"
									/>
								</a>
							}
						})
				}}
				<a
					class="shrink-0 max-w-[60%] font-semibold link link-hover truncate at-author"
					href=profile_href
				>
					{name}
				</a> {handle_el} <span class="shrink-0 opacity-60">"·"</span>
				<span class="shrink-0 opacity-60 at-date" title=c.time.clone()>
					{when}
				</span> <span class="flex-1 min-w-0" /> {app_chip}
			</header>
			<CardBody c=c add=add share=share />
		</article>
	}
}

/// What a card shows below its header (also used for record entries on pages).
#[component]
pub fn CardBody(
	c: CardView,
	/// "Add to page", on the link's line.
	#[prop(default = None)]
	add: Option<Callback<CardView>>,
	/// A share menu for the link, on its line.
	#[prop(optional)]
	share: bool,
) -> impl IntoView {
	let share = c.link.clone().filter(|_| share).map(|href| {
		view! {
			<div class="shrink-0 ml-auto">
				<ShareBtn text=href />
			</div>
		}
	});
	let link = c.link.clone().zip(c.link_label.clone()).map(|(href, label)| {
		view! {
			<a
				class="min-w-0 truncate link link-primary text-sm at-title-link"
				href=href.clone()
				title=href
				target="_blank"
				rel="noopener noreferrer"
			>
				{label}
			</a>
		}
	});
	let add = add.map(|f| {
		let c = c.clone();
		view! {
			<button
				class="btn btn-xs btn-ghost shrink-0 ml-auto"
				on:click=move |_| f.run(c.clone())
			>
				"Add to page"
			</button>
		}
	});
	let footer = (link.is_some() || add.is_some())
		.then(|| view! { <div class="flex items-center gap-2 min-w-0">{link}{add}{share}</div> });
	// A labelled record (`porn`, `!warn`…) stays behind a cover until the
	// viewer clicks it; its image isn't fetched until then.
	let warning = (!c.labels.is_empty()).then(|| label_warning(&c.labels));
	let revealed = RwSignal::new(warning.is_none());
	let content = move || {
		let image = c.image.clone().map(|src| {
			view! {
				<img
					class="rounded block mx-auto max-w-full h-auto max-h-[70vh] object-contain at-image"
					src=src
					alt=c.image_alt.clone().unwrap_or_default()
					loading="lazy"
				/>
			}
		});
		let meta = (!c.meta.is_empty())
			.then(|| view! { <div class="text-xs opacity-70 at-info">{c.meta.join(" · ")}</div> });
		view! {
			{c.title.clone().map(|t| view! { <h3 class="font-bold at-title">{t}</h3> })}
			{meta}
			{c
				.text
				.clone()
				.map(|t| view! { <p class="text-sm whitespace-pre-line at-ctn">{t}</p> })}
			{image}
		}
	};
	let cover = move || {
		view! {
			<LabelCover
				warning=warning.clone().unwrap_or_default()
				by_author=true
				revealed=revealed
			/>
		}
	};
	view! {
		<Show when=move || revealed.get() fallback=cover>
			{content.clone()}
		</Show>
		{footer}
	}
}

/// What stands in for labelled content (`porn`, `!warn`…) until the viewer
/// clicks it, which sets `revealed`.
#[component]
pub fn LabelCover(
	/// From [`label_warning`].
	warning: String,
	/// Whether only the author applied the labels.
	by_author: bool,
	revealed: RwSignal<bool>,
) -> impl IntoView {
	let note = if by_author {
		"Labelled by the author · click to show"
	} else {
		"Labelled · click to show"
	};
	view! {
		<button
			class="w-full rounded bg-base-200 px-3 py-6 flex flex-col items-center gap-1 text-sm hover:bg-base-300 at-cover"
			title="Show the content"
			on:click=move |_| revealed.set(true)
		>
			<span class="font-semibold">{warning}</span>
			<span class="opacity-60">{note}</span>
		</button>
	}
}
