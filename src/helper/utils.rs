/// `s` when it is an http(s) URL with a host and no userinfo (never
/// `javascript:` or `data:`).
pub fn safe_http_url(s: &str) -> Option<String> {
	let s = s.trim();
	let u = url::Url::parse(s).ok()?;
	let ok = matches!(u.scheme(), "https" | "http")
		&& u.host_str().is_some_and(|h| !h.is_empty())
		&& u.username().is_empty()
		&& u.password().is_none();
	ok.then(|| s.to_string())
}

/// An `https://` URL, or `http://` on a loopback host (`localhost`,
/// `127.0.0.1`, `[::1]`); the host is parsed, not prefix-matched.
pub fn https_or_loopback(s: &str) -> bool {
	let Ok(u) = url::Url::parse(s.trim()) else {
		return false;
	};
	match u.scheme() {
		"https" => u.host_str().is_some(),
		"http" => matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
		_ => false,
	}
}

/// `text` cut into `(part, is_url)` runs: whitespace-separated `http(s)://`
/// words are URLs (trailing punctuation stays text).
pub fn linkify(text: &str) -> Vec<(String, bool)> {
	let mut out: Vec<(String, bool)> = Vec::new();
	let mut push = |part: &str, is_url: bool| {
		if part.is_empty() {
			return;
		}
		match out.last_mut() {
			Some((last, false)) if !is_url => last.push_str(part),
			_ => out.push((part.to_string(), is_url)),
		}
	};
	let mut rest = text;
	while !rest.is_empty() {
		let start = rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len());
		push(&rest[..start], false);
		rest = &rest[start..];
		let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
		let word = &rest[..end];
		let trimmed = word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '"', '\'']);
		let is_link = (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
			&& safe_http_url(trimmed).is_some();
		if is_link {
			push(trimmed, true);
			push(&word[trimmed.len()..], false);
		} else {
			push(word, false);
		}
		rest = &rest[end..];
	}
	out
}

/// Drops repeated items, keeping the first of each in place (`Vec::dedup`
/// only drops adjacent ones).
pub fn dedup_stable<T: Eq + std::hash::Hash + Clone>(v: &mut Vec<T>) {
	let mut seen = std::collections::HashSet::new();
	v.retain(|x| seen.insert(x.clone()));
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

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn safe_http_url_rejects_scripts() {
		assert_eq!(safe_http_url(" https://a.com/x ").as_deref(), Some("https://a.com/x"));
		assert!(safe_http_url("javascript:alert(1)").is_none());
		assert!(safe_http_url("JavaScript:alert(1)").is_none());
		assert!(safe_http_url("data:text/html,x").is_none());
		assert!(safe_http_url("https://u:p@a.com").is_none());
		assert!(safe_http_url("/relative").is_none());
	}

	#[test]
	fn loopback_is_parsed_not_prefixed() {
		assert!(https_or_loopback("https://bsky.social"));
		assert!(https_or_loopback("http://localhost:2583"));
		assert!(https_or_loopback("http://127.0.0.1"));
		assert!(https_or_loopback("http://[::1]:3000"));
		assert!(!https_or_loopback("http://localhost.evil.com"));
		assert!(!https_or_loopback("http://127.0.0.1.evil.com"));
		assert!(!https_or_loopback("http://bsky.social"));
	}

	#[test]
	fn dedup_stable_drops_any_repeat() {
		let mut v = vec!["b", "a", "b", "c", "a"];
		dedup_stable(&mut v);
		assert_eq!(v, ["b", "a", "c"]);
	}

	#[test]
	fn linkify_splits_urls() {
		let parts = linkify("see https://a.com/x, and\njavascript:alert(1) http://b.org");
		assert_eq!(
			parts,
			vec![
				("see ".to_string(), false),
				("https://a.com/x".to_string(), true),
				(", and\njavascript:alert(1) ".to_string(), false),
				("http://b.org".to_string(), true),
			]
		);
	}
}
