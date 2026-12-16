use serde::{Deserialize, Serialize};

use crate::xrpc;

/// for put record response
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct PutResp {
	pub uri: String,
	pub cid: String,
}

pub async fn get_record(col: &str, rkey: &str, serv: &str, did: &str) -> Result<String, String> {
	let req = xrpc::client().get(xrpc::endpoint(serv, "com.atproto.repo.getRecord")).query(&[
		("repo", did),
		("collection", col),
		("rkey", rkey),
	]);
	xrpc::send_text(req).await.map_err(|e| format!("get_record err: {e}"))
}
