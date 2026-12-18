//! What a page entry shows: a Bluesky post, a record of another app (its
//! Feed card) or a web link (its stored preview).

use leptos::prelude::*;
use serde_json::Value;

use crate::feed::card::{label_warning, post_labels};
use crate::feed::text::host_of;
use crate::pagekit::load::SubjectView;
use crate::pages::feed::{CardBody, LabelCover};

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
	let mut cur = v;
	for k in path {
		cur = cur.get(*k)?;
	}
	cur.as_str()
}

/// bsky.app link of a post view.
pub fn post_url(post: &Value) -> Option<String> {
	let uri = s(post, &["uri"])?;
	let rkey = uri.rsplit('/').next()?;
	let who = s(post, &["author", "handle"]).or_else(|| s(post, &["author", "did"]))?;
	Some(format!("https://bsky.app/profile/{who}/post/{rkey}"))
}

#[component]
pub fn PostView(post: Value) -> impl IntoView {
	let name = s(&post, &["author", "displayName"])
		.filter(|n| !n.trim().is_empty())
		.or_else(|| s(&post, &["author", "handle"]))
		.unwrap_or_default()
		.to_string();
	let handle = s(&post, &["author", "handle"]).map(|h| format!("@{h}")).unwrap_or_default();
	let avatar = s(&post, &["author", "avatar"]).map(str::to_string);
	let text = s(&post, &["record", "text"]).unwrap_or_default().to_string();
	let url = post_url(&post);
	let embed = post.get("embed").cloned().unwrap_or(Value::Null);
	let images: Vec<(String, String)> = embed
		.get("images")
		.or_else(|| embed.get("media").and_then(|m| m.get("images")))
		.and_then(Value::as_array)
		.map(|a| {
			a.iter()
				.filter_map(|i| {
					Some((
						s(i, &["thumb"])?.to_string(),
						s(i, &["alt"]).unwrap_or_default().to_string(),
					))
				})
				.take(4)
				.collect()
		})
		.unwrap_or_default();
	let external = embed
		.get("external")
		.or_else(|| embed.get("media").and_then(|m| m.get("external")))
		.cloned();
	// A labelled post (`porn`, `!warn`…) stays behind a cover until clicked;
	// its images aren't fetched until then.
	let (labels, by_author) = post_labels(&post);
	let warning = (!labels.is_empty()).then(|| label_warning(&labels));
	let revealed = RwSignal::new(warning.is_none());
	let content = move || {
		view! {
			<p class="whitespace-pre-line break-words">{text.clone()}</p>
			{(!images.is_empty())
				.then(|| {
					view! {
						<div class="grid grid-cols-2 gap-1">
							{images
								.iter()
								.cloned()
								.map(|(src, alt)| {
									view! {
										<img
											class="rounded w-full object-cover max-h-60"
											src=src
											alt=alt
											loading="lazy"
										/>
									}
								})
								.collect_view()}
						</div>
					}
				})}
			{external
				.clone()
				.map(|e| {
					let uri = s(&e, &["uri"]).unwrap_or_default().to_string();
					view! {
						<LinkView
							uri=uri
							title=s(&e, &["title"]).map(str::to_string)
							description=s(&e, &["description"]).map(str::to_string)
							site_name=None
							thumb=s(&e, &["thumb"]).map(str::to_string)
						/>
					}
				})}
		}
	};
	let cover = move || {
		view! {
			<LabelCover
				warning=warning.clone().unwrap_or_default()
				by_author=by_author
				revealed=revealed
			/>
		}
	};
	view! {
		<div class="flex flex-col gap-2">
			<div class="flex items-center gap-2 text-sm">
				{avatar
					.map(|a| view! { <img class="w-5 h-5 rounded-full" src=a loading="lazy" /> })}
				<span class="font-semibold">{name}</span> <span class="opacity-60">{handle}</span>
			</div>
			<Show when=move || revealed.get() fallback=cover>
				{content.clone()}
			</Show>
			{url
				.map(|u| {
					view! {
						<a
							class="link link-primary text-sm"
							href=u
							target="_blank"
							rel="noopener noreferrer"
						>
							"Open on Bluesky"
						</a>
					}
				})}
		</div>
	}
}

#[component]
pub fn LinkView(
	uri: String,
	title: Option<String>,
	description: Option<String>,
	site_name: Option<String>,
	thumb: Option<String>,
) -> impl IntoView {
	let host = site_name.or_else(|| host_of(&uri)).unwrap_or_default();
	let safe = uri.starts_with("https://") || uri.starts_with("http://");
	let href = if safe { uri.clone() } else { String::new() };
	view! {
		<a
			class="flex gap-3 border border-base-300 rounded p-2 hover:bg-base-200"
			href=href
			target="_blank"
			rel="noopener noreferrer"
		>
			{thumb
				.map(|t| {
					view! {
						<img class="w-20 h-20 rounded object-cover shrink-0" src=t loading="lazy" />
					}
				})}
			<div class="min-w-0">
				<div class="font-semibold line-clamp-2">{title.unwrap_or_else(|| uri.clone())}</div>
				{description
					.map(|d| view! { <div class="text-sm opacity-80 line-clamp-3">{d}</div> })}
				<div class="text-xs opacity-60 truncate">{host}</div>
			</div>
		</a>
	}
}

#[component]
pub fn SubjectBody(s: SubjectView) -> impl IntoView {
	match s {
		SubjectView::Post(p) => view! { <PostView post=p /> }.into_any(),
		SubjectView::Record(c) => view! {
			<div class="flex flex-col gap-2">
				<CardBody c=c />
			</div>
		}.into_any(),
		SubjectView::Link { uri, title, description, site_name, thumb } => {
			view! { <LinkView uri=uri title=title description=description site_name=site_name thumb=thumb /> }.into_any()
		}
	}
}
