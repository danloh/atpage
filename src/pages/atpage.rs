use leptos::prelude::*;
use leptos_meta::*;
use leptos_router::hooks::{use_params_map, use_query_map};
use phosphor_leptos::{
	BUTTERFLY, COPY, FACEBOOK_LOGO, Icon, LINKEDIN_LOGO, SHARE_NETWORK,
	THREADS_LOGO, TWITTER_LOGO
};

use crate::helper::md::md2html;
use crate::helper::utils::get_ico;
use crate::pages::home::DEFAULT_STYLE;
use crate::pages::public_feed::PublicFeed;
use crate::resources::atpage::{fetch_atpage, group_links, LinkEntry, LinkGroups};
use crate::resources::auth::{get_profile, ProfileRes};

/// endpoint `/:handle`
#[component]
pub fn AtPage() -> impl IntoView {
	let params = use_params_map();
	let handle: String = params.read().get("handle").unwrap_or_default();
	if handle.trim().is_empty() {
		return "No Data".into_any();
	}

	let query = use_query_map();
	let f: String = query.read().get("f").unwrap_or_default();

	let txt = format!("{} | atpage", &handle);
	let profile = LocalResource::new(move || get_profile(handle.clone()));

	view! {
		<Title text={txt} />
		<Suspense fallback=move || "Loading" >
			{move || match profile.get() {
				Some(p) => {
					match p {
						Ok(profile) => { view! { <AtView profile filter={f.clone()} /> }.into_any() }
						Err(_e) => "".into_any()
					}
				}
				None => "".into_any()
			}}
		</Suspense>
	}
	.into_any()
}

#[component]
pub fn AtView(profile: ProfileRes, filter: String) -> impl IntoView {
	let p_signal = RwSignal::new(profile);
	let atpage = LocalResource::new(move || fetch_atpage(p_signal.get().did));

	view! {
		<Suspense fallback=move || "Loading">
			{move || match atpage.get() {
				Some(res_) => {
					if let Some(res) = res_ {
						let (is_src, style_css) = match res.style {
							Some(s) if !s.trim().is_empty() => {
								(s.starts_with("https://") && s.ends_with(".css"), s)
							}
							_ => (false, DEFAULT_STYLE.to_string())
						};
						let (is_link, js_script) = match res.script {
							Some(s) if !s.trim().is_empty() => {
								(s.starts_with("https://"), s)
							}
							_ => (false, "".to_string())
						};
						view! {
							{if is_src {
								view! { <Stylesheet href={style_css} /> }.into_any()
							} else {
								view! { <Style>{style_css}</Style> }.into_any()
							}}
							{if is_link {
								view! { <Link rel="preload" href={js_script} as_="script" /> }.into_any()
							} else {
								view! { <Script>{js_script}</Script> }.into_any()
							}}
							<div class="min-h-screen w-full overflow-x-clip at-screen">
								<div class="flex flex-col items-center justify-center p-2 mx-auto max-w-2xl at-page">
									<ProfileView profile=p_signal.get() />
									<div class="w-full flex flex-col items-center justify-center gap-2 at-view">
										<div
											class="w-full prose flex items-center justify-center p-2 at-description"
											inner_html={md2html(&res.description.unwrap_or_default()).html}
										/>
										<div class="w-full flex flex-col items-center justify-center gap-2 at-links">
											{
												let LinkGroups { icons, cards } = group_links(res.links);
												view! {
													{(!icons.is_empty()).then(|| view! {
														<div class="w-full flex flex-wrap items-center justify-center gap-2 at-links-icons">
															{icons.into_iter().map(|link| view! { <LinkCard link /> }).collect_view()}
														</div>
													})}
													{cards
														.into_iter()
														.map(|(category, links)| {
															let is_category = !category.is_empty();
															view! {
																<div class="w-full flex flex-wrap items-center justify-center gap-2 at-links-cards">
																	<Show when=move || { is_category }>
																		<span class=format!("at-cat at-cat-{}", category.replace(" ", ""))>
																			{category.clone()}
																		</span>
																	</Show>
																	{links.into_iter().map(|link| view! { <LinkCard link /> }).collect_view()}
																</div>
															}
														})
														.collect_view()
													}
												}
											}
										</div>

										<PublicFeed profile=p_signal.get() only=filter.clone() />
									</div>
									<div class="w-full flex flex-wrap items-center justify-center my-4 at-btm">
										<a href=crate::helper::base::href("/setup") class="link link-hover at-join">
											{format!(
												"Join {} on ATPage",
												p_signal.get().displayName.clone().map(|n| {
													if n.trim().is_empty() { p_signal.get().handle.clone() } else { n }
												})
												.unwrap_or_else(|| p_signal.get().handle.clone()))
											}
										</a>
									</div>
								</div>
							</div>
						}
						.into_any()
					} else {
						view! {
							<div class="min-h-screen w-full overflow-x-clip at-screen">
								<div class="flex flex-col items-center justify-center p-2 mx-auto max-w-2xl">
									<ProfileView profile=p_signal.get() />
									<a class="link link-hover mt-4" href=crate::helper::base::href("/setup")>"Setup my ATPage"</a>
								</div>
							</div>
						}
						.into_any()
				  }
				}
				None => "error".into_any()
			}}
		</Suspense>
	}
}

#[component]
pub fn LinkCard(link: LinkEntry) -> impl IntoView {
	let url = link.url.clone();
	let name = link.name.clone();

	let (link_style, styled) = match link.style {
		Some(s) if !s.trim().is_empty() => (s, true),
		_ => (String::new(), false)
	};
	let link_icon = match link.icon {
		Some(ico) if !ico.trim().is_empty() => ico,
		_ => get_ico(&url)
	};
	// no space allowed in class name
	let cname = name.replace(" ", "");
	let link_card_class =
		format!("w-full flex gap-2 at-link-card at-link-card-{cname}");
	let link_class =
		format!("w-full flex gap-2 link link-hover at-link at-link-{cname}");
	let img_class =
		format!("h-6 w-6 hover:scale-[108%] at-ico at-ico-{}", cname);

	if styled {
		view! {
			<div class={link_card_class} style={link_style}>
				<a
					class={link_class}
					href={url.clone()}
					title={name.clone()}
					target="_blank"
				>
					<img
						class={img_class}
						src={link_icon}
						alt={name.clone()}
						loading="lazy"
					/>
					<div class={format!("flex gap-2 at-desc at-desc-{}", cname)}>
						<span class={format!("at-name at-name-{}", cname)}>
							{name.clone()}
						</span>
						<span class={format!("at-des at-des-{}", cname)}>
							{link.description.unwrap_or_default()}
						</span>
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
				<img
					class={img_class}
					src={link_icon}
					alt={name.clone()}
					loading="lazy"
				/>
			</a>
		}
		.into_any()
	}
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
				{
					profile.displayName.clone().map(|n| {
						if n.trim().is_empty() { handle.clone() } else { n }
					})
					.unwrap_or_else(|| handle.clone())
				}
			</a>
			<ShareBtn text={format!("https://atpage.one/{}", handle)} />
		</div>
	}
}

#[component]
pub fn ShareBtn(text: String) -> impl IntoView {
	let txt = RwSignal::new(text);

	view! {
		<details class="dropdown dropdown-end at-share">
		  <summary class="btn btn-xs btn-ghost">
				<Icon icon=SHARE_NETWORK size="18" />
			</summary>
			<ul class="menu dropdown-content p-2 bg-base-300 rounded-sm z-50 w-32">
				<div class="flex flex-col h-full overflow-y-auto no-scrollbar">
					<div class="flex flex-col items-start justify-center gap-2">
					  <button
						  class="btn btn-xs btn-ghost rounded-sm p-1 mx-1 flex"
							style="color: #AE2983;"
	            on:click=move |_| {
								let clipboard = window().navigator().clipboard();
								let _ = clipboard.write_text(&txt.get());
							}
						>
							<Icon icon=COPY size="18px"/> " Copy"
						</button>
						<button
							class="btn btn-xs btn-ghost rounded-sm p-1 mx-1 flex"
							style="color: #AE2983;"
							on:click=move |_| {
								let share_url = format!("https://bsky.app/intent/compose?text={}", txt.get());
								_ = window().open_with_url(&share_url);
							}
						>
							<Icon icon=BUTTERFLY size="18px"/> " Bluesky"
						</button>
						<button
							class="btn btn-xs btn-ghost rounded-sm p-1 mx-1 flex"
							style="color: #AE2983;"
							on:click=move |_| {
								let share_url = format!(
									"https://www.linkedin.com/sharing/share-offsite/?url={}", txt.get()
								);
								_ = window().open_with_url(&share_url);
							}
						>
							<Icon icon=LINKEDIN_LOGO size="18px"/> " LinkedIn"
						</button>
						<button
							class="btn btn-xs btn-ghost rounded-sm p-1 mx-1 flex"
							style="color: #AE2983;"
							on:click=move |_| {
								let share_url = format!(
									"https://www.facebook.com/sharer.php?u={}", txt.get()
								);
								_ = window().open_with_url(&share_url);
							}
						>
							<Icon icon=FACEBOOK_LOGO size="18px"/> " Facebook"
						</button>
						<button
							class="btn btn-xs btn-ghost rounded-sm p-1 mx-1 flex"
							style="color: #AE2983;"
							on:click=move |_| {
								let share_url = format!(
									"https://www.threads.net/intent/post?text={}", txt.get()
								);
								_ = window().open_with_url(&share_url);
							}
						>
							<Icon icon=THREADS_LOGO size="18px"/> " Threads"
						</button>
						<button
							class="btn btn-xs btn-ghost rounded-sm p-1 mx-1 flex"
							style="color: #AE2983;"
							on:click=move |_| {
								let share_url = format!(
									"https://x.com/intent/tweet?text={}", txt.get()
								);
								_ = window().open_with_url(&share_url);
							}
						>
							<Icon icon=TWITTER_LOGO size="18px"/> " Twitter"
						</button>
					</div>
				</div>
			</ul>
		</details>
	}
}
