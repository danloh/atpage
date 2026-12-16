//! Built-in templates: ready
//! automations to start from. Using one opens the editor in dry run; blanks
//! (a page, accounts, a URL) are for the user to fill.

use serde_json::{Value, json};

use super::engine::types::t;

pub struct Template {
	pub id: &'static str,
	pub title: &'static str,
	pub description: &'static str,
	/// What to fill in before it validates or works.
	pub fill: Option<&'static str>,
	/// The record without `createdAt`.
	pub automation: Value,
}

const POST: &str = "app.bsky.feed.post";
const PAGE_FILL: &str = "In the Variable step “page”, put your page’s AT-URI in “Value” (open the page, press Copy AT-URI; it starts with at://).";

pub fn templates() -> Vec<Template> {
	vec![
		Template {
			id: "til-to-page",
			title: "Collect my #til posts into a page",
			description: "When you post or quote with #til, add the post to your page “Today I learned”. Replies are skipped.",
			fill: Some(
				"Create a page titled “Today I learned” first (Pages → New page), or put the title of another page of yours in the Variable step “pageTitle”. To use another hashtag, change the pattern in the first Condition.",
			),
			automation: json!({
				"name": "Collect my #til posts into a page",
				"trigger": {"$type": t::RECORD_TRIGGER, "collection": POST, "operations": ["create"], "actors": "self"},
				"steps": [
					{"$type": t::CONDITION, "id": "isTil", "comment": "A post or quote (not a reply) with the hashtag #til.",
					 "assertions": [
						{"field": "event.record.text", "operator": "matches", "value": "(^|\\s)#til\\b"},
						{"field": "event.record.reply", "operator": "notExists"}]},
					{"$type": t::SET_VARIABLE, "id": "pageTitle", "name": "pageTitle", "value": "Today I learned", "preserveOnDuplicate": true},
					{"$type": t::SEARCH_RECORDS, "id": "pages", "name": "pages", "source": "repo", "repo": "{{self}}",
					 "collection": "app.atpage.page", "where": [{"field": "value.title", "operator": "eq", "value": "{{vars.pageTitle}}"}],
					 "limit": 25, "comment": "Your page with this title, among your 25 newest pages."},
					{"$type": t::CONDITION, "id": "hasPage", "assertions": [{"field": "steps.pages.items.0.uri", "operator": "exists"}],
					 "comment": "No such page: stop here."},
					{"$type": t::CREATE_RECORD, "id": "collect", "collection": "app.atpage.pageItem", "record": {
						"page": "{{steps.pages.items.0.uri}}",
						"subject": {"$type": "app.atpage.pageItem#recordSubject", "ref": {"uri": "{{event.uri}}", "cid": "{{event.cid}}"}}}}
				]
			}),
		},
		Template {
			id: "save-liked-links",
			title: "Save links from posts I like",
			description: "When you like a post with a link card, add the link to one of your pages.",
			fill: Some(PAGE_FILL),
			automation: json!({
				"name": "Save links from posts I like",
				"trigger": {"$type": t::RECORD_TRIGGER, "collection": "app.bsky.feed.like", "operations": ["create"], "actors": "self"},
				"steps": [
					{"$type": t::SET_VARIABLE, "id": "page", "name": "page", "value": "", "comment": "The page that collects the links"},
					{"$type": t::GET_RECORD, "id": "liked", "name": "liked", "uri": "{{event.record.subject.uri}}"},
					{"$type": t::CONDITION, "id": "hasLink", "assertions": [{"field": "steps.liked.value.embed.external.uri", "operator": "startsWith", "value": "https://"}]},
					{"$type": t::CREATE_RECORD, "id": "save", "collection": "app.atpage.pageItem", "record": {
						"page": "{{vars.page}}",
						"subject": {"$type": "app.atpage.pageItem#linkSubject",
							"uri": "{{steps.liked.value.embed.external.uri}}", "title": "{{steps.liked.value.embed.external.title}}"}}}
				]
			}),
		},
		Template {
			id: "announce-pages",
			title: "Post about my new pages",
			description: "When you create a topic page, post its title and link to Bluesky.",
			fill: None,
			automation: json!({
				"name": "Post about my new pages",
				"trigger": {"$type": t::RECORD_TRIGGER, "collection": "app.atpage.page", "operations": ["create"], "actors": "self"},
				"steps": [
					{"$type": t::POST, "id": "announce", "text": "New page: {{event.record.title}}",
					 "embedLink": "https://atpage.app/page/{{self}}/{{event.rkey}}"}
				]
			}),
		},
		Template {
			id: "notify-accounts",
			title: "Notify me when these accounts post",
			description: "A notification on this device for every new post of up to 10 accounts you pick.",
			fill: Some(
				"Under Trigger → Accounts, enter the handles of the accounts to follow (e.g. alice.bsky.social), separated by commas.",
			),
			automation: json!({
				"name": "Notify me when these accounts post",
				"trigger": {"$type": t::RECORD_TRIGGER, "collection": POST, "operations": ["create"], "actors": "dids", "dids": []},
				"steps": [
					{"$type": t::GET_PROFILE, "id": "author", "name": "author", "actor": "{{event.did}}"},
					{"$type": t::NOTIFY, "id": "tell", "title": "@{{steps.author.handle}} posted", "body": "{{event.record.text}}", "link": "{{event.uri}}"}
				]
			}),
		},
		Template {
			id: "webhook-posts",
			title: "Send my posts to a webhook",
			description: "When you post, send the text and link to a chat or service webhook (Discord-style JSON). The webhook host must accept browser requests (CORS).",
			fill: Some(
				"In the Webhook step, replace the URL with your webhook’s address. Keep any token out of the URL text: put it under Secrets, which stay on this device.",
			),
			automation: json!({
				"name": "Send my posts to a webhook",
				"trigger": {"$type": t::RECORD_TRIGGER, "collection": POST, "operations": ["create"], "actors": "self"},
				"steps": [
					{"$type": t::WEBHOOK, "id": "send", "url": "https://example.com/webhook/{{secret:WEBHOOK_TOKEN}}",
					 "body": "{\"content\": \"{{event.record.text}}\\nhttps://bsky.app/profile/{{self}}/post/{{event.rkey}}\"}",
					 "bodyFormat": "json"}
				]
			}),
		},
		Template {
			id: "notify-replies-mentions",
			title: "Notify me of replies and mentions",
			description: "A notification on this device when someone replies to you or mentions you, with who it was and what they wrote.",
			fill: None,
			automation: json!({
				"name": "Notify me of replies and mentions",
				"trigger": {"$type": t::NOTIFICATION_TRIGGER, "reasons": ["reply", "mention"]},
				"steps": [
					{"$type": t::GET_PROFILE, "id": "author", "name": "author", "actor": "{{event.did}}"},
					{"$type": t::NOTIFY, "id": "notify", "title": "@{{steps.author.handle}} ({{event.reason}})",
					 "body": "{{event.record.text}}", "link": "{{event.uri}}"}
				]
			}),
		},
		Template {
			id: "daily-reminder",
			title: "Daily reminder",
			description: "Once a day, a notification on this device with a note to yourself.",
			fill: None,
			automation: json!({
				"name": "Daily reminder",
				"trigger": {"$type": t::SCHEDULE_TRIGGER, "everyMinutes": 1440, "timeOfDay": "09:00"},
				"steps": [
					{"$type": t::SET_VARIABLE, "id": "note", "name": "note", "value": "Catch up on the Feed", "preserveOnDuplicate": true},
					{"$type": t::NOTIFY, "id": "remind", "title": "{{vars.note}}"}
				]
			}),
		},
		Template {
			id: "holiday-post",
			title: "Post about today’s public holiday",
			description: "Every morning, check a free public-holiday calendar (date.nager.at) for your country, and post when today is a holiday. On other days it does nothing.",
			fill: Some(
				"In the Variable step “country”, put your country’s two-letter code (e.g. CN, US, DE, JP). Under Trigger, check the time and the time zone.",
			),
			automation: json!({
				"name": "Post about today’s public holiday",
				"description": "Posts the name of today’s public holiday, from date.nager.at.",
				"trigger": {"$type": t::SCHEDULE_TRIGGER, "everyMinutes": 1440, "timeOfDay": "09:00"},
				"steps": [
					{"$type": t::SET_VARIABLE, "id": "country", "name": "country", "value": "US", "preserveOnDuplicate": true},
					{"$type": t::FETCH_URL, "id": "holidays", "name": "holidays",
					 "url": "https://date.nager.at/api/v3/NextPublicHolidays/{{vars.country}}", "method": "GET", "responseFormat": "json",
					 "comment": "The coming public holidays, soonest first; a holiday today is the first one."},
					{"$type": t::CONDITION, "id": "isToday", "assertions": [{"field": "steps.holidays.body.0.date", "operator": "eq", "value": "{{today}}"}],
					 "comment": "Not a holiday today: stop here."},
					{"$type": t::POST, "id": "post", "text": "Today is {{steps.holidays.body.0.name}} ({{steps.holidays.body.0.localName}}) 🎉"}
				]
			}),
		},
	]
}

pub fn template(id: &str) -> Option<Template> {
	templates().into_iter().find(|t| t.id == id)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::automations::engine::validate::{ValidateOptions, validate_automation};

	/// Every template validates, except for its intentional blanks.
	#[test]
	fn templates_validate() {
		for t in templates() {
			let mut v = t.automation.clone();
			v["createdAt"] = "2026-12-01T00:00:00.000Z".into();
			match validate_automation(&v, &ValidateOptions::default()) {
				Ok(_) => {}
				Err(e) => assert!(
					t.id == "notify-accounts" && e.len() == 1 && e[0].path == "$.trigger.dids",
					"{}: {e:?}",
					t.id
				),
			}
		}
	}
}
