use std::collections::HashMap;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::xrpc::repo;

use super::{
	auth::{resolve_did, AuthData},
	record::{get_record, PutResp},
};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct AtPageResp {
	pub uri: String,
	pub cid: String,
	pub value: AtPageValue,
}

/// for record atpage including links, services
#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct AtPageValue {
	#[serde(rename = "$type")]
	pub kind: String,
	pub links: Vec<LinkEntry>,
	pub services: Vec<String>,
	pub title: Option<String>,
	pub description: Option<String>,
	pub style: Option<String>,
	pub script: Option<String>,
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
	let service = resolve_did(&did).await.service;
	get_atpage_record(&did, &service).await
}

pub async fn get_atpage_record(did: &str, service: &str) -> Option<AtPageValue> {
	match get_record("one.atpage.page", "self", service, &did).await {
		Ok(raw_data) => match serde_json::from_str::<AtPageResp>(&raw_data) {
			Ok(data_res) => {
				let value: AtPageValue = data_res.value;
				return Some(value);
			}
			Err(e) => {
				gloo::console::log!("get_atpage_record de error: ", format!("{:?}", e));
				return None;
			}
		},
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
		"services": data.services,
		"title": data.title.clone().unwrap_or_default(),
		"description": data.description.clone().unwrap_or_default(),
		"style": data.style.clone().unwrap_or_default(),
		"script": data.script.clone().unwrap_or_default(),
	});
	let out = repo::put_record(&usr, "one.atpage.page", "self", &record, None)
		.await
		.map_err(|e| format!("put_atpage_record err: {e}"))?;
	Ok(PutResp { uri: out.uri, cid: out.cid })
}

/// Group links by category
pub fn links_to_map(links: Vec<LinkEntry>) -> HashMap<String, Vec<LinkEntry>> {
	let mut links_map: HashMap<String, Vec<LinkEntry>> = HashMap::new();
	for link in links {
		let catrgory = if link.style.clone().unwrap_or_default().is_empty() {
			String::new()
		} else {
			link.category.clone().and_then(|w|
			  if w.trim().is_empty() {None} else {Some(w)}
			)
			.unwrap_or_default()
		};

	  links_map
			.entry(catrgory)
			.and_modify(|lnks| lnks.push(link.clone()))
			.or_insert(vec![link]);
	}
	
	links_map
}
