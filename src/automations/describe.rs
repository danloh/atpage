//! Plain-language summaries of automations and what an automation may do,
//! shown before someone copies one.

use std::collections::{BTreeMap, BTreeSet};

use super::engine::template::{literal_origin, placeholders, secret_name};
use super::engine::types::{Assertion, Automation, Step, Trigger, walk_steps};

pub fn collection_name(nsid: &str) -> &str {
	match nsid {
		"app.bsky.feed.post" => "post",
		"app.bsky.feed.like" => "like",
		"app.bsky.feed.repost" => "repost",
		"app.bsky.graph.follow" => "follow",
		"app.bsky.graph.block" => "block",
		"app.atpage.page" => "topic page",
		"app.atpage.pageItem" => "page entry",
		other => other,
	}
}

/// "every 15 min", "every 2 h", "every day", "every 7 days".
pub fn interval_text(minutes: i64) -> String {
	if minutes % 1440 == 0 {
		let d = minutes / 1440;
		return if d == 1 { "every day".into() } else { format!("every {d} days") };
	}
	if minutes % 60 == 0 {
		return format!("every {} h", minutes / 60);
	}
	format!("every {minutes} min")
}

fn notified_text(reason: &str) -> String {
	match reason {
		"reply" => "replies to you".into(),
		"mention" => "mentions you".into(),
		"quote" => "quotes you".into(),
		"like" => "likes your post".into(),
		"repost" => "reposts your post".into(),
		"follow" => "follows you".into(),
		"like-via-repost" => "likes your repost".into(),
		"repost-via-repost" => "reposts your repost".into(),
		"subscribed-post" => "you subscribed to posts".into(),
		"starterpack-joined" => "joins through your starter pack".into(),
		"verified" => "verifies you".into(),
		"unverified" => "removes your verification".into(),
		"contact-match" => "from your contacts joins".into(),
		other => format!("notifies you ({other})"),
	}
}

fn or_list(items: &[String]) -> String {
	match items {
		[] => String::new(),
		[one] => one.clone(),
		[rest @ .., last] => format!("{} or {last}", rest.join(", ")),
	}
}

pub fn trigger_text(t: &Trigger) -> String {
	match t {
		Trigger::Schedule(s) => {
			let interval = interval_text(s.every_minutes);
			match &s.time_of_day {
				Some(time) if s.every_minutes % 1440 == 0 => {
					format!(
						"Runs {interval} at {time} ({})",
						s.time_zone.as_deref().unwrap_or("UTC")
					)
				}
				_ => format!("Runs {interval}"),
			}
		}
		Trigger::Manual(_) => "Runs when you press Run".into(),
		Trigger::Notification(n) => {
			format!(
				"When someone {}",
				or_list(&n.reasons.iter().map(|r| notified_text(r)).collect::<Vec<_>>())
			)
		}
		Trigger::Record(r) => {
			let what = collection_name(&r.collection);
			let has = |o: &str| r.operations.iter().any(|x| x == o);
			let (op, own) = if has("delete") {
				("deletes", "delete")
			} else if has("create") && has("update") {
				("creates or edits", "create or edit")
			} else if has("update") {
				("edits", "edit")
			} else {
				("creates", "create")
			};
			match r.actors() {
				"self" => format!("When you {own} a {what}"),
				"follows" => format!("When someone you follow {op} a {what}"),
				"dids" => format!(
					"When one of {} accounts {op} a {what}",
					r.dids.as_ref().map_or(0, Vec::len)
				),
				_ => format!("When anyone {op} a {what}"),
			}
		}
	}
}

fn assertion_text(x: &Assertion) -> String {
	let op = x.operator.as_deref().unwrap_or("eq");
	if matches!(op, "exists" | "notExists") {
		format!("{} {op}", x.field)
	} else {
		format!("{} {op} “{}”", x.field, x.value.as_deref().unwrap_or(""))
	}
}

fn clip(s: &str, n: usize) -> String {
	if s.chars().count() > n {
		format!("{}…", s.chars().take(n - 1).collect::<String>())
	} else {
		s.to_string()
	}
}

/// One line per step (children are shown under it).
pub fn step_text(step: &Step) -> String {
	match step {
		Step::Condition(c) => {
			let join = if c.match_.as_deref() == Some("any") { " or " } else { " and " };
			let cond = c.assertions.iter().map(assertion_text).collect::<Vec<_>>().join(join);
			if c.then.as_ref().is_some_and(|l| !l.is_empty())
				|| c.else_.as_ref().is_some_and(|l| !l.is_empty())
			{
				format!("If {cond}")
			} else {
				format!("Continue only if {cond}")
			}
		}
		Step::GetRecord(s) => format!("Read the record {}", s.uri),
		Step::GetProfile(s) => format!("Read the profile of {}", s.actor),
		Step::SearchRecords(s) => match s.source.as_str() {
			"repo" => format!(
				"Find {} records of {}",
				s.collection.as_deref().unwrap_or("?"),
				s.repo.as_deref().unwrap_or("?")
			),
			"backlinks" => format!(
				"Find records linking to {} (not available here)",
				s.subject.as_deref().unwrap_or("?")
			),
			_ => format!("Search posts for “{}”", s.query.as_deref().unwrap_or("")),
		},
		Step::FetchUrl(s) => {
			format!(
				"Fetch {} ({})",
				clip(&s.url, 80),
				s.response_format.as_deref().unwrap_or("json")
			)
		}
		Step::SetVariable(s) => format!("Set {} to “{}”", s.name, clip(&s.value, 60)),
		Step::ForEach(f) => {
			format!("For each item of {} (at most {})", f.path, f.max_items.unwrap_or(10))
		}
		Step::CreateRecord(s) => format!("Create a {}", collection_name(&s.collection)),
		Step::UpdateRecord(s) => format!("Edit the record {}", s.uri),
		Step::DeleteRecord(s) => format!("Delete the record {}", s.uri),
		Step::Post(s) => format!("Post “{}”", clip(&s.text, 80)),
		Step::Webhook(s) => format!("Send a webhook to {}", clip(&s.url, 80)),
		Step::Hook(s) => format!("Call the hook {} (not available here)", s.hook),
		Step::Notify(s) => format!("Notify me: “{}”", clip(&s.title, 60)),
		Step::Stop(s) => match &s.reason {
			Some(r) => format!("Stop ({r})"),
			None => "Stop".into(),
		},
	}
}

/// A one-line summary: the trigger and the main actions.
pub fn summary(a: &Automation) -> String {
	let actions: Vec<String> = walk_steps(&a.steps)
		.into_iter()
		.filter(|(s, _)| s.is_side_effect())
		.map(|(s, _)| match s {
			Step::CreateRecord(c) => format!("create a {}", collection_name(&c.collection)),
			Step::UpdateRecord(_) => "edit a record".into(),
			Step::DeleteRecord(_) => "delete a record".into(),
			Step::Post(_) => "post".into(),
			Step::Webhook(_) => "send a webhook".into(),
			Step::Notify(_) => "notify me".into(),
			_ => "call a hook".into(),
		})
		.collect::<BTreeSet<_>>()
		.into_iter()
		.collect();
	if actions.is_empty() {
		trigger_text(&a.trigger)
	} else {
		format!("{} → {}", trigger_text(&a.trigger), actions.join(", "))
	}
}

/// What an automation may do, for "Use this automation".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Permissions {
	pub trigger: String,
	/// Hosts requests go to (`None`: a URL taken from the run).
	pub hosts: BTreeSet<String>,
	pub any_host: bool,
	/// Secret name → hosts it is sent to.
	pub secrets: BTreeMap<String, BTreeSet<String>>,
	/// What it writes: `(what, fixed target)`.
	pub writes: Vec<(String, bool)>,
	pub posts: bool,
	pub notifies: bool,
}

/// A target counts as the event's own only when it is one whole `{{event.…}}`.
fn fixed_target(uri: &str) -> bool {
	let t = uri.trim();
	!(t.starts_with("{{") && t.ends_with("}}") && t[2..t.len() - 2].trim().starts_with("event."))
}

pub fn permissions(a: &Automation) -> Permissions {
	let mut p = Permissions { trigger: trigger_text(&a.trigger), ..Default::default() };
	for (step, _) in walk_steps(&a.steps) {
		match step {
			Step::FetchUrl(s) if s.response_format.as_deref() != Some("linkMeta") => add_request(
				&mut p,
				&s.url,
				s.headers.as_deref().unwrap_or(&[]).iter().map(|h| h.value.as_str()),
			),
			Step::FetchUrl(_) => {
				p.hosts.insert("cardyb.bsky.app (link preview)".into());
			}
			Step::Webhook(s) => add_request(
				&mut p,
				&s.url,
				s.headers.as_deref().unwrap_or(&[]).iter().map(|h| h.value.as_str()),
			),
			Step::CreateRecord(s) => {
				p.writes.push((format!("creates a {}", collection_name(&s.collection)), false))
			}
			Step::UpdateRecord(s) => {
				p.writes.push((format!("edits {}", s.uri), fixed_target(&s.uri)))
			}
			Step::DeleteRecord(s) => {
				p.writes.push((format!("deletes {}", s.uri), fixed_target(&s.uri)))
			}
			Step::Post(s) => {
				p.posts = true;
				for (what, v) in
					[("replies to", &s.reply_to), ("quotes", &s.quote), ("links", &s.embed_link)]
				{
					if let Some(v) = v {
						p.writes.push((format!("post {what} {v}"), fixed_target(v)));
					}
				}
			}
			Step::Notify(_) => p.notifies = true,
			_ => {}
		}
	}
	p
}

fn add_request<'s>(p: &mut Permissions, url: &'s str, headers: impl Iterator<Item = &'s str>) {
	let host = literal_origin(url).map(|h| h.to_lowercase());
	match &host {
		Some(h) => {
			p.hosts.insert(h.clone());
		}
		None => p.any_host = true,
	}
	for text in std::iter::once(url).chain(headers) {
		for ph in placeholders(text) {
			if let Some(n) = secret_name(&ph) {
				let set = p.secrets.entry(n.to_string()).or_default();
				if let Some(h) = &host {
					set.insert(h.clone());
				}
			}
		}
	}
}

/// For each `{{secret:NAME}}` used, the literal hosts it is sent to.
pub fn secret_hosts(steps: &[Step]) -> BTreeMap<String, BTreeSet<String>> {
	let mut p = Permissions::default();
	for (step, _) in walk_steps(steps) {
		match step {
			Step::FetchUrl(s) if s.response_format.as_deref() != Some("linkMeta") => add_request(
				&mut p,
				&s.url,
				s.headers.as_deref().unwrap_or(&[]).iter().map(|h| h.value.as_str()),
			),
			Step::Webhook(s) => add_request(
				&mut p,
				&s.url,
				s.headers.as_deref().unwrap_or(&[]).iter().map(|h| h.value.as_str()),
			),
			_ => {}
		}
	}
	p.secrets
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::automations::templates::templates;

	#[test]
	fn texts() {
		let all = templates();
		let a = |id: &str| -> Automation {
			let t = all.iter().find(|t| t.id == id).unwrap();
			let mut v = t.automation.clone();
			v["createdAt"] = "2026-12-01T00:00:00.000Z".into();
			serde_json::from_value(v).unwrap()
		};
		assert_eq!(
			summary(&a("notify-replies-mentions")),
			"When someone replies to you or mentions you → notify me"
		);
		assert_eq!(trigger_text(&a("daily-reminder").trigger), "Runs every day at 09:00 (UTC)");
		assert_eq!(summary(&a("save-liked-links")), "When you create a like → create a page entry");
		let p = permissions(&a("webhook-posts"));
		assert_eq!(p.hosts.iter().collect::<Vec<_>>(), ["example.com"]);
		assert_eq!(p.secrets["WEBHOOK_TOKEN"].iter().collect::<Vec<_>>(), ["example.com"]);
		let p = permissions(&a("announce-pages"));
		assert!(p.posts);
		assert_eq!(
			p.writes,
			vec![("post links https://atpage.app/page/{{self}}/{{event.rkey}}".to_string(), true)]
		);
	}
}
