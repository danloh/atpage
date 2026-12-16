//! Manual order keys for page entries:
//! fractional indexes over `[0-9A-Za-z]`, compared byte-wise as core does,
//! stored as `pageReview.position`. Generated keys never end in `0`, so there
//! is always room between two of them.

const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// Lexicon limit.
pub const MAX_POSITION: usize = 64;

fn valid_key(s: &str) -> bool {
	!s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn digit(c: u8) -> usize {
	DIGITS.iter().position(|d| *d == c).unwrap_or(0)
}

fn check(k: Option<&str>) -> Result<(), String> {
	match k {
		Some(k) if !valid_key(k) => Err("position has characters outside [0-9A-Za-z]".into()),
		_ => Ok(()),
	}
}

/// Midpoint key strictly between `a` and `b` (`None` = no bound).
fn midpoint(a: Option<&str>, b: Option<&str>) -> Result<String, String> {
	check(a)?;
	check(b)?;
	if let (Some(a), Some(b)) = (a, b)
		&& a >= b
	{
		return Err(format!("no key between {a} and {b}"));
	}
	let a = a.map(str::as_bytes);
	let mut upper = b.map(str::as_bytes);
	let mut out = Vec::new();
	for i in 0..MAX_POSITION {
		if let Some(u) = upper
			&& i >= u.len()
		{
			return Err("no key between the bounds".into());
		}
		let da = a.and_then(|a| a.get(i)).map_or(0, |c| digit(*c));
		let db = upper.map_or(DIGITS.len(), |u| digit(u[i]));
		if da == db {
			out.push(DIGITS[da]);
			continue;
		}
		let mid = (da + db) / 2;
		if mid > da {
			out.push(DIGITS[mid]);
			return Ok(String::from_utf8(out).unwrap_or_default());
		}
		out.push(DIGITS[da]);
		upper = None;
	}
	Err("no room for a position within 64 characters".into())
}

/// A key strictly between `a` and `b` (`None` = no bound). Unbounded appends
/// and prepends step by one digit, so long runs of moves stay short.
pub fn key_between(a: Option<&str>, b: Option<&str>) -> Result<String, String> {
	match (a, b) {
		(None, None) => midpoint(None, None),
		(Some(a), None) => {
			check(Some(a))?;
			let a = a.as_bytes();
			let mut out = Vec::new();
			for i in 0..MAX_POSITION {
				let da = a.get(i).map_or(0, |c| digit(*c));
				if da < DIGITS.len() - 1 {
					out.push(DIGITS[da + 1]);
					return Ok(String::from_utf8(out).unwrap_or_default());
				}
				out.push(DIGITS[da]);
			}
			Err("no room for a position within 64 characters".into())
		}
		(None, Some(b)) => {
			check(Some(b))?;
			let b = b.as_bytes();
			let mut out = Vec::new();
			for i in 0..MAX_POSITION {
				if i >= b.len() {
					return Err("no key before the bound".into());
				}
				let db = digit(b[i]);
				if db > 1 {
					out.push(DIGITS[db - 1]);
					return Ok(String::from_utf8(out).unwrap_or_default());
				}
				out.push(b'0');
				if db == 1 {
					if i + 1 >= MAX_POSITION {
						break;
					}
					out.push(DIGITS[DIGITS.len() - 1]);
					return Ok(String::from_utf8(out).unwrap_or_default());
				}
			}
			Err("no room for a position within 64 characters".into())
		}
		(Some(_), Some(_)) => midpoint(a, b),
	}
}

/// `count` ascending keys between `lo` and `hi`, by balanced subdivision.
pub fn keys_between(
	lo: Option<&str>,
	hi: Option<&str>,
	count: usize,
) -> Result<Vec<String>, String> {
	if count == 0 {
		return Ok(Vec::new());
	}
	if count == 1 {
		return Ok(vec![key_between(lo, hi)?]);
	}
	let mid = count / 2;
	let pivot = midpoint(lo, hi)?;
	let mut out = keys_between(lo, Some(&pivot), mid)?;
	out.push(pivot.clone());
	out.extend(keys_between(Some(&pivot), hi, count - mid - 1)?);
	Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Positioned {
	pub uri: String,
	pub cid: String,
	pub position: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionWrite {
	pub uri: String,
	pub cid: String,
	pub position: String,
}

fn usable(p: &Option<String>) -> Option<&str> {
	p.as_deref().filter(|p| p.len() <= MAX_POSITION && valid_key(p))
}

/// Moves `order[from]` to index `to` and returns the position writes that make
/// it so: the moved entry, plus entries before it with no position yet or out
/// of order (core shows positioned entries first, then the others).
pub fn plan_move(
	order: &[Positioned],
	from: usize,
	to: usize,
) -> Result<Vec<PositionWrite>, String> {
	if from == to || from >= order.len() || to >= order.len() {
		return Ok(Vec::new());
	}
	let mut list: Vec<&Positioned> = order.iter().collect();
	let moved = list.remove(from);
	list.insert(to, moved);
	let mut writes = Vec::new();
	let mut prev: Option<String> = None;
	let mut i = 0;
	while i < list.len() {
		let e = list[i];
		let is_moved = i == to;
		let in_order =
			!is_moved && usable(&e.position).is_some_and(|p| prev.as_deref().is_none_or(|q| p > q));
		if i > to && (in_order || usable(&e.position).is_none()) {
			break;
		}
		if in_order {
			prev = e.position.clone();
			i += 1;
			continue;
		}
		let mut end = list.len();
		let mut keys: Option<Vec<String>> = None;
		for (j, item) in list.iter().enumerate().skip(i + 1) {
			let p = usable(&item.position);
			if j > to && p.is_none() {
				end = j;
				keys = Some(keys_between(prev.as_deref(), None, end - i)?);
				break;
			}
			if !std::ptr::eq(*item, moved)
				&& let Some(p) = p
				&& prev.as_deref().is_none_or(|q| p > q)
				&& let Ok(k) = keys_between(prev.as_deref(), Some(p), j - i)
			{
				end = j;
				keys = Some(k);
				break;
			}
		}
		let keys = match keys {
			Some(k) => k,
			None => keys_between(prev.as_deref(), None, end - i)?,
		};
		for (k, key) in keys.iter().enumerate() {
			let item = list[i + k];
			writes.push(PositionWrite {
				uri: item.uri.clone(),
				cid: item.cid.clone(),
				position: key.clone(),
			});
		}
		prev = keys.last().cloned();
		i = end;
	}
	Ok(writes)
}

/// [`plan_move`] for a move shown within `within` (a label group, a filtered
/// list), planned over the page's whole manual order `full`: up lands just
/// before the target sibling, down just after it.
pub fn plan_move_within(
	full: &[Positioned],
	within: &[Positioned],
	from: usize,
	to: usize,
) -> Result<Vec<PositionWrite>, String> {
	if from == to || from >= within.len() || to >= within.len() {
		return Ok(Vec::new());
	}
	let moved = &within[from];
	let target = &within[to];
	let Some(full_from) = full.iter().position(|e| e.uri == moved.uri) else {
		return plan_move(within, from, to);
	};
	let rest: Vec<&Positioned> =
		full.iter().enumerate().filter(|(i, _)| *i != full_from).map(|(_, e)| e).collect();
	let Some(at) = rest.iter().position(|e| e.uri == target.uri) else {
		return plan_move(within, from, to);
	};
	plan_move(full, full_from, if to < from { at } else { at + 1 })
}

#[cfg(test)]
mod tests {
	use super::*;

	fn p(uri: &str, pos: Option<&str>) -> Positioned {
		Positioned { uri: uri.into(), cid: "c".into(), position: pos.map(str::to_string) }
	}

	/// The order core would show after applying `writes`.
	fn apply(order: &[Positioned], writes: &[PositionWrite]) -> Vec<String> {
		let mut v: Vec<Positioned> = order
			.iter()
			.map(|e| {
				let w = writes.iter().find(|w| w.uri == e.uri);
				Positioned {
					position: w.map(|w| w.position.clone()).or(e.position.clone()),
					..e.clone()
				}
			})
			.collect();
		v.sort_by(|a, b| match (&a.position, &b.position) {
			(Some(x), Some(y)) => x.as_bytes().cmp(y.as_bytes()),
			(Some(_), None) => std::cmp::Ordering::Less,
			(None, Some(_)) => std::cmp::Ordering::Greater,
			(None, None) => std::cmp::Ordering::Equal,
		});
		v.into_iter().map(|e| e.uri).collect()
	}

	#[test]
	fn keys() {
		let k = key_between(None, None).unwrap();
		assert!(valid_key(&k));
		let a = key_between(Some("a"), Some("b")).unwrap();
		assert!(a.as_str() > "a" && a.as_str() < "b");
		assert!(key_between(Some("1"), Some("10")).is_err());
		let ks = keys_between(None, None, 50).unwrap();
		assert!(ks.windows(2).all(|w| w[0] < w[1]));
		assert!(key_between(None, Some("1")).unwrap().as_str() < "1");
		let mut last = key_between(None, None).unwrap();
		for _ in 0..1000 {
			let n = key_between(Some(&last), None).unwrap();
			assert!(n > last);
			last = n;
		}
		assert!(last.len() < 30);
	}

	#[test]
	fn moves() {
		let order = vec![p("a", None), p("b", None), p("c", None), p("d", None)];
		let w = plan_move(&order, 3, 0).unwrap();
		assert_eq!(apply(&order, &w), vec!["d", "a", "b", "c"]);
		let w = plan_move(&order, 0, 2).unwrap();
		assert_eq!(apply(&order, &w), vec!["b", "c", "a", "d"]);
		let placed = vec![p("a", Some("1")), p("b", Some("2")), p("c", Some("3")), p("d", None)];
		let w = plan_move(&placed, 2, 0).unwrap();
		assert_eq!(w.len(), 1);
		assert_eq!(apply(&placed, &w), vec!["c", "a", "b", "d"]);
		let within = vec![placed[0].clone(), placed[2].clone()];
		let w = plan_move_within(&placed, &within, 1, 0).unwrap();
		assert_eq!(apply(&placed, &w), vec!["c", "a", "b", "d"]);
	}
}
