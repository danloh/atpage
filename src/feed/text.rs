//! Untrusted record JSON turned into card content. Nothing here trusts the record: every value is
//! type-checked, and anything that ends up in a URL is validated first.

use serde_json::Value;

use super::refs::get_field;

/// Default excerpt length (characters).
pub const EXCERPT_MAX: usize = 280;
/// Upper bound on raw Markdown scanned for an excerpt.
const MD_MAX_INPUT: usize = 8_000;
const LEAFLET_MAX_TEXT: usize = 2_000;

/// Non-blank string.
pub fn text_of(v: Option<&Value>) -> Option<String> {
	v.and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string)
}

/// Collapses whitespace and cuts at a word boundary, adding an ellipsis.
pub fn excerpt(text: &str, max: usize) -> String {
	let mut chars: Vec<char> = Vec::new();
	let mut in_space = true;
	let mut more = false;
	for ch in text.chars() {
		if ch.is_whitespace() {
			in_space = true;
			continue;
		}
		if in_space && !chars.is_empty() {
			if chars.len() >= max {
				more = true;
				break;
			}
			chars.push(' ');
		}
		in_space = false;
		if chars.len() >= max {
			more = true;
			break;
		}
		chars.push(ch);
	}
	let cut: String = chars.iter().collect();
	if !more {
		return cut;
	}
	let shown = match cut.rfind(' ') {
		Some(i) if cut[..i].chars().count() * 10 > max * 6 => &cut[..i],
		_ => cut.as_str(),
	};
	format!("{}…", shown.trim_end())
}

fn is_heading(line: &str) -> bool {
	let t = line.trim_start_matches([' ', '\t']);
	if line.len() - t.len() > 3 {
		return false;
	}
	let hashes = t.bytes().take_while(|&b| b == b'#').count();
	(1..=6).contains(&hashes) && t[hashes..].starts_with([' ', '\t'])
}

/// Strips a leading list marker (`- `, `* `, `+ `, `1. `, `1) `).
fn strip_list_marker(line: &str) -> &str {
	let t = line.trim_start_matches([' ', '\t']);
	for m in ["- ", "* ", "+ ", "-\t", "*\t", "+\t"] {
		if let Some(rest) = t.strip_prefix(m) {
			return rest.trim_start_matches([' ', '\t']);
		}
	}
	let digits = t.bytes().take_while(u8::is_ascii_digit).count();
	if digits > 0 {
		let rest = &t[digits..];
		if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
			return r.trim_start_matches([' ', '\t']);
		}
	}
	line
}

fn is_rule(line: &str) -> bool {
	let t: String = line.chars().filter(|c| !c.is_whitespace()).collect();
	t.len() >= 3
		&& (t.chars().all(|c| c == '-')
			|| t.chars().all(|c| c == '*')
			|| t.chars().all(|c| c == '_'))
}

/// Inline Markdown removed: images dropped, links to their text, tags
/// dropped, emphasis and code marks removed.
fn strip_inline(line: &str) -> String {
	let c: Vec<char> = line.chars().collect();
	let mut out = String::with_capacity(line.len());
	let mut i = 0;
	let find = |from: usize, ch: char| c[from..].iter().position(|&x| x == ch).map(|p| p + from);
	while i < c.len() {
		let ch = c[i];
		// ![alt](url) → nothing; [text](url) → text
		if (ch == '!' && c.get(i + 1) == Some(&'[')) || ch == '[' {
			let open = if ch == '!' { i + 1 } else { i };
			if let Some(close) = find(open + 1, ']')
				&& c.get(close + 1) == Some(&'(')
				&& let Some(end) = find(close + 2, ')')
			{
				if ch == '[' {
					out.extend(&c[open + 1..close]);
				}
				i = end + 1;
				continue;
			}
		}
		if ch == '<'
			&& let Some(end) = find(i + 1, '>')
			&& end > i + 1
		{
			i = end + 1;
			continue;
		}
		if matches!(ch, '*' | '_' | '~' | '`') {
			// Drop runs of emphasis/code marks.
			while i < c.len() && c[i] == ch {
				i += 1;
			}
			continue;
		}
		out.push(ch);
		i += 1;
	}
	out
}

/// Markdown reduced to readable plain text (for excerpts, not rendering).
/// Headings are left out when there is other text.
pub fn markdown_to_plain(md: &str) -> String {
	let capped = match md.char_indices().nth(MD_MAX_INPUT) {
		Some((i, _)) => &md[..i],
		None => md,
	};
	let has_body = capped
		.lines()
		.filter(|l| !is_heading(l))
		.any(|l| l.chars().any(|c| !c.is_whitespace() && c != '#'));
	let mut out: Vec<String> = Vec::new();
	for line in capped.lines() {
		if line.trim_start().starts_with("```") {
			continue;
		}
		if is_heading(line) {
			if has_body {
				continue;
			}
			out.push(strip_inline(line.trim_start().trim_start_matches('#').trim_start()));
			continue;
		}
		if is_rule(line) {
			continue;
		}
		let mut l = line.trim_start_matches([' ', '\t']);
		if let Some(r) = l.strip_prefix('>') {
			l = r.strip_prefix(' ').unwrap_or(r);
		}
		out.push(strip_inline(strip_list_marker(l)));
	}
	out.join("\n")
}

fn leaflet_pages(value: &Value) -> &[Value] {
	if let Some(p) = value.get("pages").and_then(Value::as_array) {
		return p;
	}
	value
		.get("content")
		.and_then(|c| c.get("pages"))
		.and_then(Value::as_array)
		.map_or(&[], Vec::as_slice)
}

/// Text of a Leaflet document: the plaintext of its page blocks in order.
/// Headers are used only when there is nothing else.
pub fn leaflet_text(value: &Value) -> String {
	let mut out: Vec<String> = Vec::new();
	let mut headers: Vec<String> = Vec::new();
	let mut out_len = 0;
	let mut header_len = 0;
	fn list_items(items: Option<&Value>, depth: usize, out: &mut Vec<String>, out_len: &mut usize) {
		let Some(items) = items.and_then(Value::as_array) else { return };
		if depth > 8 {
			return;
		}
		for it in items {
			if *out_len >= LEAFLET_MAX_TEXT {
				return;
			}
			if let Some(t) = text_of(it.get("content").and_then(|c| c.get("plaintext"))) {
				*out_len += t.len();
				out.push(t);
			}
			list_items(it.get("children"), depth + 1, out, out_len);
		}
	}
	'pages: for page in leaflet_pages(value) {
		let Some(blocks) = page.get("blocks").and_then(Value::as_array) else { continue };
		for b in blocks {
			if out_len >= LEAFLET_MAX_TEXT {
				break 'pages;
			}
			let Some(block) = b.get("block").filter(|x| x.is_object()) else { continue };
			match text_of(block.get("plaintext")) {
				Some(t)
					if block.get("$type").and_then(Value::as_str)
						== Some("pub.leaflet.blocks.header") =>
				{
					if header_len < LEAFLET_MAX_TEXT {
						header_len += t.len();
						headers.push(t);
					}
				}
				Some(t) => {
					out_len += t.len();
					out.push(t);
				}
				None => list_items(block.get("children"), 0, &mut out, &mut out_len),
			}
		}
	}
	if out.is_empty() { headers.join("\n") } else { out.join("\n") }
}

/// Cover of a Leaflet document: `coverImage`, else the first image block.
pub fn leaflet_image(value: &Value) -> Option<Value> {
	if let Some(c) = value.get("coverImage")
		&& blob_cid(c).is_some()
	{
		return Some(c.clone());
	}
	for page in leaflet_pages(value) {
		for b in page.get("blocks").and_then(Value::as_array).map_or(&[][..], Vec::as_slice) {
			if let Some(block) = b.get("block")
				&& block.get("$type").and_then(Value::as_str) == Some("pub.leaflet.blocks.image")
				&& let Some(img) = block.get("image")
				&& blob_cid(img).is_some()
			{
				return Some(img.clone());
			}
		}
	}
	None
}

fn is_cid(s: &str) -> bool {
	let b = s.as_bytes();
	b.len() >= 9
		&& b[0] == b'b'
		&& b[1..].iter().all(|c| c.is_ascii_lowercase() || (b'2'..=b'7').contains(c))
}

/// CID of an image blob ref (`{ref: {$link}}` or the legacy `{cid}`).
pub fn blob_cid(blob: &Value) -> Option<String> {
	let o = blob.as_object()?;
	if let Some(m) = o.get("mimeType").and_then(Value::as_str)
		&& !m.starts_with("image/")
	{
		return None;
	}
	let cid = match o.get("ref") {
		Some(r) if r.is_object() => r.get("$link")?.as_str()?,
		_ => o.get("cid")?.as_str()?,
	};
	is_cid(cid).then(|| cid.to_string())
}

/// Whether a DID is safe to put in a URL path.
pub fn is_url_safe_did(did: &str) -> bool {
	crate::core::lexicon::is_did(did) && !did.ends_with('%') && !did.contains('/')
}

/// Thumbnail URL of an image blob in `did`'s repo via Bluesky's image CDN.
pub fn blob_thumb_url(did: &str, blob: &Value) -> Option<String> {
	let cid = blob_cid(blob)?;
	is_url_safe_did(did)
		.then(|| format!("https://cdn.bsky.app/img/feed_thumbnail/plain/{did}/{cid}@jpeg"))
}

/// Host (with non-default port) of an http(s) URL, for showing where a link goes.
pub fn host_of(url: &str) -> Option<String> {
	if url != url.trim() || url.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
		return None;
	}
	let u = url::Url::parse(url).ok()?;
	if !matches!(u.scheme(), "https" | "http") || !u.username().is_empty() || u.password().is_some()
	{
		return None;
	}
	let host = u.host_str()?;
	let host = host.strip_prefix("www.").unwrap_or(host);
	Some(match u.port() {
		Some(p) => format!("{host}:{p}"),
		None => host.to_string(),
	})
}

/// URL of an http(s) link, else `None` (never `javascript:` or userinfo).
pub fn safe_http_url(v: Option<&Value>) -> Option<String> {
	let s = v?.as_str()?;
	host_of(s).map(|_| s.to_string())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GuessedCard {
	pub title: Option<String>,
	pub text: Option<String>,
	pub image: Option<Value>,
	pub url: Option<String>,
}

const TITLE_KEYS: [&str; 4] = ["title", "name", "subject", "displayName"];
const TEXT_KEYS: [&str; 6] = ["text", "description", "summary", "content", "body", "textContent"];
const IMAGE_KEYS: [&str; 10] = [
	"image",
	"images",
	"thumb",
	"thumbnail",
	"cover",
	"coverImage",
	"banner",
	"media",
	"embed",
	"avatar",
];

fn find_image(v: &Value, depth: usize) -> Option<Value> {
	if depth > 3 {
		return None;
	}
	if blob_cid(v).is_some() {
		return Some(v.clone());
	}
	match v {
		Value::Array(a) => a.iter().take(8).find_map(|x| find_image(x, depth + 1)),
		Value::Object(o) => IMAGE_KEYS
			.iter()
			.chain(["content"].iter())
			.find_map(|k| o.get(*k).and_then(|x| find_image(x, depth + 1))),
		_ => None,
	}
}

/// Best-effort card for a record of an unknown collection.
pub fn guess_card(value: &Value) -> GuessedCard {
	if !value.is_object() {
		return GuessedCard::default();
	}
	let title = TITLE_KEYS.iter().find_map(|k| text_of(value.get(*k)));
	let text =
		TEXT_KEYS.iter().filter_map(|k| text_of(value.get(*k))).find(|t| Some(t) != title.as_ref());
	let url = ["url", "uri", "link", "href"].iter().find_map(|k| safe_http_url(value.get(*k)));
	GuessedCard { title, text, image: find_image(value, 0), url }
}

/// Pretty JSON for the details view, capped.
pub fn record_json(value: &Value, max: usize) -> String {
	let s = serde_json::to_string_pretty(value).unwrap_or_default();
	match s.char_indices().nth(max) {
		Some((i, _)) => format!("{}\n…", &s[..i]),
		None => s,
	}
}

/// Excerpt text of a `site.standard.document`.
pub fn standard_text(value: &Value) -> String {
	text_of(value.get("description"))
		.or_else(|| text_of(value.get("textContent")))
		.unwrap_or_else(|| leaflet_text(value))
}

/// URL of a standard.site document: its publication's `url` + its `path`,
/// only if the result stays on the publication's host.
pub fn standard_doc_url(publication_url: Option<&Value>, path: Option<&Value>) -> Option<String> {
	let base = safe_http_url(publication_url)?;
	let path = path?.as_str()?;
	if path.chars().any(|c| c.is_whitespace() || c == '\\') {
		return None;
	}
	let url = format!(
		"{}{}{}",
		base.trim_end_matches('/'),
		if path.starts_with('/') { "" } else { "/" },
		path
	);
	let (a, b) = (url::Url::parse(&url).ok()?, url::Url::parse(&base).ok()?);
	(a.host_str() == b.host_str() && a.port() == b.port()).then_some(url)
}

/// Semble's page for a saved link (`network.cosmik.card` of type URL).
pub fn semble_card_url(value: &Value) -> Option<String> {
	let url = safe_http_url(value.get("content").and_then(|c| c.get("url")))?;
	Some(format!("https://semble.so/url?id={}", js_encode(&url)))
}

/// Link of a NeoDB mark or review: `fediverseUri`, else `subject.uri`; https only.
pub fn neodb_url(value: &Value) -> Option<String> {
	let https = |v: Option<&Value>| safe_http_url(v).filter(|u| u.starts_with("https://"));
	https(value.get("fediverseUri"))
		.or_else(|| https(value.get("subject").and_then(|s| s.get("uri"))))
}

/// Work title, category, status, rating (value, max).
pub type NeodbMeta = (Option<String>, Option<String>, Option<String>, Option<(i64, i64)>);

/// NeoDB display fields: work title, category, status and a well-formed rating.
pub fn neodb_meta(value: &Value) -> NeodbMeta {
	let subject = value.get("subject");
	let ok = |n: Option<i64>| n.filter(|n| (1..=100).contains(n));
	let rating = match (
		ok(get_field(value, "rating.value").and_then(Value::as_i64)),
		ok(get_field(value, "rating.max").and_then(Value::as_i64)),
	) {
		(Some(v), Some(m)) if v <= m => Some((v, m)),
		_ => None,
	};
	(
		text_of(subject.and_then(|s| s.get("title"))),
		text_of(subject.and_then(|s| s.get("category"))),
		text_of(value.get("status")),
		rating,
	)
}

/// `encodeURIComponent`.
pub fn js_encode(s: &str) -> String {
	let mut out = String::with_capacity(s.len());
	for b in s.bytes() {
		if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
			out.push(b as char);
		} else {
			out.push_str(&format!("%{b:02X}"));
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	#[test]
	fn excerpts() {
		assert_eq!(excerpt("  a \n b  ", 280), "a b");
		let long = "word ".repeat(100);
		let e = excerpt(&long, 20);
		assert!(e.ends_with('…') && e.chars().count() <= 21, "{e}");
	}

	#[test]
	fn markdown() {
		let md = "# Title\n\nSome **bold** and [a link](https://x.y) ![img](i.png)\n- item\n> quote\n---\n```\ncode\n```";
		assert_eq!(markdown_to_plain(md), "\nSome bold and a link \nitem\nquote\ncode");
		assert_eq!(markdown_to_plain("# Only heading"), "Only heading");
	}

	#[test]
	fn blobs() {
		let b = json!({"$type": "blob", "ref": {"$link": "bafkreiabcdefghij"}, "mimeType": "image/png"});
		assert_eq!(blob_cid(&b).as_deref(), Some("bafkreiabcdefghij"));
		assert_eq!(
			blob_thumb_url("did:plc:abc", &b).as_deref(),
			Some(
				"https://cdn.bsky.app/img/feed_thumbnail/plain/did:plc:abc/bafkreiabcdefghij@jpeg"
			)
		);
		let video = json!({"ref": {"$link": "bafkreiabcdefghij"}, "mimeType": "video/mp4"});
		assert_eq!(blob_cid(&video), None);
	}

	#[test]
	fn urls() {
		assert_eq!(host_of("https://www.example.com/x").as_deref(), Some("example.com"));
		assert_eq!(host_of("javascript:alert(1)"), None);
		assert_eq!(host_of("https://u:p@example.com/"), None);
		assert_eq!(
			standard_doc_url(Some(&json!("https://blog.example")), Some(&json!("/p/1"))).as_deref(),
			Some("https://blog.example/p/1")
		);
		assert_eq!(
			standard_doc_url(Some(&json!("https://blog.example")), Some(&json!("/a b"))),
			None
		);
	}

	#[test]
	fn leaflet() {
		let v = json!({"pages": [{"blocks": [
			{"block": {"$type": "pub.leaflet.blocks.header", "plaintext": "Head"}},
			{"block": {"$type": "pub.leaflet.blocks.text", "plaintext": "Body"}},
			{"block": {"$type": "pub.leaflet.blocks.unorderedList", "children": [{"content": {"plaintext": "li"}}]}}
		]}]});
		assert_eq!(leaflet_text(&v), "Body\nli");
	}

	#[test]
	fn guesses() {
		let g = guess_card(&json!({"name": "N", "description": "D", "url": "https://x.example/"}));
		assert_eq!(g.title.as_deref(), Some("N"));
		assert_eq!(g.text.as_deref(), Some("D"));
		assert_eq!(g.url.as_deref(), Some("https://x.example/"));
	}
}
