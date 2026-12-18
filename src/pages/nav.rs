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
			<a
				href=crate::helper::base::href(href)
				class=if on { "nav-link nav-link-on" } else { "nav-link" }
				aria-current=on.then_some("page")
			>
				{label}
			</a>
		}
	};
	let item = move |href: &'static str, label: &'static str| {
		let on = active.with_value(|a| a == href);
		view! {
			<li>
				<a href=crate::helper::base::href(href) class=if on { "menu-active" } else { "" }>
					{label}
				</a>
			</li>
		}
	};
	view! {
		<header class="app-nav sticky top-0 z-40 w-full">
			<nav class="flex items-center gap-0.5 sm:gap-1 w-full max-w-2xl mx-auto px-2 sm:px-3 h-14">
				<a
					href=crate::helper::base::href("/")
					class="flex items-center gap-2 mr-1 sm:mr-3 shrink-0"
					title="atpage.one"
				>
					<img
						class="h-7 w-7 rounded-lg"
						src=crate::helper::base::href("/favicon.svg")
						alt=""
					/>
					<span class="hidden sm:inline font-bold tracking-tight">
						"atpage"<span class="text-secondary">".one"</span>
					</span>
				</a>
				{link("/feed", "Feed")}
				{link("/pages", "Pages")}
				{link("/automations", "Automations")}
				<span class="flex-1" />
				// A focus dropdown: it closes when focus leaves it, e.g. on an outside click.
				<div class="dropdown dropdown-end">
					<div
						tabindex="0"
						role="button"
						class="btn btn-sm btn-ghost btn-square"
						title="Menu"
						aria-label="Menu"
					>
						<Icon icon=LIST size="20px" />
					</div>
					<ul
						tabindex="-1"
						class="dropdown-content menu bg-base-200 rounded-box shadow-xl border border-base-content/10 z-50 w-52 p-2 mt-2"
					>
						<Show when=signed_in>
							<li>
								<a
									class="block truncate font-medium"
									href=move || crate::helper::base::href(
										&format!("/{}", auth.get().handle),
									)
								>
									{move || format!("@{}", auth.get().handle)}
								</a>
							</li>
							<li class="menu-title p-0 my-1">
								<hr class="border-base-content/10" />
							</li>
						</Show>
						{item("/apps", "Apps")}
						{item("/setup", "Setup")}
						<Show
							when=signed_in
							fallback=|| {
								view! {
									<li>
										<a
											href=crate::helper::base::href("/login")
											class="text-secondary"
										>
											"Sign in"
										</a>
									</li>
								}
							}
						>
							<li>
								<button on:click=move |_| logout()>"Sign out"</button>
							</li>
						</Show>
					</ul>
				</div>
			</nav>
		</header>
	}
}
