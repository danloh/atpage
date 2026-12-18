//! The Feed's live channel (atpage-app's `channel.ts` and `backfill.ts`):
//! one Jetstream connection that keeps the Following sources' records
//! current in the record index, so a page reads each covered source from
//! the cache instead of its PDS.
//!
//! - Accounts: the viewer and the follows holding one of the Feed's
//!   collections (the saved source list). Past Jetstream's
//!   [`MAX_WANTED_DIDS`] the connection streams the collections whole and
//!   keeps only those accounts' commits ([`stream_options`]); the Feed's
//!   collections are small next to the network, so that costs little.
//! - Coverage (since when each source is current) is kept per DID and
//!   collection ([`Coverage`]): a new follow or app only starts over for
//!   itself.
//! - Offered to pages only once the replay has caught up: until then the
//!   cache may lack what happened while the app was closed.
//! - Restart (no replayable cursor: a new device, or closed for longer than
//!   Jetstream's history): the channel replays the last hour and a second
//!   connection backfills from 11.5 hours back, so pages know every source
//!   from coverage alone instead of reading each one's head.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use gloo::timers::callback::Interval;

use super::coverage::{Coverage, DEEP_REPLAY_MS, RECENT_REPLAY_MS, REPLAY_HORIZON_MS, replayable};
use super::persist;
use crate::core::feed::RawRecord;
use crate::xrpc::jetstream::{
	Commit, LiveEvent, LiveOptions, LiveStream, MAX_WANTED_DIDS, saved_cursor,
};
use crate::xrpc::now_ms;

pub const CHANNEL: &str = "atfeed";
const COVERAGE_KEY: &str = "coverage:atfeed";
/// How long a page waits at most for the replay to catch up...
const FRESH_WAIT_MS: i64 = 2_000;
/// ...after a restart, while the last hour is replayed.
const RESTART_WAIT_MS: i64 = 8_000;
/// How long a page waits at most for a channel being set up.
const ENSURE_WAIT_MS: i64 = 3_000;
/// The stream is caught up once an event is this close to now, or once it
/// has been quiet this long after connecting.
const CAUGHT_UP_LAG_MS: i64 = 5_000;
const CAUGHT_UP_QUIET_MS: i64 = 1_500;
/// A backfill is through after this much quiet past its scan budget, and
/// gives up after [`BACKFILL_MAX_MS`].
const BACKFILL_QUIET_MS: i64 = 2_000;
const BACKFILL_MAX_MS: i64 = 5 * 60 * 1000;

// ---- Pure ----

/// What the channel keeps for `viewer` and their sources' DIDs, any number
/// of them (`None` without collections). See [`stream_options`] for what
/// the connection asks Jetstream for.
pub fn channel_want(viewer: &str, dids: &[String], collections: &[String]) -> Option<LiveOptions> {
	let mut d: Vec<String> = dids.iter().filter(|x| x.starts_with("did:")).cloned().collect();
	d.push(viewer.to_string());
	d.sort();
	d.dedup();
	let mut c = collections.to_vec();
	c.sort();
	c.dedup();
	(!c.is_empty()).then_some(LiveOptions { wanted_collections: c, wanted_dids: d })
}

/// What a connection asks Jetstream for to keep `want`: its DIDs, or past
/// Jetstream's limit every account (the commits are then filtered here,
/// see [`keeps`]).
pub fn stream_options(want: &LiveOptions) -> LiveOptions {
	if want.wanted_dids.len() <= MAX_WANTED_DIDS {
		return want.clone();
	}
	LiveOptions { wanted_collections: want.wanted_collections.clone(), wanted_dids: Vec::new() }
}

/// The DIDs whose commits are kept from a connection that streams every
/// account (`None`: Jetstream filters them).
fn did_filter(want: &LiveOptions) -> Option<Rc<HashSet<String>>> {
	(want.wanted_dids.len() > MAX_WANTED_DIDS)
		.then(|| Rc::new(want.wanted_dids.iter().cloned().collect()))
}

/// Whether a commit from `did` is one the channel keeps.
fn keeps(filter: Option<&HashSet<String>>, did: &str) -> bool {
	filter.is_none_or(|f| f.contains(did))
}

/// Whether the stream has caught up with the present.
#[derive(Debug, Default, Clone)]
pub struct ReplayWatch {
	connected_at: Option<i64>,
	last_event_at: Option<i64>,
	caught: bool,
}

impl ReplayWatch {
	pub fn connected(&mut self, now: i64) {
		self.connected_at = Some(now);
		self.last_event_at = None;
	}

	pub fn disconnected(&mut self) {
		self.connected_at = None;
	}

	pub fn event(&mut self, time_us: i64, now: i64) {
		self.last_event_at = Some(now);
		if now - time_us / 1000 <= CAUGHT_UP_LAG_MS {
			self.caught = true;
		}
	}

	pub fn caught_up(&mut self, now: i64) -> bool {
		if !self.caught
			&& let Some(c) = self.connected_at
			&& now - self.last_event_at.unwrap_or(c).max(c) >= CAUGHT_UP_QUIET_MS
		{
			self.caught = true;
		}
		self.caught
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackfillState {
	Running,
	Through,
	GiveUp,
}

/// How long Jetstream may take to scan `window_ms` of history.
pub fn scan_budget_ms(window_ms: i64) -> i64 {
	(window_ms * 6_000 / 3_600_000).max(5_000)
}

/// Whether a backfill up to `until_ms` is through.
#[derive(Debug, Clone)]
pub struct BackfillWatch {
	until_us: i64,
	budget: i64,
	started: i64,
	connected: Option<i64>,
	last_event: Option<i64>,
}

impl BackfillWatch {
	pub fn new(until_ms: i64, window_ms: i64, now: i64) -> Self {
		BackfillWatch {
			until_us: until_ms * 1000,
			budget: scan_budget_ms(window_ms),
			started: now,
			connected: None,
			last_event: None,
		}
	}

	pub fn connected(&mut self, now: i64) {
		self.connected.get_or_insert(now);
	}

	/// The budget and the quiet time start again at the next connection.
	pub fn disconnected(&mut self) {
		self.connected = None;
		self.last_event = None;
	}

	pub fn event(&mut self, time_us: i64, now: i64) -> BackfillState {
		self.last_event = Some(now);
		if time_us >= self.until_us { BackfillState::Through } else { self.tick(now) }
	}

	pub fn tick(&self, now: i64) -> BackfillState {
		if now - self.started >= BACKFILL_MAX_MS {
			return BackfillState::GiveUp;
		}
		let Some(c) = self.connected else { return BackfillState::Running };
		let quiet = now - self.last_event.unwrap_or(c);
		if now - c >= self.budget && quiet >= BACKFILL_QUIET_MS {
			BackfillState::Through
		} else {
			BackfillState::Running
		}
	}
}

// ---- Runtime ----

struct Backfill {
	generation: u64,
	stream: LiveStream,
	/// Records the live stream changed meanwhile (the backfill leaves them).
	touched: HashSet<String>,
	from_ms: i64,
	back_ms: i64,
	watch: BackfillWatch,
	_timer: Interval,
}

struct Channel {
	viewer: String,
	want: LiveOptions,
	/// See [`did_filter`]; shared with the backfill.
	filter: Option<Rc<HashSet<String>>>,
	stream: LiveStream,
	coverage: Coverage,
	replay: ReplayWatch,
	/// How long the next page waits for the replay.
	wait_ms: i64,
	backfill: Option<Backfill>,
}

thread_local! {
	static CH: RefCell<Option<Channel>> = const { RefCell::new(None) };
	static ENSURING: Cell<u32> = const { Cell::new(0) };
	static GENERATION: Cell<u64> = const { Cell::new(0) };
}

fn save_coverage(c: &Coverage) {
	let json = c.to_json();
	leptos::task::spawn_local(
		async move { crate::helper::cache_db::put(COVERAGE_KEY, &json).await },
	);
}

/// Writes a commit into the index.
fn apply(c: &Commit) {
	persist::with(|ix| {
		if c.operation == "delete" {
			ix.delete(&c.uri);
		} else if let Some(value) = &c.record {
			let rec = RawRecord {
				uri: c.uri.clone(),
				cid: c.cid.clone().unwrap_or_default(),
				value: value.clone(),
			};
			ix.put_records(&c.did, &c.collection, &[rec], now_ms());
		}
	});
	persist::schedule_flush();
}

fn on_live(ev: LiveEvent) {
	let now = now_ms();
	let kept = CH.with(|ch| {
		let mut ch = ch.borrow_mut();
		let Some(ch) = ch.as_mut() else { return false };
		match &ev {
			LiveEvent::Connected { .. } => ch.replay.connected(now),
			LiveEvent::Disconnected { .. } => ch.replay.disconnected(),
			LiveEvent::Commit(c) => {
				// Any commit shows how far the replay has got.
				ch.replay.event(c.time_us, now);
				if !keeps(ch.filter.as_deref(), &c.did) {
					return false;
				}
				if let Some(b) = ch.backfill.as_mut() {
					b.touched.insert(c.uri.clone());
				}
				return true;
			}
			LiveEvent::Other { time_us } => ch.replay.event(*time_us, now),
		}
		false
	});
	if let (true, LiveEvent::Commit(c)) = (kept, &ev) {
		apply(c);
	}
}

/// Ends backfill `generation` (through: its window counts as covered).
fn end_backfill(generation: u64, state: BackfillState) {
	CH.with(|ch| {
		let mut ch = ch.borrow_mut();
		let Some(ch) = ch.as_mut() else { return };
		if ch.backfill.as_ref().map(|b| b.generation) != Some(generation) {
			return;
		}
		let b = ch.backfill.take().expect("checked");
		b.stream.stop();
		if state == BackfillState::Through {
			ch.coverage = ch.coverage.backfilled(b.from_ms, b.back_ms);
			save_coverage(&ch.coverage);
		}
	});
}

fn on_backfill(generation: u64, ev: LiveEvent) {
	let now = now_ms();
	let mut write = None;
	let state = CH.with(|ch| {
		let mut ch = ch.borrow_mut();
		let ch = ch.as_mut()?;
		let filter = ch.filter.clone();
		let b = ch.backfill.as_mut().filter(|b| b.generation == generation)?;
		match ev {
			LiveEvent::Connected { .. } => {
				b.watch.connected(now);
				None
			}
			LiveEvent::Disconnected { .. } => {
				b.watch.disconnected();
				None
			}
			LiveEvent::Commit(c) => {
				if c.time_us < b.from_ms * 1000
					&& keeps(filter.as_deref(), &c.did)
					&& !b.touched.contains(&c.uri)
				{
					write = Some(c.clone());
				}
				Some(b.watch.event(c.time_us, now))
			}
			LiveEvent::Other { time_us } => Some(b.watch.event(time_us, now)),
		}
	});
	if let Some(c) = write {
		apply(&c);
	}
	if let Some(s) = state.filter(|s| *s != BackfillState::Running) {
		end_backfill(generation, s);
	}
}

/// Starts the backfill of `[back_ms, from_ms)` on its own connection.
fn start_backfill(want: &LiveOptions, from_ms: i64, back_ms: i64) -> Backfill {
	let generation = GENERATION.with(|g| {
		g.set(g.get() + 1);
		g.get()
	});
	let stream =
		LiveStream::start_at(None, stream_options(want), Some(back_ms * 1000), move |ev| {
			on_backfill(generation, ev)
		});
	let timer = Interval::new(1_000, move || {
		let state = CH.with(|ch| {
			ch.borrow()
				.as_ref()
				.and_then(|c| c.backfill.as_ref())
				.filter(|b| b.generation == generation)
				.map(|b| b.watch.tick(now_ms()))
		});
		if let Some(s) = state.filter(|s| *s != BackfillState::Running) {
			end_backfill(generation, s);
		}
	});
	Backfill {
		generation,
		stream,
		touched: HashSet::new(),
		from_ms,
		back_ms,
		watch: BackfillWatch::new(from_ms, from_ms - back_ms, now_ms()),
		_timer: timer,
	}
}

/// Stops the channel (signed out, another account); a later
/// [`ensure`] starts it again.
pub fn stop() {
	if let Some(ch) = CH.with(|c| c.borrow_mut().take()) {
		ch.stream.stop();
		if let Some(b) = ch.backfill {
			b.stream.stop();
		}
	}
}

/// Runs the channel for `viewer`'s sources of `collections` (an unchanged
/// subscription is left alone). Call after a Following page: the source
/// list it saved names the accounts.
pub async fn ensure(viewer: &str, collections: &[String]) {
	if viewer.is_empty() {
		return;
	}
	ENSURING.with(|e| e.set(e.get() + 1));
	let dids = crate::feed::gather::saved_source_dids(viewer).await;
	let stored = crate::helper::cache_db::get::<String>(COVERAGE_KEY).await;
	ENSURING.with(|e| e.set(e.get().saturating_sub(1)));
	let Some(dids) = dids else { return };
	let Some(want) = channel_want(viewer, &dids, collections) else {
		stop();
		return;
	};
	let now = now_ms();
	// Running for this viewer: only what it streams changes.
	let updated = CH.with(|ch| {
		let mut ch = ch.borrow_mut();
		match ch.as_mut() {
			Some(c) if c.viewer == viewer => {
				if c.want != want {
					c.stream.update_options(stream_options(&want));
					c.filter = did_filter(&want);
					c.coverage = c.coverage.subscribe(&want, now);
					c.want = want.clone();
					save_coverage(&c.coverage);
				}
				true
			}
			_ => false,
		}
	});
	if updated {
		return;
	}
	stop();
	let coverage = Coverage::parse(stored.as_deref());
	let cursor = saved_cursor(CHANNEL);
	let (coverage, stream, wait_ms, backfill) = if replayable(cursor, now) {
		let stream =
			LiveStream::start(Some(CHANNEL), stream_options(&want), REPLAY_HORIZON_MS, on_live);
		(coverage.subscribe(&want, now), stream, FRESH_WAIT_MS, None)
	} else {
		let from = now - RECENT_REPLAY_MS;
		let stream =
			LiveStream::start_at(Some(CHANNEL), stream_options(&want), Some(from * 1000), on_live);
		let backfill = start_backfill(&want, from, now - DEEP_REPLAY_MS);
		(coverage.restart(&want, from), stream, RESTART_WAIT_MS, Some(backfill))
	};
	save_coverage(&coverage);
	CH.with(|ch| {
		*ch.borrow_mut() = Some(Channel {
			viewer: viewer.to_string(),
			filter: did_filter(&want),
			want,
			stream,
			coverage,
			replay: ReplayWatch::default(),
			wait_ms,
			backfill,
		})
	});
}

async fn sleep(ms: u32) {
	gloo::timers::future::TimeoutFuture::new(ms).await;
}

/// The coverage a page of `collections` may trust (`None`: none), once the
/// replay has caught up (waiting a little for it, and for a channel being set up).
pub async fn fresh(collections: &[String]) -> Option<Coverage> {
	let start = now_ms();
	while ENSURING.with(Cell::get) > 0 && now_ms() - start < ENSURE_WAIT_MS {
		sleep(100).await;
	}
	let wait = CH.with(|ch| {
		let mut ch = ch.borrow_mut();
		let c = ch.as_mut()?;
		if !collections.iter().any(|n| c.want.wanted_collections.contains(n)) {
			return None;
		}
		Some(std::mem::replace(&mut c.wait_ms, FRESH_WAIT_MS))
	})?;
	let start = now_ms();
	loop {
		let caught =
			CH.with(|ch| ch.borrow_mut().as_mut().map(|c| c.replay.caught_up(now_ms())))?;
		if caught {
			return coverage();
		}
		if now_ms() - start >= wait {
			return None;
		}
		sleep(100).await;
	}
}

/// The channel's coverage now (`None` when it is not running).
pub fn coverage() -> Option<Coverage> {
	CH.with(|ch| ch.borrow().as_ref().map(|c| c.coverage.clone()))
}

pub fn backfilling() -> bool {
	CH.with(|ch| ch.borrow().as_ref().is_some_and(|c| c.backfill.is_some()))
}

/// Waits until the backfill (if any) ends, at most `ms`.
pub async fn wait_backfill(ms: u32) {
	let start = now_ms();
	while backfilling() && now_ms() - start < i64::from(ms) {
		sleep(250).await;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn want_is_sorted_and_filtered_past_the_limit() {
		let w = channel_want(
			"did:me",
			&["did:b".into(), "did:a".into(), "x".into(), "did:a".into()],
			&["c.d".into(), "a.b".into()],
		)
		.unwrap();
		assert_eq!(w.wanted_dids, ["did:a", "did:b", "did:me"]);
		assert_eq!(w.wanted_collections, ["a.b", "c.d"]);
		assert!(channel_want("did:me", &[], &[]).is_none());
		assert_eq!(stream_options(&w), w);
		assert!(did_filter(&w).is_none());
		assert!(keeps(None, "did:x"));
		// Past Jetstream's limit: every account streamed, the wanted ones kept.
		let many: Vec<String> = (0..MAX_WANTED_DIDS).map(|i| format!("did:plc:{i}")).collect();
		let w = channel_want("did:me", &many, &["a.b".into()]).unwrap();
		assert_eq!(w.wanted_dids.len(), MAX_WANTED_DIDS + 1);
		let s = stream_options(&w);
		assert!(s.wanted_dids.is_empty());
		assert_eq!(s.wanted_collections, ["a.b"]);
		let f = did_filter(&w).unwrap();
		assert!(keeps(Some(&f), "did:plc:42") && keeps(Some(&f), "did:me"));
		assert!(!keeps(Some(&f), "did:plc:stranger"));
	}

	#[test]
	fn replay_catches_up() {
		let now = 100_000_000;
		let mut r = ReplayWatch::default();
		assert!(!r.caught_up(now));
		r.connected(now);
		// An old event (an hour back): still replaying.
		r.event((now - 3_600_000) * 1000, now + 100);
		assert!(!r.caught_up(now + 200));
		// An event close to now.
		r.event((now + 150) * 1000, now + 200);
		assert!(r.caught_up(now + 200));
		// Or quiet after connecting.
		let mut q = ReplayWatch::default();
		q.connected(now);
		assert!(!q.caught_up(now + 1_000));
		assert!(q.caught_up(now + CAUGHT_UP_QUIET_MS));
	}

	#[test]
	fn backfill_through_or_given_up() {
		let mut w = BackfillWatch::new(10_000, 3_600_000, 0);
		assert_eq!(w.tick(1), BackfillState::Running);
		w.connected(0);
		assert_eq!(w.event(9_000_000, 10), BackfillState::Running);
		assert_eq!(w.event(10_000_000, 20), BackfillState::Through);
		let mut q = BackfillWatch::new(i64::MAX / 2_000, 3_600_000, 0);
		q.connected(0);
		assert_eq!(q.tick(5_999), BackfillState::Running);
		assert_eq!(q.tick(6_000 + BACKFILL_QUIET_MS), BackfillState::Through);
		assert_eq!(q.tick(BACKFILL_MAX_MS), BackfillState::GiveUp);
		assert_eq!(scan_budget_ms(1), 5_000);
	}
}
