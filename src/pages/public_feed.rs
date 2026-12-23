//! One account's own records in other atproto apps (the Feed's Mine tab,
//! public): shown on its `/:handle` page. The apps are the account's own
//! choice (its `app.atpage.feedPrefs` and custom apps), read without signing
//! in.

use std::collections::{BTreeSet, HashMap};

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::feed::card::CardView;
use crate::feed::catalog::bundled_catalog;
use crate::feed::custom::{self, MAX_CUSTOM_APPS};
use crate::feed::directory::Directory;
use crate::feed::gather::{FeedRequest, Scope, cards_for, feed_page};
use crate::feed::prefs;
use crate::pages::feed::{AppChips, Card};
use crate::resources::auth::{AuthData, ProfileRes, session};

/// The account's app directory and the apps it shows.
async fn directory_of(did: &str) -> (Directory, Vec<String>) {
	let mut dir = Directory::new(bundled_catalog());
	if let Ok((entries, complete)) = custom::list_custom_apps(did).await {
		let apps: Vec<_> =
			entries.iter().filter_map(|e| e.app.clone().ok()).take(MAX_CUSTOM_APPS).collect();
		let existing = entries.iter().map(|e| custom::custom_app_id(&e.rkey)).collect();
		dir.set_custom_apps(complete.then(|| did.to_string()), apps, existing);
	}
	let record = prefs::read_public(did).await.ok().flatten();
	let enabled = dir.resolve_prefs(record.as_ref()).enabled_apps;
	(dir, enabled)
}

#[component]
pub fn PublicFeed(
	profile: ProfileRes,
	/// App id to show only (`?f=`).
	#[prop(optional)]
	only: Option<String>,
) -> impl IntoView {
	let did = profile.did.clone();
	// `!no-unauthenticated`: the account (all of its Feed) or a record asked
	// not to be shown to signed-out viewers.
	let account_hidden = profile.no_unauthenticated();
	let auth = session();
	let signed_out = move || auth.with(AuthData::is_null);
	let hidden = move || account_hidden && signed_out();
	let dir = RwSignal::new(None::<Directory>);
	let enabled = RwSignal::new(Vec::<String>::new());
	let filter = RwSignal::new(
		only.into_iter().filter(|f| !f.trim().is_empty()).collect::<BTreeSet<String>>(),
	);
	let cards = RwSignal::new(Vec::<CardView>::new());
	let cursor = RwSignal::new(None::<String>);
	let done = RwSignal::new(false);
	let loading = RwSignal::new(true);
	let error = RwSignal::new(None::<String>);
	let profiles = RwSignal::new(HashMap::from([(profile.did.clone(), profile)]));
	let generation = StoredValue::new(0u64);

	let shown = Memo::new(move |_| {
		let f = filter.get();
		let list = enabled.get();
		let narrowed: Vec<String> = list.iter().filter(|a| f.contains(*a)).cloned().collect();
		// A filter naming no shown app (an old link): show them all.
		if narrowed.is_empty() { list } else { narrowed }
	});

	let did_load = StoredValue::new(did.clone());
	let load = move |reset: bool| {
		let Some(d) = dir.get_untracked() else { return };
		if reset {
			generation.update_value(|g| *g += 1);
			cards.set(Vec::new());
			cursor.set(None);
			done.set(false);
		} else if loading.get_untracked() || done.get_untracked() {
			return;
		}
		let generation_now = generation.get_value();
		let ids = shown.get_untracked();
		let specs = d.collections_for(&ids);
		if specs.is_empty() {
			done.set(true);
			loading.set(false);
			return;
		}
		let req = FeedRequest {
			cursor: if reset { None } else { cursor.get_untracked() },
			..FeedRequest::new(did_load.get_value(), Scope::Mine, specs)
		};
		loading.set(true);
		error.set(None);
		spawn_local(async move {
			let res = feed_page(&req).await;
			if generation.try_get_value() != Some(generation_now) {
				return;
			}
			match res {
				Ok(page) => {
					let set: BTreeSet<String> = ids.into_iter().collect();
					let new_cards = cards_for(&d, &set, page.items).await;
					if generation.try_get_value() != Some(generation_now) {
						return;
					}
					cards.update(|c| c.extend(new_cards));
					done.set(page.cursor.is_none());
					cursor.set(page.cursor);
				}
				Err(e) => error.set(Some(e.to_string())),
			}
			loading.set(false);
		});
	};

	let did_dir = did.clone();
	spawn_local(async move {
		let (d, apps) = directory_of(&did_dir).await;
		let _ = enabled.try_set(apps);
		let _ = dir.try_set(Some(d));
	});
	Effect::new(move |_| {
		shown.track();
		if !hidden() && dir.with(Option::is_some) {
			load(true);
		}
	});

	let chip_apps = Signal::derive(move || {
		let Some(d) = dir.get() else { return Vec::new() };
		let list = enabled.get();
		// One app: nothing to filter.
		if list.len() < 2 {
			return Vec::new();
		}
		list.into_iter()
			.filter_map(|id| d.get_app(&id).map(|a| (id.clone(), a.name.clone())))
			.collect()
	});

	let visible = move || {
		let out = signed_out();
		cards.get().into_iter().filter(|c| !(out && c.signed_in_only)).collect::<Vec<_>>()
	};
	let notice = || {
		view! {
			<p class="text-sm opacity-70 text-center py-2">
				"This account's Feed is shown only to signed-in users."
			</p>
		}
	};
	view! {
		<Show when=move || !hidden() fallback=notice>
			<div class="w-full flex flex-col gap-2 at-box at-feed">
				<Show when=move || chip_apps.with(|a| !a.is_empty())>
					<AppChips apps=chip_apps filter=filter />
				</Show>
				{move || {
					error.get().map(|e| view! { <div class="alert alert-error text-sm">{e}</div> })
				}}
				<For each=visible key=|c| c.uri.clone() let:c>
					<Card c=c profiles=profiles filter=filter share=true />
				</For>
				<div class="flex flex-col items-center gap-1 py-2 text-sm opacity-70">
					<Show when=move || loading.get()>
						<span class="loading loading-dots" />
					</Show>
					<Show when=move || !loading.get() && !done.get()>
						<button class="btn btn-sm" on:click=move |_| load(false)>
							"Load more"
						</button>
					</Show>
					<Show when=move || !loading.get() && done.get() && visible().is_empty()>
						<span>"Nothing here yet."</span>
					</Show>
				</div>
			</div>
		</Show>
	}
}
