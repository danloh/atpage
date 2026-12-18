//! `/pages`: the signed-in account's pages: **Updates** (the latest entries
//! of pages it owns, edits or follows) and **Pages** (owned, edited,
//! followed, contributed to).

use std::collections::HashMap;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;

use crate::feed::card::time_ago;
use crate::pagekit::mine::{MyPage, Update as PageUpdate, my_pages, update_sources, updates};
use crate::pagekit::{page_path, parse_page_uri};
use crate::pages::nav::Nav;
use crate::pages::subject::SubjectBody;
use crate::resources::auth::{ProfileRes, use_auth};
use crate::xrpc::{graph, now_ms};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
	Updates,
	Pages,
}

fn handle_or_did(profiles: &HashMap<String, ProfileRes>, did: &str) -> String {
	profiles
		.get(did)
		.map(|p| p.handle.clone())
		.filter(|h| h != "handle.invalid")
		.unwrap_or_else(|| did.to_string())
}

#[component]
pub fn PagesPage() -> impl IntoView {
	use_auth("/pages");
	let tab = RwSignal::new(Tab::Updates);
	let pages = RwSignal::new(None::<Vec<MyPage>>);
	let owners = RwSignal::new(HashMap::<String, ProfileRes>::new());
	let ups = RwSignal::new(None::<Vec<PageUpdate>>);
	let error = RwSignal::new(None::<String>);

	Effect::new(move |_| {
		let did = crate::resources::auth::session_did().get();
		if did.is_empty() {
			return;
		}
		spawn_local(async move {
			match my_pages(&did).await {
				Ok(list) => {
					let mut dids: Vec<String> = list
						.iter()
						.filter_map(|p| parse_page_uri(&p.record.uri).map(|(d, _)| d))
						.collect();
					dids.sort();
					dids.dedup();
					let sources = update_sources(&list);
					pages.set(Some(list));
					let got = graph::profiles(&dids).await;
					owners.update(|o| o.extend(got));
					let u = updates(&did, &sources).await;
					ups.set(Some(u));
				}
				Err(e) => error.set(Some(e.to_string())),
			}
		});
	});

	let tab_link = move |t: Tab, label: &'static str| {
		view! {
			<a
				role="tab"
				class=move || if tab.get() == t { "tab tab-active" } else { "tab" }
				on:click=move |_| tab.set(t)
			>
				{label}
			</a>
		}
	};

	let page_list = move || {
		pages.get().map(|list| {
			if list.is_empty() {
				return view! {
					<p class="opacity-70 text-sm">
						"No pages yet. Create one, or follow pages others share."
					</p>
				}
				.into_any();
			}
			let profiles = owners.get();
			list.into_iter()
				.map(|p| {
					let (owner, rkey) = parse_page_uri(&p.record.uri).unwrap_or_default();
					let href = crate::helper::base::href(&page_path(
						&handle_or_did(&profiles, &owner),
						&rkey,
					));
					let owner_name =
						profiles.get(&owner).map(|x| x.name()).unwrap_or_else(|| owner.clone());
					let desc = p
						.record
						.value
						.get("description")
						.and_then(|d| d.as_str())
						.map(|d| crate::feed::text::excerpt(d, 160));
					view! {
						<a
							class="card card-border p-3 hover:bg-base-200 flex flex-col gap-1"
							href=href
						>
							<div class="flex items-center gap-2">
								<span class="font-semibold flex-1 truncate">{p.title()}</span>
								<span class="badge badge-sm badge-outline">{p.role.label()}</span>
							</div>
							<span class="text-xs opacity-70">{format!("by {owner_name}")}</span>
							{desc
								.filter(|d| !d.is_empty())
								.map(|d| view! { <span class="text-sm opacity-80">{d}</span> })}
						</a>
					}
				})
				.collect_view()
				.into_any()
		})
	};

	let update_list = move || {
		ups.get().map(|list| {
			if list.is_empty() {
				return view! {
					<p class="opacity-70 text-sm">
						"No updates yet. New entries in your pages and the pages you follow show here."
					</p>
				}
				.into_any();
			}
			let now = now_ms();
			list.into_iter()
				.map(|u| {
					let p = &u.page;
					let owner = p.owner().to_string();
					let href = crate::helper::base::href(&page_path(
						&handle_or_did(&p.profiles, &owner),
						p.rkey(),
					));
					let collector = u
						.entry
						.original_collector
						.clone()
						.unwrap_or_else(|| u.entry.collector.clone());
					let who = p.profiles.get(&collector).map(|x| x.name()).unwrap_or(collector);
					let subject = p.subjects.get(&u.entry.subject_key).cloned();
					view! {
						<article class="card card-border p-3 flex flex-col gap-2 break-words">
							<div class="text-xs opacity-80">
								<a class="link font-semibold" href=href>
									{p.page.title.clone()}
								</a>
								{format!(" · {who} · {}", time_ago(&u.entry.collected_at, now))}
							</div>
							{u
								.entry
								.title
								.clone()
								.map(|t| view! { <h3 class="font-bold">{t}</h3> })}
							{subject.map(|s| view! { <SubjectBody s=s /> })}
							{u
								.entry
								.note
								.clone()
								.map(|n| view! { <p class="text-sm whitespace-pre-line">{n}</p> })}
						</article>
					}
				})
				.collect_view()
				.into_any()
		})
	};

	view! {
		<Title text="Pages · atpage" />
		<Nav active="/pages" />
		<div class="flex flex-col gap-3 p-2 mx-auto max-w-2xl w-full">
			<div class="flex items-center gap-2">
				<div role="tablist" class="tabs tabs-box tabs-sm">
					{tab_link(Tab::Updates, "Updates")}
					{tab_link(Tab::Pages, "Pages")}
				</div>
				<span class="flex-1" />
				<a class="btn btn-sm btn-primary" href=crate::helper::base::href("/page-edit")>
					"New page"
				</a>
			</div>
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			<Show when=move || tab.get() == Tab::Pages>
				<Show
					when=move || pages.with(Option::is_some)
					fallback=|| view! { <span class="loading loading-dots self-center" /> }
				>
					<div class="flex flex-col gap-2">{page_list}</div>
				</Show>
			</Show>
			<Show when=move || tab.get() == Tab::Updates>
				<Show
					when=move || ups.with(Option::is_some)
					fallback=|| view! { <span class="loading loading-dots self-center" /> }
				>
					<div class="flex flex-col gap-3">{update_list}</div>
				</Show>
			</Show>
		</div>
	}
}
