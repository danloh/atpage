//! The automation runner: runs the signed-in account's automations in this tab while it is open.
//!
//! - Loads the account's automations and keeps those that validate, are
//!   enabled and not disabled on this device.
//! - Streams the triggers' collections from Jetstream, filtered to the owner
//!   and the listed accounts (a named channel: it resumes from its cursor,
//!   no further back than the catch-up window).
//! - Checks schedules every minute, and then polls the owner's notifications
//!   when a notification trigger needs them.
//! - Runs each automation's runs one at a time (up to [`MAX_CONCURRENCY`]
//!   automations at once; manual and scheduled runs first), logs each run,
//!   enforces the rate windows (a breach disables the automation on this
//!   device until it is edited), skips events of its own writes and sources
//!   already handled, and retries failures that may pass.
//! - One tab per account runs them (a Web Lock); the others wait.
//! - One device per account runs them: the tab holding the Web Lock runs them
//!   only while this device holds the account's runner lease ([`super::lease`]);
//!   "Run here instead" takes it over.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};

use futures::future::LocalBoxFuture;
use gloo::timers::callback::{Interval, Timeout};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use super::effects::{WebEffects, list_notifications};
use super::engine::limits::{MAX_CATCH_UP_MS, RateWindow, UsageKind, UsageWindow};
use super::engine::matching::{
	event_source_key, is_stale, matches_event, notification_event, notification_reasons,
	schedule_due, schedule_slot, stream_wants,
};
use super::engine::rkey::fnv1a;
use super::engine::run::{RunInput, RunResult, RunSource, RunStatus, WriteOutcome, run_automation};
use super::engine::types::{Automation, SourceEvent, Trigger};
use super::engine::validate::{ValidateOptions, validate_record};
use super::lease::{Claim, LEASE_MS, PdsLease, RENEW_MS, RETRY_MS, claim, device_id, release};
use super::log::{self, RunLogEntry};
use super::records;
use super::state::store::{self, Shared};
use super::state::{Disabled, PendingRetry};
use crate::core::time::parse_datetime_ms;
use crate::xrpc::jetstream::{LiveEvent, LiveOptions, LiveStream, MAX_WANTED_DIDS};
use crate::xrpc::now_ms;

pub const SCHEDULE_TICK_MS: u32 = 60_000;
/// A run its first condition stopped is logged at most this often per automation.
pub const GATED_LOG_EVERY_MS: i64 = 60_000;
const PENDING_WRITE_TTL_MS: i64 = 30_000;
pub const MAX_EVENT_ATTEMPTS: u32 = 3;
pub const RETRY_BACKOFF_MS: [i64; 3] = [15_000, 60_000, 5 * 60_000];
const RETRY_BLOCKED_MS: i64 = 5_000;
pub const MAX_QUEUE_DEPTH: usize = 100;
pub const MAX_CONCURRENCY: usize = 4;
pub const NOTIFICATION_PAGE_LIMIT: usize = 50;
pub const MAX_NOTIFICATION_PAGES: usize = 4;
pub const NOTIFICATION_OVERLAP_MS: i64 = 10_000;

/// The account's stream channel (its own cursor).
pub fn channel_name(did: &str) -> String {
	format!("automations-{:08x}", fnv1a(did))
}

/// Why an automation does not run on this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idle {
	Invalid,
	Disabled,
	DeviceDisabled,
	Manual,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
	pub uri: String,
	pub cid: String,
	pub value: Value,
	pub automation: Option<Automation>,
	pub issues: Vec<String>,
	pub idle: Option<Idle>,
	/// Why the device disabled it (rate caps).
	pub disabled: Option<Disabled>,
}

impl Loaded {
	pub fn name(&self) -> String {
		self.automation
			.as_ref()
			.map(|a| a.name.clone())
			.or_else(|| self.value.get("name").and_then(Value::as_str).map(str::to_string))
			.unwrap_or_else(|| "(unnamed)".into())
	}
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Phase {
	/// The device switch is off.
	#[default]
	Off,
	/// Another tab of this browser runs them.
	Waiting,
	/// Checking which device runs them (the lease).
	Claiming,
	/// Another device holds the lease, until then (ms).
	Elsewhere(i64),
	Running,
}

/// What the screens show.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
	pub did: String,
	/// This device's state is read (the switch can be used).
	pub ready: bool,
	pub phase: Phase,
	pub run_here: bool,
	pub loaded: Vec<Loaded>,
	pub loading: bool,
	pub error: Option<String>,
	pub stream: Option<String>,
}

struct Job {
	automation: String,
	run: Box<dyn FnOnce() -> LocalBoxFuture<'static, ()>>,
}

struct Inner {
	did: String,
	store: Shared,
	loaded: Vec<Loaded>,
	loaded_once: bool,
	loading: bool,
	error: Option<String>,
	running: bool,
	phase: Phase,
	generation: u64,
	stream: Option<LiveStream>,
	stream_state: Option<String>,
	tick: Option<Interval>,
	retry_timer: Option<Timeout>,
	polling: bool,
	handled: HashMap<String, i64>,
	polled: bool,
	high: VecDeque<Job>,
	normal: VecDeque<Job>,
	in_flight: HashSet<String>,
	queued_events: HashSet<String>,
	active: usize,
	last_backpressure: i64,
	pending_writes: HashMap<String, i64>,
	rates: HashMap<String, RateWindow>,
	usage: HashMap<String, (UsageWindow, UsageWindow)>,
	gated_logged: HashMap<String, i64>,
	lock_release: Option<js_sys::Function>,
	lock_abort: Option<JsValue>,
	ready: bool,
	/// This device's lease id for the account.
	device: String,
	/// Bumped to end the lease loop.
	lease_gen: u64,
	lease_wake: Option<futures::channel::oneshot::Sender<()>>,
	take_over: bool,
	/// When this device's lease, as last written, ends (0: not held).
	held_until: i64,
}

#[derive(Clone)]
pub struct Runner(Rc<RefCell<Inner>>);

thread_local! {
	static RUNNER: RefCell<Option<Runner>> = const { RefCell::new(None) };
	static VERSION: std::cell::OnceCell<RwSignal<u64>> = const { std::cell::OnceCell::new() };
}

/// Bumped on every change the screens show.
pub fn version() -> RwSignal<u64> {
	VERSION.with(|v| {
		*v.get_or_init(|| {
			let caller = Owner::current();
			let owner = Owner::new_root(None);
			let s = owner.with(|| RwSignal::new(0));
			std::mem::forget(owner);
			if let Some(c) = caller {
				c.set();
			}
			s
		})
	})
}

fn changed() {
	version().update(|v| *v += 1);
}

/// The runner of the signed-in account, if any.
pub fn current() -> Option<Runner> {
	RUNNER.with(|r| r.borrow().clone())
}

/// What the screens show (tracks changes).
pub fn snapshot() -> Snapshot {
	version().track();
	match current() {
		Some(r) => r.snapshot(),
		None => Snapshot::default(),
	}
}

/// Follows the session: a runner per signed-in account, started when this
/// device's switch is on.
pub fn sync_session(did: Option<String>) {
	let same = current().is_some_and(|r| Some(r.did()) == did);
	if same {
		return;
	}
	if let Some(old) = RUNNER.with(|r| r.borrow_mut().take()) {
		old.stop();
	}
	if let Some(did) = did {
		let r = Runner::new(&did);
		RUNNER.with(|slot| *slot.borrow_mut() = Some(r.clone()));
		spawn_local(async move {
			let st = r.store();
			store::load(&st).await;
			if !current().is_some_and(|c| Rc::ptr_eq(&c.0, &r.0)) {
				return;
			}
			r.0.borrow_mut().ready = true;
			changed();
			let run_here = st.borrow().state.run_here == Some(true);
			if run_here {
				r.acquire();
			} else {
				r.load().await;
			}
		});
	}
	changed();
}

/// Before signing out: stops the automations and gives up this device's
/// lease while `auth` still works (a write after sign-out would fail and
/// leave other devices locked out until the lease expires). Waits at most
/// 3 s. Stops at once; the returned future gives up the lease.
pub fn release_for_logout(auth: crate::resources::auth::AuthData) -> impl Future<Output = ()> {
	let release = RUNNER.with(|r| r.borrow_mut().take()).and_then(|old| old.shut(Some(auth)));
	changed();
	async move {
		if let Some(release) = release {
			let timer = gloo::timers::future::TimeoutFuture::new(3_000);
			futures::future::select(release, timer).await;
		}
	}
}

fn idle_of(a: &Automation, store: &Shared, uri: &str, cid: &str) -> Option<Idle> {
	if !a.enabled() {
		Some(Idle::Disabled)
	} else if store.borrow().state.disabled_for(uri, cid).is_some() {
		Some(Idle::DeviceDisabled)
	} else if matches!(a.trigger, Trigger::Manual(_)) {
		Some(Idle::Manual)
	} else {
		None
	}
}

impl Runner {
	fn new(did: &str) -> Self {
		Runner(Rc::new(RefCell::new(Inner {
			did: did.to_string(),
			store: store::empty(did),
			loaded: Vec::new(),
			loaded_once: false,
			loading: false,
			error: None,
			running: false,
			phase: Phase::Off,
			generation: 0,
			stream: None,
			stream_state: None,
			tick: None,
			retry_timer: None,
			polling: false,
			handled: HashMap::new(),
			polled: false,
			high: VecDeque::new(),
			normal: VecDeque::new(),
			in_flight: HashSet::new(),
			queued_events: HashSet::new(),
			active: 0,
			last_backpressure: 0,
			pending_writes: HashMap::new(),
			rates: HashMap::new(),
			usage: HashMap::new(),
			gated_logged: HashMap::new(),
			lock_release: None,
			lock_abort: None,
			ready: false,
			device: device_id(did),
			lease_gen: 0,
			lease_wake: None,
			take_over: false,
			held_until: 0,
		})))
	}

	fn weak(&self) -> Weak<RefCell<Inner>> {
		Rc::downgrade(&self.0)
	}

	pub fn did(&self) -> String {
		self.0.borrow().did.clone()
	}

	pub fn store(&self) -> Shared {
		self.0.borrow().store.clone()
	}

	pub fn snapshot(&self) -> Snapshot {
		let i = self.0.borrow();
		Snapshot {
			did: i.did.clone(),
			ready: i.ready,
			phase: i.phase.clone(),
			run_here: i.store.borrow().state.run_here == Some(true),
			loaded: i.loaded.clone(),
			loading: i.loading,
			error: i.error.clone(),
			stream: i.stream_state.clone(),
		}
	}

	fn active(&self) -> Vec<Loaded> {
		self.0
			.borrow()
			.loaded
			.iter()
			.filter(|l| l.idle.is_none() && l.automation.is_some())
			.cloned()
			.collect()
	}

	// ---- The device switch and the tab lock ----

	/// Turns this device's switch on or off.
	pub fn set_run_here(&self, on: bool) {
		if !self.0.borrow().ready {
			return;
		}
		{
			let i = self.0.borrow();
			i.store.borrow_mut().state.run_here = Some(on);
			store::save_now(&i.store);
		}
		if on {
			self.acquire()
		} else {
			self.stop()
		}
		changed();
	}

	/// Waits for this account's Web Lock (one tab runs the automations), then starts.
	fn acquire(&self) {
		if self.0.borrow().lock_release.is_some() || self.0.borrow().phase == Phase::Waiting {
			return;
		}
		let locks = web_sys::window()
			.map(|w| w.navigator())
			.and_then(|n| js_sys::Reflect::get(&n, &"locks".into()).ok())
			.filter(|l| !l.is_undefined() && !l.is_null());
		let Some(locks) = locks else {
			// No Web Locks: run here anyway.
			self.0.borrow_mut().lock_release = Some(js_sys::Function::new_no_args(""));
			let me = self.clone();
			spawn_local(async move { me.lease_loop().await });
			return;
		};
		self.0.borrow_mut().phase = Phase::Waiting;
		changed();
		let weak = self.weak();
		let granted = Closure::once_into_js(move |_lock: JsValue| -> js_sys::Promise {
			let mut release = None;
			let held = js_sys::Promise::new(&mut |resolve, _| release = Some(resolve));
			match weak.upgrade() {
				Some(inner) => {
					let me = Runner(inner);
					me.0.borrow_mut().lock_release = release;
					me.0.borrow_mut().lock_abort = None;
					spawn_local(async move { me.lease_loop().await });
				}
				None => {
					if let Some(r) = release {
						let _ = r.call0(&JsValue::NULL);
					}
				}
			}
			held
		});
		let controller = js_sys::Reflect::get(&js_sys::global(), &"AbortController".into())
			.ok()
			.and_then(|c| c.dyn_into::<js_sys::Function>().ok())
			.and_then(|c| js_sys::Reflect::construct(&c, &js_sys::Array::new()).ok());
		let opts = js_sys::Object::new();
		if let Some(c) = &controller
			&& let Ok(signal) = js_sys::Reflect::get(c, &"signal".into())
		{
			let _ = js_sys::Reflect::set(&opts, &"signal".into(), &signal);
		}
		let name = format!("atpage-automations-{}", self.did());
		let request = js_sys::Reflect::get(&locks, &"request".into())
			.ok()
			.and_then(|f| f.dyn_into::<js_sys::Function>().ok());
		let Some(request) = request else { return };
		let p = request.call3(&locks, &name.into(), &opts, &granted);
		self.0.borrow_mut().lock_abort = controller;
		if let Ok(p) = p.and_then(|p| p.dyn_into::<js_sys::Promise>()) {
			// Aborting a wait rejects; nothing to report.
			spawn_local(async move {
				let _ = wasm_bindgen_futures::JsFuture::from(p).await;
			});
		}
	}

	fn release_lock(&self) {
		let (release, abort) = {
			let mut i = self.0.borrow_mut();
			(i.lock_release.take(), i.lock_abort.take())
		};
		if let Some(r) = release {
			let _ = r.call0(&JsValue::NULL);
		}
		if let Some(c) = abort
			&& let Ok(f) = js_sys::Reflect::get(&c, &"abort".into())
			&& let Ok(f) = f.dyn_into::<js_sys::Function>()
		{
			let _ = f.call0(&c);
		}
	}

	// ---- Lifecycle ----

	async fn start(&self) {
		if self.0.borrow().running {
			return;
		}
		let generation = {
			let mut i = self.0.borrow_mut();
			i.running = true;
			i.phase = Phase::Running;
			i.polled = false;
			i.handled.clear();
			i.generation += 1;
			i.generation
		};
		changed();
		self.load().await;
		if !self.live(generation) {
			return;
		}
		self.subscribe();
		self.check_schedules();
		let weak = self.weak();
		let tick = Interval::new(SCHEDULE_TICK_MS, move || {
			if let Some(inner) = weak.upgrade() {
				Runner(inner).check_schedules();
			}
		});
		self.0.borrow_mut().tick = Some(tick);
	}

	fn live(&self, generation: u64) -> bool {
		let i = self.0.borrow();
		i.running && i.generation == generation
	}

	/// Stops running here (stream, timers); the lock and lease stay.
	fn halt(&self) {
		let mut i = self.0.borrow_mut();
		i.generation += 1;
		i.running = false;
		i.tick = None;
		i.retry_timer = None;
		i.stream_state = None;
		if let Some(s) = i.stream.take() {
			s.stop();
		}
		store::save_now(&i.store);
	}

	/// Stops running here, ends the lease loop, gives up the lease and the lock.
	pub fn stop(&self) {
		if let Some(release) = self.shut(None) {
			spawn_local(release);
		}
	}

	/// [`Runner::stop`], returning the lease release (when this device holds
	/// the lease) for the caller to run, written with `auth` when given.
	fn shut(
		&self,
		auth: Option<crate::resources::auth::AuthData>,
	) -> Option<LocalBoxFuture<'static, ()>> {
		self.halt();
		let (held, device, did) = {
			let mut i = self.0.borrow_mut();
			i.phase = Phase::Off;
			i.lease_gen += 1;
			if let Some(w) = i.lease_wake.take() {
				let _ = w.send(());
			}
			let held = std::mem::take(&mut i.held_until) > 0;
			(held, i.device.clone(), i.did.clone())
		};
		self.release_lock();
		changed();
		held.then(|| {
			Box::pin(async move {
				if let Err(e) = release(&PdsLease { did, auth }, &device, now_ms()).await {
					leptos::logging::warn!("[atpage] automations: lease not released: {e}");
				}
			}) as LocalBoxFuture<'static, ()>
		})
	}

	// ---- The lease: which device runs them ----

	fn lease_live(&self, generation: u64) -> bool {
		let i = self.0.borrow();
		i.lease_gen == generation && i.lock_release.is_some()
	}

	/// While this tab holds the lock: runs the automations while this device
	/// holds the lease, renewing it; waits while another device holds it.
	async fn lease_loop(&self) {
		let (generation, device, did) = {
			let mut i = self.0.borrow_mut();
			i.lease_gen += 1;
			i.held_until = 0;
			i.phase = Phase::Claiming;
			(i.lease_gen, i.device.clone(), i.did.clone())
		};
		changed();
		let io = PdsLease { did, auth: None };
		while self.lease_live(generation) {
			let mut wait = RENEW_MS;
			let at = now_ms();
			let force = std::mem::take(&mut self.0.borrow_mut().take_over);
			let claimed = claim(&io, &device, at, force).await;
			if !self.lease_live(generation) {
				break;
			}
			match claimed {
				Ok(Claim::Held) => {
					self.0.borrow_mut().held_until = at + LEASE_MS;
					if !self.0.borrow().running {
						self.start().await;
					}
				}
				Ok(Claim::NotHeld { until_ms }) => {
					if self.0.borrow().running {
						self.halt();
					}
					self.0.borrow_mut().phase = Phase::Elsewhere(until_ms);
					// Check again once its lease would end, at most in an hour.
					wait = (until_ms - now_ms() + 5_000).clamp(60_000, RENEW_MS);
				}
				Err(e) => {
					// Offline: keep things as they are while the lease lasts. Once
					// it has ended, another device may hold it: stop rather than
					// run twice.
					leptos::logging::warn!("[atpage] automations: lease unavailable: {e}");
					wait = RETRY_MS;
					let ended = now_ms() >= self.0.borrow().held_until;
					if ended {
						if self.0.borrow().running {
							self.halt();
						}
						self.0.borrow_mut().phase = Phase::Claiming;
					}
				}
			}
			changed();
			self.sleep(wait).await;
		}
	}

	/// Waits `ms`, or less when woken ("Run here instead", stop).
	async fn sleep(&self, ms: i64) {
		let (tx, rx) = futures::channel::oneshot::channel();
		self.0.borrow_mut().lease_wake = Some(tx);
		let timer = gloo::timers::future::TimeoutFuture::new(ms.clamp(0, u32::MAX as i64) as u32);
		futures::future::select(timer, rx).await;
	}

	/// "Run here instead": claims the lease now, even another device's.
	pub fn take_over(&self) {
		let mut i = self.0.borrow_mut();
		i.take_over = true;
		if let Some(w) = i.lease_wake.take() {
			let _ = w.send(());
		}
	}

	/// Re-reads the automations (after an edit) and resubscribes.
	pub async fn reload(&self) {
		self.load().await;
		if self.0.borrow().running {
			self.subscribe();
			self.poll_notifications().await;
		}
	}

	pub async fn load(&self) {
		let did = {
			let mut i = self.0.borrow_mut();
			i.loading = true;
			i.did.clone()
		};
		changed();
		let records = records::list_automations(&did).await;
		let store = self.store();
		let mut i = self.0.borrow_mut();
		i.loading = false;
		match records {
			Err(e) => i.error = Some(format!("Could not read your automations: {e}")),
			Ok(records) => {
				i.error = None;
				i.loaded = records
					.into_iter()
					.map(|r| {
						let rkey = r.uri.rsplit('/').next().unwrap_or_default().to_string();
						match validate_record(&r.value, Some(&rkey), &ValidateOptions::default()) {
							Ok(a) => Loaded {
								idle: idle_of(&a, &store, &r.uri, &r.cid),
								disabled: store
									.borrow()
									.state
									.disabled_for(&r.uri, &r.cid)
									.cloned(),
								uri: r.uri,
								cid: r.cid,
								value: r.value,
								automation: Some(a),
								issues: vec![],
							},
							Err(issues) => Loaded {
								uri: r.uri,
								cid: r.cid,
								value: r.value,
								automation: None,
								issues: issues.iter().map(ToString::to_string).collect(),
								idle: Some(Idle::Invalid),
								disabled: None,
							},
						}
					})
					.collect();
				i.loaded_once = true;
				let uris: Vec<String> = i.loaded.iter().map(|l| l.uri.clone()).collect();
				store.borrow_mut().state.prune(&uris);
				store::save_soon(&store);
				for uri in uris {
					let st = store.borrow();
					i.rates.entry(uri.clone()).or_insert_with(|| {
						RateWindow::new(st.state.rate.get(&uri).map_or(&[], Vec::as_slice))
					});
					let usage = st.state.usage.get(&uri);
					let w = |k: &str| {
						UsageWindow::new(&usage.and_then(|u| u.get(k)).cloned().unwrap_or_default())
					};
					i.usage.entry(uri.clone()).or_insert_with(|| (w("reads"), w("calls")));
				}
			}
		}
		drop(i);
		changed();
	}

	// ---- Streams ----

	fn subscribe(&self) {
		if !self.0.borrow().running {
			return;
		}
		let list = self.active();
		let autos: Vec<&Automation> = list.iter().filter_map(|l| l.automation.as_ref()).collect();
		let did = self.did();
		// `follows` and `any` are off: no follows list, no unfiltered stream.
		let wants = stream_wants(&autos, &did, &HashSet::new(), MAX_WANTED_DIDS);
		let mut i = self.0.borrow_mut();
		match wants.filtered {
			Some((collections, dids)) => {
				let o = LiveOptions { wanted_collections: collections, wanted_dids: dids };
				match &i.stream {
					Some(s) => s.update_options(o),
					None => {
						let weak = self.weak();
						let s = LiveStream::start(
							Some(&channel_name(&did)),
							o,
							MAX_CATCH_UP_MS,
							move |e| {
								let Some(inner) = weak.upgrade() else { return };
								let r = Runner(inner);
								match e {
									LiveEvent::Commit(c) => {
										r.dispatch(SourceEvent {
											did: c.did,
											collection: c.collection,
											rkey: c.rkey,
											uri: c.uri,
											cid: c.cid,
											operation: c.operation,
											record: c.record,
											time_us: c.time_us,
											reason: None,
											reason_subject: None,
										});
									}
									LiveEvent::Connected { .. } => {
										r.0.borrow_mut().stream_state = Some("connected".into());
										changed();
									}
									LiveEvent::Disconnected { reason, retry_in_ms } => {
										r.0.borrow_mut().stream_state = Some(format!(
											"reconnecting in {}s ({reason})",
											retry_in_ms / 1000
										));
										changed();
									}
									LiveEvent::Other { .. } => {}
								}
							},
						);
						i.stream = Some(s);
					}
				}
			}
			None => {
				if let Some(s) = i.stream.take() {
					s.stop();
				}
				i.stream_state = None;
			}
		}
	}

	// ---- Queue ----

	fn take_next(i: &mut Inner) -> Option<Job> {
		for q in [true, false] {
			let list = if q { &mut i.high } else { &mut i.normal };
			if let Some(pos) = list.iter().position(|j| !i.in_flight.contains(&j.automation)) {
				return list.remove(pos);
			}
		}
		None
	}

	fn pump(&self) {
		loop {
			let job = {
				let mut i = self.0.borrow_mut();
				if i.active >= MAX_CONCURRENCY {
					return;
				}
				let Some(job) = Self::take_next(&mut i) else { return };
				i.active += 1;
				i.in_flight.insert(job.automation.clone());
				job
			};
			let me = self.clone();
			spawn_local(async move {
				(job.run)().await;
				{
					let mut i = me.0.borrow_mut();
					i.in_flight.remove(&job.automation);
					i.active -= 1;
				}
				me.pump();
			});
		}
	}

	fn enqueue(
		&self,
		automation: &str,
		priority: bool,
		run: impl FnOnce() -> LocalBoxFuture<'static, ()> + 'static,
	) -> bool {
		{
			let mut i = self.0.borrow_mut();
			if !priority && i.normal.len() >= MAX_QUEUE_DEPTH {
				let now = now_ms();
				if now - i.last_backpressure >= GATED_LOG_EVERY_MS {
					i.last_backpressure = now;
					leptos::logging::warn!(
						"[atpage] automation queue full ({MAX_QUEUE_DEPTH} pending); dropping excess event"
					);
				}
				return false;
			}
			let job = Job { automation: automation.to_string(), run: Box::new(run) };
			if priority { i.high.push_back(job) } else { i.normal.push_back(job) }
		}
		self.pump();
		true
	}

	// ---- Runs ----

	async fn execute(
		&self,
		l: &Loaded,
		source: RunSource,
		trigger: &str,
		resume: bool,
	) -> Option<RunResult> {
		let a = l.automation.clone()?;
		let did = self.did();
		let effects = WebEffects { did: did.clone() };
		let uri = l.uri.clone();
		let run_id = crate::pagekit::next_tid();
		let store = self.store();
		let me = self.clone();

		let secret = |name: &str, host: &str| store.borrow().secrets.for_host(name, host);
		let before_write = || -> Option<String> {
			let mut i = me.0.borrow_mut();
			let now = now_ms();
			let rate = i.rates.entry(uri.clone()).or_default();
			if let Some((ms, max)) = rate.would_exceed(now) {
				return Some(format!("more than {max} writes in {} min", ms / 60_000));
			}
			rate.add(now);
			let snap = rate.snapshot();
			store.borrow_mut().state.rate.insert(uri.clone(), snap);
			store::save_soon(&store);
			None
		};
		let on_write = |u: &str| {
			me.0.borrow_mut().pending_writes.insert(u.to_string(), now_ms());
		};
		let on_write_result = |u: &str, outcome: WriteOutcome| {
			me.0.borrow_mut().pending_writes.remove(u);
			if let WriteOutcome::Done { cid, op } = outcome {
				store.borrow_mut().state.mark_own_write(u, cid.as_deref(), op, now_ms());
				store::save_soon(&store);
			}
		};
		let before_use = |kind: UsageKind| -> Option<String> {
			let mut i = me.0.borrow_mut();
			let now = now_ms();
			let (reads, calls) = i.usage.entry(uri.clone()).or_default();
			let w = if kind == UsageKind::Reads { reads } else { calls };
			if let Some(over) = w.would_exceed(kind, now) {
				return Some(over);
			}
			w.add(now);
			let snap = w.snapshot();
			store
				.borrow_mut()
				.state
				.usage
				.entry(uri.clone())
				.or_default()
				.insert(kind.as_str().into(), snap);
			store::save_soon(&store);
			None
		};

		let mut input = RunInput::new(&a, &uri, &did, &effects, source.clone());
		input.now_ms = now_ms();
		input.run_id = &run_id;
		input.resume = resume;
		input.secret_for_host = Some(&secret);
		input.before_write = Some(&before_write);
		input.on_write = Some(&on_write);
		input.on_write_result = Some(&on_write_result);
		input.before_use = Some(&before_use);
		let result = run_automation(&input).await;

		// A run its first condition stopped is logged at most once a minute.
		let quiet = result.status == RunStatus::Gated && trigger == "event";
		let now = now_ms();
		{
			let mut i = self.0.borrow_mut();
			if quiet {
				if i.gated_logged.get(&uri).is_some_and(|t| now - t < GATED_LOG_EVERY_MS) {
					return Some(result);
				}
				i.gated_logged.insert(uri.clone(), now);
			}
		}
		log::add(RunLogEntry {
			id: run_id.clone(),
			did: did.clone(),
			automation: uri.clone(),
			automation_name: a.name.clone(),
			automation_cid: l.cid.clone(),
			trigger: trigger.into(),
			source_uri: source.event.as_ref().map(|e| e.uri.clone()),
			at: now,
			status: result.status,
			dry_run: a.dry_run(),
			steps: result.steps.clone(),
			wrote: result.wrote.clone(),
			error: result.error.clone(),
			count: None,
			first_at: None,
		})
		.await;
		if result.status == RunStatus::Limited && trigger != "manual" {
			let d = Disabled {
				reason: result.error.clone().unwrap_or_else(|| "limit reached".into()),
				at: now,
				cid: l.cid.clone(),
			};
			store.borrow_mut().state.disabled.insert(uri.clone(), d.clone());
			store::save_soon(&store);
			if let Some(x) = self.0.borrow_mut().loaded.iter_mut().find(|x| x.uri == uri) {
				x.idle = Some(Idle::DeviceDisabled);
				x.disabled = Some(d);
			}
			self.subscribe();
		}
		changed();
		Some(result)
	}

	fn event_id(automation: &str, key: &str) -> String {
		format!("{automation}\u{0}{key}")
	}

	/// Queues a run of `l` for an event source; false when the queue had no room.
	fn enqueue_event(
		&self,
		l: &Loaded,
		key: &str,
		time_us: i64,
		event: Option<SourceEvent>,
	) -> bool {
		let dedupe = l.automation.as_ref().is_some_and(|a| a.dedupe_by_source != Some(false));
		let store = self.store();
		let done = {
			let (uri, key, store) = (l.uri.clone(), key.to_string(), store.clone());
			move || {
				let s = store.borrow();
				(dedupe && s.state.seen(&uri, &key))
					|| s.state.failure_count(&uri, &key) >= MAX_EVENT_ATTEMPTS
			}
		};
		if done() {
			store.borrow_mut().state.remove_retry(&l.uri, key);
			return true;
		}
		let id = Self::event_id(&l.uri, key);
		if !self.0.borrow_mut().queued_events.insert(id.clone()) {
			return true;
		}
		let me = self.clone();
		let l = l.clone();
		let key = key.to_string();
		let uri = l.uri.clone();
		let id2 = id.clone();
		let queued = self.enqueue(&uri, false, move || {
			Box::pin(async move {
				let still = me.0.borrow().running
					&& me.0.borrow().loaded.iter().any(|x| x.uri == l.uri && x.idle.is_none());
				if still {
					if done() {
						store.borrow_mut().state.remove_retry(&l.uri, &key);
					} else {
						let resume = store.borrow().state.failure_count(&l.uri, &key) > 0;
						let source = RunSource { key: key.clone(), time_us, event: event.clone() };
						if let Some(r) = me.execute(&l, source, "event", resume).await {
							let mut s = store.borrow_mut();
							match r.status {
								RunStatus::Ok
								| RunStatus::Stopped
								| RunStatus::Limited
								| RunStatus::Duplicate => {
									s.state.remove_retry(&l.uri, &key);
									if dedupe {
										s.state.mark_seen(&l.uri, &key);
									} else {
										s.state.clear_failure(&l.uri, &key);
									}
								}
								RunStatus::Gated => s.state.remove_retry(&l.uri, &key),
								RunStatus::Failed => {
									let attempts = s.state.add_failure(
										&l.uri,
										&key,
										r.permanent.then_some(MAX_EVENT_ATTEMPTS),
									);
									if attempts >= MAX_EVENT_ATTEMPTS {
										s.state.remove_retry(&l.uri, &key);
										if dedupe {
											s.state.mark_seen(&l.uri, &key);
										}
									} else {
										let delay = RETRY_BACKOFF_MS[(attempts as usize - 1)
											.min(RETRY_BACKOFF_MS.len() - 1)];
										let now = now_ms();
										s.state.schedule_retry(
											PendingRetry {
												automation: l.uri.clone(),
												key: key.clone(),
												time_us,
												event: event.clone(),
												next_at: now + delay,
												attempts,
											},
											now,
										);
									}
								}
							}
							drop(s);
							store::save_soon(&store);
						}
					}
				}
				me.0.borrow_mut().queued_events.remove(&id2);
				me.arm_retry_timer();
			})
		});
		if !queued {
			self.0.borrow_mut().queued_events.remove(&id);
		}
		queued
	}

	fn arm_retry_timer(&self) {
		let mut i = self.0.borrow_mut();
		i.retry_timer = None;
		if !i.running {
			return;
		}
		let now = now_ms();
		let active: HashSet<String> =
			i.loaded.iter().filter(|l| l.idle.is_none()).map(|l| l.uri.clone()).collect();
		let next = i.store.borrow().state.next_retry_at(now, |r| {
			i.queued_events.contains(&Self::event_id(&r.automation, &r.key))
				|| !active.contains(&r.automation)
		});
		let Some(at) = next else { return };
		let delay =
			if at <= now { RETRY_BLOCKED_MS } else { (at - now).min(i64::from(SCHEDULE_TICK_MS)) };
		let weak = self.weak();
		i.retry_timer = Some(Timeout::new(delay as u32, move || {
			if let Some(inner) = weak.upgrade() {
				let r = Runner(inner);
				r.0.borrow_mut().retry_timer = None;
				r.check_retries();
			}
		}));
	}

	fn check_retries(&self) {
		if !self.0.borrow().running {
			return;
		}
		let now = now_ms();
		let store = self.store();
		let due = store.borrow_mut().state.due_retries(now);
		let active = self.active();
		for r in due {
			if self.0.borrow().queued_events.contains(&Self::event_id(&r.automation, &r.key)) {
				continue;
			}
			let Some(l) = active.iter().find(|l| l.uri == r.automation) else { continue };
			if let (Some(e), Some(a)) = (&r.event, &l.automation)
				&& is_stale(a, e, now)
			{
				store.borrow_mut().state.remove_retry(&r.automation, &r.key);
				continue;
			}
			if !self.enqueue_event(l, &r.key, r.time_us, r.event.clone()) {
				break;
			}
		}
		self.arm_retry_timer();
	}

	/// Queues the runs an event starts; false when the full queue dropped one.
	fn dispatch(&self, event: SourceEvent) -> bool {
		let now = now_ms();
		{
			let mut i = self.0.borrow_mut();
			if let Some(at) = i.pending_writes.get(&event.uri).copied() {
				if now - at <= PENDING_WRITE_TTL_MS {
					return true;
				}
				i.pending_writes.remove(&event.uri);
			}
			if i.store.borrow().state.was_own_write(
				&event.uri,
				event.cid.as_deref(),
				&event.operation,
			) {
				return true;
			}
		}
		let did = self.did();
		let key = event_source_key(&event);
		let mut queued = true;
		for l in self.active() {
			let Some(a) = &l.automation else { continue };
			if !matches_event(a, &event, &did, &HashSet::new()) || is_stale(a, &event, now) {
				continue;
			}
			if !self.enqueue_event(&l, &key, event.time_us, Some(event.clone())) {
				queued = false;
			}
		}
		queued
	}

	async fn poll_notifications(&self) {
		let reasons = {
			let i = self.0.borrow();
			if i.polling || !i.running {
				return;
			}
			let active: Vec<&Automation> = i
				.loaded
				.iter()
				.filter(|l| l.idle.is_none())
				.filter_map(|l| l.automation.as_ref())
				.collect();
			notification_reasons(&active)
		};
		if reasons.is_empty() {
			return;
		}
		let generation = {
			let mut i = self.0.borrow_mut();
			i.polling = true;
			i.generation
		};
		let store = self.store();
		let mark = store.borrow().state.notified_at.unwrap_or(0).max(now_ms() - MAX_CATCH_UP_MS);
		let floor = if self.0.borrow().polled { mark - NOTIFICATION_OVERLAP_MS } else { mark };
		self.0.borrow_mut().handled.retain(|_, ms| *ms > floor);
		let mut newest = mark;
		let mut found: Vec<(SourceEvent, String, i64)> = Vec::new();
		let mut cursor: Option<String> = None;
		let mut failed = false;
		for _ in 0..MAX_NOTIFICATION_PAGES {
			let page =
				list_notifications(&reasons, cursor.as_deref(), NOTIFICATION_PAGE_LIMIT).await;
			if !self.live(generation) {
				self.0.borrow_mut().polling = false;
				return;
			}
			let (list, next) = match page {
				Ok(p) => p,
				Err(e) => {
					leptos::logging::warn!("[atpage] automations: notifications unavailable: {e}");
					failed = true;
					break;
				}
			};
			let mut reached_floor = false;
			for n in &list {
				let Some(ms) =
					n.get("indexedAt").and_then(Value::as_str).and_then(parse_datetime_ms)
				else {
					continue;
				};
				if ms <= floor {
					reached_floor = true;
					continue;
				}
				let id = format!(
					"{}#{}",
					n.get("uri").and_then(Value::as_str).unwrap_or_default(),
					n.get("reason").and_then(Value::as_str).unwrap_or_default()
				);
				if self.0.borrow().handled.contains_key(&id) {
					continue;
				}
				newest = newest.max(ms);
				if let Some(event) = notification_event(n) {
					found.push((event, id, ms));
				}
			}
			if reached_floor || list.is_empty() || next.is_none() {
				break;
			}
			cursor = next;
		}
		if !failed {
			found.sort_by_key(|(_, _, ms)| *ms);
			let mut next_mark = newest;
			for (event, id, ms) in found {
				if !self.dispatch(event) {
					next_mark = ms - 1;
					break;
				}
				self.0.borrow_mut().handled.insert(id, ms);
			}
			if newest > mark {
				let mut s = store.borrow_mut();
				let prev = s.state.notified_at.unwrap_or(0);
				s.state.notified_at = Some(prev.max(next_mark));
				drop(s);
				store::save_soon(&store);
			}
			self.0.borrow_mut().polled = true;
		}
		self.0.borrow_mut().polling = false;
	}

	fn check_schedules(&self) {
		let now = now_ms();
		let store = self.store();
		for l in self.active() {
			let Some(a) = &l.automation else { continue };
			let Trigger::Schedule(t) = &a.trigger else { continue };
			let last = store.borrow().state.last_slot.get(&l.uri).copied();
			if !schedule_due(t, now, last) {
				continue;
			}
			let slot = schedule_slot(t, now);
			store.borrow_mut().state.last_slot.insert(l.uri.clone(), slot);
			store::save_soon(&store);
			// A slot that began before the automation existed is not run.
			if last.is_none() && slot < parse_datetime_ms(&a.created_at).unwrap_or(0) {
				continue;
			}
			let me = self.clone();
			let l2 = l.clone();
			self.enqueue(&l.uri, true, move || {
				Box::pin(async move {
					let still = me.0.borrow().running
						&& me.0.borrow().loaded.iter().any(|x| x.uri == l2.uri && x.idle.is_none());
					if still {
						let source = RunSource {
							key: format!("schedule:{slot}"),
							time_us: slot * 1000,
							event: None,
						};
						me.execute(&l2, source, "schedule", false).await;
					}
				})
			});
		}
		self.check_retries();
		let me = self.clone();
		spawn_local(async move { me.poll_notifications().await });
	}

	/// Runs an automation now ("Run now"), whatever its trigger.
	pub async fn run_now(&self, uri: &str) -> Option<RunResult> {
		let l = self
			.0
			.borrow()
			.loaded
			.iter()
			.find(|l| l.uri == uri && l.automation.is_some())
			.cloned()?;
		let (tx, rx) = futures::channel::oneshot::channel();
		let me = self.clone();
		let id = crate::pagekit::next_tid();
		self.enqueue(uri, true, move || {
			Box::pin(async move {
				let source = RunSource {
					key: format!("manual:{id}"),
					time_us: now_ms() * 1000,
					event: None,
				};
				let r = me.execute(&l, source, "manual", false).await;
				let _ = tx.send(r);
			})
		});
		rx.await.ok().flatten()
	}

	/// Clears a device disable.
	pub async fn enable(&self, uri: &str) {
		{
			let mut i = self.0.borrow_mut();
			i.store.borrow_mut().state.enable(uri);
			store::save_now(&i.store);
			i.rates.insert(uri.to_string(), RateWindow::default());
			i.usage.insert(uri.to_string(), Default::default());
		}
		self.reload().await;
	}
}
