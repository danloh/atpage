//! Rich-text facets for automation posts: links, mentions and hashtags, at
//! UTF-8 byte offsets, as Bluesky's composer detects them (simplified).

/// What a span of text is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Facet {
	Link(String),
	/// A handle, without the `@`.
	Mention(String),
	/// A tag, without the `#`.
	Tag(String),
}

const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', '"', '\'', ']', '}'];

fn is_handle(h: &str) -> bool {
	let parts: Vec<&str> = h.split('.').collect();
	parts.len() >= 2
		&& h.len() <= 253
		&& parts.iter().all(|p| {
			!p.is_empty()
				&& p.len() <= 63
				&& p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
		})
		&& parts.last().is_some_and(|tld| tld.as_bytes()[0].is_ascii_alphabetic())
}

/// The facets of `text`: `(start, end, facet)` with byte offsets.
pub fn detect(text: &str) -> Vec<(usize, usize, Facet)> {
	let mut out = Vec::new();
	let mut start = 0;
	for word in text.split_inclusive(char::is_whitespace) {
		let w_end = start + word.trim_end().len();
		let w = &text[start..w_end];
		// A leading bracket does not belong to the token.
		let lead = w.len() - w.trim_start_matches(['(', '[', '"', '\'']).len();
		let tok_start = start + lead;
		let tok = &text[tok_start..w_end];
		if tok.starts_with("https://") || tok.starts_with("http://") {
			let t = tok.trim_end_matches(TRAILING);
			if t.len() > "https://".len() && url::Url::parse(t).is_ok() {
				out.push((tok_start, tok_start + t.len(), Facet::Link(t.to_string())));
			}
		} else if let Some(h) = tok.strip_prefix('@') {
			let h = h.trim_end_matches(TRAILING);
			if is_handle(h) {
				out.push((tok_start, tok_start + 1 + h.len(), Facet::Mention(h.to_lowercase())));
			}
		} else if let Some(tag) = tok.strip_prefix('#').or_else(|| tok.strip_prefix('＃')) {
			let tag = tag.trim_end_matches(TRAILING);
			let hash = tok.len() - tok.trim_start_matches(['#', '＃']).len();
			if !tag.is_empty()
				&& tag.chars().count() <= 64
				&& !tag.chars().all(|c| c.is_ascii_digit())
				&& !tag.starts_with(['#', '＃'])
			{
				out.push((tok_start, tok_start + hash + tag.len(), Facet::Tag(tag.to_string())));
			}
		}
		start += word.len();
	}
	out
}

/// `text` cut to `max` characters (an ellipsis marks the cut).
pub fn clip_chars(text: &str, max: usize) -> String {
	if text.chars().count() <= max {
		return text.to_string();
	}
	let cut: String = text.chars().take(max - 1).collect();
	format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn detects() {
		let text =
			"Hi @alice.bsky.social, see (https://ex.example/a?b=1). #rust #123 日本 #日本語!";
		let f = detect(text);
		let spans: Vec<&str> = f.iter().map(|(s, e, _)| &text[*s..*e]).collect();
		assert_eq!(spans, ["@alice.bsky.social", "https://ex.example/a?b=1", "#rust", "#日本語"]);
		assert_eq!(f[0].2, Facet::Mention("alice.bsky.social".into()));
		assert_eq!(f[3].2, Facet::Tag("日本語".into()));
		assert_eq!(clip_chars("abcdef", 4), "abc…");
	}
}
