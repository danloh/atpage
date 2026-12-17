//! Feed: what people you follow publish in other atproto apps, read
//! straight from their repos.
//!
//! - `catalog`, `directory`, `custom`, `refs`, `check`, `text`: the app
//!   directory (pure);
//! - `prefs`: `app.atpage.feedPrefs` sync;
//! - `gather`: one page of the feed around `core::feed`;
//! - `live`: the "N new" counter over Jetstream.

// Some helpers (ref cards, catalog refresh) are not wired up yet.
#![allow(dead_code)]

pub mod borrow;
pub mod card;
pub mod catalog;
pub mod check;
pub mod custom;
pub mod directory;
pub mod gather;
pub mod index;
pub mod lexicon;
pub mod live;
pub mod moderation;
pub mod prefs;
pub mod refs;
pub mod sample;
pub mod starters;
pub mod text;

use std::cell::OnceCell;

use leptos::prelude::*;
use serde_json::Value;

use custom::CustomAppEntry;
use directory::{Directory, FeedPrefs};

/// The user's custom apps as last read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CustomApps {
	pub entries: Vec<CustomAppEntry>,
	/// The repo has been read (the list is complete).
	pub loaded: bool,
	pub error: Option<String>,
}

/// Shared Feed state (signals live for the whole app).
#[derive(Clone, Copy)]
pub struct FeedState {
	pub dir: RwSignal<Directory>,
	/// The settings record as last known (`None`: defaults).
	pub prefs_record: RwSignal<Option<Value>>,
	pub custom: RwSignal<CustomApps>,
	/// The account the state was loaded for.
	pub loaded_for: RwSignal<Option<String>>,
}

thread_local! {
	static STATE: OnceCell<FeedState> = const { OnceCell::new() };
}

pub fn state() -> FeedState {
	STATE.with(|s| {
		*s.get_or_init(|| {
			// Owned by a root that is never dropped: the state outlives every
			// screen (signals made under a page's owner die with the page).
			// `new_root` makes itself the current owner: put the caller's back,
			// or the rest of its component would lose its contexts (router, meta).
			let caller = Owner::current();
			let owner = Owner::new_root(None);
			let state = owner.with(|| FeedState {
				dir: RwSignal::new(Directory::new(catalog::bundled_catalog())),
				prefs_record: RwSignal::new(None),
				custom: RwSignal::new(CustomApps::default()),
				loaded_for: RwSignal::new(None),
			});
			std::mem::forget(owner);
			if let Some(caller) = caller {
				caller.set();
			}
			state
		})
	})
}

impl FeedState {
	/// The resolved settings (tracks the directory and the record).
	pub fn prefs(&self) -> FeedPrefs {
		let record = self.prefs_record.get();
		self.dir.with(|d| d.resolve_prefs(record.as_ref()))
	}

	fn apply_custom(&self, did: &str) {
		let c = self.custom.get_untracked();
		let apps: Vec<_> = c
			.entries
			.iter()
			.filter_map(|e| e.app.clone().ok())
			.take(custom::MAX_CUSTOM_APPS)
			.collect();
		let existing = c.entries.iter().map(|e| custom::custom_app_id(&e.rkey)).collect();
		let owner = c.loaded.then(|| did.to_string());
		self.dir.update(|d| d.set_custom_apps(owner, apps, existing));
	}

	/// Loads settings and custom apps for `did` (this device's copy first).
	pub async fn load(&self, did: &str, refresh: bool) {
		if !refresh && self.loaded_for.get_untracked().as_deref() == Some(did) {
			return;
		}
		self.loaded_for.set(Some(did.to_string()));
		let local = prefs::load_local(did);
		self.prefs_record.set(local.record.clone());
		self.reload_custom(did).await;
		let auth = crate::resources::auth::current_session();
		let auth = (auth.did == did).then_some(auth);
		if let Ok(c) = prefs::sync(auth.as_ref(), did).await {
			self.prefs_record.set(c.record);
		}
	}

	/// Re-reads the account's custom apps.
	pub async fn reload_custom(&self, did: &str) {
		match custom::list_custom_apps(did).await {
			Ok((entries, complete)) => {
				self.custom.set(CustomApps { entries, loaded: complete, error: None });
			}
			Err(e) => self.custom.update(|c| c.error = Some(e.to_string())),
		}
		self.apply_custom(did);
	}

	/// Saves new settings (local at once, then the repo).
	pub async fn save_prefs(&self, next: FeedPrefs) -> Result<(), String> {
		let auth = crate::resources::auth::current_session();
		if auth.is_null() {
			return Err("sign in to change the Feed".into());
		}
		let dir = self.dir.get_untracked();
		let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
		let optimistic = prefs::record_for(
			&dir,
			&next,
			self.prefs_record.get_untracked().as_ref(),
			&auth.did,
			&now,
		);
		self.prefs_record.set(Some(optimistic));
		let c = prefs::update(&auth, &dir, &next).await.map_err(|e| e.to_string())?;
		self.prefs_record.set(c.record);
		Ok(())
	}
}
