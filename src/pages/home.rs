use leptos::html::{Input, Textarea};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_use_textarea_autosize::{UseTextareaAutosizeReturn, use_textarea_autosize};

use crate::helper::utils::go_to;
use crate::resources::atpage::{
	AtPageValue, LinkEntry, fetch_atpage, put_atpage_record, sorted_links,
};
use crate::resources::auth::{get_profile, use_auth};

/// endpoint `/`
#[component]
pub fn Home() -> impl IntoView {
	let handle_ref = NodeRef::<Input>::new();

	view! {
		<Title text="ATPage" />
		<div class="min-h-screen w-full overflow-x-clip" style="background-color: #1a404f;">
			<div class="flex flex-col items-center justify-center px-4 pt-8 mx-auto max-w-xl">
				<h1 class="text-4xl text-center mt-8" style="color: #d2e823;">
					"atpage.one"
				</h1>
				<h2 class="text-2xl text-center mt-2" style="color: #d2e823;">
					"Links and Footprints on atproto, into one customizable page."
				</h2>
				<p class="p-2" style="color: white;">
					"One link in bio for ATmosphere"
				</p>
				<div class="flex items-center justify-center gap-2 w-full mt-4">
					<input
						node_ref=handle_ref
						class="input input-bordered "
						placeholder="/handle"
					/>
					<button
					  class="w-12 btn rounded"
						on:click=move |_| {
							let handle = handle_ref.get().unwrap().value();
							let url = if handle.trim().is_empty() {
								format!("/atpage.app")
							} else {
								format!("/{}", handle)
							};
							window().open_with_url_and_target(&crate::helper::base::href(&url), "_self").unwrap();
						}
					>
						"View"
					</button>
					<button
					  class="w-16 btn rounded"
						style="background-color: #d2e823;"
						on:click=move |_| {
							window().open_with_url_and_target(&crate::helper::base::href("/setup"), "_self").unwrap();
						}
					>
						"Setup"
					</button>
				</div>
				<div class="flex items-center justify-center gap-4 w-full mt-4">
					<a href=crate::helper::base::href("/feed") class="link" style="color: #d2e823;">"Feed"</a>
					<a href=crate::helper::base::href("/pages") class="link" style="color: #d2e823;">"Pages"</a>
					<a href=crate::helper::base::href("/automations") class="link" style="color: #d2e823;">"Automations"</a>
					<a href=crate::helper::base::href("/apps") class="link" style="color: #d2e823;">"Apps"</a>
				</div>
				<div class="flex items-center justify-center gap-4 mt-8 absolute bottom-8">
					<a href="https://atpage.app/profile/atpage.app" target="_blank">
						<img class="h-6 w-6 hover:scale-[110%]" src=crate::helper::base::href("/bluesky.svg") loading="lazy" />
					</a>
					<a href=crate::helper::base::href("/atpage.app") title="ATPage">
						<img class="h-6 w-6 hover:scale-[110%]" src=crate::helper::base::href("/favicon.svg") loading="lazy" />
					</a>
					<a href="https://github.com/danloh/atpage" target="_blank" title="Source Code">
						<img class="h-6 w-6 hover:scale-[110%]" src=crate::helper::base::href("/github.svg") loading="lazy" />
					</a>
				</div>
			</div>
		</div>
	}
}

/// endpoint `/setup`
#[component]
pub fn SetupPage() -> impl IntoView {
	let auth = use_auth("/setup");
	if auth.get().is_null() {
		go_to("/login?to=/setup");
	}

	let profile = LocalResource::new(move || get_profile(auth.get().handle));

	view! {
		<Title text="Setup atpage" />
		<crate::pages::nav::Nav active="/setup" />
		<div class="flex flex-col items-center justify-center p-2 mx-auto max-w-2xl">
			<Suspense fallback=move || "Loading" >
				{move || match profile.get() {
					Some(p) => {
						match p {
							Ok(profile) => {
								view! {
									<div class="flex flex-col gap-2 w-full mb-4 break-all">
										<div class="flex flex-col items-center justify-center gap-2 mb-4">
											<div class="flex flex-wrap items-center justify-start gap-2">
												<img
													class="h-4 w-4 rounded"
													src={profile.avatar.clone().unwrap_or_default()}
													loading="lazy"
												/>
												<a
													href={format!("https://atpage.app/profile/{}", profile.handle.clone())}
													target="_blank"
													class="link link-hover"
												>
													{
														profile.displayName.clone().map(|n| {
															if n.trim().is_empty() { profile.handle.clone() } else { n }
														})
														.unwrap_or_else(|| profile.handle.clone())
													}
												</a>
											</div>
											<div>{profile.description.clone().unwrap_or_default()}</div>
										</div>
										<hr class="p-2" />
										<SetupWrap did=profile.did.clone() />
									</div>
								}
								.into_any()
							}
							Err(_e) => "".into_any()
						}
					}
					None => "".into_any()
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
			<Suspense fallback=move || "Loading" >
				{move || match atpage.get() {
					Some(val) => {
						view! { <SetupForm val=val.unwrap_or_default() /> }.into_any()
					}
					None => "".into_any()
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
	let script_ref = NodeRef::<Textarea>::new();

	let links: RwSignal<Vec<LinkEntry>> = RwSignal::new(sorted_links(val.links));
	let disable_btn = RwSignal::new(false);
	// the link form: None = closed, Some("") = adding, Some(url) = editing that link
	let editing: RwSignal<Option<String>> = RwSignal::new(None);

	let UseTextareaAutosizeReturn { content: _, set_content: set_desc, trigger_resize: _ } =
		use_textarea_autosize(desc_ref);

	let UseTextareaAutosizeReturn { content: _, set_content: set_style, trigger_resize: _ } =
		use_textarea_autosize(style_ref);

	let UseTextareaAutosizeReturn { content: _, set_content: set_script, trigger_resize: _ } =
		use_textarea_autosize(script_ref);

	view! {
		<div class="setup-form flex flex-col gap-2 w-full h-full mb-4">
		  <b class="text-start hidden">"Title"</b>
			<textarea
				node_ref=title_ref
				name="title"
				id="title"
				class="textarea font-bold w-full hidden"
				prop:value={val.title.unwrap_or_default()}
				placeholder="Title"
			></textarea>
			<b class="text-start">"Description"</b>
			<textarea
				prop:value={val.description.unwrap_or_default()}
				node_ref=desc_ref
				name="description"
				id="description"
				class="textarea h-full w-full"
				placeholder="Description of my atpage..."
				on:input=move |evt| set_desc.set(event_target_value(&evt))
			></textarea>
			<div class="flex flex-wrap items-center gap-2">
				<b class="text-start">"Apps on my atpage"</b>
				<a class="link link-primary text-sm" href=crate::helper::base::href("/apps")>"Choose apps and their order"</a>
			</div>
			<p class="text-xs opacity-70">
				"Your page shows your own records from the apps your Feed shows."
			</p>
			<div class="flex flex-wrap items-center justify-between gap-2">
			  <b class="text-start">"Links on my atpage"</b>
				<button
					class="btn btn-xs btn-ghost rounded-sm p-1 m-1 text-success"
					title="Add a link"
					on:click=move |_| editing.update(|e| *e = if e.as_deref() == Some("") { None } else { Some(String::new()) })
				>
					{move || if editing.with(|e| e.as_deref() == Some("")) { "Cancel" } else { "+ Add Link" }}
				</button>
			</div>
			<Show when=move || editing.with(|e| e.as_deref() == Some(""))>
				<LinkForm links link=LinkEntry::default() editing />
			</Show>
			<div class="flex flex-col items-center justify-center gap-2 w-full">
				{move || {
					let lnks = links.get();
					let n = lnks.len();
					lnks
						.into_iter()
						.enumerate()
						.map(|(i, link)| {
							view! { <LinkBox links link idx=i count=n editing /> }
						})
						.collect_view()
				}}
				<Show when=move || links.with(|l| l.is_empty()) && editing.with(|e| e.is_none())>
					<p class="text-xs opacity-60">"No links yet."</p>
				</Show>
			</div>
			<div class="flex flex-wrap items-center justify-between gap-2">
			  <b class="text-start">"Customize styles of my atpage(Optional)"</b>
				<a
					class="link link-hover text-xs text-primary"
					href="https://github.com/danloh/atpage/tree/main/shared"
					target="_blank"
				>
					"Shared"
				</a>
			</div>
			<div class="flex flex-wrap items-center justify-start gap-2">
			  <span class="text-sm text-primary">
					"Customize or use default style(no input)"
				</span>
				<button
					class="btn btn-xs btn-ghost text-xs text-success"
					on:click=move |_| _ = window().navigator().clipboard().write_text(DEFAULT_STYLE)
				>
					"Copy default style"
				</button>
			</div>
			<textarea
				prop:value={val.style.unwrap_or_default()}
				node_ref=style_ref
				name="style"
				id="style"
				class="textarea h-full w-full code-box"
				placeholder="Customize the style/css of my atpage"
				on:input=move |evt| set_style.set(event_target_value(&evt))
			></textarea>
			<div class="flex flex-wrap items-center justify-between gap-2">
			  <b class="text-start">"Inject script into my atpage(Optional)"</b>
				<a
					class="link link-hover text-xs text-primary"
					href="https://github.com/danloh/atpage/tree/main/shared"
					target="_blank"
				>
					"Shared"
				</a>
			</div>
			<textarea
				prop:value={val.script.unwrap_or_default()}
				node_ref=script_ref
				name="script"
				id="script"
				class="textarea h-full w-full code-box"
				placeholder="Inject JavaScript"
				on:input=move |evt| set_script.set(event_target_value(&evt))
			></textarea>
			<button
				class="btn text-success mt-4"
				disabled={disable_btn}
				on:click=move |event| {
					event.prevent_default();
					spawn_local(async move {
						disable_btn.set(true);
						// the list order is the display order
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
							script: script_ref.get().map(|s| s.value()),
							..Default::default()
						};

						// gloo::console::log!("value: ", format!("{:?}", new_data));
						let auth = use_auth("/setup");
						_ = put_atpage_record(auth.get(), &new_data).await;

						disable_btn.set(false);
						window()
						  .open_with_url_and_target(&crate::helper::base::href(&format!("/{}", auth.get().handle)), "_self")
							.unwrap();
					});
				}
			>
				"DONE"
			</button>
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
			class="at-link-form w-full flex flex-col gap-2 p-3 rounded-box border border-success/40 bg-base-100 shadow-sm"
			on:keydown=move |ev| match ev.key().as_str() {
				"Escape" => close(),
				"Enter" if ev.target().and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(t).ok()).is_some() => {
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
					<input node_ref=name_ref type="text" class=input prop:value=link.name placeholder="My blog" on:input=move |_| error.set(None) />
				</label>
				<label class=field>
					<span class=label>"Link address *"</span>
					<input node_ref=url_ref type="url" class=input prop:value=link.url placeholder="https://example.com" on:input=move |_| error.set(None) />
				</label>
			</div>
			<label class=field>
				<span class=label>"Description"</span>
				<input node_ref=desc_ref type="text" class=input prop:value=link.description.unwrap_or_default() placeholder="A few words about the link (optional)" />
			</label>
			<label class=field>
				<span class=label>"Icon"</span>
				<input node_ref=icon_ref type="url" class=input prop:value=link.icon.unwrap_or_default() placeholder="https://example.com/icon.png (optional)" />
			</label>
			<Show when=move || more_option.get()>
				<label class=field>
					<span class=label>"Category"</span>
					<input node_ref=category_ref type="text" class=input prop:value=link.category.clone().unwrap_or_default() placeholder="e.g. Social, Projects (optional)" />
				</label>
				<div class=field>
					<div class="flex flex-wrap items-center gap-2">
						<span class=label>"Style"</span>
						<button
							class="btn btn-xs btn-ghost text-xs text-success"
							on:click=move |_| _ = window().navigator().clipboard().write_text(LINK_STYLE)
						>
							"Copy the snippet"
						</button>
					</div>
					<code class="text-xs opacity-70 whitespace-pre-wrap">{LINK_STYLE}</code>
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
				<button class="btn btn-xs btn-ghost text-xs" on:click=move |_| more_option.update(|m| *m = !*m)>
					{move || if more_option.get() { "− Fewer options" } else { "+ More options" }}
				</button>
				<div class="flex gap-2">
					<button class="btn btn-sm btn-ghost" on:click=move |_| close()>"Cancel"</button>
					<button class="btn btn-sm btn-success" on:click=move |_| save()>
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
			class="w-full flex flex-col items-center justify-center p-2 bg-base-300 rounded"
			class=("ring-2", move || is_open.get())
			class=("ring-success/50", move || is_open.get())
		>
			<div class="w-full flex flex-wrap items-center justify-between gap-2">
				<div class="flex items-center justify-start">
				  <span class="text-start text-sm">{link.name}</span>
					<button
						class="btn btn-xs btn-ghost text-success"
						title=move || if is_open.get() { "Close editor" } else { "Edit Link" }
						on:click=move |event| {
							event.prevent_default();
							let u = url3.clone();
							editing.update(|e| *e = if e.as_deref() == Some(u.as_str()) { None } else { Some(u) });
						}
					>
						{move || if is_open.get() { "−" } else { "✎" }}
					</button>
				</div>
				<a href={link.url} target="_blank" class="link link-hover text-xs">
				  {link.url.clone()}
				</a>
				<button
					class="btn btn-xs btn-ghost text-warning"
					title="Remove Link"
					on:click=move |event| {
						event.prevent_default();
						let url = url.clone();
						links.update(|lnks| lnks.retain(|l| l.url != url));
						editing.update(|e| if e.as_deref() == Some(url.as_str()) { *e = None });
					}
				>
					"X"
				</button>
				<div class="flex flex-col">
					<button class="btn btn-xs btn-ghost" title="Move up" disabled=idx == 0 on:click=move |_| shift(-1)>"▲"</button>
					<button class="btn btn-xs btn-ghost" title="Move down" disabled=idx + 1 == count on:click=move |_| shift(1)>"▼"</button>
				</div>
			</div>
			<div class="w-full flex flex-wrap gap-2 text-xs opacity-75">
			  <span class="text-primary">{link.category}</span><span>{link.description}</span>
			</div>
			<div class="w-full text-xs opacity-75">{link.icon}</div>
			<code class="w-full text-xs opacity-75 mt-2">{link.style}</code>
		</div>
		<Show when=move || is_open.get()>
			<LinkForm links link=link0.clone() editing />
		</Show>
	}
}

pub const DEFAULT_STYLE: &str = "
	body {
		background-color: #fff8e3;
	}
	.at-page {
	  max-width: 520px;
	}
	.at-card {
		padding: 10px;
		margin: 5px 0;
		background: #dee9de;
		word-break: break-word;
		border-radius: 8px;
		box-sizing: border-box;
	}
	.at-hdl {
	  display: none;
		color: rgb(25, 137, 254);
	}
	.at-kind {
		color: green;
	}
";

pub const LINK_STYLE: &str =
	"padding: 10px 18px; background-color: blue; color: white; border-radius: 5%;";
