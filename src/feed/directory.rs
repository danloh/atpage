//! The active app directory (catalog + the user's custom apps) and the Feed
//! settings over it. Pure.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::catalog::{AppEntry, Catalog, CollectionSpec, MAX_APPS, RefSpec};
use super::custom::is_custom_app_id;
use super::refs::{RefLookup, accepts_record, filter_count};
use crate::core::lexicon::is_tid;

/// Ids that once were in the catalog and are gone for good. Dropped when a
/// settings record is rewritten, unlike unknown ids from newer clients.
pub const RETIRED_APP_IDS: [&str; 5] = ["bluesky", "whitewind", "frontpage", "readup", "neodb"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directory {
	pub catalog: Catalog,
	/// The user's custom apps as set (before collections the catalog reads are dropped).
	pub custom: Vec<AppEntry>,
	/// The account whose complete custom-app list this is; `None` when the
	/// list may be incomplete.
	pub custom_owner: Option<String>,
	/// Every custom app id present in `custom_owner`'s repo.
	pub custom_existing: BTreeSet<String>,
	/// Catalog apps, then custom apps (see [`Directory::rebuild`]).
	pub apps: Vec<AppEntry>,
}

impl Directory {
	pub fn new(catalog: Catalog) -> Self {
		let mut d = Directory {
			catalog,
			custom: Vec::new(),
			custom_owner: None,
			custom_existing: BTreeSet::new(),
			apps: Vec::new(),
		};
		d.rebuild();
		d
	}

	/// The catalog app reading `nsid`, if any (custom apps never shadow it).
	pub fn catalog_app_for(&self, nsid: &str) -> Option<&AppEntry> {
		self.catalog.apps.iter().find(|a| a.collections.iter().any(|c| c.nsid == nsid))
	}

	/// Catalog plus custom apps. A custom collection the catalog also reads is
	/// dropped, and an app left without collections is left out.
	fn rebuild(&mut self) {
		let mut apps = self.catalog.apps.clone();
		for app in &self.custom {
			let collections: Vec<CollectionSpec> = app
				.collections
				.iter()
				.filter(|c| self.catalog_app_for(&c.nsid).is_none())
				.cloned()
				.collect();
			if !collections.is_empty() {
				apps.push(AppEntry { collections, ..app.clone() });
			}
		}
		self.apps = apps;
	}

	/// Replaces the catalog when `next` has a higher revision.
	pub fn set_catalog(&mut self, next: Catalog) -> bool {
		if next.revision <= self.catalog.revision {
			return false;
		}
		self.catalog = next;
		self.rebuild();
		true
	}

	/// Sets the signed-in user's custom apps (`owner` when the list is complete).
	pub fn set_custom_apps(
		&mut self,
		owner: Option<String>,
		apps: Vec<AppEntry>,
		existing: Vec<String>,
	) {
		self.custom = apps.into_iter().filter(|a| is_custom_app_id(&a.id)).collect();
		self.custom_existing = existing.into_iter().filter(|id| is_custom_app_id(id)).collect();
		self.custom_owner = owner;
		self.rebuild();
	}

	/// Custom apps whose every collection the catalog now reads, so they show
	/// nothing of their own; each with the catalog apps that took them over.
	pub fn shadowed_custom(&self) -> Vec<(AppEntry, Vec<AppEntry>)> {
		self.custom
			.iter()
			.filter(|a| !a.collections.is_empty())
			.filter_map(|a| {
				let mut by: Vec<AppEntry> = Vec::new();
				for c in &a.collections {
					let cat = self.catalog_app_for(&c.nsid)?;
					if !by.iter().any(|b| b.id == cat.id) {
						by.push(cat.clone());
					}
				}
				Some((a.clone(), by))
			})
			.collect()
	}

	pub fn get_app(&self, id: &str) -> Option<&AppEntry> {
		self.apps.iter().find(|a| a.id == id)
	}

	/// Whether a stored id can be dropped when settings are rewritten.
	pub fn is_stale_app_id(&self, id: &str, owner: &str) -> bool {
		RETIRED_APP_IDS.contains(&id)
			|| (is_custom_app_id(id)
				&& self.custom_owner.as_deref() == Some(owner)
				&& !self.custom_existing.contains(id))
	}

	pub fn default_enabled_apps(&self) -> Vec<String> {
		self.apps.iter().filter(|a| a.default_enabled).map(|a| a.id.clone()).collect()
	}

	fn known_ids(&self, value: Option<&Value>) -> Vec<String> {
		let mut out: Vec<String> = Vec::new();
		for v in value.and_then(Value::as_array).into_iter().flatten() {
			if let Some(s) = v.as_str()
				&& self.get_app(s).is_some()
				&& !out.iter().any(|x| x == s)
			{
				out.push(s.to_string());
			}
		}
		out
	}

	/// Ids from `order` that the directory knows, then the rest in directory order.
	pub fn display_order(&self, order: Option<&Value>) -> Vec<String> {
		let mut head = self.known_ids(order);
		for a in &self.apps {
			if !head.contains(&a.id) {
				head.push(a.id.clone());
			}
		}
		head
	}

	/// Feed settings from an `app.atpage.feedPrefs` body (`None`: defaults).
	pub fn resolve_prefs(&self, record: Option<&Value>) -> FeedPrefs {
		let obj = record.filter(|r| r.is_object());
		let order = self.display_order(obj.and_then(|o| o.get("order")));
		let enabled: BTreeSet<String> = match obj {
			None => self.default_enabled_apps().into_iter().collect(),
			Some(o) => self.known_ids(o.get("enabledApps")).into_iter().collect(),
		};
		FeedPrefs {
			enabled_apps: order.iter().filter(|id| enabled.contains(*id)).cloned().collect(),
			order,
		}
	}

	pub fn with_app_enabled(&self, prefs: &FeedPrefs, id: &str, on: bool) -> FeedPrefs {
		if self.get_app(id).is_none() {
			return prefs.clone();
		}
		let mut set: BTreeSet<&str> = prefs.enabled_apps.iter().map(String::as_str).collect();
		if on {
			set.insert(id);
		} else {
			set.remove(id);
		}
		FeedPrefs {
			enabled_apps: prefs
				.order
				.iter()
				.filter(|x| set.contains(x.as_str()))
				.cloned()
				.collect(),
			order: prefs.order.clone(),
		}
	}

	pub fn with_order(&self, prefs: &FeedPrefs, order: &[String]) -> FeedPrefs {
		let next = self.display_order(Some(&Value::from(order.to_vec())));
		let set: BTreeSet<&String> = prefs.enabled_apps.iter().collect();
		FeedPrefs {
			enabled_apps: next.iter().filter(|x| set.contains(x)).cloned().collect(),
			order: next,
		}
	}

	/// Collections the Feed reads for these app ids, one rule per NSID
	/// (shared collections merged, see [`merge_specs`]).
	pub fn collections_for(&self, app_ids: &[String]) -> Vec<CollectionSpec> {
		let mut out: Vec<CollectionSpec> = Vec::new();
		let mut index: BTreeMap<String, usize> = BTreeMap::new();
		for id in app_ids {
			for c in self.get_app(id).map_or(&[][..], |a| a.collections.as_slice()) {
				match index.get(&c.nsid) {
					None => {
						index.insert(c.nsid.clone(), out.len());
						out.push(c.clone());
					}
					Some(&i) => out[i] = merge_specs(&out[i], c),
				}
			}
		}
		out
	}

	/// The app a record belongs to: among apps (`apps`, else all) reading its
	/// collection, the most specific one whose filters accept it.
	pub fn app_for_record(
		&self,
		collection: &str,
		value: &Value,
		apps: Option<&BTreeSet<String>>,
		rkey: Option<&str>,
		did_refs: Option<(&str, &dyn RefLookup)>,
	) -> Option<(&AppEntry, &CollectionSpec)> {
		let tid = rkey.is_none_or(is_tid);
		let mut best: Option<(&AppEntry, &CollectionSpec)> = None;
		for app in &self.apps {
			if apps.is_some_and(|s| !s.contains(&app.id)) {
				continue;
			}
			for spec in &app.collections {
				if spec.nsid != collection
					|| (spec.tid_keys() && !tid)
					|| !accepts_record(spec, value, did_refs)
				{
					continue;
				}
				if best.is_none_or(|(_, b)| filter_count(spec) > filter_count(b)) {
					best = Some((app, spec));
				}
			}
		}
		best
	}

	/// The first app (and spec) reading `nsid`.
	pub fn find_collection(&self, nsid: &str) -> Option<(&AppEntry, &CollectionSpec)> {
		self.apps.iter().find_map(|a| a.collections.iter().find(|c| c.nsid == nsid).map(|c| (a, c)))
	}

	/// `known` followed by the ids of `previous` this client does not know
	/// (kept for newer clients), minus stale and malformed ids, capped.
	pub fn keep_unknown(&self, known: &[String], previous: &[String], did: &str) -> Vec<String> {
		let mut out: Vec<String> = Vec::new();
		let valid = |id: &str| !id.is_empty() && id.len() <= 64;
		for id in known {
			if valid(id) && !out.contains(id) {
				out.push(id.clone());
				if out.len() >= MAX_APPS {
					return out;
				}
			}
		}
		for id in previous {
			if !valid(id)
				|| out.contains(id)
				|| self.get_app(id).is_some()
				|| self.is_stale_app_id(id, did)
			{
				continue;
			}
			out.push(id.clone());
			if out.len() >= MAX_APPS {
				break;
			}
		}
		out
	}
}

/// Feed settings as the UI uses them: known ids in display order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPrefs {
	pub enabled_apps: Vec<String>,
	pub order: Vec<String>,
}

/// Two apps reading one collection: read it once with the broader rule.
pub fn merge_specs(a: &CollectionSpec, b: &CollectionSpec) -> CollectionSpec {
	let (va, vb) = (a.visibility(), b.visibility());
	let visibility = if va.len() == 1
		&& vb.len() == 1
		&& va[0].field == vb[0].field
		&& va[0].default == vb[0].default
	{
		let mut public = va[0].public.clone();
		for p in &vb[0].public {
			if !public.contains(p) {
				public.push(p.clone());
			}
		}
		Some(vec![super::catalog::VisibilitySpec { public, ..va[0].clone() }])
	} else if !va.is_empty() && va == vb {
		Some(va.to_vec())
	} else {
		None
	};
	let time = if a.time.field.is_some() { a.time.clone() } else { b.time.clone() };
	let unordered = (a.unordered_keys() || b.unordered_keys()) && time.field.is_some();
	// References of both, read once each. A reference's filters narrow the
	// collection, so they stay only where both apps filter it alike.
	let same_ref = |x: &RefSpec, y: &RefSpec| {
		x.name == y.name && x.field == y.field && x.collection == y.collection
	};
	let mut refs: Vec<RefSpec> = Vec::new();
	for r in a.refs() {
		let other = b.refs().iter().find(|o| same_ref(r, o));
		let keep = other.is_some_and(|o| o.visibility == r.visibility);
		refs.push(RefSpec {
			visibility: if keep { r.visibility.clone() } else { None },
			same_repo: match other {
				// Read from anywhere only when both allow it.
				Some(o) => {
					(r.same_repo.unwrap_or(false) || o.same_repo.unwrap_or(false)).then_some(true)
				}
				None => r.same_repo,
			},
			..r.clone()
		});
	}
	for r in b.refs() {
		// A name taken by a different reference of `a` keeps `a`'s.
		if !refs.iter().any(|x| x.name == r.name) {
			refs.push(RefSpec { visibility: None, ..r.clone() });
		}
	}
	CollectionSpec {
		time,
		visibility,
		refs: (!refs.is_empty()).then_some(refs),
		tid_keys: Some(a.tid_keys() && b.tid_keys()),
		unordered_keys: unordered.then_some(true),
		announcement: a.announcement.clone().or_else(|| b.announcement.clone()),
		..a.clone()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::feed::catalog::bundled_catalog;
	use serde_json::json;

	#[test]
	fn prefs_resolve_and_toggle() {
		let d = Directory::new(bundled_catalog());
		let p = d.resolve_prefs(None);
		assert!(p.enabled_apps.is_empty());
		assert_eq!(p.order.len(), d.apps.len());
		let p = d.with_app_enabled(&p, "pinksea", true);
		assert_eq!(p.enabled_apps, vec!["pinksea"]);
		let rec = json!({"enabledApps": ["pinksea", "unknown", "leaflet"], "order": ["pinksea"]});
		let p = d.resolve_prefs(Some(&rec));
		assert_eq!(p.enabled_apps, vec!["pinksea", "leaflet"]);
		assert_eq!(p.order[0], "pinksea");
		let kept =
			d.keep_unknown(&p.enabled_apps, &["future-app".into(), "bluesky".into()], "did:plc:x");
		assert_eq!(kept, vec!["pinksea", "leaflet", "future-app"]);
	}

	#[test]
	fn custom_app_shadowed_by_catalog() {
		let mut d = Directory::new(bundled_catalog());
		let spec = |nsid: &str| CollectionSpec {
			nsid: nsid.into(),
			..d.catalog.apps[0].collections[0].clone()
		};
		let taken = d.catalog.apps[0].collections[0].nsid.clone();
		let app = |id: &str, cols: Vec<CollectionSpec>| AppEntry {
			id: format!("{}{id}", crate::feed::custom::CUSTOM_APP_PREFIX),
			name: id.into(),
			homepage: "https://example.com".into(),
			description: None,
			description_i18n: None,
			default_enabled: false,
			collections: cols,
		};
		d.set_custom_apps(
			None,
			vec![
				app("all", vec![spec(&taken)]),
				app("some", vec![spec(&taken), spec("com.example.own")]),
			],
			vec![],
		);
		let shadowed = d.shadowed_custom();
		assert_eq!(shadowed.len(), 1);
		assert_eq!(shadowed[0].0.name, "all");
		assert_eq!(shadowed[0].1[0].id, d.catalog.apps[0].id);
		assert!(d.get_app(&shadowed[0].0.id).is_none());
	}

	#[test]
	fn shared_collection_goes_to_most_specific_app() {
		let d = Directory::new(bundled_catalog());
		let both = d.collections_for(&["leaflet".into(), "standard".into()]);
		let doc = both.iter().find(|c| c.nsid == "site.standard.document").unwrap();
		assert!(doc.visibility.is_none(), "union of a filter and none is unfiltered");
		let leaflet_doc = json!({"content": {"$type": "pub.leaflet.content"}});
		let (app, _) =
			d.app_for_record("site.standard.document", &leaflet_doc, None, None, None).unwrap();
		assert_eq!(app.id, "leaflet");
		let other = json!({"textContent": "x"});
		let (app, _) =
			d.app_for_record("site.standard.document", &other, None, None, None).unwrap();
		assert_eq!(app.id, "standard");
	}

	#[test]
	fn merged_specs_keep_both_refs_and_only_shared_ref_filters() {
		let vis = |v: &str| {
			Some(vec![
				serde_json::from_value(
					json!({"field": "status", "public": [v], "default": "public"}),
				)
				.unwrap(),
			])
		};
		let r = |name: &str, col: &str, v: Option<Vec<super::super::catalog::VisibilitySpec>>| {
			RefSpec {
				name: name.into(),
				field: "subject.uri".into(),
				collection: col.into(),
				same_repo: None,
				visibility: v,
			}
		};
		let spec = |refs: Vec<RefSpec>| CollectionSpec {
			nsid: "x.y.z".into(),
			refs: Some(refs),
			..Default::default()
		};
		let a = spec(vec![r("book", "b.b.b", vis("ok")), r("shelf", "s.s.s", vis("ok"))]);
		let mut b = spec(vec![
			r("book", "b.b.b", vis("ok")),
			r("shelf", "s.s.s", None),
			r("film", "f.f.f", vis("ok")),
		]);
		b.refs.as_mut().unwrap()[0].same_repo = Some(true);
		let m = merge_specs(&a, &b);
		let refs = m.refs.unwrap();
		let names: Vec<&str> = refs.iter().map(|r| r.name.as_str()).collect();
		assert_eq!(names, ["book", "shelf", "film"]);
		assert_eq!(refs[0].visibility, vis("ok"), "both filter the book alike");
		assert_eq!(refs[0].same_repo, Some(true), "the stricter source rule wins");
		assert!(refs[1].visibility.is_none(), "only one app filters the shelf");
		assert!(refs[2].visibility.is_none(), "only one app reads films");
	}
}
