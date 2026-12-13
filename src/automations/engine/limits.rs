//! Limits of automation runs, a port of atpage-app's `engine/limits.ts`.
//! Per run: steps, reads, calls and writes are capped. Per automation:
//! writes, reads and calls are counted in rolling windows; a breach disables
//! the automation on the device.

use std::collections::BTreeMap;

pub const STEPS_PER_RUN: usize = 50;
pub const READS_PER_RUN: usize = 25;
pub const CALLS_PER_RUN: usize = 10;
pub const WRITES_PER_RUN: usize = 10;
pub const STEPS_PER_AUTOMATION: usize = 25;
pub const DEPTH: usize = 3;
/// Source events older than this are not run (catch-up after a pause).
pub const MAX_CATCH_UP_MS: i64 = 6 * 60 * 60 * 1000;
pub const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024;

/// Writes allowed per automation in each rolling window `(ms, max)`.
pub const RATE_WINDOWS: [(i64, usize); 3] = [(60_000, 10), (3_600_000, 100), (86_400_000, 500)];

/// Rolling write counter of one automation.
#[derive(Debug, Clone, Default)]
pub struct RateWindow {
	times: Vec<i64>,
}

impl RateWindow {
	pub fn new(initial: &[i64]) -> Self {
		let mut times = initial.to_vec();
		times.sort_unstable();
		Self { times }
	}

	pub fn add(&mut self, now: i64) {
		self.times.push(now);
		self.prune(now);
	}

	/// The window `(ms, max)` one more write at `now` would exceed.
	pub fn would_exceed(&mut self, now: i64) -> Option<(i64, usize)> {
		self.prune(now);
		RATE_WINDOWS.into_iter().find(|(ms, max)| self.times.iter().filter(|t| **t > now - ms).count() + 1 > *max)
	}

	pub fn snapshot(&self) -> Vec<i64> {
		self.times.clone()
	}

	fn prune(&mut self, now: i64) {
		let longest = RATE_WINDOWS[RATE_WINDOWS.len() - 1].0;
		self.times.retain(|t| *t > now - longest);
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageKind {
	Reads,
	Calls,
}

impl UsageKind {
	pub fn as_str(self) -> &'static str {
		match self {
			UsageKind::Reads => "reads",
			UsageKind::Calls => "calls",
		}
	}

	/// `(per minute, per hour, per day)`.
	pub fn limits(self) -> (usize, usize, usize) {
		match self {
			UsageKind::Reads => (60, 1000, 5000),
			UsageKind::Calls => (20, 200, 1000),
		}
	}
}

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

/// Rolling usage counter: exact times for the last minute (in memory), hour
/// buckets for the hour and day (persisted).
#[derive(Debug, Clone, Default)]
pub struct UsageWindow {
	recent: Vec<i64>,
	hours: BTreeMap<i64, usize>,
}

impl UsageWindow {
	pub fn new(snapshot: &BTreeMap<String, usize>) -> Self {
		Self { recent: Vec::new(), hours: snapshot.iter().filter_map(|(h, n)| Some((h.parse().ok()?, *n))).collect() }
	}

	pub fn would_exceed(&mut self, kind: UsageKind, now: i64) -> Option<String> {
		self.prune(now);
		let (per_minute, per_hour, per_day) = kind.limits();
		let hour = now.div_euclid(HOUR);
		let sum = |from: i64| self.hours.range(from..).map(|(_, n)| n).sum::<usize>();
		let k = kind.as_str();
		if self.recent.len() + 1 > per_minute {
			return Some(format!("more than {per_minute} {k} in a minute"));
		}
		if sum(hour - 1) + 1 > per_hour {
			return Some(format!("more than {per_hour} {k} in an hour"));
		}
		if sum(hour - 24) + 1 > per_day {
			return Some(format!("more than {per_day} {k} in a day"));
		}
		None
	}

	pub fn add(&mut self, now: i64) {
		self.prune(now);
		self.recent.push(now);
		*self.hours.entry(now.div_euclid(HOUR)).or_default() += 1;
	}

	pub fn snapshot(&self) -> BTreeMap<String, usize> {
		self.hours.iter().map(|(h, n)| (h.to_string(), *n)).collect()
	}

	fn prune(&mut self, now: i64) {
		self.recent.retain(|t| *t > now - MINUTE && *t <= now);
		let hour = now.div_euclid(HOUR);
		self.hours.retain(|h, _| *h >= hour - 24 && *h <= hour);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn rate() {
		let mut r = RateWindow::default();
		for i in 0..10 {
			assert_eq!(r.would_exceed(1000 + i), None);
			r.add(1000 + i);
		}
		assert_eq!(r.would_exceed(1100), Some((60_000, 10)));
		assert_eq!(r.would_exceed(1000 + 61_000), None);
	}

	#[test]
	fn usage() {
		let mut u = UsageWindow::default();
		for i in 0..20 {
			assert!(u.would_exceed(UsageKind::Calls, 10 * HOUR + i).is_none());
			u.add(10 * HOUR + i);
		}
		assert!(u.would_exceed(UsageKind::Calls, 10 * HOUR + 30).is_some());
		let snap = u.snapshot();
		let mut again = UsageWindow::new(&snap);
		assert!(again.would_exceed(UsageKind::Calls, 10 * HOUR + 2 * MINUTE).is_none());
	}
}
