use leptos::prelude::*;
use leptos_meta::*;
use leptos_router::hooks::{use_params_map, use_query_map};
use phosphor_leptos::{
	COPY, FACEBOOK_LOGO, Icon, LINKEDIN_LOGO, SHARE_NETWORK, THREADS_LOGO, TWITTER_LOGO,
};

use crate::helper::utils::{get_ico, linkify, safe_http_url};
use crate::pages::home::DEFAULT_STYLE;
use crate::pages::public_feed::PublicFeed;
use crate::resources::atpage::{LinkEntry, LinkGroups, fetch_atpage, group_links};
use crate::resources::auth::{ProfileRes, get_profile};

/// endpoint `/:handle`
#[component]
pub fn AtPage() -> impl IntoView {
	// Read reactively: going from one `/:handle` to another reuses this view.
	let params = use_params_map();
	let query = use_query_map();
	let handle = Memo::new(move |_| params.read().get("handle").unwrap_or_default());
	let filter = Memo::new(move |_| query.read().get("f").unwrap_or_default());
	// Owners style their page against daisyUI's `light`, not the app's theme.
	keep_light_theme();

	let profile = LocalResource::new(move || {
		let h = handle.get();
		async move {
			if h.trim().is_empty() {
				return Err("no handle".to_string());
			}
			// First load: index.html may have asked already.
			if let Some(a) = crate::helper::prefetch::profile(&h).await
				&& a.status == 200
				&& let Ok(p) = serde_json::from_str::<ProfileRes>(&a.text)
			{
				return Ok(p);
			}
			get_profile(h).await
		}
	});

	view! {
		<Title text=move || format!("{} | atpage", handle.get()) />
		<Suspense fallback=page_skeleton>
			{move || match profile.get() {
				Some(Ok(profile)) => view! { <AtView profile filter=filter.get() /> }.into_any(),
				Some(Err(_)) if handle.with(|h| h.trim().is_empty()) => "No Data".into_any(),
				_ => "".into_any(),
			}}
		</Suspense>
	}
}

/// The page's loading view: the same skeleton index.html shows before the
/// app starts (styles there too), so the wait looks like one step.
fn page_skeleton() -> impl IntoView {
	view! {
		<div class="pg-sk" role="status" aria-label="Loading">
			<div class="pg-sk-in">
				<span class="sk sk-avatar" />
				<span class="sk sk-name" />
				<span class="sk sk-line" />
				<span class="sk sk-line sk-short" />
				<div class="sk-row">
					<span class="sk sk-ico" />
					<span class="sk sk-ico" />
					<span class="sk sk-ico" />
					<span class="sk sk-ico" />
				</div>
				<span class="sk sk-card" />
				<span class="sk sk-card" />
				<span class="sk sk-card" />
			</div>
		</div>
	}
}

/// Switches the document to the `light` theme while the calling view is mounted.
pub fn keep_light_theme() {
	let root = document().document_element();
	if let Some(root) = &root {
		let _ = root.set_attribute("data-theme", "light");
	}
	on_cleanup(move || {
		if let Some(root) = root {
			let _ = root.remove_attribute("data-theme");
		}
	});
}

#[component]
pub fn AtView(profile: ProfileRes, filter: String) -> impl IntoView {
	let p_signal = RwSignal::new(profile);
	let atpage = LocalResource::new(move || fetch_atpage(p_signal.get().did));

	view! {
		<Suspense fallback=page_skeleton>
			{move || match atpage.get() {
				Some(res_) => {
					if let Some(res) = res_ {
						let (is_src, style_css) = match res.style {
							Some(s) if !s.trim().is_empty() => {
								(s.starts_with("https://") && s.ends_with(".css"), s)
							}
							_ => (false, DEFAULT_STYLE.to_string()),
						};
						view! {
							{if is_src {
								view! { <Stylesheet href={style_css} /> }.into_any()
							} else {
								view! { <Style>{style_css}</Style> }.into_any()
							}}
							<div class="min-h-screen w-full overflow-x-clip at-screen">
								<div class="flex flex-col items-center justify-center p-2 mx-auto max-w-2xl at-page">
									<ProfileView profile=p_signal.get() />
									<div class="w-full flex flex-col items-center justify-center gap-2 at-view">
										<p class="w-full p-2 text-center whitespace-pre-line break-words at-description">
											<Linkified text=res.description.unwrap_or_default() />
										</p>
										<div class="w-full flex flex-col items-center justify-center gap-2 at-links">
											{
												let LinkGroups { icons, cards } = group_links(res.links);
												view! {
													{(!icons.is_empty())
														.then(|| {
															view! {
																<div class="w-full flex flex-wrap items-center justify-center gap-2 at-links-icons">
																	{icons
																		.into_iter()
																		.map(|link| view! { <LinkCard link /> })
																		.collect_view()}
																</div>
															}
														})}
													{cards
														.into_iter()
														.map(|(category, links)| {
															let is_category = !category.is_empty();
															view! {
																<div class="w-full flex flex-wrap items-center justify-center gap-2 at-links-cards">
																	<Show when=move || { is_category }>
																		<span class=format!(
																			"at-cat at-cat-{}",
																			category.replace(" ", ""),
																		)>{category.clone()}</span>
																	</Show>
																	{links
																		.into_iter()
																		.map(|link| view! { <LinkCard link /> })
																		.collect_view()}
																</div>
															}
														})
														.collect_view()}
												}
											}
										</div>

										<PublicFeed profile=p_signal.get() only=filter.clone() />
									</div>
									<div class="w-full flex flex-wrap items-center justify-center my-4 at-btm">
										<a
											href=crate::helper::base::href("/setup")
											class="link link-hover at-join"
										>
											{format!(
												"Join {} on ATPage",
												p_signal
													.get()
													.displayName
													.clone()
													.map(|n| {
														if n.trim().is_empty() {
															p_signal.get().handle.clone()
														} else {
															n
														}
													})
													.unwrap_or_else(|| p_signal.get().handle.clone()),
											)}
										</a>
									</div>
								</div>
							</div>
						}
							.into_any()
					} else {
						// No page record: the default style, as the skeleton before it.
						view! {
							<Style>{DEFAULT_STYLE}</Style>
							<div class="min-h-screen w-full overflow-x-clip at-screen">
								<div class="flex flex-col items-center justify-center p-2 mx-auto max-w-2xl at-page">
									<ProfileView profile=p_signal.get() />
									<a
										class="mt-4 at-join"
										href=crate::helper::base::href("/setup")
									>
										"Setup my ATPage"
									</a>
								</div>
							</div>
						}
							.into_any()
					}
				}
				None => "error".into_any(),
			}}
		</Suspense>
	}
}

#[component]
pub fn LinkCard(link: LinkEntry) -> impl IntoView {
	// Links come from someone else's record: only http(s) URLs are shown.
	let Some(url) = safe_http_url(&link.url) else {
		return ().into_any();
	};
	let name = link.name.clone();

	let (link_style, styled) = match link.style {
		Some(s) if !s.trim().is_empty() => (s, true),
		_ => (String::new(), false),
	};
	let link_icon = link.icon.as_deref().and_then(safe_http_url).unwrap_or_else(|| get_ico(&url));
	// no space allowed in class name
	let cname = name.replace(" ", "");
	let link_card_class = format!("w-full flex gap-2 at-link-card at-link-card-{cname}");
	let link_class = format!("w-full flex gap-2 link link-hover at-link at-link-{cname}");
	let img_class = format!("h-6 w-6 hover:scale-[108%] at-ico at-ico-{}", cname);

	if styled {
		view! {
			<div class={link_card_class} style={link_style}>
				<a class={link_class} href={url.clone()} title={name.clone()} target="_blank">
					<img class={img_class} src={link_icon} alt={name.clone()} loading="lazy" />
					<div class={format!("flex gap-2 at-desc at-desc-{}", cname)}>
						<span class={format!("at-name at-name-{}", cname)}>{name.clone()}</span>
						<span class={format!(
							"at-des at-des-{}",
							cname,
						)}>{link.description.unwrap_or_default()}</span>
					</div>
				</a>
				<ShareBtn text={url} />
			</div>
		}
		.into_any()
	} else {
		view! {
			<a
				class={format!("link link-hover at-link at-link-{}", cname)}
				href={url}
				title={name.clone()}
				target="_blank"
			>
				<img class={img_class} src={link_icon} alt={name.clone()} loading="lazy" />
			</a>
		}
		.into_any()
	}
}

/// Plain text with its http(s) URLs as links.
#[component]
fn Linkified(text: String) -> impl IntoView {
	linkify(&text)
		.into_iter()
		.map(|(part, is_url)| {
			if is_url {
				let href = part.clone();
				view! {
					<a class="link" href=href target="_blank" rel="noopener noreferrer">
						{part}
					</a>
				}
				.into_any()
			} else {
				part.into_any()
			}
		})
		.collect_view()
}

#[component]
pub fn ProfileView(profile: ProfileRes) -> impl IntoView {
	let handle = profile.handle.clone();

	view! {
		<div class="w-full flex flex-wrap items-center justify-center gap-2 at-profile">
			<a href={format!("https://bsky.app/profile/{}", handle)} target="_blank">
				<img
					class="h-8 w-8 rounded-full at-avatar"
					src={profile.avatar.clone().unwrap_or_default()}
					loading="lazy"
				/>
			</a>
			<a
				class="link link-hover text-2xl at-handle"
				on:click=move |_| {
					let page_url = crate::helper::base::href(&format!("/{}", profile.handle));
					_ = window().open_with_url_and_target(&page_url, "_self");
				}
			>
				{profile
					.displayName
					.clone()
					.map(|n| { if n.trim().is_empty() { handle.clone() } else { n } })
					.unwrap_or_else(|| handle.clone())}
			</a>
			<ShareBtn text={format!("https://atpage.one/{}", handle)} />
		</div>
	}
}

/// Bluesky's logo (`asset/bluesky.svg`) in the text's colour; Phosphor has none.
#[component]
fn BlueskyLogo() -> impl IntoView {
	view! {
		<svg
			xmlns="http://www.w3.org/2000/svg"
			width="16px"
			height="16px"
			viewBox="0 0 24 22"
			fill="currentColor"
			aria-hidden="true"
		>
			<path d="M5.202 1.857C7.954 3.922 10.913 8.11 12 10.358c1.087-2.247 4.046-6.436 6.798-8.501C20.783.367 24-.787 24 2.883c0 .733-.42 6.157-.667 7.037-.856 3.061-3.978 3.842-6.755 3.37 4.854.826 6.089 3.562 3.422 6.299-5.065 5.196-7.28-1.304-7.847-2.97-.104-.305-.152-.448-.153-.327 0-.121-.05.022-.154.327-.567 1.666-2.782 8.166-7.846 2.97-2.667-2.737-1.432-5.473 3.422-6.3-2.777.473-5.899-.308-6.755-3.369C.42 9.04 0 3.616 0 2.883 0-.787 3.217.366 5.202 1.857" />
		</svg>
	}
}

/// Room the open share menu needs (its six items, with some to spare).
const SHARE_MENU_PX: f64 = 240.0;

/// A share menu: copy the address or post it elsewhere. It closes on an
/// outside click, on Escape and once an item is chosen. It opens upward when
/// it doesn't fit below: past the page's end it would stretch the page, beyond
/// the background.
#[component]
pub fn ShareBtn(text: String) -> impl IntoView {
	let txt = StoredValue::new(text);
	let open = RwSignal::new(false);
	let upward = RwSignal::new(false);
	let root = NodeRef::<leptos::html::Details>::new();

	// On the click, before the menu shows, so it never jumps.
	let place = move |_| {
		if open.get_untracked() {
			return;
		}
		let Some(el) = root.get_untracked() else { return };
		let rect = el.get_bounding_client_rect();
		let height = window().inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(f64::MAX);
		upward.set(height - rect.bottom() < SHARE_MENU_PX && rect.top() >= SHARE_MENU_PX);
	};

	let outside = window_event_listener(leptos::ev::pointerdown, move |ev| {
		if !open.get_untracked() {
			return;
		}
		let inside = root.get_untracked().zip(ev.target()).is_some_and(|(el, t)| {
			wasm_bindgen::JsCast::dyn_ref::<web_sys::Node>(&t).is_some_and(|n| el.contains(Some(n)))
		});
		if !inside {
			open.set(false);
		}
	});
	on_cleanup(move || outside.remove());

	let enc =
		move || js_sys::encode_uri_component(&txt.get_value()).as_string().unwrap_or_default();
	let go = move |url: String| {
		_ = window().open_with_url_and_target(&url, "_blank");
		open.set(false);
	};
	let item = move |icon: AnyView, label: &'static str, url: fn(&str) -> String| {
		view! {
			<li>
				<button type="button" on:click=move |_| go(url(&enc()))>
					{icon}
					{label}
				</button>
			</li>
		}
	};

	view! {
		<details
			node_ref=root
			class="dropdown dropdown-end at-share"
			class:dropdown-top=move || upward.get()
			prop:open=move || open.get()
			on:toggle=move |_| open.set(root.get_untracked().is_some_and(|d| d.open()))
			on:keydown=move |ev| {
				if ev.key() == "Escape" {
					open.set(false)
				}
			}
		>
			<summary
				class="btn btn-xs btn-ghost btn-square"
				title="Share"
				aria-label="Share"
				on:click=place
			>
				<Icon icon=SHARE_NETWORK size="18" />
			</summary>
			<ul class="menu dropdown-content at-share-menu z-50 w-40 p-1.5 my-1">
				<li>
					<button
						type="button"
						on:click=move |_| {
							let _ = window().navigator().clipboard().write_text(&txt.get_value());
							open.set(false);
						}
					>
						<Icon icon=COPY size="16px" />
						"Copy link"
					</button>
				</li>
				{item(
					view! { <BlueskyLogo /> }.into_any(),
					"Bluesky",
					|t| format!("https://bsky.app/intent/compose?text={t}"),
				)}
				{item(
					view! { <Icon icon=THREADS_LOGO size="16px" /> }.into_any(),
					"Threads",
					|t| format!("https://www.threads.net/intent/post?text={t}"),
				)}
				{item(
					view! { <Icon icon=TWITTER_LOGO size="16px" /> }.into_any(),
					"X / Twitter",
					|t| format!("https://x.com/intent/tweet?text={t}"),
				)}
				{item(
					view! { <Icon icon=LINKEDIN_LOGO size="16px" /> }.into_any(),
					"LinkedIn",
					|t| format!("https://www.linkedin.com/sharing/share-offsite/?url={t}"),
				)}
				{item(
					view! { <Icon icon=FACEBOOK_LOGO size="16px" /> }.into_any(),
					"Facebook",
					|t| format!("https://www.facebook.com/sharer.php?u={t}"),
				)}
			</ul>
		</details>
	}
}
