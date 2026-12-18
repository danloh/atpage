//! Linear-time Thompson NFA regular expressions: no backtracking, so no pattern can freeze the app.
//!
//! Syntax of a JavaScript `RegExp` without flags (case-insensitive unless
//! asked): literals, `.`, `^`, `$`, `\b`, `\B`, groups `(…)`, `(?:…)`,
//! `(?<name>…)`, `|`, classes with ranges, `\d \w \s` and negations, Unicode
//! properties `\p{…}` / `\P{…}`, the quantifiers `* + ? {m} {m,} {m,n}` (lazy
//! forms accepted), the usual escapes. Backreferences and lookarounds are
//! refused, and so are repeated groups that themselves repeat or alternate.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub const MAX_REGEX_LENGTH: usize = 200;
pub const MAX_REGEX_INPUT: usize = 10_000;
const MAX_NFA_STATES: usize = 1024;
const CACHE_LIMIT: usize = 128;

#[derive(Debug, Clone)]
struct Property {
	negated: bool,
	test: PropTest,
}

#[cfg(target_arch = "wasm32")]
type PropTest = js_sys::RegExp;
#[cfg(not(target_arch = "wasm32"))]
type PropTest = fn(char) -> bool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shorthand {
	D,
	ND,
	W,
	NW,
	S,
	NS,
}

#[derive(Debug, Clone)]
enum ClassItem {
	Single(u32),
	Range(u32, u32),
	Short(Shorthand),
	Prop(Property),
}

#[derive(Debug, Clone)]
enum Pred {
	Any,
	Char(u32),
	Class { negated: bool, items: Vec<ClassItem> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Assert {
	Start,
	End,
	WordBoundary,
	NonWordBoundary,
}

#[derive(Debug, Clone)]
enum State {
	Accept,
	Split(usize, usize),
	Assert(Assert, usize),
	Match(Pred, usize),
}

#[derive(Debug, Clone)]
enum Node {
	Empty,
	Pred(Pred),
	Assert(Assert),
	Seq(Vec<Node>),
	Alt(Vec<Node>),
	Repeat { body: Box<Node>, min: usize, max: Option<usize> },
}

fn fold_cp(cp: u32, case_sensitive: bool) -> u32 {
	if case_sensitive {
		return cp;
	}
	if (65..=90).contains(&cp) {
		return cp + 32;
	}
	if cp < 128 {
		return cp;
	}
	char::from_u32(cp).and_then(|c| c.to_lowercase().next()).map_or(cp, |c| c as u32)
}

fn is_word(cp: u32) -> bool {
	(48..=57).contains(&cp) || (65..=90).contains(&cp) || (97..=122).contains(&cp) || cp == 95
}

fn is_digit(cp: u32) -> bool {
	(48..=57).contains(&cp)
}

fn is_space(cp: u32) -> bool {
	matches!(
		cp,
		0x20 | 0x09
			| 0x0a
			| 0x0b
			| 0x0c
			| 0x0d
			| 0xa0
			| 0xfeff
			| 0x1680
			| 0x2028
			| 0x2029
			| 0x202f
			| 0x205f
			| 0x3000
	) || (0x2000..=0x200a).contains(&cp)
}

fn match_short(s: Shorthand, cp: u32) -> bool {
	match s {
		Shorthand::D => is_digit(cp),
		Shorthand::ND => !is_digit(cp),
		Shorthand::W => is_word(cp),
		Shorthand::NW => !is_word(cp),
		Shorthand::S => is_space(cp),
		Shorthand::NS => !is_space(cp),
	}
}

fn shorthand(c: char) -> Option<Shorthand> {
	Some(match c {
		'd' => Shorthand::D,
		'D' => Shorthand::ND,
		'w' => Shorthand::W,
		'W' => Shorthand::NW,
		's' => Shorthand::S,
		'S' => Shorthand::NS,
		_ => return None,
	})
}

fn prop_matches(p: &Property, cp: u32) -> bool {
	let Some(c) = char::from_u32(cp) else { return false };
	#[cfg(target_arch = "wasm32")]
	let hit = p.test.test(&c.to_string());
	#[cfg(not(target_arch = "wasm32"))]
	let hit = (p.test)(c);
	hit != p.negated
}

fn match_pred(pred: &Pred, cp: u32) -> bool {
	match pred {
		Pred::Any => !matches!(cp, 0x0a | 0x0d | 0x2028 | 0x2029),
		Pred::Char(c) => cp == *c,
		Pred::Class { negated, items } => {
			let hit = items.iter().any(|item| match item {
				ClassItem::Single(c) => cp == *c,
				ClassItem::Range(lo, hi) => (*lo..=*hi).contains(&cp),
				ClassItem::Prop(p) => prop_matches(p, cp),
				ClassItem::Short(s) => match_short(*s, cp),
			});
			if *negated { !hit } else { hit }
		}
	}
}

/// A property test, through the platform's own `RegExp` on the web.
#[cfg(target_arch = "wasm32")]
fn property(name: &str, case_sensitive: bool) -> Option<PropTest> {
	use wasm_bindgen::JsCast;
	thread_local! {
		static MAKE: js_sys::Function = js_sys::Function::new_with_args(
			"p, f",
			"try { return new RegExp(p, f) } catch (e) { return null }",
		);
	}
	let re = MAKE.with(|f| {
		f.call2(
			&wasm_bindgen::JsValue::NULL,
			&format!("^\\p{{{name}}}$").into(),
			&(if case_sensitive { "u" } else { "iu" }).into(),
		)
	});
	re.ok()?.dyn_into::<js_sys::RegExp>().ok()
}

/// Host builds (tests) know a few properties.
#[cfg(not(target_arch = "wasm32"))]
fn property(name: &str, _case_sensitive: bool) -> Option<PropTest> {
	Some(match name {
		"L" | "Letter" | "Alphabetic" => char::is_alphabetic,
		"Lu" | "Uppercase_Letter" => char::is_uppercase,
		"Ll" | "Lowercase_Letter" => char::is_lowercase,
		"N" | "Nd" | "Number" => char::is_numeric,
		"White_Space" => char::is_whitespace,
		_ => return None,
	})
}

struct ParseError;
type PResult<T> = Result<T, ParseError>;

struct Parser {
	cps: Vec<u32>,
	pos: usize,
	case_sensitive: bool,
}

impl Parser {
	fn peek(&self) -> Option<u32> {
		self.cps.get(self.pos).copied()
	}

	fn next(&mut self) -> PResult<u32> {
		let c = self.peek().ok_or(ParseError)?;
		self.pos += 1;
		Ok(c)
	}

	fn consume(&mut self, ch: char) -> bool {
		if self.peek() == Some(ch as u32) {
			self.pos += 1;
			true
		} else {
			false
		}
	}

	fn parse(&mut self) -> PResult<Node> {
		let node = self.parse_alt()?;
		if self.pos != self.cps.len() {
			return Err(ParseError);
		}
		Ok(node)
	}

	fn parse_alt(&mut self) -> PResult<Node> {
		let mut branches = vec![self.parse_seq()?];
		while self.consume('|') {
			branches.push(self.parse_seq()?);
		}
		Ok(if branches.len() == 1 {
			branches.pop().unwrap_or(Node::Empty)
		} else {
			Node::Alt(branches)
		})
	}

	fn parse_seq(&mut self) -> PResult<Node> {
		let mut parts = Vec::new();
		while let Some(c) = self.peek() {
			if c == '|' as u32 || c == ')' as u32 {
				break;
			}
			parts.push(self.parse_piece()?);
		}
		Ok(match parts.len() {
			0 => Node::Empty,
			1 => parts.pop().unwrap_or(Node::Empty),
			_ => Node::Seq(parts),
		})
	}

	fn parse_piece(&mut self) -> PResult<Node> {
		let mut atom = self.parse_atom()?;
		if let Some((min, max)) = self.parse_quantifier()? {
			if matches!(atom, Node::Assert(_)) {
				return Err(ParseError);
			}
			atom = Node::Repeat { body: Box::new(atom), min, max };
			if self.quantifier_ahead() {
				return Err(ParseError);
			}
		}
		Ok(atom)
	}

	fn parse_quantifier(&mut self) -> PResult<Option<(usize, Option<usize>)>> {
		match self.peek().and_then(char::from_u32) {
			Some('*') => {
				self.pos += 1;
				self.consume('?');
				Ok(Some((0, None)))
			}
			Some('+') => {
				self.pos += 1;
				self.consume('?');
				Ok(Some((1, None)))
			}
			Some('?') => {
				self.pos += 1;
				self.consume('?');
				Ok(Some((0, Some(1))))
			}
			Some('{') => {
				let save = self.pos;
				let Some((min, max)) = self.read_braces() else {
					self.pos = save;
					return Ok(None);
				};
				if max.is_some_and(|m| m < min) {
					return Err(ParseError);
				}
				if min > MAX_NFA_STATES || max.is_some_and(|m| m > MAX_NFA_STATES) {
					return Err(ParseError);
				}
				self.consume('?');
				Ok(Some((min, max)))
			}
			_ => Ok(None),
		}
	}

	fn read_braces(&mut self) -> Option<(usize, Option<usize>)> {
		if !self.consume('{') {
			return None;
		}
		let min = self.read_digits()?;
		let mut max = Some(min);
		if self.consume(',') {
			if self.peek() == Some('}' as u32) {
				max = None;
			} else {
				max = Some(self.read_digits()?);
			}
		}
		self.consume('}').then_some((min, max))
	}

	fn quantifier_ahead(&mut self) -> bool {
		match self.peek().and_then(char::from_u32) {
			Some('*' | '+' | '?') => true,
			Some('{') => {
				let save = self.pos;
				let q = self.read_braces();
				self.pos = save;
				q.is_some()
			}
			_ => false,
		}
	}

	fn read_digits(&mut self) -> Option<usize> {
		let mut n = 0usize;
		let mut seen = false;
		while let Some(c) = self.peek().filter(|c| is_digit(*c)) {
			seen = true;
			n = n * 10 + (c - 48) as usize;
			self.pos += 1;
			if n > 100_000 {
				return Some(n);
			}
		}
		seen.then_some(n)
	}

	fn parse_atom(&mut self) -> PResult<Node> {
		let c = self.next()?;
		let ch = char::from_u32(c).unwrap_or('\0');
		match ch {
			'^' => return Ok(Node::Assert(Assert::Start)),
			'$' => return Ok(Node::Assert(Assert::End)),
			'.' => return Ok(Node::Pred(Pred::Any)),
			'*' | '+' | '?' => return Err(ParseError),
			'{' => {
				self.pos -= 1;
				let q = self.quantifier_ahead();
				self.pos += 1;
				if q {
					return Err(ParseError);
				}
			}
			'(' => {
				if self.consume('?') {
					if self.consume('<') {
						if matches!(self.peek().and_then(char::from_u32), Some('=' | '!')) {
							return Err(ParseError);
						}
						let mut name = 0;
						while self.peek().is_some_and(|c| c != '>' as u32) {
							if !is_word(self.next()?) {
								return Err(ParseError);
							}
							name += 1;
						}
						if name == 0 || !self.consume('>') {
							return Err(ParseError);
						}
					} else if !self.consume(':') {
						return Err(ParseError);
					}
				}
				let inner = self.parse_alt()?;
				if !self.consume(')') {
					return Err(ParseError);
				}
				return Ok(inner);
			}
			'[' => return self.parse_class(),
			'\\' => return self.parse_escape_outside(),
			_ => {}
		}
		Ok(Node::Pred(Pred::Char(fold_cp(c, self.case_sensitive))))
	}

	fn parse_escape_outside(&mut self) -> PResult<Node> {
		let c = self.next()?;
		let ch = char::from_u32(c).unwrap_or('\0');
		match ch {
			'b' => return Ok(Node::Assert(Assert::WordBoundary)),
			'B' => return Ok(Node::Assert(Assert::NonWordBoundary)),
			'1'..='9' | 'k' => return Err(ParseError),
			'p' | 'P' => {
				let p = self.read_property(ch == 'P')?;
				return Ok(Node::Pred(Pred::Class {
					negated: false,
					items: vec![ClassItem::Prop(p)],
				}));
			}
			_ => {}
		}
		if let Some(s) = shorthand(ch) {
			return Ok(Node::Pred(Pred::Class {
				negated: false,
				items: vec![ClassItem::Short(s)],
			}));
		}
		let cp = self.resolve_char_escape(c)?;
		Ok(Node::Pred(Pred::Char(fold_cp(cp, self.case_sensitive))))
	}

	fn resolve_char_escape(&mut self, c: u32) -> PResult<u32> {
		Ok(match char::from_u32(c).unwrap_or('\0') {
			'n' => 0x0a,
			'r' => 0x0d,
			't' => 0x09,
			'f' => 0x0c,
			'v' => 0x0b,
			'0' => 0x00,
			'c' => {
				let letter = self.next()?;
				if !((65..=90).contains(&letter) || (97..=122).contains(&letter)) {
					return Err(ParseError);
				}
				letter % 32
			}
			'x' => self.read_hex(2)?,
			'u' => {
				if self.consume('{') {
					let mut val = 0u32;
					let mut count = 0;
					while self.peek().is_some_and(|c| c != '}' as u32) {
						let d = hex_digit(self.next()?).ok_or(ParseError)?;
						val = val * 16 + d;
						count += 1;
						if val > 0x10ffff {
							return Err(ParseError);
						}
					}
					if count == 0 || !self.consume('}') {
						return Err(ParseError);
					}
					val
				} else {
					self.read_hex(4)?
				}
			}
			_ => c,
		})
	}

	fn read_hex(&mut self, n: usize) -> PResult<u32> {
		let mut val = 0;
		for _ in 0..n {
			val = val * 16 + hex_digit(self.next()?).ok_or(ParseError)?;
		}
		Ok(val)
	}

	fn parse_class(&mut self) -> PResult<Node> {
		let negated = self.consume('^');
		let mut items = Vec::new();
		let mut first = true;
		while self.pos < self.cps.len() {
			if !first && self.consume(']') {
				if items.is_empty() {
					return Err(ParseError);
				}
				return Ok(Node::Pred(Pred::Class { negated, items }));
			}
			first = false;
			let left = self.read_class_atom()?;
			if let ClassItem::Single(lo) = left
				&& self.peek() == Some('-' as u32)
				&& self.cps.get(self.pos + 1) != Some(&(']' as u32))
			{
				self.pos += 1;
				let ClassItem::Single(hi) = self.read_class_atom()? else { return Err(ParseError) };
				if lo > hi {
					return Err(ParseError);
				}
				if self.case_sensitive {
					items.push(ClassItem::Range(lo, hi));
				} else {
					add_case_insensitive_range(&mut items, lo, hi);
				}
			} else {
				items.push(match left {
					ClassItem::Single(c) => ClassItem::Single(fold_cp(c, self.case_sensitive)),
					other => other,
				});
			}
		}
		Err(ParseError)
	}

	fn read_class_atom(&mut self) -> PResult<ClassItem> {
		let c = self.next()?;
		if c == '\\' as u32 {
			let e = self.next()?;
			let ch = char::from_u32(e).unwrap_or('\0');
			if let Some(s) = shorthand(ch) {
				return Ok(ClassItem::Short(s));
			}
			if ch == 'p' || ch == 'P' {
				return Ok(ClassItem::Prop(self.read_property(ch == 'P')?));
			}
			if ch == 'k' {
				return Err(ParseError);
			}
			let cp = if ch == 'b' { 0x08 } else { self.resolve_char_escape(e)? };
			return Ok(ClassItem::Single(cp));
		}
		Ok(ClassItem::Single(c))
	}

	fn read_property(&mut self, negated: bool) -> PResult<Property> {
		if !self.consume('{') {
			return Err(ParseError);
		}
		let mut name = String::new();
		while self.peek().is_some_and(|c| c != '}' as u32) {
			let cp = self.next()?;
			if !(is_word(cp) || cp == '=' as u32) {
				return Err(ParseError);
			}
			name.push(char::from_u32(cp).unwrap_or('_'));
			if name.len() > 64 {
				return Err(ParseError);
			}
		}
		if name.is_empty() || !self.consume('}') {
			return Err(ParseError);
		}
		let test = property(&name, self.case_sensitive).ok_or(ParseError)?;
		Ok(Property { negated, test })
	}
}

fn hex_digit(cp: u32) -> Option<u32> {
	char::from_u32(cp)?.to_digit(16)
}

fn add_case_insensitive_range(items: &mut Vec<ClassItem>, lo: u32, hi: u32) {
	if lo <= 0x7f && hi > 0x7f {
		add_case_insensitive_range(items, lo, 0x7f);
		add_case_insensitive_range(items, 0x80, hi);
		return;
	}
	if hi <= 0x7f {
		let upper_lo = lo.max(65);
		let upper_hi = hi.min(90);
		if lo < 65 {
			items.push(ClassItem::Range(lo, hi.min(64)));
		}
		if upper_lo <= upper_hi {
			items.push(ClassItem::Range(upper_lo + 32, upper_hi + 32));
		}
		if hi > 90 {
			items.push(ClassItem::Range(lo.max(91), hi));
		}
		return;
	}
	items.push(ClassItem::Range(fold_cp(lo, false), fold_cp(hi, false)));
}

#[derive(Default)]
struct Compiler {
	states: Vec<State>,
}

impl Compiler {
	fn emit(&mut self, s: State) -> PResult<usize> {
		if self.states.len() >= MAX_NFA_STATES {
			return Err(ParseError);
		}
		self.states.push(s);
		Ok(self.states.len() - 1)
	}

	fn compile(&mut self, node: &Node) -> PResult<usize> {
		let accept = self.emit(State::Accept)?;
		self.build(node, accept)
	}

	fn build(&mut self, node: &Node, next: usize) -> PResult<usize> {
		match node {
			Node::Empty => Ok(next),
			Node::Pred(p) => self.emit(State::Match(p.clone(), next)),
			Node::Assert(a) => self.emit(State::Assert(*a, next)),
			Node::Seq(parts) => {
				let mut cur = next;
				for p in parts.iter().rev() {
					cur = self.build(p, cur)?;
				}
				Ok(cur)
			}
			Node::Alt(branches) => {
				let mut cur = self.build(&branches[branches.len() - 1], next)?;
				for b in branches[..branches.len() - 1].iter().rev() {
					let left = self.build(b, next)?;
					cur = self.emit(State::Split(left, cur))?;
				}
				Ok(cur)
			}
			Node::Repeat { body, min, max } => {
				let mut cur = next;
				match max {
					None => {
						let split = self.emit(State::Split(next, next))?;
						let entry = self.build(body, split)?;
						self.states[split] = State::Split(entry, next);
						cur = split;
					}
					Some(max) => {
						for _ in 0..(max - min) {
							let entry = self.build(body, cur)?;
							cur = self.emit(State::Split(entry, cur))?;
						}
					}
				}
				for _ in 0..*min {
					cur = self.build(body, cur)?;
				}
				Ok(cur)
			}
		}
	}
}

fn eval_assert(kind: Assert, pos: usize, cps: &[u32]) -> bool {
	let before = pos > 0 && is_word(cps[pos - 1]);
	let after = pos < cps.len() && is_word(cps[pos]);
	match kind {
		Assert::Start => pos == 0,
		Assert::End => pos == cps.len(),
		Assert::WordBoundary => before != after,
		Assert::NonWordBoundary => before == after,
	}
}

/// A compiled linear-time regular expression.
#[derive(Debug)]
pub struct LinearRegex {
	states: Vec<State>,
	start: usize,
	case_sensitive: bool,
}

impl LinearRegex {
	pub fn test(&self, input: &str) -> bool {
		let cps: Vec<u32> = input
			.chars()
			.take(MAX_REGEX_INPUT)
			.map(|c| fold_cp(c as u32, self.case_sensitive))
			.collect();
		let mut visited = vec![0u32; self.states.len()];
		let mut stamp = 0u32;
		let mut current: Vec<usize> = Vec::new();
		let mut next: Vec<usize> = Vec::new();

		let add = |list: &mut Vec<usize>,
		           visited: &mut Vec<u32>,
		           id: usize,
		           pos: usize,
		           gen_: u32|
		 -> bool {
			let mut stack = vec![id];
			let mut accepted = false;
			while let Some(s_id) = stack.pop() {
				if visited[s_id] == gen_ {
					continue;
				}
				visited[s_id] = gen_;
				match &self.states[s_id] {
					State::Accept => accepted = true,
					State::Split(a, b) => {
						stack.push(*b);
						stack.push(*a);
					}
					State::Assert(k, out) => {
						if eval_assert(*k, pos, &cps) {
							stack.push(*out);
						}
					}
					State::Match(..) => list.push(s_id),
				}
			}
			accepted
		};

		stamp += 1;
		if add(&mut current, &mut visited, self.start, 0, stamp) {
			return true;
		}
		for (pos, &cp) in cps.iter().enumerate() {
			next.clear();
			stamp += 1;
			for &s in &current {
				if let State::Match(pred, out) = &self.states[s]
					&& match_pred(pred, cp)
					&& add(&mut next, &mut visited, *out, pos + 1, stamp)
				{
					return true;
				}
			}
			if add(&mut next, &mut visited, self.start, pos + 1, stamp) {
				return true;
			}
			std::mem::swap(&mut current, &mut next);
		}
		false
	}
}

/// The legacy refusal of repeated groups that repeat or alternate, so a
/// record stays safe on older clients using the platform's `RegExp`.
fn has_nested_quantifier(pattern: &str) -> bool {
	let p: Vec<char> = pattern.chars().collect();
	let mut groups: Vec<bool> = Vec::new();
	let mut in_class = false;
	let mut i = 0;
	while i < p.len() {
		let c = p[i];
		if c == '\\' {
			let next = p.get(i + 1).copied().unwrap_or('\0');
			if !in_class && (('1'..='9').contains(&next) || next == 'k') {
				return true;
			}
			if matches!(next, 'p' | 'P' | 'u')
				&& p.get(i + 2) == Some(&'{')
				&& let Some(close) = p[i + 3..].iter().position(|c| *c == '}')
			{
				i = i + 3 + close + 1;
				continue;
			}
			i += 2;
			continue;
		}
		if in_class {
			if c == ']' {
				in_class = false;
			}
			i += 1;
			continue;
		}
		match c {
			'[' => in_class = true,
			'(' => {
				groups.push(false);
				if p.get(i + 1) == Some(&'?') {
					i += 1;
				}
			}
			'|' | '+' | '*' | '?' | '{' => {
				if let Some(g) = groups.last_mut() {
					*g = true;
				}
			}
			')' => {
				let varies = groups.pop().unwrap_or(false);
				let after = &p[i + 1..];
				let repeats = match after.first() {
					Some('+' | '*') => true,
					Some('{') => {
						let digits = after[1..].iter().take_while(|c| c.is_ascii_digit()).count();
						digits > 0 && after.get(1 + digits) == Some(&',')
					}
					_ => false,
				};
				if varies && repeats {
					return true;
				}
				if varies && let Some(g) = groups.last_mut() {
					*g = true;
				}
			}
			_ => {}
		}
		i += 1;
	}
	false
}

type RegexCache = HashMap<(bool, String), Option<Rc<LinearRegex>>>;

thread_local! {
	static CACHE: RefCell<RegexCache> = RefCell::new(HashMap::new());
}

fn compile_uncached(pattern: &str, case_sensitive: bool) -> Option<LinearRegex> {
	if pattern.chars().count() > MAX_REGEX_LENGTH || has_nested_quantifier(pattern) {
		return None;
	}
	let mut parser =
		Parser { cps: pattern.chars().map(|c| c as u32).collect(), pos: 0, case_sensitive };
	let ast = parser.parse().ok()?;
	let mut compiler = Compiler::default();
	let start = compiler.compile(&ast).ok()?;
	Some(LinearRegex { states: compiler.states, start, case_sensitive })
}

/// Compiles a pattern, or `None` when invalid, unsafe or too long.
pub fn compile_linear_regex(pattern: &str, case_sensitive: bool) -> Option<Rc<LinearRegex>> {
	let key = (case_sensitive, pattern.to_string());
	if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
		return hit;
	}
	let compiled = compile_uncached(pattern, case_sensitive).map(Rc::new);
	CACHE.with(|c| {
		let mut c = c.borrow_mut();
		if c.len() >= CACHE_LIMIT {
			c.clear();
		}
		c.insert(key, compiled.clone());
	});
	compiled
}

#[cfg(test)]
mod tests {
	use super::*;

	fn m(p: &str, s: &str) -> bool {
		compile_linear_regex(p, false).expect(p).test(s)
	}

	#[test]
	fn matching() {
		assert!(m(r"(^|\s)#til\b", "today #TIL: x"));
		assert!(!m(r"(^|\s)#til\b", "#tilde"));
		assert!(m("^a.c$", "abc"));
		assert!(m("[A-Z]{2,3}", "xx ab"));
		assert!(!m("^[0-9]+$", "12a"));
		assert!(m("colou?r", "COLOR"));
		assert!(m(r"\d{4}-\d{2}", "on 2026-12"));
		assert!(m("a|b|c", "zzc"));
		assert!(m(r"\p{L}+", "日本"));
		assert!(m(r"(?<y>\d+)x", "12x"));
		assert!(compile_linear_regex("Ab", true).unwrap().test("xAb"));
		assert!(!compile_linear_regex("Ab", true).unwrap().test("ab"));
		assert!(m("a{", "a{"));
	}

	#[test]
	fn refusals() {
		for p in [
			r"(a+)+", r"(a|b)*", r"\1", r"(?=a)", r"(?<!a)", "a**", "a{2000}", "[", "(", "*a",
			"{2}",
		] {
			assert!(compile_linear_regex(p, false).is_none(), "{p}");
		}
		assert!(compile_linear_regex(&"a".repeat(201), false).is_none());
	}

	#[test]
	fn linear_time() {
		let re = compile_linear_regex("(?:a|aa)b", false);
		// `(a|aa)` alone is fine; a nested repeat is refused before it runs.
		assert!(re.is_some());
		let re = compile_linear_regex("a*a*a*a*a*b", false).unwrap();
		assert!(!re.test(&"a".repeat(10_000)));
	}
}
