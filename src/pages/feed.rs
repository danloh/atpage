//! `/feed`: what the viewer and the accounts they follow publish in other
//! atproto apps (Following), or the viewer's own records (Mine).

use std::collections::{BTreeSet, HashMap};

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;

use crate::feed::card::{CardView, time_ago};
use crate::feed::gather::{FeedRequest, Scope, cards_for, feed_page};
use crate::feed::live::{self, LiveCount};
use crate::feed::{self as feedmod};
use crate::pages::nav::Nav;
use crate::resources::auth::{ProfileRes, use_auth};
use crate::xrpc::{graph, now_ms};

#[component]
pub fn FeedPage() -> impl IntoView {
	let auth = use_auth("/feed");
	let st = feedmod::state();
	let scope = RwSignal::new(Scope::Following);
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

	// Apps shown: the enabled ones, narrowed by the chips.
	let shown = Memo::new(move |_| {
		let enabled = st.prefs().enabled_apps;
		let f = filter.get();
		if f.is_empty() { enabled } else { enabled.into_iter().filter(|a| f.contains(a)).collect::<Vec<_>>() }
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
			stop_live();
		} else if loading.get_untracked() || done.get_untracked() {
			return;
		}
		let generation_now = generation.get_value();
		let ids = shown.get_untracked();
		let dir = st.dir.get_untracked();
		let specs = dir.collections_for(&ids);
		if specs.is_empty() {
			done.set(true);
			loading.set(false);
			info.set(String::new());
			return;
		}
		let scope_now = scope.get_untracked();
		let req = FeedRequest {
			viewer: a.did.clone(),
			scope: scope_now,
			collections: specs.clone(),
			cursor: if reset { None } else { cursor.get_untracked() },
			refresh,
		};
		loading.set(true);
		error.set(None);
		spawn_local(async move {
			let res = feed_page(&req).await;
			// The page may be gone (or reloaded) by now.
			if generation.try_get_value() != Some(generation_now) {
				return;
			}
			let page = match res {
				Ok(p) => p,
				Err(e) => {
					error.set(Some(e.to_string()));
					loading.set(false);
					return;
				}
			};
			let set: BTreeSet<String> = ids.iter().cloned().collect();
			let new_cards = cards_for(&dir, &set, page.items).await;
			if generation.try_get_value() != Some(generation_now) {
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
			cards.update(|c| c.extend(new_cards));
			done.set(page.cursor.is_none());
			cursor.set(page.cursor);
			info.set(match (scope_now, page.failed) {
				(Scope::Mine, 0) => String::new(),
				(Scope::Mine, _) => "Some records could not be read.".into(),
				(_, 0) => format!("From {} accounts.", page.sources),
				(_, f) => format!("From {} accounts; {f} reads failed.", page.sources),
			});
			loading.set(false);
			if !missing.is_empty() {
				let got = graph::profiles(&missing).await;
				let _ = profiles.try_update(|m| m.extend(got));
			}
			if reset {
				// The saved source list spares reading follows: read them now,
				// after the first page is shown.
				let follows = match graph::cached_follows(&a.did) {
					Some(f) => f,
					None if scope_now == Scope::Following => graph::follows(&a.did, false).await.unwrap_or_default(),
					None => Vec::new(),
				};
				if generation.try_get_value() != Some(generation_now) {
					return;
				}
				let lc = live::start(&a.did, scope_now, &follows, &specs);
				live_count.set(Some(lc.count));
				live.set_value(Some(lc));
			}
		});
	};

	// Settings and custom apps first, then the first page.
	Effect::new(move |_| {
		let did = auth.get().did;
		if did.is_empty() {
			return;
		}
		spawn_local(async move {
			st.load(&did, false).await;
			ready.set(true);
		});
	});
	Effect::new(move |_| {
		scope.track();
		shown.track();
		if ready.get() {
			load(true, false);
		}
	});

	let chips = move || {
		let dir = st.dir.get();
		st.prefs()
			.enabled_apps
			.into_iter()
			.filter_map(|id| dir.get_app(&id).map(|a| (id.clone(), a.name.clone())))
			.map(|(id, name)| {
				let id2 = id.clone();
				let on = move || filter.with(|f| f.contains(&id2));
				view! {
					<button
						class=move || if on() { "btn btn-xs btn-primary" } else { "btn btn-xs btn-outline" }
						on:click=move |_| filter.update(|f| { if !f.remove(&id) { f.insert(id.clone()); } })
					>
						{name}
					</button>
				}
			})
			.collect_view()
	};

	let tab = move |s: Scope, label: &'static str| {
		view! {
			<a
				role="tab"
				class=move || if scope.get() == s { "tab tab-active" } else { "tab" }
				on:click=move |_| scope.set(s)
			>
				{label}
			</a>
		}
	};

	view! {
		<Title text="Feed · atpage" />
		<Nav active="/feed" />
		<div class="flex flex-col gap-3 p-2 mx-auto max-w-2xl w-full">
			<div class="flex items-center gap-2">
				<div role="tablist" class="tabs tabs-box tabs-sm">
					{tab(Scope::Following, "Following")}
					{tab(Scope::Mine, "Mine")}
				</div>
				<span class="flex-1"></span>
				{move || {
					live_count
						.get()
						.map(|c| c.get())
						.filter(|n| *n > 0)
						.map(|n| view! {
							<button class="btn btn-sm btn-primary rounded-full" on:click=move |_| load(true, true)>
								{format!("{n} new")}
							</button>
						})
				}}
				<button class="btn btn-sm btn-ghost" title="Refresh" on:click=move |_| load(true, true)>"↻"</button>
			</div>
			<div class="flex flex-wrap gap-1 items-center">
				{chips}
				<a href=crate::helper::base::href("/apps") class="btn btn-xs btn-ghost">"Apps…"</a>
			</div>
			<Show when=move || ready.get() && shown.with(|s| s.is_empty())>
				<div class="alert">
					"No apps are on. "
					<a class="link" href=crate::helper::base::href("/apps")>"Choose the apps your Feed shows."</a>
				</div>
			</Show>
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			<For each=move || cards.get() key=|c| c.uri.clone() let:c>
				<Card c=c profiles=profiles filter=filter add=add />
			</For>
			<div class="flex flex-col items-center gap-1 py-4 text-sm opacity-70">
				<Show when=move || !ready.get() || loading.get()>
					<span class="loading loading-dots"></span>
				</Show>
				<Show when=move || ready.get() && !loading.get() && !done.get()>
					<button class="btn btn-sm" on:click=move |_| load(false, false)>"Load more"</button>
				</Show>
				<Show when=move || ready.get() && !loading.get() && done.get() && !shown.with(|s| s.is_empty())>
					<span>{move || if cards.with(|c| c.is_empty()) { "Nothing here yet." } else { "End of the Feed." }}</span>
				</Show>
				<span>{move || info.get()}</span>
			</div>
			<crate::pages::add_to_page::AddToPage target=add_target />
		</div>
	}
}

/// One Feed card.
#[component]
pub fn Card(
	c: CardView,
	profiles: RwSignal<HashMap<String, ProfileRes>>,
	#[prop(optional)] filter: Option<RwSignal<BTreeSet<String>>>,
	/// "Add to page…" (signed-in Feed).
	#[prop(optional)] add: Option<Callback<CardView>>,
) -> impl IntoView {
	let did = c.did.clone();
	let did2 = did.clone();
	let profile = Signal::derive(move || profiles.with(|m| m.get(&did).cloned()));
	let name = move || profile.get().map(|p| p.name()).unwrap_or_else(|| did2.clone());
	let handle = move || profile.get().map(|p| format!("@{}", p.handle)).unwrap_or_default();
	let avatar = move || profile.get().and_then(|p| p.avatar);
	let did3 = c.did.clone();
	let profile_href = move || crate::helper::base::href(&format!("/{}", profile.get().map(|p| p.handle).unwrap_or_else(|| did3.clone())));
	let when = time_ago(&c.time, now_ms());
	let app_chip = c.app_id.clone().zip(c.app_name.clone()).map(|(id, app_name)| match filter {
		Some(f) => view! {
			<button class="badge badge-ghost badge-sm" title="Show only this app" on:click=move |_| f.set(BTreeSet::from([id.clone()]))>
				{app_name}
			</button>
		}
		.into_any(),
		None => view! { <span class="badge badge-ghost badge-sm">{app_name}</span> }.into_any(),
	});
	view! {
		<article class="card card-border bg-base-100 p-3 flex flex-col gap-2 break-words">
			<header class="flex items-center gap-2 text-sm">
				{move || avatar().map(|src| view! { <img class="w-6 h-6 rounded-full" src=src loading="lazy" /> })}
				<a class="font-semibold link link-hover truncate" href=profile_href>{name}</a>
				<span class="opacity-60 truncate">{handle}</span>
				<span class="opacity-60">"·"</span>
				<span class="opacity-60" title=c.time.clone()>{when}</span>
				<span class="flex-1"></span>
				{app_chip}
			</header>
			<CardBody c=c.clone() />
			{add.map(|f| {
				let c = c.clone();
				view! {
					<div class="flex justify-end">
						<button class="btn btn-xs btn-ghost" on:click=move |_| f.run(c.clone())>"Add to page…"</button>
					</div>
				}
			})}
		</article>
	}
}

/// What a card shows below its header (also used for record entries on pages).
#[component]
pub fn CardBody(c: CardView) -> impl IntoView {
	let image = c.image.clone().map(|src| {
		view! { <img class="rounded max-h-64 object-cover w-full" src=src alt=c.image_alt.clone().unwrap_or_default() loading="lazy" /> }
	});
	let meta = (!c.meta.is_empty()).then(|| view! { <div class="text-xs opacity-70">{c.meta.join(" · ")}</div> });
	let link = c.link.clone().zip(c.link_label.clone()).map(|(href, label)| {
		view! { <a class="link link-primary text-sm" href=href target="_blank" rel="noopener noreferrer">{label}</a> }
	});
	view! {
		{c.title.clone().map(|t| view! { <h3 class="font-bold">{t}</h3> })}
		{meta}
		{c.text.clone().map(|t| view! { <p class="text-sm whitespace-pre-line">{t}</p> })}
		{image}
		{link}
	}
}
