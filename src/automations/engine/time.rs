//! Local time for schedules and `{{today}}`: a schedule trigger's `timeZone` (IANA, default UTC) and
//! `timeOfDay` (`HH:MM`). Time zone data comes from the browser's `Intl`;
//! host builds (tests) know only UTC.

use super::types::Trigger;
use crate::core::time::utc_date;

const DAY_MS: i64 = 86_400_000;

/// `HH:MM`, 24-hour.
pub fn parse_time_of_day(s: &str) -> Option<(i64, i64)> {
	let b = s.as_bytes();
	if b.len() != 5
		|| b[2] != b':'
		|| !b.iter().enumerate().all(|(i, c)| i == 2 || c.is_ascii_digit())
	{
		return None;
	}
	let h = i64::from(b[0] - b'0') * 10 + i64::from(b[1] - b'0');
	let m = i64::from(b[3] - b'0') * 10 + i64::from(b[4] - b'0');
	(h < 24 && m < 60).then_some((h, m))
}

#[cfg(target_arch = "wasm32")]
mod zone {
	use std::cell::RefCell;
	use std::collections::HashMap;

	use js_sys::{Array, Object, Reflect};
	use wasm_bindgen::{JsCast, JsValue};

	thread_local! {
		static FORMATTERS: RefCell<HashMap<String, Option<JsValue>>> = RefCell::new(HashMap::new());
	}

	fn make(time_zone: &str) -> Option<JsValue> {
		let intl = Reflect::get(&js_sys::global(), &"Intl".into()).ok()?;
		let ctor: js_sys::Function =
			Reflect::get(&intl, &"DateTimeFormat".into()).ok()?.dyn_into().ok()?;
		let opts = Object::new();
		for (k, v) in [
			("timeZone", time_zone),
			("hourCycle", "h23"),
			("year", "numeric"),
			("month", "2-digit"),
			("day", "2-digit"),
			("hour", "2-digit"),
			("minute", "2-digit"),
			("second", "2-digit"),
		] {
			Reflect::set(&opts, &k.into(), &v.into()).ok()?;
		}
		let args = Array::of2(&"en-US".into(), &opts);
		Reflect::construct(&ctor, &args).ok()
	}

	pub fn formatter(time_zone: &str) -> Option<JsValue> {
		FORMATTERS.with(|f| {
			f.borrow_mut().entry(time_zone.to_string()).or_insert_with(|| make(time_zone)).clone()
		})
	}

	/// `[year, month, day, hour, minute, second]` of `at_ms` in the zone.
	pub fn parts(time_zone: &str, at_ms: i64) -> Option<[i64; 6]> {
		let f = formatter(time_zone)?;
		let method: js_sys::Function =
			Reflect::get(&f, &"formatToParts".into()).ok()?.dyn_into().ok()?;
		let list: Array =
			method.call1(&f, &JsValue::from_f64(at_ms as f64)).ok()?.dyn_into().ok()?;
		let mut out = [0i64; 6];
		for p in list.iter() {
			let kind = Reflect::get(&p, &"type".into()).ok()?.as_string()?;
			let value: i64 =
				Reflect::get(&p, &"value".into()).ok()?.as_string()?.parse().unwrap_or(0);
			let i = match kind.as_str() {
				"year" => 0,
				"month" => 1,
				"day" => 2,
				"hour" => 3,
				"minute" => 4,
				"second" => 5,
				_ => continue,
			};
			out[i] = value;
		}
		Some(out)
	}

	pub fn device() -> Option<String> {
		let f = make_default()?;
		let method: js_sys::Function =
			Reflect::get(&f, &"resolvedOptions".into()).ok()?.dyn_into().ok()?;
		let o = method.call0(&f).ok()?;
		Reflect::get(&o, &"timeZone".into()).ok()?.as_string()
	}

	fn make_default() -> Option<JsValue> {
		let intl = Reflect::get(&js_sys::global(), &"Intl".into()).ok()?;
		let ctor: js_sys::Function =
			Reflect::get(&intl, &"DateTimeFormat".into()).ok()?.dyn_into().ok()?;
		Reflect::construct(&ctor, &Array::new()).ok()
	}
}

/// Whether the platform knows the IANA time zone.
pub fn is_valid_time_zone(time_zone: &str) -> bool {
	if time_zone.is_empty() || time_zone.len() > 64 {
		return false;
	}
	#[cfg(target_arch = "wasm32")]
	{
		zone::formatter(time_zone).is_some()
	}
	#[cfg(not(target_arch = "wasm32"))]
	{
		time_zone == "UTC"
			|| (time_zone.contains('/')
				&& time_zone.bytes().all(|c| c.is_ascii_alphabetic() || b"/_-+".contains(&c)))
	}
}

/// The time zone of this device (`UTC` when unknown).
pub fn device_time_zone() -> String {
	#[cfg(target_arch = "wasm32")]
	{
		zone::device().filter(|z| !z.is_empty()).unwrap_or_else(|| "UTC".into())
	}
	#[cfg(not(target_arch = "wasm32"))]
	{
		"UTC".into()
	}
}

/// How far `time_zone` is ahead of UTC at `at_ms` (ms; negative west of UTC).
pub fn zone_offset_ms(time_zone: Option<&str>, at_ms: i64) -> i64 {
	let Some(tz) = time_zone.filter(|z| *z != "UTC") else { return 0 };
	#[cfg(target_arch = "wasm32")]
	{
		let Some([y, mo, d, h, mi, s]) = zone::parts(tz, at_ms) else { return 0 };
		let Some(as_utc) = chrono::NaiveDate::from_ymd_opt(y as i32, mo as u32, d as u32)
			.and_then(|date| date.and_hms_opt(h as u32, mi as u32, s as u32))
			.map(|t| t.and_utc().timestamp_millis())
		else {
			return 0;
		};
		as_utc - at_ms.div_euclid(1000) * 1000
	}
	#[cfg(not(target_arch = "wasm32"))]
	{
		let _ = (tz, at_ms);
		0
	}
}

/// `YYYY-MM-DD` of `at_ms` in `time_zone` (default UTC).
pub fn local_date(at_ms: i64, time_zone: Option<&str>) -> String {
	utc_date(at_ms + zone_offset_ms(time_zone, at_ms))
}

/// The time zone an automation's `{{today}}` uses: its schedule's, else UTC.
pub fn automation_time_zone(trigger: &Trigger) -> Option<&str> {
	match trigger {
		Trigger::Schedule(s) => s.time_zone.as_deref(),
		_ => None,
	}
}

fn time_of_day_ms(every_minutes: i64, time_of_day: Option<&str>) -> i64 {
	match time_of_day.filter(|_| every_minutes % 1440 == 0).and_then(parse_time_of_day) {
		Some((h, m)) => (h * 60 + m) * 60_000,
		None => 0,
	}
}

/// The start (UTC ms) of the schedule period that contains `now_ms`.
pub fn schedule_slot_start(
	every_minutes: i64,
	time_of_day: Option<&str>,
	time_zone: Option<&str>,
	now_ms: i64,
) -> i64 {
	let period = every_minutes.max(1) * 60_000;
	// Only whole-day periods follow local days; shorter ones stay on UTC.
	let zone = if period % DAY_MS == 0 { time_zone } else { None };
	let shift = time_of_day_ms(every_minutes, time_of_day);
	let local = now_ms + zone_offset_ms(zone, now_ms);
	let slot_local = (local - shift).div_euclid(period) * period + shift;
	let mut slot = i64::MIN;
	for l in [slot_local - period, slot_local, slot_local + period] {
		let u = local_to_utc(zone, l);
		if u <= now_ms && u > slot {
			slot = u;
		}
	}
	slot
}

/// The UTC time of a local wall-clock time: a time that occurs twice is its
/// first occurrence, one that does not occur moves forward by the gap.
pub fn local_to_utc(zone: Option<&str>, local_ms: i64) -> i64 {
	let a = local_ms - zone_offset_ms(zone, local_ms - DAY_MS);
	let b = local_ms - zone_offset_ms(zone, local_ms + DAY_MS);
	let valid: Vec<i64> =
		[a, b].into_iter().filter(|u| u + zone_offset_ms(zone, *u) == local_ms).collect();
	valid.into_iter().min().unwrap_or(a.max(b))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::core::time::parse_datetime_ms;

	#[test]
	fn slots_utc() {
		let now = parse_datetime_ms("2026-12-02T10:30:00Z").unwrap();
		let day = schedule_slot_start(1440, Some("09:00"), None, now);
		assert_eq!(day, parse_datetime_ms("2026-12-02T09:00:00Z").unwrap());
		let early = parse_datetime_ms("2026-12-02T08:00:00Z").unwrap();
		assert_eq!(
			schedule_slot_start(1440, Some("09:00"), None, early),
			parse_datetime_ms("2026-12-01T09:00:00Z").unwrap()
		);
		assert_eq!(
			schedule_slot_start(60, None, None, now),
			parse_datetime_ms("2026-12-02T10:00:00Z").unwrap()
		);
		// A time of day applies to whole-day periods only.
		assert_eq!(
			schedule_slot_start(60, Some("09:15"), None, now),
			parse_datetime_ms("2026-12-02T10:00:00Z").unwrap()
		);
		assert_eq!(local_date(now, None), "2026-12-02");
		assert_eq!(parse_time_of_day("23:59"), Some((23, 59)));
		assert_eq!(parse_time_of_day("24:00"), None);
	}
}
