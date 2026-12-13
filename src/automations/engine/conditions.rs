//! Condition assertions, a port of atpage-app's `engine/conditions.ts`.
//!
//! `field` is a dot path into the run context; `value` is templated. Text
//! comparisons ignore case unless `caseSensitive`. `contains` on an array
//! checks its elements; `gt`/`lt`… compare numbers when both sides are
//! numeric, otherwise text. `exists` means neither missing, null nor empty.

use serde_json::Value;

use super::regex::{MAX_REGEX_INPUT, compile_linear_regex};
use super::template::{RenderOptions, TemplateContext, TemplateError, as_text, lookup, render_text};
use super::types::Assertion;

pub const OPERATORS: [&str; 14] = [
	"eq",
	"neq",
	"contains",
	"notContains",
	"startsWith",
	"endsWith",
	"matches",
	"gt",
	"gte",
	"lt",
	"lte",
	"exists",
	"notExists",
	"in",
];

fn num(v: Option<&Value>) -> Option<f64> {
	match v? {
		Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
		Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
		_ => None,
	}
}

fn is_empty(v: &Option<Value>) -> bool {
	matches!(v, None | Some(Value::Null)) || matches!(v, Some(Value::String(s)) if s.is_empty())
}

pub fn evaluate_assertion(a: &Assertion, ctx: &TemplateContext) -> Result<bool, TemplateError> {
	let actual = lookup(ctx, &a.field);
	let op = a.operator.as_deref().unwrap_or("eq");
	match op {
		"exists" => return Ok(!is_empty(&actual)),
		"notExists" => return Ok(is_empty(&actual)),
		_ => {}
	}
	let expected = render_text(a.value.as_deref().unwrap_or(""), ctx, RenderOptions::default())?;
	let case = a.case_sensitive.unwrap_or(false);
	let fold = |s: &str| if case { s.to_string() } else { s.to_lowercase() };
	let text = fold(&as_text(actual.as_ref()));
	let want = fold(&expected);

	Ok(match op {
		"eq" => text == want,
		"neq" => text != want,
		"contains" | "notContains" => {
			let has = match &actual {
				Some(Value::Array(items)) => items.iter().any(|x| fold(&as_text(Some(x))) == want),
				_ => text.contains(&want),
			};
			if op == "contains" { has } else { !has }
		}
		"startsWith" => text.starts_with(&want),
		"endsWith" => text.ends_with(&want),
		"matches" => match compile_linear_regex(&expected, case) {
			Some(re) => {
				let input: String = as_text(actual.as_ref()).chars().take(MAX_REGEX_INPUT).collect();
				re.test(&input)
			}
			None => false,
		},
		"in" => want.split(',').map(str::trim).filter(|s| !s.is_empty()).any(|s| s == text),
		"gt" | "gte" | "lt" | "lte" => {
			if matches!(actual, None | Some(Value::Null)) {
				return Ok(false);
			}
			let cmp = match (num(actual.as_ref()), num(Some(&Value::String(expected.clone())))) {
				(Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
				_ => as_text(actual.as_ref()).as_str().cmp(expected.as_str()),
			};
			use std::cmp::Ordering::*;
			match op {
				"gt" => cmp == Greater,
				"gte" => cmp != Less,
				"lt" => cmp == Less,
				_ => cmp != Greater,
			}
		}
		// Unknown operators never hold (the validator refuses them anyway).
		_ => false,
	})
}

pub fn evaluate_all(assertions: &[Assertion], match_: Option<&str>, ctx: &TemplateContext) -> Result<bool, TemplateError> {
	if match_ == Some("any") {
		for a in assertions {
			if evaluate_assertion(a, ctx)? {
				return Ok(true);
			}
		}
		Ok(false)
	} else {
		for a in assertions {
			if !evaluate_assertion(a, ctx)? {
				return Ok(false);
			}
		}
		Ok(true)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	fn a(field: &str, op: &str, value: &str) -> Assertion {
		Assertion { field: field.into(), operator: Some(op.into()), value: Some(value.into()), case_sensitive: None }
	}

	#[test]
	fn operators() {
		let c = TemplateContext {
			self_did: "did:plc:me".into(),
			event: Some(json!({"text": "Hello #TIL", "n": 5, "tags": ["a", "B"], "empty": ""})),
			..Default::default()
		};
		let t = |x: Assertion| evaluate_assertion(&x, &c).unwrap();
		assert!(t(a("event.text", "contains", "#til")));
		assert!(t(a("event.tags", "contains", "b")));
		assert!(!t(a("event.tags", "contains", "x")));
		assert!(t(a("event.n", "gt", "4")));
		assert!(t(a("event.n", "lte", "5")));
		assert!(!t(a("event.missing", "lt", "5")));
		assert!(t(a("event.text", "matches", "#til\\b")));
		assert!(t(a("event.n", "in", "1, 5")));
		assert!(t(a("event.empty", "notExists", "")));
		assert!(t(a("self", "startsWith", "did:")));
		assert!(t(a("event.text", "eq", "hello #til")));
		let any = [a("event.n", "eq", "1"), a("event.n", "eq", "5")];
		assert!(evaluate_all(&any, Some("any"), &c).unwrap());
		assert!(!evaluate_all(&any, None, &c).unwrap());
	}
}
