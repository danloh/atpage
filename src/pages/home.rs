use leptos::html::{Input, Textarea};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_use_textarea_autosize::{UseTextareaAutosizeReturn, use_textarea_autosize};
use phosphor_leptos::{
	ARROW_SQUARE_OUT, CARET_DOWN, CARET_UP, COPY, Icon, LINK_SIMPLE, PENCIL_SIMPLE, PLUS, TRASH,
};

use crate::resources::atpage::{
	AtPageValue, LinkEntry, fetch_atpage, put_atpage_record, sorted_links,
};
use crate::resources::auth::{current_session, get_profile, use_auth};

/// endpoint `/`
#[component]
pub fn Home() -> impl IntoView {
	let handle_ref = NodeRef::<Input>::new();
	let go = |path: &str| {
		window().open_with_url_and_target(&crate::helper::base::href(path), "_self").unwrap();
	};
	let view_page = move || {
		let handle = handle_ref.get().map(|i| i.value()).unwrap_or_default();
		let handle = handle.trim().trim_start_matches('/').trim_start_matches('@');
		go(&format!("/{}", if handle.is_empty() { "atpage.app" } else { handle }));
	};

	view! {
		<Title text="ATPage" />
		<div class="home min-h-screen w-full overflow-x-clip flex flex-col">
			<main class="flex-1 flex flex-col items-center w-full max-w-3xl mx-auto px-5 pt-16 sm:pt-24 pb-12">
				<img
					class="home-logo h-14 w-14 rounded-2xl"
					src=crate::helper::base::href("/favicon.svg")
					alt=""
				/>
				<h1 class="home-wordmark mt-6 text-5xl sm:text-6xl font-bold tracking-tight text-center">
					"atpage"<span class="home-accent">".one"</span>
				</h1>
				<p class="home-tagline mt-4 text-lg sm:text-xl text-center">
					"ATmosphere, gathered and wired."
				</p>

				<div class="mt-10 w-full max-w-lg flex flex-col sm:flex-row gap-3">
					<label class="home-field flex-1 flex items-center rounded-xl px-3">
						<span class="home-muted text-sm select-none">"atpage.one/"</span>
						<input
							node_ref=handle_ref
							class="flex-1 min-w-0 bg-transparent py-3 pl-0.5 outline-none"
							placeholder=":handle"
							aria-label="Handle"
							autocomplete="off"
							spellcheck="false"
							on:keydown=move |ev| {
								if ev.key() == "Enter" {
									view_page()
								}
							}
						/>
						<button
							class="home-ghost text-sm font-medium px-2 py-1 rounded-lg cursor-pointer"
							on:click=move |_| view_page()
						>
							"View"
						</button>
					</label>
					<button
						class="home-cta whitespace-nowrap rounded-xl px-5 py-3 font-semibold cursor-pointer"
						on:click=move |_| go("/setup")
					>
						"Set up my page"
					</button>
				</div>

				<div class="mt-14 w-full grid gap-4 sm:grid-cols-3">
					<a
						href=crate::helper::base::href("/feed")
						class="home-card rounded-2xl p-5 flex flex-col gap-2"
					>
						<svg
							class="home-icon h-6 w-6"
							viewBox="0 0 24 24"
							fill="none"
							stroke="currentColor"
							stroke-width="1.8"
							stroke-linecap="round"
							stroke-linejoin="round"
						>
							<path d="M4 11a9 9 0 0 1 9 9" />
							<path d="M4 4a16 16 0 0 1 16 16" />
							<circle cx="5" cy="19" r="1" />
						</svg>
						<span class="font-semibold text-lg">"Feed"</span>
						<span class="home-muted text-sm">
							"Everything your follows publish, across every app."
						</span>
					</a>
					<a
						href=crate::helper::base::href("/automations")
						class="home-card rounded-2xl p-5 flex flex-col gap-2"
					>
						<svg
							class="home-icon h-6 w-6"
							viewBox="0 0 24 24"
							fill="none"
							stroke="currentColor"
							stroke-width="1.8"
							stroke-linecap="round"
							stroke-linejoin="round"
						>
							<path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z" />
						</svg>
						<span class="font-semibold text-lg">"Automations"</span>
						<span class="home-muted text-sm">"Make your apps talk to each other."</span>
					</a>
					<a
						href=crate::helper::base::href("/pages")
						class="home-card rounded-2xl p-5 flex flex-col gap-2"
					>
						<svg
							class="home-icon h-6 w-6"
							viewBox="0 0 24 24"
							fill="none"
							stroke="currentColor"
							stroke-width="1.8"
							stroke-linecap="round"
							stroke-linejoin="round"
						>
							<path d="m12 2 9 5-9 5-9-5 9-5z" />
							<path d="m3 12 9 5 9-5" />
							<path d="m3 17 9 5 9-5" />
						</svg>
						<span class="font-semibold text-lg">"Pages"</span>
						<span class="home-muted text-sm">"Curate by topic, from any app."</span>
					</a>
				</div>

				<a href=crate::helper::base::href("/apps") class="home-link mt-6 text-sm">
					"Choose the apps →"
				</a>
			</main>

			<footer class="flex items-center justify-center gap-5 pb-8">
				<a
					href="https://atpage.app/profile/atpage.app"
					target="_blank"
					title="Bluesky"
					class="home-social"
				>
					<img
						class="home-mono h-5 w-5"
						src=crate::helper::base::href("/bluesky.svg")
						alt="Bluesky"
						loading="lazy"
					/>
				</a>
				<a href=crate::helper::base::href("/atpage.app") title="ATPage" class="home-social">
					<img
						class="h-5 w-5 rounded"
						src=crate::helper::base::href("/favicon.svg")
						alt="ATPage"
						loading="lazy"
					/>
				</a>
				<a
					href="https://github.com/danloh/atpage"
					target="_blank"
					title="Source Code"
					class="home-social"
				>
					<img
						class="home-mono h-5 w-5"
						src=crate::helper::base::href("/github.svg")
						alt="GitHub"
						loading="lazy"
					/>
				</a>
			</footer>
		</div>
	}
}

/// endpoint `/setup`
#[component]
pub fn SetupPage() -> impl IntoView {
	// Sends signed-out visitors to the login page.
	use_auth("/setup");
	// The account, not the session: a token refresh must not reload the form.
	let did = crate::resources::auth::session_did();
	let profile = LocalResource::new(move || {
		let did = did.get();
		async move {
			if did.is_empty() { Err("signed out".to_string()) } else { get_profile(did).await }
		}
	});

	view! {
		<Title text="Setup atpage" />
		<crate::pages::nav::Nav active="/setup" />
		<div class="flex flex-col items-center justify-center px-3 mx-auto max-w-2xl">
			<Suspense fallback=move || {
				view! {
					<div class="w-full flex justify-center py-10">
						<span class="loading loading-dots opacity-60" />
					</div>
				}
			}>
				{move || match profile.get() {
					Some(p) => {
						match p {
							Ok(profile) => {
								view! {
									<div class="flex flex-col gap-4 w-full py-4 break-words">
										<div class="flex items-center gap-4 p-4 rounded-box bg-base-200/60 border border-base-content/10">
											<img
												class="h-14 w-14 rounded-full shrink-0 bg-base-300 object-cover"
												src={profile.avatar.clone().unwrap_or_default()}
												alt=""
												loading="lazy"
											/>
											<div class="flex-1 min-w-0">
												<div class="font-semibold text-lg truncate">
													{profile
														.displayName
														.clone()
														.map(|n| {
															if n.trim().is_empty() { profile.handle.clone() } else { n }
														})
														.unwrap_or_else(|| profile.handle.clone())}
												</div>
												<div class="text-sm opacity-60 truncate">
													{format!("@{}", profile.handle)}
												</div>
												{profile
													.description
													.clone()
													.filter(|d| !d.trim().is_empty())
													.map(|d| {
														view! {
															<p class="text-sm opacity-80 mt-1 line-clamp-2">{d}</p>
														}
													})}
											</div>
											<a
												class="btn btn-sm shrink-0"
												href=crate::helper::base::href(
													&format!("/{}", profile.handle),
												)
												title="View my page"
											>
												<Icon icon=ARROW_SQUARE_OUT size="16px" />
												<span class="hidden sm:inline">"View my page"</span>
											</a>
										</div>
										<SetupWrap did=profile.did.clone() />
									</div>
								}
									.into_any()
							}
							Err(_e) => "".into_any(),
						}
					}
					None => "".into_any(),
				}}
			</Suspense>
		</div>
	}
}

#[component]
pub fn SetupWrap(did: String) -> impl IntoView {
	let atpage = LocalResource::new(move || fetch_atpage(did.clone()));

	view! {
		<div class="flex flex-col items-center justify-center">
			<Suspense fallback=move || {
				view! {
					<div class="w-full flex justify-center py-10">
						<span class="loading loading-dots opacity-60" />
					</div>
				}
			}>
				{move || match atpage.get() {
					Some(val) => view! { <SetupForm val=val.unwrap_or_default() /> }.into_any(),
					None => "".into_any(),
				}}
			</Suspense>
		</div>
	}
}

#[component]
pub fn SetupForm(val: AtPageValue) -> impl IntoView {
	let title_ref = NodeRef::<Textarea>::new();
	let desc_ref = NodeRef::<Textarea>::new();
	let style_ref = NodeRef::<Textarea>::new();

	let links: RwSignal<Vec<LinkEntry>> = RwSignal::new(sorted_links(val.links));
	let disable_btn = RwSignal::new(false);
	let save_error = RwSignal::new(None::<String>);
	// the link form: None = closed, Some("") = adding, Some(url) = editing that link
	let editing: RwSignal<Option<String>> = RwSignal::new(None);

	let UseTextareaAutosizeReturn { content: _, set_content: set_desc, trigger_resize: _ } =
		use_textarea_autosize(desc_ref);

	let UseTextareaAutosizeReturn { content: _, set_content: set_style, trigger_resize: _ } =
		use_textarea_autosize(style_ref);

	view! {
		<div class="setup-form flex flex-col gap-4 w-full h-full mb-4">
			<textarea
				node_ref=title_ref
				name="title"
				id="title"
				class="textarea font-bold w-full hidden"
				prop:value={val.title.unwrap_or_default()}
				placeholder="Title"
			/>
			<section class="setup-section">
				<label for="description" class="setup-h">
					"Description"
				</label>
				<textarea
					prop:value={val.description.unwrap_or_default()}
					node_ref=desc_ref
					name="description"
					id="description"
					class="textarea min-h-24 w-full"
					placeholder="A line or two about you, shown at the top of your page"
					on:input=move |evt| set_desc.set(event_target_value(&evt))
				/>
			</section>
			<section class="setup-section">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div>
						<h2 class="setup-h">"Apps"</h2>
						<p class="setup-help">
							"Your page shows your own records from the apps your Feed shows."
						</p>
					</div>
					<a class="btn btn-sm" href=crate::helper::base::href("/apps")>
						"Choose apps"
					</a>
				</div>
			</section>
			<section class="setup-section">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div>
						<h2 class="setup-h">"Links"</h2>
						<p class="setup-help">"Shown on your page in this order."</p>
					</div>
					<button
						class=move || {
							if editing.with(|e| e.as_deref() == Some("")) {
								"btn btn-sm btn-ghost"
							} else {
								"btn btn-sm"
							}
						}
						title="Add a link"
						on:click=move |_| {
							editing
								.update(|e| {
									*e = if e.as_deref() == Some("") {
										None
									} else {
										Some(String::new())
									};
								})
						}
					>
						{move || {
							if editing.with(|e| e.as_deref() == Some("")) {
								view! { "Cancel" }.into_any()
							} else {
								view! {
									<Icon icon=PLUS size="14px" />
									"Add link"
								}
									.into_any()
							}
						}}
					</button>
				</div>
				<Show when=move || editing.with(|e| e.as_deref() == Some(""))>
					<LinkForm links link=LinkEntry::default() editing />
				</Show>
				<div class="flex flex-col gap-2 w-full">
					{move || {
						let lnks = links.get();
						let n = lnks.len();
						lnks.into_iter()
							.enumerate()
							.map(|(i, link)| {
								view! { <LinkBox links link idx=i count=n editing /> }
							})
							.collect_view()
					}}
					<Show when=move || {
						links.with(|l| l.is_empty()) && editing.with(|e| e.is_none())
					}>
						<p class="text-sm opacity-60 text-center py-4">"No links yet."</p>
					</Show>
				</div>
			</section>
			<section class="setup-section">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div>
						<label for="style" class="setup-h">
							"Custom style "
							<span class="font-normal opacity-60">"(optional)"</span>
						</label>
						<p class="setup-help">
							"CSS for your page; leave it empty for the default (light, or dark on dark systems). "
							<a
								class="link link-hover text-secondary"
								href="https://github.com/danloh/atpage/tree/main/shared"
								target="_blank"
							>
								"Shared styles"
							</a>
						</p>
					</div>
					<div class="flex gap-1">
						<button
							class="btn btn-sm btn-ghost"
							title="Copy the default style (light, dark for dark systems)"
							on:click=move |_| {
								_ = window().navigator().clipboard().write_text(DEFAULT_STYLE);
							}
						>
							<Icon icon=COPY size="14px" />
							"Copy default"
						</button>
						<button
							class="btn btn-sm btn-ghost"
							title="Copy the dark style (always dark)"
							on:click=move |_| {
								_ = window().navigator().clipboard().write_text(DARK_STYLE);
							}
						>
							<Icon icon=COPY size="14px" />
							"Copy dark"
						</button>
					</div>
				</div>
				<textarea
					prop:value={val.style.unwrap_or_default()}
					node_ref=style_ref
					name="style"
					id="style"
					class="textarea min-h-24 w-full code-box"
					placeholder="body { background: #fff8e3; }"
					on:input=move |evt| set_style.set(event_target_value(&evt))
				/>
			</section>
			{move || {
				save_error
					.get()
					.map(|e| {
						view! {
							<div class="alert alert-error text-sm">{format!("Not saved: {e}")}</div>
						}
					})
			}}
			<div class="setup-save sticky bottom-0 -mx-3 px-3 py-3 z-10">
				<button
					class="btn btn-primary w-full"
					disabled={disable_btn}
					on:click=move |event| {
						event.prevent_default();
						spawn_local(async move {
							disable_btn.set(true);
							let ordered = links
								.get()
								.into_iter()
								.enumerate()
								.map(|(i, l)| LinkEntry { order: i as i32, ..l })
								.collect();
							let new_data = AtPageValue {
								links: ordered,
								title: title_ref.get().map(|t| t.value()),
								description: desc_ref.get().map(|d| d.value()),
								style: style_ref.get().map(|s| s.value()),
								..Default::default()
							};
							let auth = current_session();
							match put_atpage_record(auth.clone(), &new_data).await {
								Ok(_) => {
									window()
										.open_with_url_and_target(
											&crate::helper::base::href(&format!("/{}", auth.handle)),
											"_self",
										)
										.unwrap();
								}
								Err(e) => {
									save_error.set(Some(e));
									disable_btn.set(false);
								}
							}
						});
					}
				>
					{move || if disable_btn.get() { "Saving…" } else { "Save and view my page" }}
				</button>
			</div>
		</div>
	}
}

/// The form that adds a link, or edits `link` (a link with a url) in place.
#[component]
pub fn LinkForm(
	links: RwSignal<Vec<LinkEntry>>,
	link: LinkEntry,
	editing: RwSignal<Option<String>>,
) -> impl IntoView {
	let name_ref = NodeRef::<Input>::new();
	let url_ref = NodeRef::<Input>::new();
	let desc_ref = NodeRef::<Input>::new();
	let category_ref = NodeRef::<Input>::new();
	let icon_ref = NodeRef::<Input>::new();
	let style_ref = NodeRef::<Textarea>::new();

	let is_edit = !link.url.is_empty();
	// open the extra options when the link already uses them
	let more_option = RwSignal::new(
		link.style.as_deref().is_some_and(|s| !s.is_empty())
			|| link.category.as_deref().is_some_and(|s| !s.is_empty()),
	);
	let error = RwSignal::new(None::<&'static str>);
	let orig = link.clone();

	// focus the first field when the form opens
	Effect::new(move || {
		if let Some(el) = name_ref.get() {
			let _ = el.focus();
		}
	});

	let close = move || editing.set(None);
	let save = move || {
		let name =
			name_ref.get_untracked().map(|e| e.value().trim().to_string()).unwrap_or_default();
		let url = url_ref.get_untracked().map(|e| e.value().trim().to_string()).unwrap_or_default();
		if name.is_empty() || url.is_empty() {
			error.set(Some("Name and link address are required."));
			return;
		}
		// the handle page shows only http(s) links
		if crate::helper::utils::safe_http_url(&url).is_none() {
			error.set(Some("The link address must start with https:// or http://."));
			return;
		}
		// hidden fields (options folded) keep their old values
		let new_link = LinkEntry {
			url: url.clone(),
			name,
			description: desc_ref
				.get_untracked()
				.map(|e| e.value().trim().to_string())
				.or(orig.description.clone()),
			category: category_ref
				.get_untracked()
				.map(|e| e.value().trim().to_string())
				.or(orig.category.clone()),
			style: style_ref
				.get_untracked()
				.map(|e| e.value().trim().to_string())
				.or(orig.style.clone()),
			icon: icon_ref
				.get_untracked()
				.map(|e| e.value().trim().to_string())
				.or(orig.icon.clone()),
			createdAt: if orig.createdAt > 0 {
				orig.createdAt
			} else {
				(js_sys::Date::now() / 1000.0) as i64
			},
			..Default::default()
		};
		links.update(|lnks| {
			// an edited link keeps its place, a new one goes last;
			// any other link with the same url is dropped
			let key = if orig.url.is_empty() { url.clone() } else { orig.url.clone() };
			match lnks.iter().position(|l| l.url == key) {
				Some(i) => {
					lnks[i] = new_link;
					let mut k = 0;
					lnks.retain(|l| {
						let keep = k == i || l.url != url;
						k += 1;
						keep
					});
				}
				None => {
					lnks.retain(|l| l.url != url);
					lnks.push(new_link);
				}
			}
		});
		close();
	};
	let save2 = save.clone();
	let field = "flex flex-col gap-1 w-full";
	let label = "text-xs font-semibold opacity-70";
	let input = "input input-sm w-full";

	view! {
		<div
			class="at-link-form w-full flex flex-col gap-3 p-4 rounded-box border border-secondary/40 bg-base-100 shadow-lg"
			on:keydown=move |ev| match ev.key().as_str() {
				"Escape" => close(),
				"Enter" if ev
					.target()
					.and_then(|t| {
						wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(t).ok()
					})
					.is_some() => {
					ev.prevent_default();
					save2();
				}
				_ => {}
			}
		>
			<b class="text-sm">{if is_edit { "Edit link" } else { "New link" }}</b>
			<div class="grid gap-2 sm:grid-cols-2">
				<label class=field>
					<span class=label>"Name *"</span>
					<input
						node_ref=name_ref
						type="text"
						class=input
						prop:value=link.name
						placeholder="My blog"
						on:input=move |_| error.set(None)
					/>
				</label>
				<label class=field>
					<span class=label>"Link address *"</span>
					<input
						node_ref=url_ref
						type="url"
						class=input
						prop:value=link.url
						placeholder="https://example.com"
						on:input=move |_| error.set(None)
					/>
				</label>
			</div>
			<label class=field>
				<span class=label>"Description"</span>
				<input
					node_ref=desc_ref
					type="text"
					class=input
					prop:value=link.description.unwrap_or_default()
					placeholder="A few words about the link (optional)"
				/>
			</label>
			<label class=field>
				<span class=label>"Icon"</span>
				<input
					node_ref=icon_ref
					type="url"
					class=input
					prop:value=link.icon.unwrap_or_default()
					placeholder="https://example.com/icon.png (optional)"
				/>
			</label>
			<Show when=move || more_option.get()>
				<label class=field>
					<span class=label>"Category"</span>
					<input
						node_ref=category_ref
						type="text"
						class=input
						prop:value=link.category.clone().unwrap_or_default()
						placeholder="e.g. Social, Projects (optional)"
					/>
				</label>
				<div class=field>
					<div class="flex flex-wrap items-center gap-2">
						<span class=label>"Style"</span>
						<button
							class="btn btn-xs btn-ghost"
							on:click=move |_| {
								_ = window().navigator().clipboard().write_text(LINK_STYLE);
							}
						>
							"Copy the snippet"
						</button>
					</div>
					<code class="text-xs opacity-70 whitespace-pre-wrap break-all">
						{LINK_STYLE}
					</code>
					<textarea
						node_ref=style_ref
						class="textarea textarea-sm w-full code-box"
						placeholder="style the link as banner, card... (optional)"
						prop:value=link.style.clone().unwrap_or_default()
					/>
				</div>
			</Show>
			<Show when=move || error.get().is_some()>
				<p class="text-xs text-error">{move || error.get()}</p>
			</Show>
			<div class="flex flex-wrap items-center justify-between gap-2 mt-1">
				<button
					class="btn btn-xs btn-ghost text-xs"
					on:click=move |_| more_option.update(|m| *m = !*m)
				>
					{move || if more_option.get() { "− Fewer options" } else { "+ More options" }}
				</button>
				<div class="flex gap-2">
					<button class="btn btn-sm btn-ghost" on:click=move |_| close()>
						"Cancel"
					</button>
					<button class="btn btn-sm btn-primary" on:click=move |_| save()>
						{if is_edit { "Save" } else { "Add Link" }}
					</button>
				</div>
			</div>
		</div>
	}
}

#[component]
pub fn LinkBox(
	links: RwSignal<Vec<LinkEntry>>,
	link: LinkEntry,
	/// position in the list, and the list's length
	idx: usize,
	count: usize,
	editing: RwSignal<Option<String>>,
) -> impl IntoView {
	let url = link.url.clone();
	let url2 = url.clone();
	let url3 = url.clone();
	let is_open = Signal::derive(move || editing.with(|e| e.as_deref() == Some(url2.as_str())));
	let link0 = link.clone();
	let shift = move |by: isize| {
		let j = idx as isize + by;
		if j < 0 || j as usize >= count {
			return;
		}
		links.update(|lnks| lnks.swap(idx, j as usize));
	};
	view! {
		<div
			class="link-row w-full flex items-start gap-3 p-3 rounded-box"
			class=("link-row-open", move || is_open.get())
		>
			<div class="h-9 w-9 shrink-0 rounded-lg bg-base-300/70 flex items-center justify-center overflow-hidden">
				{match link
					.icon
					.clone()
					.filter(|i| crate::helper::utils::safe_http_url(i).is_some())
				{
					Some(src) => {
						view! {
							<img class="h-6 w-6 object-contain" src=src alt="" loading="lazy" />
						}
							.into_any()
					}
					None => {
						view! { <Icon icon=LINK_SIMPLE size="18px" attr:class="opacity-60" /> }
							.into_any()
					}
				}}
			</div>
			<div class="flex-1 min-w-0 flex flex-col gap-0.5">
				<span class="font-medium truncate">{link.name}</span>
				<a
					href={link.url.clone()}
					target="_blank"
					rel="noopener noreferrer"
					class="link link-hover text-xs opacity-60 truncate"
				>
					{link.url.clone()}
				</a>
				{(link.category.as_deref().is_some_and(|c| !c.is_empty())
					|| link.description.as_deref().is_some_and(|d| !d.is_empty()))
					.then(|| {
						view! {
							<div class="flex flex-wrap items-center gap-2 text-xs opacity-80 mt-1">
								{link
									.category
									.clone()
									.filter(|c| !c.is_empty())
									.map(|c| {
										view! {
											<span class="badge badge-sm badge-ghost">{c}</span>
										}
									})} <span>{link.description.clone()}</span>
							</div>
						}
					})}
				{link
					.style
					.clone()
					.filter(|st| !st.is_empty())
					.map(|st| {
						view! { <code class="text-xs opacity-70 mt-1 break-all">{st}</code> }
					})}
			</div>
			<div class="flex items-center shrink-0 -mr-1">
				<button
					class="btn btn-xs btn-ghost btn-square"
					title=move || if is_open.get() { "Close editor" } else { "Edit link" }
					aria-label="Edit link"
					on:click=move |event| {
						event.prevent_default();
						let u = url3.clone();
						editing
							.update(|e| {
								*e = if e.as_deref() == Some(u.as_str()) { None } else { Some(u) };
							});
					}
				>
					<Icon icon=PENCIL_SIMPLE size="16px" />
				</button>
				<button
					class="btn btn-xs btn-ghost btn-square"
					title="Move up"
					aria-label="Move up"
					disabled=idx == 0
					on:click=move |_| shift(-1)
				>
					<Icon icon=CARET_UP size="16px" />
				</button>
				<button
					class="btn btn-xs btn-ghost btn-square"
					title="Move down"
					aria-label="Move down"
					disabled=idx + 1 == count
					on:click=move |_| shift(1)
				>
					<Icon icon=CARET_DOWN size="16px" />
				</button>
				<button
					class="btn btn-xs btn-ghost btn-square hover:text-error"
					title="Remove link"
					aria-label="Remove link"
					on:click=move |event| {
						event.prevent_default();
						let url = url.clone();
						links.update(|lnks| lnks.retain(|l| l.url != url));
						editing
							.update(|e| {
								if e.as_deref() == Some(url.as_str()) {
									*e = None;
								}
							});
					}
				>
					<Icon icon=TRASH size="16px" />
				</button>
			</div>
		</div>
		<Show when=move || is_open.get()>
			<LinkForm links link=link0.clone() editing />
		</Show>
	}
}

// The default page styles. Colours live in variables, so the dark one only
// swaps them; both are commented, as "Copy default" / "Copy dark" hand them out.
macro_rules! paper_css {
	() => {
		r#"
/* ---- Paper & Rust: the default atpage style ---- */

/* colours: change these first */
body {
  --paper: #f6f1e8;
  --glow: rgb(183 65 14 / 0.16);
  --ink: #1f2d33;
  --muted: #4a5a60;
  --faint: #8a9599;
  --card: #fff;
  --icon-chip: #fff;
  --line: rgb(31 45 51 / 0.08);
  --accent: #a63c0f;
  --accent-fill: #b7410e;
  --accent-soft: rgb(183 65 14 / 0.09);
  --shadow: rgb(31 45 51 / 0.35);
  --at-menu-bg: var(--card);
  --at-menu-fg: var(--ink);
  --at-menu-border: var(--line);
  --at-accent: var(--accent);
  background: radial-gradient(ellipse 90% 260px at 50% -80px, var(--glow), transparent 70%), var(--paper);
  color: var(--ink);
}

/* page */
.at-screen {
  background: transparent;
}
.at-page {
  max-width: 560px;
  padding: 28px 16px 24px;
  gap: 14px;
}
.at-page a {
  color: var(--accent);
}

/* profile: avatar, name and share in a compact block */
.at-profile {
  gap: 2px 4px;
}
.at-profile > a:first-child {
  flex-basis: 100%;
  display: flex;
  justify-content: center;
  margin-bottom: 4px;
}
.at-avatar {
  width: 72px;
  height: 72px;
  border: 3px solid var(--card);
  box-shadow: 0 6px 22px -10px var(--shadow);
}
.at-handle {
  font-family: ui-serif, Georgia, "Times New Roman", serif;
  font-size: 1.6rem;
  font-weight: 700;
  letter-spacing: -0.01em;
  line-height: 1.2;
  color: var(--ink) !important;
  text-decoration: none !important;
}
.at-share summary {
  color: var(--faint);
}
.at-share summary:hover {
  color: var(--ink);
}

/* description */
.at-view {
  gap: 12px;
}
.at-description {
  max-width: 34rem;
  margin: 0 auto;
  padding: 0 8px;
  font-size: 0.98rem;
  line-height: 1.55;
  color: var(--muted);
}

/* icon links: round chips */
.at-links {
  gap: 10px;
}
.at-links-icons {
  gap: 8px;
}
.at-links-icons .at-link {
  display: grid;
  place-items: center;
  width: 40px;
  height: 40px;
  border-radius: 999px;
  background: var(--icon-chip);
  box-shadow: 0 2px 10px -4px var(--shadow);
  transition: transform .15s, box-shadow .15s;
}
.at-links-icons .at-link:hover {
  transform: translateY(-2px);
  box-shadow: 0 8px 18px -8px var(--shadow);
}
.at-ico {
  width: 20px;
  height: 20px;
}

/* link cards (links with their own style) */
.at-links-cards {
  gap: 10px;
}
.at-link-card {
  align-items: center;
  border-radius: 14px;
  padding: 12px 14px;
  background: var(--card);
  box-shadow: 0 2px 12px -6px var(--shadow);
  transition: box-shadow .15s;
}
.at-link-card:hover {
  box-shadow: 0 10px 24px -12px var(--shadow);
}
.at-link-card .at-link {
  color: inherit;
  text-decoration: none;
  align-items: center;
}
.at-name {
  font-weight: 600;
}
.at-des {
  opacity: 0.7;
}

/* a category's title */
.at-cat {
  width: 100%;
  margin-top: 6px;
  text-align: center;
  text-transform: uppercase;
  font-size: 0.72rem;
  font-weight: 700;
  letter-spacing: 0.14em;
  color: var(--faint);
}

/* feed: app filter chips */
.at-app-chip.btn-primary {
  background: var(--accent-fill);
  border-color: var(--accent-fill);
  color: #fff;
}
.at-app-chip:not(.btn-primary) {
  background: var(--card);
  border-color: var(--line);
  color: var(--muted);
}

/* feed: cards */
.at-feed {
  gap: 14px;
  margin-top: 6px;
}
.at-card {
  padding: 16px;
  background: var(--card);
  border: 1px solid var(--line);
  border-radius: 16px;
  box-shadow: 0 2px 14px -8px var(--shadow);
  word-break: break-word;
}
.at-author {
  color: var(--ink) !important;
}
.at-hdl {
  display: none;
}
.at-date {
  color: var(--faint);
  opacity: 1;
}
.at-kind {
  background: var(--accent-soft);
  border: none;
  color: var(--accent);
  font-weight: 600;
}
.at-title {
  font-size: 1.05rem;
  line-height: 1.35;
}
.at-info {
  color: var(--faint);
  opacity: 1;
}
.at-ctn {
  color: var(--muted);
  line-height: 1.55;
}
.at-image {
  border-radius: 10px;
}
.at-title-link {
  color: var(--accent) !important;
}
.at-cover {
  background: var(--accent-soft);
  color: var(--muted);
}

/* footer */
.at-btm {
  margin-top: 24px;
}
.at-join {
  padding: 8px 16px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: color-mix(in srgb, var(--card) 60%, transparent);
  font-size: 0.85rem;
  color: var(--muted) !important;
  text-decoration: none !important;
}
.at-join:hover {
  background: var(--card);
}
"#
	};
}

macro_rules! night_vars {
	() => {
		r#"
/* ---- Night & Rust: the dark colours ---- */
body {
  --paper: #11232b;
  --glow: rgb(183 65 14 / 0.28);
  --ink: #ede7dd;
  --muted: #b3c0c4;
  --faint: #7f9399;
  --card: #1a323c;
  --icon-chip: #e9e3d8; /* light, so dark site icons stay visible */
  --line: rgb(237 231 221 / 0.08);
  --accent: #f0956a;
  --accent-fill: #b7410e;
  --accent-soft: rgb(240 149 106 / 0.14);
  --shadow: rgb(0 0 0 / 0.6);
  color-scheme: dark;
}
.at-feed .btn:not(.at-app-chip, .at-share > *) {
  background: var(--card);
  border-color: var(--line);
  color: var(--ink);
}
"#
	};
}

/// The style of a page whose owner set none: "Paper & Rust", turning to
/// "Night & Rust" for visitors whose system is dark.
pub const DEFAULT_STYLE: &str =
	concat!(paper_css!(), "\n@media (prefers-color-scheme: dark) {", night_vars!(), "}\n");

/// The dark style on its own (always dark), for "Copy dark".
pub const DARK_STYLE: &str = concat!(paper_css!(), night_vars!());

pub const LINK_STYLE: &str =
	"padding: 10px 18px; background-color: blue; color: white; border-radius: 5%;";
