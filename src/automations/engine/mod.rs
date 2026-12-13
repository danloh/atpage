//! The automation engine, ported from atpage-app's
//! `packages/social-core/src/ext/automations/engine` (commit e5cd6fb): pure
//! code, no I/O. Validation, templates, conditions, a linear-time regex
//! engine, schedules, deterministic record keys, limits, matching and the
//! interpreter.

pub mod conditions;
pub mod limits;
pub mod matching;
pub mod regex;
pub mod rkey;
pub mod run;
pub mod template;
pub mod time;
pub mod types;
pub mod validate;
