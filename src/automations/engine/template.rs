//! `{{placeholder}}` templating.
//!
//! A placeholder is a dot path into the run context: `event.record.text`,
//! `steps.parent.value.text`, `vars.tag`, a loop variable, `self`, `now`,
//! `today`, `automation.uri`. Numeric segments index arrays, `length` gives a
//! length. `{{secret:NAME}}` reads a device secret where the caller allows it.
//!
//! - In text, a placeholder becomes the value as text (objects as JSON).
//! - In a JSON value, a string that is exactly one placeholder keeps the type.
//! - In a JSON template string, placeholders inside string literals are
//!   escaped text, outside them JSON values.
//! - In a URL, values are percent-encoded; a URL that is one placeholder must
//!   itself resolve to an https URL.

use std::fmt;

use serde_json::{Map, Value};

use crate::feed::text::js_encode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError(pub String);

impl fmt::Display for TemplateError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

fn err<T>(m: impl Into<String>) -> Result<T, TemplateError> {
	Err(TemplateError(m.into()))
}

/// Looks up a device secret for `(name, host)`: `Ok(None)` when not set.
pub type SecretFn<'a> = &'a dyn Fn(&str, Option<&str>) -> Result<Option<String>, TemplateError>;

#[derive(Clone, Default)]
pub struct TemplateContext<'a> {
	pub self_did: String,
	/// ISO time of the run.
	pub now: String,
	/// `YYYY-MM-DD` in the automation's time zone.
	pub today: Option<String>,
	pub event: Option<Value>,
	pub automation: Option<Value>,
	pub steps: Map<String, Value>,
	pub vars: Map<String, Value>,
	/// Loop variables in scope.
	pub locals: Map<String, Value>,
	pub secret: Option<SecretFn<'a>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOptions<'s> {
	/// Whether `{{secret:NAME}}` may be used here.
	pub secrets: bool,
	/// Literal target host (for per-host secret authorization).
	pub secret_host: Option<&'s str>,
}

/// Roots a placeholder path may start with (besides loop variables).
pub const ROOTS: [&str; 7] = ["self", "now", "today", "event", "automation", "steps", "vars"];

/// One `{{…}}` match: byte range and the trimmed inside.
struct Found<'s> {
	start: usize,
	end: usize,
	inner: &'s str,
}

/// The matches of `\{\{\s*([^{}]+?)\s*\}\}`, left to right.
fn scan(s: &str) -> Vec<Found<'_>> {
	let b = s.as_bytes();
	let mut out = Vec::new();
	let mut i = 0;
	while i + 1 < b.len() {
		if b[i] == b'{' && b[i + 1] == b'{' {
			let from = i + 2;
			let mut k = from;
			while k < b.len() && b[k] != b'{' && b[k] != b'}' {
				k += 1;
			}
			if k > from && k + 1 < b.len() && b[k] == b'}' && b[k + 1] == b'}' {
				let raw = &s[from..k];
				let trimmed = raw.trim();
				out.push(Found {
					start: i,
					end: k + 2,
					inner: if trimmed.is_empty() { raw } else { trimmed },
				});
				i = k + 2;
				continue;
			}
		}
		i += 1;
	}
	out
}

/// The placeholders of a string, as written (trimmed).
pub fn placeholders(s: &str) -> Vec<String> {
	scan(s).into_iter().map(|f| f.inner.to_string()).collect()
}

/// The placeholder when the whole string is exactly one.
fn only_placeholder(s: &str) -> Option<&str> {
	let f = scan(s);
	match f.as_slice() {
		[one] if one.start == 0 && one.end == s.len() => Some(one.inner),
		_ => None,
	}
}

fn replace(
	s: &str,
	mut f: impl FnMut(&str) -> Result<String, TemplateError>,
) -> Result<String, TemplateError> {
	let mut out = String::with_capacity(s.len());
	let mut last = 0;
	for m in scan(s) {
		out.push_str(&s[last..m.start]);
		out.push_str(&f(m.inner)?);
		last = m.end;
	}
	out.push_str(&s[last..]);
	Ok(out)
}

/// Every string inside a JSON value (keys excluded).
pub fn strings_of(v: &Value) -> Vec<&str> {
	let mut out = Vec::new();
	fn go<'v>(v: &'v Value, out: &mut Vec<&'v str>) {
		match v {
			Value::String(s) => out.push(s),
			Value::Array(a) => a.iter().for_each(|x| go(x, out)),
			Value::Object(o) => o.values().for_each(|x| go(x, out)),
			_ => {}
		}
	}
	go(v, &mut out);
	out
}

/// Every string inside a JSON value, object keys included.
pub fn strings_and_keys_of(v: &Value) -> Vec<&str> {
	let mut out = Vec::new();
	fn go<'v>(v: &'v Value, out: &mut Vec<&'v str>) {
		match v {
			Value::String(s) => out.push(s),
			Value::Array(a) => a.iter().for_each(|x| go(x, out)),
			Value::Object(o) => o.iter().for_each(|(k, x)| {
				out.push(k);
				go(x, out)
			}),
			_ => {}
		}
	}
	go(v, &mut out);
	out
}

/// `NAME` of `secret:NAME` (1–64 of `[A-Za-z0-9_-]`).
pub fn secret_name(placeholder: &str) -> Option<&str> {
	let n = placeholder.strip_prefix("secret:")?;
	(!n.is_empty()
		&& n.len() <= 64
		&& n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))
	.then_some(n)
}

/// Follows `keys` from `start` (`length` of an array or string, numeric array indices).
fn walk(start: &Value, keys: &[&str]) -> Option<Value> {
	let mut cur = start;
	for (i, key) in keys.iter().enumerate() {
		if *key == "length" {
			let n = match cur {
				Value::Array(a) => Some(a.len()),
				Value::String(s) => Some(s.encode_utf16().count()),
				_ => None,
			};
			if let Some(n) = n {
				// A number has no further fields.
				return (i + 1 == keys.len()).then(|| Value::from(n));
			}
		}
		cur = match cur {
			Value::Array(a) if !key.is_empty() && key.bytes().all(|c| c.is_ascii_digit()) => {
				a.get(key.parse::<usize>().ok()?)?
			}
			Value::Object(o) => o.get(*key)?,
			_ => return None,
		};
	}
	Some(cur.clone())
}

fn walk_map(map: &Map<String, Value>, keys: &[&str]) -> Option<Value> {
	match keys.split_first() {
		None => Some(Value::Object(map.clone())),
		Some((first, rest)) => walk(map.get(*first)?, rest),
	}
}

/// The value at a dot path, or `None` (JavaScript's `undefined`).
pub fn lookup(ctx: &TemplateContext, path: &str) -> Option<Value> {
	let parts: Vec<&str> = path.split('.').collect();
	let (root, rest) = parts.split_first()?;
	match *root {
		"self" => walk(&Value::String(ctx.self_did.clone()), rest),
		"now" => walk(&Value::String(ctx.now.clone()), rest),
		"today" => walk(&Value::String(ctx.today.clone()?), rest),
		"event" => walk(ctx.event.as_ref()?, rest),
		"automation" => walk(ctx.automation.as_ref()?, rest),
		"steps" => walk_map(&ctx.steps, rest),
		"vars" => walk_map(&ctx.vars, rest),
		_ => walk(ctx.locals.get(*root)?, rest),
	}
}

fn resolve(
	ctx: &TemplateContext,
	placeholder: &str,
	opts: RenderOptions,
) -> Result<Option<Value>, TemplateError> {
	if let Some(name) = secret_name(placeholder) {
		if !opts.secrets {
			return err(format!("secrets are not allowed here ({{{{secret:{name}}}}})"));
		}
		let got = match ctx.secret {
			Some(f) => f(name, opts.secret_host)?,
			None => None,
		};
		return match got {
			Some(v) => Ok(Some(Value::String(v))),
			None => err(format!("secret {name} is not set on this device")),
		};
	}
	if placeholder.starts_with("secret:") {
		return err(format!("bad secret name in {{{{{placeholder}}}}}"));
	}
	Ok(lookup(ctx, placeholder))
}

/// A number as JavaScript's `String(n)` writes it (for the usual range).
pub fn js_number(n: &serde_json::Number) -> String {
	if n.is_i64() || n.is_u64() {
		return n.to_string();
	}
	let f = n.as_f64().unwrap_or(0.0);
	if f.fract() == 0.0 && f.abs() < 1e21 { format!("{}", f as i128) } else { format!("{f}") }
}

/// A value as text.
pub fn as_text(v: Option<&Value>) -> String {
	match v {
		None | Some(Value::Null) => String::new(),
		Some(Value::String(s)) => s.clone(),
		Some(Value::Number(n)) => js_number(n),
		Some(Value::Bool(b)) => b.to_string(),
		Some(other) => other.to_string(),
	}
}

/// Renders a text template.
pub fn render_text(
	template: &str,
	ctx: &TemplateContext,
	opts: RenderOptions,
) -> Result<String, TemplateError> {
	replace(template, |p| Ok(as_text(resolve(ctx, p, opts)?.as_ref())))
}

/// Renders a URL template: the result must be an https URL.
pub fn render_url(
	template: &str,
	ctx: &TemplateContext,
	opts: RenderOptions,
) -> Result<String, TemplateError> {
	let url = match only_placeholder(template.trim()) {
		Some(p) => as_text(resolve(ctx, p, opts)?.as_ref()),
		None => replace(template, |p| Ok(js_encode(&as_text(resolve(ctx, p, opts)?.as_ref()))))?,
	};
	// The template, not the result: the result may carry a secret.
	if !is_https_url(&url) {
		let shown: String = template.chars().take(200).collect();
		return err(format!("not an https URL: {shown}"));
	}
	Ok(url)
}

pub fn is_https_url(s: &str) -> bool {
	url::Url::parse(s).is_ok_and(|u| {
		u.scheme() == "https"
			&& u.host_str().is_some_and(|h| !h.is_empty())
			&& u.username().is_empty()
			&& u.password().is_none()
	})
}

/// `host[:port]` of an https URL, as JavaScript's `URL.host`.
pub fn url_host(s: &str) -> Option<String> {
	let u = url::Url::parse(s).ok()?;
	let h = u.host_str()?;
	Some(match u.port() {
		Some(p) => format!("{h}:{p}"),
		None => h.to_string(),
	})
}

/// A bare https origin on the default port: `https://host` (an optional `/`).
pub fn is_https_origin(s: &str) -> bool {
	if s.contains('?') || s.contains('#') {
		return false;
	}
	url::Url::parse(s).is_ok_and(|u| {
		u.scheme() == "https"
			&& u.host_str().is_some_and(|h| !h.is_empty())
			&& u.port().is_none()
			&& u.username().is_empty()
			&& u.password().is_none()
			&& u.path() == "/"
			&& u.query().is_none()
			&& u.fragment().is_none()
	})
}

/// The literal https host a URL template starts with (`https://host/…{{x}}`).
pub fn literal_origin(template: &str) -> Option<String> {
	let Some(i) = template.find("{{") else {
		return if is_https_url(template) { url_host(template) } else { None };
	};
	let rest = template[..i].strip_prefix("https://")?;
	let end = rest.find(['/', '?', '#'])?;
	let host = &rest[..end];
	(!host.is_empty() && !host.contains(['{', '}', '@'])).then(|| host.to_string())
}

/// Renders a JSON value: strings are templated; a lone placeholder keeps the value's type.
pub fn render_value(
	v: &Value,
	ctx: &TemplateContext,
	opts: RenderOptions,
) -> Result<Value, TemplateError> {
	Ok(match v {
		Value::String(s) => match only_placeholder(s) {
			Some(p) => resolve(ctx, p, opts)?.unwrap_or(Value::Null),
			None => Value::String(render_text(s, ctx, opts)?),
		},
		Value::Array(a) => {
			Value::Array(a.iter().map(|x| render_value(x, ctx, opts)).collect::<Result<_, _>>()?)
		}
		Value::Object(o) => {
			let mut out = Map::new();
			for (k, x) in o {
				out.insert(k.clone(), render_value(x, ctx, opts)?);
			}
			Value::Object(out)
		}
		other => other.clone(),
	})
}

/// Renders a JSON template string (a webhook body) and parses it.
pub fn render_json(
	template: &str,
	ctx: &TemplateContext,
	opts: RenderOptions,
) -> Result<Value, TemplateError> {
	let mut out = String::with_capacity(template.len());
	let mut in_string = false;
	let mut i = 0;
	while i < template.len() {
		let rest = &template[i..];
		if let Some(inner) = rest.strip_prefix("{{") {
			let Some(end) = inner.find("}}") else { return err("unclosed {{ in JSON template") };
			let value = resolve(ctx, inner[..end].trim(), opts)?;
			if in_string {
				let quoted = Value::String(as_text(value.as_ref())).to_string();
				out.push_str(&quoted[1..quoted.len() - 1]);
			} else {
				out.push_str(&value.unwrap_or(Value::Null).to_string());
			}
			i += end + 4;
			continue;
		}
		let mut chars = rest.chars();
		let c = chars.next().unwrap_or_default();
		if c == '\\' && in_string {
			out.push(c);
			let mut n = c.len_utf8();
			if let Some(d) = chars.next() {
				out.push(d);
				n += d.len_utf8();
			}
			i += n;
			continue;
		}
		if c == '"' {
			in_string = !in_string;
		}
		out.push(c);
		i += c.len_utf8();
	}
	serde_json::from_str(&out).or_else(|_| err("the JSON template does not produce valid JSON"))
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	fn ctx<'a>() -> TemplateContext<'a> {
		let mut steps = Map::new();
		steps.insert("p".into(), json!({"value": {"text": "hi", "n": 3, "list": [1, 2]}}));
		TemplateContext {
			self_did: "did:plc:me".into(),
			now: "2026-12-01T00:00:00.000Z".into(),
			today: Some("2026-12-01".into()),
			event: Some(json!({"uri": "at://x", "record": {"text": "a b"}})),
			steps,
			..Default::default()
		}
	}

	#[test]
	fn scanning() {
		assert_eq!(placeholders("a {{ x.y }} b {{z}}"), vec!["x.y", "z"]);
		assert_eq!(placeholders("{{{x}}"), vec!["x"]);
		assert!(placeholders("{{a}b}}").is_empty());
		assert_eq!(secret_name("secret:K_1"), Some("K_1"));
		assert_eq!(secret_name("secret:"), None);
	}

	#[test]
	fn rendering() {
		let c = ctx();
		let o = RenderOptions::default();
		assert_eq!(
			render_text("{{self}} {{steps.p.value.text}} {{steps.p.value.list.length}}", &c, o)
				.unwrap(),
			"did:plc:me hi 2"
		);
		assert_eq!(render_text("{{missing}}|{{steps.p.value.list}}", &c, o).unwrap(), "|[1,2]");
		assert_eq!(
			render_value(&json!({"n": "{{steps.p.value.n}}", "t": "x{{today}}"}), &c, o).unwrap(),
			json!({"n": 3, "t": "x2026-12-01"})
		);
		assert_eq!(
			render_url("https://h.example/{{event.record.text}}", &c, o).unwrap(),
			"https://h.example/a%20b"
		);
		assert!(render_url("{{event.uri}}", &c, o).is_err());
		assert!(render_text("{{secret:K}}", &c, o).is_err());
		assert_eq!(
			render_json(
				r#"{"a": "say {{event.record.text}} \"q\"", "n": {{steps.p.value.n}}}"#,
				&c,
				o
			)
			.unwrap(),
			json!({"a": "say a b \"q\"", "n": 3})
		);
	}

	#[test]
	fn origins() {
		assert_eq!(literal_origin("https://a.example/x/{{y}}").as_deref(), Some("a.example"));
		assert_eq!(literal_origin("https://a.example{{y}}"), None);
		assert_eq!(literal_origin("https://a.example:8443/x").as_deref(), Some("a.example:8443"));
		assert!(is_https_origin("https://h.example"));
		assert!(!is_https_origin("https://h.example/x"));
	}
}
