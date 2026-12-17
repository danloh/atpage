//! Starting points for a custom app: common record shapes with the field
//! names most apps use, whose collection NSID is the user's to fill in
//! ("Fill from records" then corrects the fields from real records), and
//! complete examples of real apps: Frontpage (plain fields only) and kipclip
//! (a reference: each annotation points at the bookmark record holding the
//! URL). Ported from atpage-app's `custom/templates.ts`.

use serde_json::{Value, json};

use super::catalog::CollectionSpec;

#[derive(Debug, Clone, PartialEq)]
pub struct StarterApp {
	pub name: &'static str,
	pub homepage: &'static str,
	pub description: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Starter {
	pub id: &'static str,
	pub label: &'static str,
	pub hint: &'static str,
	/// The collection; examples of real apps name theirs.
	pub collection: CollectionSpec,
	/// A real app: the template fills in the whole app.
	pub app: Option<StarterApp>,
}

fn spec(v: Value) -> CollectionSpec {
	serde_json::from_value(v).expect("starter templates are valid collection specs")
}

pub fn starters() -> Vec<Starter> {
	let shape = |id, label, hint, card: Value| Starter {
		id,
		label,
		hint,
		collection: spec(json!({"nsid": "", "time": {"field": "createdAt"}, "card": card})),
		app: None,
	};
	vec![
		shape(
			"blank",
			"Blank",
			"Start empty, then fill the fields from records.",
			json!({"text": "text"}),
		),
		Starter {
			id: "article",
			label: "Articles and blog posts",
			hint: "A title, Markdown text and an optional cover image.",
			collection: spec(json!({
				"nsid": "",
				"time": {"field": "createdAt"},
				"visibility": [{"field": "draft", "public": ["false"], "default": "false"}],
				"card": {"title": "title", "text": "content", "textFormat": "markdown", "image": "coverImage"},
			})),
			app: None,
		},
		shape(
			"photo",
			"Pictures and drawings",
			"An image stored in the author's repo, with alt text and a caption.",
			json!({"text": "caption", "image": "image", "imageAlt": "alt"}),
		),
		shape(
			"link",
			"Links and bookmarks",
			"A shared URL with its title and description.",
			json!({"title": "title", "text": "description", "externalUrl": "url"}),
		),
		shape("status", "Short posts and statuses", "Just text.", json!({"text": "text"})),
		shape(
			"review",
			"Reviews and ratings",
			"What was reviewed, the review text and a poster or cover.",
			json!({"title": "title", "text": "text", "image": "poster"}),
		),
		Starter {
			id: "frontpage",
			label: "Example: Frontpage",
			hint: "A complete app to learn from: links shared on Frontpage, with their title, the shared site and a link to the post.",
			collection: spec(json!({
				"nsid": "fyi.unravel.frontpage.post",
				"time": {"field": "createdAt"},
				"card": {"title": "title", "externalUrl": "url"},
				"link": "https://frontpage.fyi/post/{did}/{rkey}",
			})),
			app: Some(StarterApp {
				name: "Frontpage",
				homepage: "https://frontpage.fyi",
				description: "Links shared on Frontpage.",
			}),
		},
		Starter {
			id: "kipclip",
			label: "Example: kipclip (references)",
			hint: "A complete app that reads a second record: kipclip bookmarks, whose title and note are in the annotation and whose URL is in the bookmark record it points at (@bookmark.subject).",
			collection: spec(json!({
				"nsid": "com.kipclip.annotation",
				"time": {"field": "createdAt"},
				// Bookmarks imported from other services keep their old non-TID keys.
				"tidKeys": true,
				"refs": [{"name": "bookmark", "field": "subject", "collection": "community.lexicon.bookmarks.bookmark", "sameRepo": true}],
				"card": {"title": "title", "text": "description", "externalUrl": "@bookmark.subject"},
			})),
			app: Some(StarterApp {
				name: "kipclip",
				homepage: "https://kipclip.com",
				description: "Bookmarks saved with kipclip.",
			}),
		},
	]
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::feed::custom::{custom_app_record, parse_custom_app};

	#[test]
	fn examples_are_usable_apps() {
		let all = starters();
		assert_eq!(all.len(), 8);
		for s in all.iter().filter(|s| s.app.is_some()) {
			let a = s.app.as_ref().unwrap();
			let app = crate::feed::catalog::AppEntry {
				id: "custom:x".into(),
				name: a.name.into(),
				homepage: a.homepage.into(),
				description: Some(a.description.into()),
				description_i18n: None,
				default_enabled: false,
				collections: vec![s.collection.clone()],
			};
			let rec = custom_app_record(&app, "2026-01-01T00:00:00.000Z", None);
			parse_custom_app("x", &rec).unwrap_or_else(|e| panic!("{}: {e}", s.id));
		}
	}
}
