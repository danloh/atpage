//! Shared requests and bounded caches: callers asking for the same key at
//! the same time share one request ([`join`]), and memory caches keep at
//! most a fixed number of entries ([`prune`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::thread::LocalKey;

use futures::future::{FutureExt, LocalBoxFuture, Shared};

/// The requests running, by key.
pub type Flights<K, V> = RefCell<HashMap<K, Shared<LocalBoxFuture<'static, V>>>>;

/// Runs `fut` for `key`, or waits for the run already going for it (then
/// `fut` is dropped unpolled). The key is free again once the run ends.
pub async fn join<K, V, F>(flights: &'static LocalKey<Flights<K, V>>, key: K, fut: F) -> V
where
	K: Eq + Hash + Clone + 'static,
	V: Clone + 'static,
	F: Future<Output = V> + 'static,
{
	let shared = flights.with(|f| {
		if let Some(s) = f.borrow().get(&key) {
			return s.clone();
		}
		let k = key.clone();
		let s = async move {
			let v = fut.await;
			flights.with(|f| f.borrow_mut().remove(&k));
			v
		}
		.boxed_local()
		.shared();
		f.borrow_mut().insert(key, s.clone());
		s
	});
	shared.await
}

/// Keeps a cache of time-stamped entries at most `max` long: when it is over,
/// drops entries older than `ttl_ms`, then the oldest down to 3/4 of `max`.
pub fn prune<K, V>(m: &mut HashMap<K, V>, max: usize, ttl_ms: i64, now: i64, at: impl Fn(&V) -> i64)
where
	K: Eq + Hash + Clone,
{
	if m.len() <= max {
		return;
	}
	m.retain(|_, v| now - at(v) < ttl_ms);
	if m.len() <= max {
		return;
	}
	let mut ages: Vec<(i64, K)> = m.iter().map(|(k, v)| (at(v), k.clone())).collect();
	ages.sort_by_key(|(t, _)| *t);
	let drop = m.len() - max * 3 / 4;
	for (_, k) in ages.into_iter().take(drop) {
		m.remove(&k);
	}
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;
	use std::rc::Rc;

	use futures::FutureExt;
	use futures::channel::oneshot;
	use futures::executor::block_on;

	use super::*;

	thread_local! {
		static TEST: Flights<&'static str, u32> = RefCell::new(HashMap::new());
	}

	#[test]
	fn concurrent_callers_share_one_run() {
		let runs = Rc::new(Cell::new(0));
		let (tx, rx) = oneshot::channel::<u32>();
		let r1 = runs.clone();
		let mut first = Box::pin(join(&TEST, "k", async move {
			r1.set(r1.get() + 1);
			rx.await.unwrap()
		}));
		// Started and waiting.
		assert!((&mut first).now_or_never().is_none());
		let r2 = runs.clone();
		let mut second = Box::pin(join(&TEST, "k", async move {
			r2.set(r2.get() + 1);
			0
		}));
		assert!((&mut second).now_or_never().is_none(), "joined the first run");
		tx.send(7).unwrap();
		let (a, b) = block_on(futures::future::join(first, second));
		assert_eq!((a, b, runs.get()), (7, 7, 1));
		// Ended: the next call runs again.
		assert_eq!(block_on(join(&TEST, "k", async { 8 })), 8);
	}

	#[test]
	fn prune_drops_expired_then_oldest() {
		let mut m: HashMap<u32, i64> = (0..10).map(|i| (i, i as i64)).collect();
		prune(&mut m, 20, 100, 100, |v| *v);
		assert_eq!(m.len(), 10, "under the cap: untouched");
		prune(&mut m, 8, 1_000, 100, |v| *v);
		assert_eq!(m.len(), 6);
		assert!(!m.contains_key(&0) && m.contains_key(&9));
		prune(&mut m, 2, 95, 100, |v| *v);
		assert_eq!(m.keys().copied().collect::<std::collections::BTreeSet<_>>().len(), 1);
	}
}
