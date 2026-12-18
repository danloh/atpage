mod automations;
mod core;
mod feed;
mod helper;
mod pagekit;
mod pages;
mod resources;
mod xrpc;

use leptos::prelude::*;
use leptos_meta::provide_meta_context;
use leptos_router::{
	components::{Route, Router, Routes},
	path,
};
use pages::{
	atpage::AtPage,
	auth::LogIn,
	home::{Home, SetupPage},
};

#[component]
fn App() -> impl IntoView {
	provide_meta_context();
	resources::auth::provide_session();
	// Automations follow the signed-in account (they run only when this
	// device's switch is on).
	let did = resources::auth::session_did();
	Effect::new(move |_| {
		let did = did.get();
		automations::runner::sync_session((!did.is_empty()).then_some(did));
	});

	view! {
		<Router base=crate::helper::base::base()>
			<Routes fallback=|| "Not found">
				<Route path=path!("/") view=move || view! { <Home /> } />
				<Route path=path!("/login") view=move || view! { <LogIn /> } />
				<Route
					path=path!("/oauth/callback")
					view=move || view! { <pages::auth::OAuthCallback /> }
				/>
				<Route path=path!("/setup") view=move || view! { <SetupPage /> } />
				<Route path=path!("/feed") view=move || view! { <pages::feed::FeedPage /> } />
				<Route path=path!("/apps") view=move || view! { <pages::apps::AppsPage /> } />
				<Route
					path=path!("/pages")
					view=move || view! { <pages::topic_list::PagesPage /> }
				/>
				<Route
					path=path!("/page-edit")
					view=move || view! { <pages::topic_edit::TopicEditPage /> }
				/>
				<Route
					path=path!("/page/:name/:rkey")
					view=move || view! { <pages::topic_page::TopicPage /> }
				/>
				<Route
					path=path!("/apps/edit")
					view=move || view! { <pages::app_edit::AppEditPage /> }
				/>
				<Route
					path=path!("/automations")
					view=move || view! { <pages::automations::AutomationsPage /> }
				/>
				<Route
					path=path!("/automation")
					view=move || view! { <pages::automation::AutomationPage /> }
				/>
				<Route
					path=path!("/automation-edit")
					view=move || view! { <pages::automation_edit::AutomationEditPage /> }
				/>
				<Route path=path!("/:handle") view=move || view! { <AtPage /> } />
			</Routes>
			<div id="at-toast" />
		</Router>
	}
}

fn main() {
	console_error_panic_hook::set_once();
	let doc = document();
	// index.html guesses the theme for the boot screen; the route decides
	// from here on (`AtPage` sets it again while it mounts, before a paint).
	if let Some(root) = doc.document_element() {
		let _ = root.remove_attribute("data-theme");
	}
	mount_to_body(App);
	// The static boot screen from index.html.
	if let Some(boot) = doc.get_element_by_id("boot") {
		boot.remove();
	}
}
