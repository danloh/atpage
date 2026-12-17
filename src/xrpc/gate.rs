//! At most [`PER_HOST`] requests to one host at a time: the Feed reads many
//! repos at once, and a burst at one server (the PLC directory, a PDS, the
//! AppView) invites `429 Too Many Requests`. Later requests wait in line.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use futures::channel::oneshot;

pub const PER_HOST: usize = 8;

#[derive(Default)]
struct Host {
	active: usize,
	waiting: VecDeque<oneshot::Sender<()>>,
}

thread_local! {
	static HOSTS: RefCell<HashMap<String, Host>> = RefCell::new(HashMap::new());
}

/// A place in line for a host; dropping it lets the next request go.
pub struct Permit {
	host: String,
}

impl Drop for Permit {
	fn drop(&mut self) {
		HOSTS.with(|h| {
			let mut hosts = h.borrow_mut();
			let Some(e) = hosts.get_mut(&self.host) else { return };
			// Hand the place to the next waiter still waiting.
			while let Some(next) = e.waiting.pop_front() {
				if next.send(()).is_ok() {
					return;
				}
			}
			e.active -= 1;
			if e.active == 0 {
				hosts.remove(&self.host);
			}
		});
	}
}

/// Waits for a place to send a request to `host`.
pub async fn enter(host: &str) -> Permit {
	let wait = HOSTS.with(|h| {
		let mut hosts = h.borrow_mut();
		let e = hosts.entry(host.to_string()).or_default();
		if e.active < PER_HOST {
			e.active += 1;
			None
		} else {
			let (tx, rx) = oneshot::channel();
			e.waiting.push_back(tx);
			Some(rx)
		}
	});
	if let Some(rx) = wait {
		// The place is handed over by a dropped permit (`active` unchanged).
		let _ = rx.await;
	}
	Permit { host: host.to_string() }
}

#[cfg(test)]
mod tests {
	use futures::FutureExt;
	use futures::executor::block_on;

	use super::*;

	#[test]
	fn waits_past_the_limit_and_hands_places_over() {
		let held: Vec<Permit> = (0..PER_HOST).map(|_| block_on(enter("h"))).collect();
		let mut next = Box::pin(enter("h"));
		assert!((&mut next).now_or_never().is_none(), "full: waits");
		assert!(block_on(enter("other")).host == "other", "other hosts are free");
		drop(held);
		let p = block_on(next);
		drop(p);
		assert!(HOSTS.with(|h| h.borrow().is_empty()), "all places given back");
	}
}
