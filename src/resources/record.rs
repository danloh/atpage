use serde::{Deserialize, Serialize};

use crate::xrpc;

/// for put record response
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct PutResp {
	pub uri: String,
	pub cid: String,
}

// FIXME, how to handle panic better?
/// split at: URI, return (did, collection, rkey)
pub fn uri_parts(uri: &str) -> (String, String, String) {
	// uri: at://<DID>/<COLLECTION>/<RKEY>
	let lst: Vec<&str> = uri.split("/").collect();
	if lst.len() < 5 {
		return (String::new(), String::new(), String::new());
	}
	(lst[2].to_string(), lst[3].to_string(), lst[4].to_string())
}

pub async fn get_record(col: &str, rkey: &str, serv: &str, did: &str) -> Result<String, String> {
	let req = xrpc::client()
		.get(xrpc::endpoint(serv, "com.atproto.repo.getRecord"))
		.query(&[("repo", did), ("collection", col), ("rkey", rkey)]);
	xrpc::send_text(req).await.map_err(|e| format!("get_record err: {e}"))
}

pub async fn list_record(
	col: &str,
	serv: &str,
	did: &str,
	cursor: Option<String>,
) -> Result<String, String> {
	let mut params = vec![("repo", did), ("collection", col)];
	if let Some(cur) = cursor.as_deref() {
		params.push(("cursor", cur));
	}
	let req = xrpc::client().get(xrpc::endpoint(serv, "com.atproto.repo.listRecords")).query(&params);
	xrpc::send_text(req).await.map_err(|e| format!("list_record err: {e}"))
}
