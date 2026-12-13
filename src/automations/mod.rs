#![allow(dead_code)]

//! Automations: `app.atpage.automation` rules run in the owner's own browser
//! tab, ported from atpage-app (`docs/automations.md`). The engine is pure;
//! the runner streams, schedules, polls notifications and runs with the
//! signed-in session while this tab is open.

pub mod describe;
pub mod effects;
pub mod engine;
pub mod facets;
pub mod idb;
pub mod lease;
pub mod log;
pub mod records;
pub mod runner;
pub mod state;
pub mod templates;
pub mod test_run;

/// The in-app path of an automation.
pub fn automation_path(uri: &str) -> String {
	format!("/automation?uri={}", crate::feed::text::js_encode(uri))
}
