use leptos::prelude::*;

use crate::resources::auth::{logout, session};

/// Top bar of the signed-in screens.
#[component]
pub fn Nav(#[prop(into)] active: String) -> impl IntoView {
	let auth = session();
	let link = move |href: &'static str, label: &'static str| {
		let on = active == href;
		view! {
			<a href=crate::helper::base::href(href) class=if on { "btn btn-sm btn-ghost btn-active" } else { "btn btn-sm btn-ghost" }>
				{label}
			</a>
		}
	};
	view! {
		<nav class="flex flex-wrap items-center gap-1 w-full max-w-2xl mx-auto p-2 border-b border-base-300">
			<a href=crate::helper::base::href("/") class="font-bold mr-2">"atpage"</a>
			{link("/feed", "Feed")}
			{link("/pages", "Pages")}
			{link("/automations", "Automations")}
			{link("/apps", "Apps")}
			{link("/setup", "Setup")}
			<span class="flex-1"></span>
			<Show
				when=move || !auth.get().is_null()
				fallback=|| view! { <a href=crate::helper::base::href("/login") class="btn btn-sm">"Sign in"</a> }
			>
				<a class="text-sm link link-hover" href=move || crate::helper::base::href(&format!("/{}", auth.get().handle))>
					{move || format!("@{}", auth.get().handle)}
				</a>
				<button class="btn btn-sm btn-ghost" on:click=move |_| logout()>"Sign out"</button>
			</Show>
		</nav>
	}
}
