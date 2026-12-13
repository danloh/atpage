mod resources;
mod pages;
mod helper;
mod core;
mod xrpc;
mod feed;
mod pagekit;

use leptos::prelude::*;
use leptos_meta::provide_meta_context;
use leptos_router::{components::{Route, Router, Routes}, path};
use pages::{atpage::AtPage, auth::LogIn, home::{Home, SetupPage}};

#[component]
fn App() -> impl IntoView {
	provide_meta_context();
	resources::auth::provide_session();

	view! {
		<Router>
			<Routes fallback=|| "Not found">
			  <Route path=path!("/") view=move || view! { <Home /> } />
				<Route path=path!("/login") view=move || view! { <LogIn /> } />
				<Route path=path!("/setup") view=move || view! { <SetupPage /> } />
				<Route path=path!("/feed") view=move || view! { <pages::feed::FeedPage /> } />
				<Route path=path!("/apps") view=move || view! { <pages::apps::AppsPage /> } />
				<Route path=path!("/pages") view=move || view! { <pages::topic_list::PagesPage /> } />
				<Route path=path!("/page-edit") view=move || view! { <pages::topic_edit::TopicEditPage /> } />
				<Route path=path!("/page/:name/:rkey") view=move || view! { <pages::topic_page::TopicPage /> } />
				<Route path=path!("/apps/edit") view=move || view! { <pages::app_edit::AppEditPage /> } />
				<Route path=path!("/:handle") view=move || view! { <AtPage /> } />
			  // <Route path=path!("/t/:did") view=move || view! { <pages::tpage::TestAtPage /> } />
			</Routes>
			<div id="at-toast"></div>
		</Router>
	}
}

fn main() {
  console_error_panic_hook::set_once();
  mount_to_body(App);
}
