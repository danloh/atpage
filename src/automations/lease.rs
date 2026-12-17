//! Which device runs an account's automations: a lease in the account's repo
//! (`app.atpage.automationRunner/self`), so several devices with "Run on this
//! device" on do not each run every automation.
//!
//! - A device claims a lease that is missing or has ended, and renews its own
//!   every [`RENEW_MS`] for [`LEASE_MS`].
//! - Claims and renewals are compare-and-swap writes (`createRecord` when
//!   there is none, `putRecord` with `swapRecord` otherwise), so of two
//!   devices claiming at once exactly one wins.
//! - The holder ends its lease when it stops (switch off, sign out); a device
//!   that just vanishes (tab closed) is replaced once its lease ends.
//! - "Run here instead" claims another device's live lease; that device
//!   stops at its next renewal.
//!
//! The record is public: it shows a random device id and, through its
//! renewals, roughly when atpage runs; hence the long lease and rare renewals.

use serde_json::{Value, json};

use crate::core::time::{format_datetime_ms, parse_datetime_ms};

pub const RUNNER: &str = "app.atpage.automationRunner";

const HOUR: i64 = 60 * 60 * 1000;
/// How long a lease lasts unless renewed.
pub const LEASE_MS: i64 = 2 * HOUR;
/// How often the holder renews it.
pub const RENEW_MS: i64 = HOUR;
/// How soon a device that could not read the lease tries again.
pub const RETRY_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq)]
pub struct Lease {
	pub device: String,
	pub until_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LeaseRead {
	pub lease: Option<Lease>,
	pub cid: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
	Mine,
	Other,
	Free,
}

/// Reads and writes the lease record.
#[allow(async_fn_in_trait)]
pub trait LeaseIo {
	async fn read(&self) -> Result<LeaseRead, String>;
	/// Writes `record` if the stored lease is still `cid` (`None`: none);
	/// `Ok(false)` when it changed meanwhile.
	async fn write(&self, record: &Value, cid: Option<&str>) -> Result<bool, String>;
}

/// Who holds the lease at `now`.
pub fn holder(read: &LeaseRead, device: &str, now: i64) -> Holder {
	match &read.lease {
		Some(l) if l.until_ms > now => {
			if l.device == device {
				Holder::Mine
			} else {
				Holder::Other
			}
		}
		_ => Holder::Free,
	}
}

pub fn lease_record(device: &str, now: i64, until_ms: i64) -> Value {
	json!({
		"$type": RUNNER,
		"device": device,
		"until": format_datetime_ms(until_ms),
		"updatedAt": format_datetime_ms(now),
	})
}

/// A stored lease record (`None` when malformed).
pub fn parse_lease(value: &Value) -> Option<Lease> {
	let device = value.get("device")?.as_str()?;
	let until_ms = parse_datetime_ms(value.get("until")?.as_str()?)?;
	Some(Lease { device: device.to_string(), until_ms })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
	Held,
	/// Another device holds it until then.
	NotHeld {
		until_ms: i64,
	},
}

/// Claims or renews the lease (`force`: even another device's live one).
pub async fn claim(
	io: &impl LeaseIo,
	device: &str,
	now: i64,
	force: bool,
) -> Result<Claim, String> {
	let read = io.read().await?;
	let h = holder(&read, device, now);
	if h == Holder::Other && !force {
		return Ok(Claim::NotHeld {
			until_ms: read.lease.map(|l| l.until_ms).unwrap_or(now + RETRY_MS),
		});
	}
	let record = lease_record(device, now, now + LEASE_MS);
	if io.write(&record, read.cid.as_deref()).await? {
		return Ok(Claim::Held);
	}
	// Another device wrote first: it holds the lease now. Or the record was
	// deleted or ended meanwhile: then it is free, and this device takes it.
	let after = io.read().await?;
	let h2 = holder(&after, device, now);
	if h2 == Holder::Mine {
		return Ok(Claim::Held);
	}
	if h2 == Holder::Free && io.write(&record, after.cid.as_deref()).await? {
		return Ok(Claim::Held);
	}
	let last = if h2 == Holder::Free { io.read().await? } else { after };
	Ok(if holder(&last, device, now) == Holder::Mine {
		Claim::Held
	} else {
		Claim::NotHeld { until_ms: last.lease.map(|l| l.until_ms).unwrap_or(now + RETRY_MS) }
	})
}

/// Ends this device's lease (nothing when it does not hold it).
pub async fn release(io: &impl LeaseIo, device: &str, now: i64) -> Result<(), String> {
	let read = io.read().await?;
	if holder(&read, device, now) == Holder::Mine {
		io.write(&lease_record(device, now, now), read.cid.as_deref()).await?;
	}
	Ok(())
}

/// This device's random lease id for an account (made once, kept in localStorage).
pub fn device_id(did: &str) -> String {
	use gloo::storage::{LocalStorage, Storage};
	let key = format!("atpage.automations.device-id.{did}");
	if let Ok(saved) = LocalStorage::get::<String>(&key)
		&& saved.len() >= 8
	{
		return saved;
	}
	let id: String = (0..16)
		.map(|_| {
			let n = (js_sys::Math::random() * 36.0) as u32 % 36;
			char::from_digit(n, 36).unwrap_or('0')
		})
		.collect();
	let _ = LocalStorage::set(&key, &id);
	id
}

/// The lease record through the account's PDS.
pub struct PdsLease {
	pub did: String,
	/// The session to write with; `None` uses the current one. Signing out
	/// passes the session it is about to clear.
	pub auth: Option<crate::resources::auth::AuthData>,
}

impl LeaseIo for PdsLease {
	async fn read(&self) -> Result<LeaseRead, String> {
		let pds = crate::xrpc::identity::pds_for(&self.did).await.map_err(|e| e.to_string())?;
		match crate::xrpc::repo::get_record(&pds, &self.did, RUNNER, "self").await {
			Ok(r) => Ok(LeaseRead {
				lease: parse_lease(&r.value),
				cid: Some(r.cid).filter(|c| !c.is_empty()),
			}),
			Err(e) if e.is_not_found() => Ok(LeaseRead::default()),
			Err(e) => Err(e.to_string()),
		}
	}

	async fn write(&self, record: &Value, cid: Option<&str>) -> Result<bool, String> {
		let auth = self.auth.clone().unwrap_or_else(crate::resources::auth::current_session);
		if auth.did != self.did {
			return Err("signed out".into());
		}
		let out = match cid {
			None => crate::xrpc::repo::create_record(&auth, RUNNER, Some("self"), record)
				.await
				.map(|_| ()),
			Some(c) => crate::xrpc::repo::put_record(&auth, RUNNER, "self", record, Some(c))
				.await
				.map(|_| ()),
		};
		match out {
			Ok(()) => Ok(true),
			Err(e) if cid.is_some() && e.error == "InvalidSwap" => Ok(false),
			Err(e) => {
				// Created by another device meanwhile?
				if cid.is_none() && self.read().await?.cid.is_some() {
					Ok(false)
				} else {
					Err(e.to_string())
				}
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use std::cell::RefCell;

	use futures::executor::block_on;

	use super::*;

	/// A repo with one record slot; cids count writes.
	#[derive(Default)]
	struct Mock {
		slot: RefCell<Option<(Value, String)>>,
		writes: RefCell<u32>,
		/// Another device's write right before this one's next write.
		race: RefCell<Option<Value>>,
	}

	impl Mock {
		fn put(&self, v: Value) {
			*self.writes.borrow_mut() += 1;
			*self.slot.borrow_mut() = Some((v, format!("cid{}", self.writes.borrow())));
		}
	}

	impl LeaseIo for Mock {
		async fn read(&self) -> Result<LeaseRead, String> {
			Ok(match &*self.slot.borrow() {
				Some((v, cid)) => LeaseRead { lease: parse_lease(v), cid: Some(cid.clone()) },
				None => LeaseRead::default(),
			})
		}
		async fn write(&self, record: &Value, cid: Option<&str>) -> Result<bool, String> {
			if let Some(v) = self.race.borrow_mut().take() {
				self.put(v);
			}
			let current = self.slot.borrow().as_ref().map(|(_, c)| c.clone());
			if current.as_deref() != cid {
				return Ok(false);
			}
			self.put(record.clone());
			Ok(true)
		}
	}

	const NOW: i64 = 1_800_000_000_000;

	#[test]
	fn claims_a_missing_lease_and_renews_it() {
		let io = Mock::default();
		assert_eq!(block_on(claim(&io, "deviceAAA", NOW, false)), Ok(Claim::Held));
		assert_eq!(block_on(claim(&io, "deviceAAA", NOW + RENEW_MS, false)), Ok(Claim::Held));
		let r = block_on(io.read()).unwrap();
		assert_eq!(r.lease.unwrap().until_ms, NOW + RENEW_MS + LEASE_MS);
	}

	#[test]
	fn respects_a_live_lease_unless_forced() {
		let io = Mock::default();
		io.put(lease_record("deviceBBB", NOW, NOW + LEASE_MS));
		assert_eq!(
			block_on(claim(&io, "deviceAAA", NOW, false)),
			Ok(Claim::NotHeld { until_ms: NOW + LEASE_MS })
		);
		assert_eq!(block_on(claim(&io, "deviceAAA", NOW, true)), Ok(Claim::Held));
		assert_eq!(
			block_on(claim(&io, "deviceBBB", NOW + 1, false)),
			Ok(Claim::NotHeld { until_ms: NOW + LEASE_MS })
		);
	}

	#[test]
	fn takes_an_ended_lease() {
		let io = Mock::default();
		io.put(lease_record("deviceBBB", NOW - LEASE_MS, NOW - 1));
		assert_eq!(block_on(claim(&io, "deviceAAA", NOW, false)), Ok(Claim::Held));
	}

	#[test]
	fn loses_a_race_to_another_device() {
		let io = Mock::default();
		*io.race.borrow_mut() = Some(lease_record("deviceBBB", NOW, NOW + LEASE_MS));
		assert_eq!(
			block_on(claim(&io, "deviceAAA", NOW, false)),
			Ok(Claim::NotHeld { until_ms: NOW + LEASE_MS })
		);
	}

	#[test]
	fn release_ends_only_its_own_lease() {
		let io = Mock::default();
		io.put(lease_record("deviceBBB", NOW, NOW + LEASE_MS));
		block_on(release(&io, "deviceAAA", NOW)).unwrap();
		assert_eq!(holder(&block_on(io.read()).unwrap(), "deviceBBB", NOW), Holder::Mine);
		block_on(release(&io, "deviceBBB", NOW)).unwrap();
		assert_eq!(holder(&block_on(io.read()).unwrap(), "deviceBBB", NOW), Holder::Free);
	}
}
