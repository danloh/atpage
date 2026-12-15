use leptos::prelude::*;
use phosphor_leptos::{Icon, LIST};

use crate::resources::auth::{logout, session};

/// Top bar of the signed-in screens: the main sections stay in the bar, the
/// rest (Apps, Setup, the account, Sign in/out) sit in a menu so the bar
/// keeps to one line on small screens.
#[component]
pub fn Nav(#[prop(into)] active: String) -> impl IntoView {
	let auth = session();
	let signed_in = move || !auth.get().is_null();
	let active = StoredValue::new(active);
	let link = move |href: &'static str, label: &'static str| {
		let on = active.with_value(|a| a == href);
		view! {
			<a href=crate::helper::base::href(href) class=if on { "btn btn-sm btn-ghost btn-active" } else { "btn btn-sm btn-ghost" }>
				{label}
			</a>
		}
	};
	let item = move |href: &'static str, label: &'static str| {
		let on = active.with_value(|a| a == href);
		view! {
			<li><a href=crate::helper::base::href(href) class=if on { "menu-active" } else { "" }>{label}</a></li>
		}
	};
	view! {
		<nav class="flex items-center gap-1 w-full max-w-2xl mx-auto p-2 border-b border-base-300">
			<a href=crate::helper::base::href("/") class="font-bold mr-2">"atpage"</a>
			{link("/feed", "Feed")}
			{link("/pages", "Pages")}
			{link("/automations", "Automations")}
			<span class="flex-1"></span>
			// A focus dropdown: it closes when focus leaves it, e.g. on an outside click.
			<div class="dropdown dropdown-end">
				<div tabindex="0" role="button" class="btn btn-sm btn-ghost px-2" title="Menu" aria-label="Menu">
					<Icon icon=LIST size="20px" />
				</div>
				<ul tabindex="-1" class="dropdown-content menu bg-base-100 rounded-box shadow border border-base-300 z-50 w-48 p-2 mt-1">
					<Show when=signed_in>
						<li>
							<a class="block truncate" href=move || crate::helper::base::href(&format!("/{}", auth.get().handle))>
								{move || format!("@{}", auth.get().handle)}
							</a>
						</li>
					</Show>
					{item("/apps", "Apps")}
					{item("/setup", "Setup")}
					<Show
						when=signed_in
						fallback=|| view! { <li><a href=crate::helper::base::href("/login")>"Sign in"</a></li> }
					>
						<li><button on:click=move |_| logout()>"Sign out"</button></li>
					</Show>
				</ul>
			</div>
		</nav>
	}
}
