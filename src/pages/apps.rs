//! `/apps`: which apps the Feed shows, in which order, and the user's own
//! (custom) app definitions.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use phosphor_leptos::{CARET_DOWN, CARET_UP, Icon};

use crate::feed::custom::{CUSTOM_APP_PREFIX, delete_custom_app, is_custom_app_id};
use crate::feed::{self as feedmod};
use crate::pages::nav::Nav;
use crate::resources::auth::{current_session, use_auth};

#[component]
pub fn AppsPage() -> impl IntoView {
	use_auth("/apps");
	let st = feedmod::state();
	let error = RwSignal::new(None::<String>);
	let saving = RwSignal::new(false);

	Effect::new(move |_| {
		let did = crate::resources::auth::session_did().get();
		if !did.is_empty() {
			spawn_local(async move { st.load(&did, false).await });
		}
	});

	let save = move |next: crate::feed::directory::FeedPrefs| {
		saving.set(true);
		error.set(None);
		spawn_local(async move {
			if let Err(e) = st.save_prefs(next).await {
				error.set(Some(e));
			}
			saving.set(false);
		});
	};
	let toggle = move |id: String, on: bool| {
		let dir = st.dir.get_untracked();
		save(dir.with_app_enabled(&st.prefs(), &id, on));
	};
	let shift = move |id: String, by: isize| {
		let prefs = st.prefs();
		let mut order = prefs.order.clone();
		let Some(i) = order.iter().position(|x| *x == id) else { return };
		let j = i as isize + by;
		if j < 0 || j as usize >= order.len() {
			return;
		}
		order.swap(i, j as usize);
		let dir = st.dir.get_untracked();
		save(dir.with_order(&prefs, &order));
	};
	let remove = move |rkey: String| {
		let ok = window()
			.confirm_with_message(&format!("Delete the custom app \"{rkey}\"?"))
			.unwrap_or(false);
		if !ok {
			return;
		}
		let a = current_session();
		spawn_local(async move {
			match delete_custom_app(&a, &rkey).await {
				Ok(()) => st.reload_custom(&a.did).await,
				Err(e) => error.set(Some(e.to_string())),
			}
		});
	};

	let rows = move || {
		let dir = st.dir.get();
		let prefs = st.prefs();
		let n = prefs.order.len();
		prefs
			.order
			.iter()
			.enumerate()
			.filter_map(|(i, id)| dir.get_app(id).map(|a| (i, a.clone())))
			.map(|(i, app)| {
				let on = prefs.enabled_apps.contains(&app.id);
				let custom = is_custom_app_id(&app.id);
				let (id1, id2, id3) = (app.id.clone(), app.id.clone(), app.id.clone());
				let rkey = app.id.strip_prefix(CUSTOM_APP_PREFIX).unwrap_or_default().to_string();
				let nsids =
					app.collections.iter().map(|c| c.nsid.clone()).collect::<Vec<_>>().join(", ");
				view! {
					<li class="flex items-start gap-2 p-2 border-b border-base-300">
						<input
							type="checkbox"
							class="toggle toggle-sm mt-1"
							prop:checked=on
							disabled=move || saving.get()
							on:change=move |ev| toggle(id1.clone(), event_target_checked(&ev))
						/>
						<div class="flex-1 min-w-0">
							<div class="flex items-center gap-2">
								<a
									class="font-semibold link link-hover"
									href=app.homepage.clone()
									target="_blank"
									rel="noopener noreferrer"
								>
									{app.name.clone()}
								</a>
								{custom
									.then(|| {
										view! {
											<span class="badge badge-sm badge-outline">"custom"</span>
										}
									})}
							</div>
							{app
								.description
								.clone()
								.map(|d| view! { <p class="text-sm opacity-80">{d}</p> })}
							<p class="text-xs opacity-60 break-all">{nsids}</p>
							{custom
								.then(|| {
									let r2 = rkey.clone();
									view! {
										<div class="flex gap-2 mt-1">
											<a
												class="link text-xs"
												href=crate::helper::base::href(
													&format!("/apps/edit?key={rkey}"),
												)
											>
												"Edit"
											</a>
											<button
												class="link text-xs text-error"
												on:click=move |_| remove(r2.clone())
											>
												"Delete"
											</button>
										</div>
									}
								})}
						</div>
						<div class="flex flex-col">
							<button
								class="btn btn-xs btn-ghost btn-square"
								title="Move up"
								aria-label="Move up"
								disabled=i == 0
								on:click=move |_| shift(id2.clone(), -1)
							>
								<Icon icon=CARET_UP size="14px" />
							</button>
							<button
								class="btn btn-xs btn-ghost btn-square"
								title="Move down"
								aria-label="Move down"
								disabled=i + 1 == n
								on:click=move |_| shift(id3.clone(), 1)
							>
								<Icon icon=CARET_DOWN size="14px" />
							</button>
						</div>
					</li>
				}
			})
			.collect_view()
	};

	// Custom app records this client cannot use (shown so they can be fixed or deleted).
	let broken = move || {
		st.custom
			.get()
			.entries
			.into_iter()
			.filter_map(|e| e.app.err().map(|why| (e.rkey, why)))
			.map(|(rkey, why)| {
				let r2 = rkey.clone();
				view! {
					<li class="text-sm">
						<span class="font-mono">{rkey.clone()}</span>
						": "
						{why}
						" "
						<button class="link text-error" on:click=move |_| remove(r2.clone())>
							"Delete"
						</button>
					</li>
				}
			})
			.collect_view()
	};

	// Custom apps the catalog now covers: they show nothing of their own.
	let shadowed = move || {
		st.dir
			.get()
			.shadowed_custom()
			.into_iter()
			.map(|(app, by)| {
				let rkey = app.id.strip_prefix(CUSTOM_APP_PREFIX).unwrap_or_default().to_string();
				let r2 = rkey.clone();
				let names = by.iter().map(|b| b.name.clone()).collect::<Vec<_>>().join(", ");
				view! {
					<li class="text-sm">
						<span class="font-semibold">{app.name.clone()}</span>
						": the app directory now includes this app's records ("
						{names}
						"); turn that on instead. "
						<a
							class="link"
							href=crate::helper::base::href(&format!("/apps/edit?key={rkey}"))
						>
							"Edit"
						</a>
						" "
						<button class="link text-error" on:click=move |_| remove(r2.clone())>
							"Delete"
						</button>
					</li>
				}
			})
			.collect_view()
	};

	view! {
		<Title text="Apps · atpage" />
		<Nav active="/apps" />
		<div class="flex flex-col gap-3 p-2 mx-auto max-w-2xl w-full">
			<div class="flex items-center gap-2">
				<h1 class="text-xl font-bold flex-1">"Apps in your Feed"</h1>
				<a class="btn btn-sm btn-primary" href=crate::helper::base::href("/apps/edit")>
					"Add an app"
				</a>
			</div>
			<p class="text-sm opacity-70">
				"Turn apps on to see their records in your Feed. Settings are saved in your repo ("
				<code>"app.atpage.feedPrefs"</code> ") and shared with atpage.app."
			</p>
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			{move || {
				st.custom
					.get()
					.error
					.map(|e| view! { <div class="alert alert-warning">"Custom apps: "{e}</div> })
			}}
			<ul>{rows}</ul>
			<ul class="flex flex-col gap-1">{shadowed}</ul>
			<ul class="flex flex-col gap-1">{broken}</ul>
		</div>
	}
}
