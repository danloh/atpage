//! The URL path the app is served under: empty at a domain root (custom
//! domain, local `trunk serve`), `/atpage` on `danloh.github.io/atpage`.
//!
//! Set at build time with `ATPAGE_BASE`, next to Trunk's `--public-url`
//! (see `.github/workflows/pages.yml`). App paths everywhere else stay
//! base-less (`/feed`); `use_navigate` adds the base itself, while plain
//! `<a href>`, `location.set_href` and `window.open` go through [`href`].

/// The base path, without a trailing slash (`""` at the root).
pub fn base() -> &'static str {
	option_env!("ATPAGE_BASE").unwrap_or("").trim_end_matches('/')
}

/// An app path (`/feed`) as a URL path the browser can load (`/atpage/feed`).
pub fn href(path: &str) -> String {
	format!("{}{}", base(), path)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn root_is_unchanged() {
		if base().is_empty() {
			assert_eq!(href("/feed"), "/feed");
			assert_eq!(href("/"), "/");
		}
	}
}
