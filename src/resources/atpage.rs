use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::xrpc::repo;

use super::{
	auth::{AuthData, resolve_did},
	record::{PutResp, get_record},
};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct AtPageResp {
	pub uri: String,
	pub cid: String,
	pub value: AtPageValue,
}

/// for record atpage including links
#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct AtPageValue {
	#[serde(rename = "$type")]
	pub kind: String,
	pub links: Vec<LinkEntry>,
	pub title: Option<String>,
	pub description: Option<String>,
	pub style: Option<String>,
}

/// for record link entry
#[derive(Clone, Default, Serialize, Deserialize, Debug)]
#[allow(non_snake_case)]
pub struct LinkEntry {
	pub url: String,
	pub name: String,
	pub order: i32,
	pub createdAt: i64,
	pub description: Option<String>,
	pub category: Option<String>,
	pub icon: Option<String>,
	pub style: Option<String>,
}

pub async fn fetch_atpage(did: String) -> Option<AtPageValue> {
	// First `/:handle` load: index.html may have read the record already.
	if let Some(pre) = crate::helper::prefetch::page(&did).await {
		if let Some(doc) = &pre.doc {
			crate::xrpc::identity::remember_doc(&did, doc);
		}
		match pre.record.status {
			200 => return parse_atpage(&pre.record.text),
			// No page record (RecordNotFound), as `get_atpage_record` reads it.
			400 | 404 => return None,
			_ => {}
		}
	}
	let service = resolve_did(&did).await.service;
	get_atpage_record(&did, &service).await
}

fn parse_atpage(raw: &str) -> Option<AtPageValue> {
	match serde_json::from_str::<AtPageResp>(raw) {
		Ok(data_res) => Some(data_res.value),
		Err(e) => {
			gloo::console::log!("get_atpage_record de error: ", format!("{:?}", e));
			None
		}
	}
}

pub async fn get_atpage_record(did: &str, service: &str) -> Option<AtPageValue> {
	match get_record("one.atpage.page", "self", service, &did).await {
		Ok(raw_data) => parse_atpage(&raw_data),
		Err(e) => {
			gloo::console::log!("get_atpage_record error: ", format!("{:?}", e));
			return None;
		}
	}
}

pub async fn put_atpage_record(usr: AuthData, data: &AtPageValue) -> Result<PutResp, String> {
	let record = json!({
		"$type": "one.atpage.page",
		"links": data.links,
		"title": data.title.clone().unwrap_or_default(),
		"description": data.description.clone().unwrap_or_default(),
		"style": data.style.clone().unwrap_or_default(),
	});
	let out = repo::put_record(&usr, "one.atpage.page", "self", &record, None)
		.await
		.map_err(|e| format!("put_atpage_record err: {e}"))?;
	Ok(PutResp { uri: out.uri, cid: out.cid })
}

/// Links sorted by their `order`; ties keep the record's array order.
pub fn sorted_links(mut links: Vec<LinkEntry>) -> Vec<LinkEntry> {
	links.sort_by_key(|l| l.order);
	links
}

/// Links grouped for display on the handle page.
pub struct LinkGroups {
	/// Links without a style, shown as a row of icons.
	pub icons: Vec<LinkEntry>,
	/// Styled links shown as cards, by category ("" = no category). A category
	/// takes the place of its first link; links keep their order inside it.
	pub cards: Vec<(String, Vec<LinkEntry>)>,
}

fn is_styled(link: &LinkEntry) -> bool {
	link.style.as_deref().is_some_and(|s| !s.trim().is_empty())
}

pub fn group_links(links: Vec<LinkEntry>) -> LinkGroups {
	let mut icons = Vec::new();
	let mut cards: Vec<(String, Vec<LinkEntry>)> = Vec::new();
	for link in sorted_links(links) {
		if !is_styled(&link) {
			icons.push(link);
			continue;
		}
		let category = link.category.as_deref().map(str::trim).unwrap_or_default().to_string();
		match cards.iter_mut().find(|(c, _)| *c == category) {
			Some((_, lnks)) => lnks.push(link),
			None => cards.push((category, vec![link])),
		}
	}
	LinkGroups { icons, cards }
}
