use leptos::prelude::request_animation_frame;
use leptos_router::NavigateOptions;
use leptos_router::hooks::use_navigate;

/// navigate page
pub fn go_to(page: impl AsRef<str>) {
	let navigate = use_navigate();
	let page = page.as_ref().to_string();
	request_animation_frame(move || {
		navigate(&page, NavigateOptions::default());
	});
}

/// get URL's domain name
pub fn get_host(uri: &str) -> String {
	let new_uri = uri.replace("http://", "").replace("https://", "").replace("www.", "");
	let parts: Vec<&str> = new_uri.split("/").collect();

	parts.first().map(|s| s.to_string()).unwrap_or_else(|| uri.to_string())
}

/// get ico of a webpage via duckduckgo
pub fn get_ico(uri: &str) -> String {
	let hostname = get_host(uri);
	format!("https://icons.duckduckgo.com/ip3/{hostname}.ico")
}
