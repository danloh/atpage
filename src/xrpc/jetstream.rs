//! Browser Jetstream client: URL building (DID lists go in the first
//! message, never the URL), rewind on reconnect, backoff, endpoint
//! rotation and frame mapping. A named channel keeps its cursor in
//! localStorage and resumes from it (no further back than `max_replay_ms`).

use std::cell::RefCell;
use std::rc::Rc;

use gloo::storage::{LocalStorage, Storage};
use gloo::timers::callback::Timeout;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{CloseEvent, MessageEvent, WebSocket};

use super::now_ms;

pub const ENDPOINTS: [&str; 4] = [
	"wss://jetstream2.us-east.bsky.network/subscribe",
	"wss://jetstream1.us-east.bsky.network/subscribe",
	"wss://jetstream1.us-west.bsky.network/subscribe",
	"wss://jetstream2.us-west.bsky.network/subscribe",
];
pub const MAX_WANTED_COLLECTIONS: usize = 100;
pub const MAX_WANTED_DIDS: usize = 10_000;
/// Replayed on reconnect so nothing between the last event and the drop is missed.
const REWIND_US: i64 = 5_000_000;
/// A connection that lasted this long resets the backoff.
const STABLE_CONNECTION_MS: i64 = 30_000;
const CONNECT_TIMEOUT_MS: u32 = 15_000;
const MIN_BACKOFF_MS: u32 = 1_000;
const MAX_BACKOFF_MS: u32 = 60_000;
/// How often a named channel saves its cursor at most.
const CURSOR_SAVE_MS: i64 = 10_000;

/// What to stream. Empty `wanted_dids`: every account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveOptions {
	pub wanted_collections: Vec<String>,
	pub wanted_dids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
	Commit(Commit),
	/// Identity and account events (they only move the cursor).
	Other {
		time_us: i64,
	},
	Connected {
		endpoint: String,
	},
	Disconnected {
		reason: String,
		retry_in_ms: u32,
	},
}

#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
	pub did: String,
	pub time_us: i64,
	/// `create`, `update` or `delete`.
	pub operation: String,
	pub collection: String,
	pub rkey: String,
	pub uri: String,
	pub cid: Option<String>,
	pub record: Option<Value>,
}

/// Whether `channel` is a valid stream name: 1–32 of `[a-z0-9-]`.
pub fn is_channel_name(channel: &str) -> bool {
	!channel.is_empty()
		&& channel.len() <= 32
		&& channel.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub fn cursor_key(channel: &str) -> String {
	format!("jetstream:{channel}")
}

/// Where a named channel would resume (Jetstream µs), any age.
pub fn saved_cursor(channel: &str) -> Option<i64> {
	LocalStorage::get::<i64>(cursor_key(channel)).ok()
}

/// The URL to connect to; DIDs follow in the first message (`requireHello`).
pub fn subscribe_url(base: &str, o: &LiveOptions, cursor: Option<i64>) -> String {
	let mut q: Vec<String> = o
		.wanted_collections
		.iter()
		.take(MAX_WANTED_COLLECTIONS)
		.map(|c| format!("wantedCollections={}", crate::feed::text::js_encode(c)))
		.collect();
	if !o.wanted_dids.is_empty() {
		q.push("requireHello=true".into());
	}
	if let Some(c) = cursor {
		q.push(format!("cursor={c}"));
	}
	if q.is_empty() { base.to_string() } else { format!("{base}?{}", q.join("&")) }
}

pub fn options_update(o: &LiveOptions) -> String {
	json!({
		"type": "options_update",
		"payload": {
			"wantedCollections": o.wanted_collections.iter().take(MAX_WANTED_COLLECTIONS).collect::<Vec<_>>(),
			"wantedDids": o.wanted_dids.iter().take(MAX_WANTED_DIDS).collect::<Vec<_>>(),
			"maxMessageSizeBytes": 0,
		}
	})
	.to_string()
}

/// Parses a Jetstream frame; unknown kinds yield `None`.
pub fn parse_frame(text: &str) -> Option<LiveEvent> {
	let f: Value = serde_json::from_str(text).ok()?;
	let did = f.get("did")?.as_str()?.to_string();
	let time_us = f.get("time_us")?.as_i64().filter(|t| *t >= 0)?;
	match f.get("kind")?.as_str()? {
		"commit" => {
			let c = f.get("commit")?;
			let operation = c.get("operation")?.as_str()?;
			if !matches!(operation, "create" | "update" | "delete") {
				return None;
			}
			let collection = c.get("collection")?.as_str()?.to_string();
			let rkey = c.get("rkey")?.as_str()?.to_string();
			c.get("rev")?.as_str()?;
			Some(LiveEvent::Commit(Commit {
				uri: format!("at://{did}/{collection}/{rkey}"),
				did,
				time_us,
				operation: operation.to_string(),
				collection,
				rkey,
				cid: c.get("cid").and_then(Value::as_str).map(str::to_string),
				record: c.get("record").filter(|r| !r.is_null()).cloned(),
			}))
		}
		"identity" | "account" => Some(LiveEvent::Other { time_us }),
		_ => None,
	}
}

struct Inner {
	channel: Option<String>,
	options: LiveOptions,
	cursor: Option<i64>,
	saved_at: i64,
	endpoint_ix: usize,
	backoff: u32,
	stopped: bool,
	/// Bumped per connection; stale sockets' callbacks check it.
	generation: u64,
	ws: Option<WebSocket>,
	timer: Option<Timeout>,
	connect_timer: Option<Timeout>,
	opened_at: Option<i64>,
	emit: Rc<dyn Fn(LiveEvent)>,
	// Kept alive while the socket is.
	_onopen: Option<Closure<dyn FnMut()>>,
	_onmessage: Option<Closure<dyn FnMut(MessageEvent)>>,
	_onclose: Option<Closure<dyn FnMut(CloseEvent)>>,
}

/// A reconnecting stream; dropped streams keep running until [`LiveStream::stop`].
#[derive(Clone)]
pub struct LiveStream {
	inner: Rc<RefCell<Inner>>,
}

impl LiveStream {
	/// Starts streaming. With a `channel`, resumes from its saved cursor when
	/// that is newer than `max_replay_ms` ago, and keeps saving it.
	pub fn start(
		channel: Option<&str>,
		options: LiveOptions,
		max_replay_ms: i64,
		emit: impl Fn(LiveEvent) + 'static,
	) -> Self {
		let cursor = channel.filter(|c| is_channel_name(c)).and_then(saved_cursor).filter(|c| {
			let age_ms = now_ms() - c / 1000;
			(0..max_replay_ms).contains(&age_ms)
		});
		Self::start_at(channel, options, cursor, emit)
	}

	/// Starts streaming from `cursor` (Jetstream µs; `None`: the live tip).
	/// With a `channel`, keeps saving its cursor.
	pub fn start_at(
		channel: Option<&str>,
		options: LiveOptions,
		cursor: Option<i64>,
		emit: impl Fn(LiveEvent) + 'static,
	) -> Self {
		let channel = channel.filter(|c| is_channel_name(c)).map(str::to_string);
		let s = LiveStream {
			inner: Rc::new(RefCell::new(Inner {
				channel,
				options,
				cursor,
				saved_at: 0,
				endpoint_ix: 0,
				backoff: MIN_BACKOFF_MS,
				stopped: false,
				generation: 0,
				ws: None,
				timer: None,
				connect_timer: None,
				opened_at: None,
				emit: Rc::new(emit),
				_onopen: None,
				_onmessage: None,
				_onclose: None,
			})),
		};
		s.connect();
		s
	}

	pub fn options(&self) -> LiveOptions {
		self.inner.borrow().options.clone()
	}

	/// Changes what is streamed (sent at once when connected).
	pub fn update_options(&self, o: LiveOptions) {
		let mut i = self.inner.borrow_mut();
		if i.options == o {
			return;
		}
		let needs_url = i.options.wanted_dids.is_empty() != o.wanted_dids.is_empty();
		i.options = o;
		if needs_url {
			// `requireHello` is part of the URL: reconnect.
			drop(i);
			self.reconnect_now();
			return;
		}
		if let Some(ws) = &i.ws
			&& ws.ready_state() == WebSocket::OPEN
		{
			let _ = ws.send_with_str(&options_update(&i.options));
		}
	}

	pub fn stop(&self) {
		let mut i = self.inner.borrow_mut();
		i.stopped = true;
		i.timer = None;
		i.connect_timer = None;
		i.generation += 1;
		if let Some(ws) = i.ws.take() {
			let _ = ws.close();
		}
		Self::save_cursor(&mut i, true);
	}

	fn reconnect_now(&self) {
		{
			let mut i = self.inner.borrow_mut();
			i.generation += 1;
			i.timer = None;
			if let Some(ws) = i.ws.take() {
				let _ = ws.close();
			}
		}
		self.connect();
	}

	fn save_cursor(i: &mut Inner, force: bool) {
		let (Some(channel), Some(cursor)) = (i.channel.clone(), i.cursor) else { return };
		let now = now_ms();
		if force || now - i.saved_at >= CURSOR_SAVE_MS {
			i.saved_at = now;
			let _ = LocalStorage::set(cursor_key(&channel), cursor);
		}
	}

	fn connect(&self) {
		let mut i = self.inner.borrow_mut();
		if i.stopped {
			return;
		}
		i.generation += 1;
		let generation = i.generation;
		let base = ENDPOINTS[i.endpoint_ix % ENDPOINTS.len()];
		let resume = i.cursor.map(|c| (c - REWIND_US).max(0));
		let url = subscribe_url(base, &i.options, resume);
		let ws = match WebSocket::new(&url) {
			Ok(ws) => ws,
			Err(_) => {
				drop(i);
				self.schedule_retry(generation, "connect: could not open a socket".into(), false);
				return;
			}
		};
		i.opened_at = None;

		let me = self.clone();
		let onopen = Closure::<dyn FnMut()>::new(move || {
			let mut i = me.inner.borrow_mut();
			if i.generation != generation || i.stopped {
				return;
			}
			i.connect_timer = None;
			if let Some(ws) = &i.ws
				&& !i.options.wanted_dids.is_empty()
			{
				let _ = ws.send_with_str(&options_update(&i.options));
			}
			i.opened_at = Some(now_ms());
			let emit = i.emit.clone();
			drop(i);
			emit(LiveEvent::Connected { endpoint: base.to_string() });
		});
		let me = self.clone();
		let onmessage = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
			let Some(text) = ev.data().as_string() else { return };
			let Some(event) = parse_frame(&text) else { return };
			let mut i = me.inner.borrow_mut();
			if i.generation != generation || i.stopped {
				return;
			}
			let t = match &event {
				LiveEvent::Commit(c) => c.time_us,
				LiveEvent::Other { time_us } => *time_us,
				_ => return,
			};
			i.cursor = Some(t);
			Self::save_cursor(&mut i, false);
			let emit = i.emit.clone();
			drop(i);
			if matches!(event, LiveEvent::Commit(_)) {
				emit(event);
			}
		});
		let me = self.clone();
		let onclose = Closure::<dyn FnMut(CloseEvent)>::new(move |ev: CloseEvent| {
			let opened = me.inner.borrow().opened_at;
			let reason = match opened {
				Some(_) if ev.code() != 1006 => format!("closed: {}", ev.reason()),
				Some(_) => "read: socket error".into(),
				None => "connect: socket error".into(),
			};
			let stable = opened.is_some_and(|t| now_ms() - t >= STABLE_CONNECTION_MS);
			me.schedule_retry(generation, reason, stable);
		});
		ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
		ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
		ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));
		i.ws = Some(ws);
		i._onopen = Some(onopen);
		i._onmessage = Some(onmessage);
		i._onclose = Some(onclose);
		// A handshake that hangs counts as a failed connect.
		let me = self.clone();
		i.connect_timer = Some(Timeout::new(CONNECT_TIMEOUT_MS, move || {
			let i = me.inner.borrow();
			if i.generation == generation
				&& i.opened_at.is_none()
				&& let Some(ws) = &i.ws
			{
				let _ = ws.close();
			}
		}));
	}

	fn schedule_retry(&self, generation: u64, reason: String, stable: bool) {
		let mut i = self.inner.borrow_mut();
		if i.generation != generation || i.stopped {
			return;
		}
		i.ws = None;
		i.connect_timer = None;
		// Only a connection that held resets the backoff; otherwise try the next endpoint.
		if stable {
			i.backoff = MIN_BACKOFF_MS;
		} else {
			i.endpoint_ix += 1;
		}
		let retry = i.backoff;
		i.backoff = (i.backoff * 2).min(MAX_BACKOFF_MS);
		Self::save_cursor(&mut i, true);
		let me = self.clone();
		i.timer = Some(Timeout::new(retry, move || me.connect()));
		let emit = i.emit.clone();
		drop(i);
		emit(LiveEvent::Disconnected { reason, retry_in_ms: retry });
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn urls_and_hello() {
		let o = LiveOptions {
			wanted_collections: vec!["a.b.c".into()],
			wanted_dids: vec!["did:plc:x".into()],
		};
		assert_eq!(
			subscribe_url("wss://h/subscribe", &o, Some(5)),
			"wss://h/subscribe?wantedCollections=a.b.c&requireHello=true&cursor=5"
		);
		let none = LiveOptions::default();
		assert_eq!(subscribe_url("wss://h/subscribe", &none, None), "wss://h/subscribe");
		assert!(options_update(&o).contains("\"wantedDids\":[\"did:plc:x\"]"));
	}

	#[test]
	fn frames() {
		let f = r#"{"did":"did:plc:a","time_us":10,"kind":"commit","commit":{"rev":"r","operation":"create","collection":"a.b.c","rkey":"k","cid":"c","record":{"x":1}}}"#;
		match parse_frame(f) {
			Some(LiveEvent::Commit(c)) => {
				assert_eq!(c.uri, "at://did:plc:a/a.b.c/k");
				assert_eq!(c.cid.as_deref(), Some("c"));
			}
			other => panic!("{other:?}"),
		}
		assert_eq!(
			parse_frame(
				r#"{"did":"did:plc:a","time_us":10,"kind":"account","account":{"active":true}}"#
			),
			Some(LiveEvent::Other { time_us: 10 })
		);
		assert_eq!(parse_frame(r#"{"did":"did:plc:a","time_us":-1,"kind":"commit"}"#), None);
		assert!(is_channel_name("automations-abc"));
		assert!(!is_channel_name("Bad"));
	}
}
