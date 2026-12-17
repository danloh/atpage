//! `com.atproto.repo.*`: public reads from any repo's PDS, and writes to the
//! signed-in account's own repo.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{XrpcError, auth_procedure, identity, query, split_at_uri};
use crate::resources::auth::AuthData;

/// One record as `getRecord` / `listRecords` return it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
	pub uri: String,
	#[serde(default)]
	pub cid: String,
	pub value: Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListOut {
	#[serde(default)]
	pub records: Vec<Record>,
	#[serde(default)]
	pub cursor: Option<String>,
}

/// `uri` + `cid` of a written record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteOut {
	pub uri: String,
	pub cid: String,
}

/// Reads one record from `pds`.
pub async fn get_record(
	pds: &str,
	repo: &str,
	collection: &str,
	rkey: &str,
) -> Result<Record, XrpcError> {
	query(
		pds,
		"com.atproto.repo.getRecord",
		&[("repo", repo), ("collection", collection), ("rkey", rkey)],
	)
	.await
}

/// Reads a record by AT-URI, resolving the repo's PDS. A PDS that says the
/// record does not exist may be stale after a move: the DID is resolved
/// again once.
pub async fn get_record_by_uri(uri: &str) -> Result<Record, XrpcError> {
	let (did, col, rkey) =
		split_at_uri(uri).ok_or_else(|| XrpcError::local("InvalidUri", uri.to_string()))?;
	let pds = identity::pds_for(did).await?;
	match get_record(&pds, did, col, rkey).await {
		Err(e) if e.is_not_found() || e.error == "RepoNotFound" => {
			identity::forget(did);
			let again = identity::pds_for(did).await?;
			if again == pds { Err(e) } else { get_record(&again, did, col, rkey).await }
		}
		other => other,
	}
}

/// One page of a collection, newest record key first unless `reverse`.
pub async fn list_records(
	pds: &str,
	repo: &str,
	collection: &str,
	limit: u32,
	cursor: Option<&str>,
	reverse: bool,
) -> Result<ListOut, XrpcError> {
	let limit = limit.clamp(1, 100).to_string();
	let mut params: Vec<(&str, &str)> =
		vec![("repo", repo), ("collection", collection), ("limit", &limit)];
	if let Some(c) = cursor {
		params.push(("cursor", c));
	}
	if reverse {
		params.push(("reverse", "true"));
	}
	query(pds, "com.atproto.repo.listRecords", &params).await
}

/// Reads up to `max` records of a collection (newest first), paging as needed.
/// Returns the records and whether more were left unread.
pub async fn list_all(
	pds: &str,
	repo: &str,
	collection: &str,
	max: usize,
) -> Result<(Vec<Record>, bool), XrpcError> {
	let mut out = Vec::new();
	let mut cursor: Option<String> = None;
	loop {
		let want = (max - out.len()).min(100) as u32;
		let page = list_records(pds, repo, collection, want, cursor.as_deref(), false).await?;
		let n = page.records.len();
		out.extend(page.records);
		match page.cursor {
			// A repeated cursor would loop forever: stop there.
			Some(c) if n > 0 && out.len() < max && Some(&c) != cursor.as_ref() => cursor = Some(c),
			Some(_) if n > 0 && out.len() >= max => return Ok((out, true)),
			_ => return Ok((out, false)),
		}
	}
}

#[derive(Debug, Clone, Deserialize)]
struct Described {
	#[serde(default)]
	collections: Vec<String>,
}

/// The collections a repo holds records in (`describeRepo`).
pub async fn collections_of(pds: &str, repo: &str) -> Result<Vec<String>, XrpcError> {
	let d: Described = query(pds, "com.atproto.repo.describeRepo", &[("repo", repo)]).await?;
	Ok(d.collections)
}

/// Creates a record in the signed-in account's repo. `rkey` `None` lets the
/// PDS pick a TID.
pub async fn create_record(
	auth: &AuthData,
	collection: &str,
	rkey: Option<&str>,
	record: &Value,
) -> Result<WriteOut, XrpcError> {
	let mut body = json!({
		"repo": auth.did,
		"collection": collection,
		"record": record,
	});
	if let Some(k) = rkey {
		body["rkey"] = json!(k);
	}
	let out = auth_procedure(auth, "com.atproto.repo.createRecord", &body).await;
	super::listing::forget(&auth.did);
	out
}

/// Creates or replaces a record. With `swap`, the write fails unless the
/// current record has that CID (`Some("")` is not allowed; use `None`).
pub async fn put_record(
	auth: &AuthData,
	collection: &str,
	rkey: &str,
	record: &Value,
	swap: Option<&str>,
) -> Result<WriteOut, XrpcError> {
	let mut body = json!({
		"repo": auth.did,
		"collection": collection,
		"rkey": rkey,
		"record": record,
	});
	if let Some(cid) = swap {
		body["swapRecord"] = json!(cid);
	}
	let out = auth_procedure(auth, "com.atproto.repo.putRecord", &body).await;
	super::listing::forget(&auth.did);
	out
}

pub async fn delete_record(auth: &AuthData, collection: &str, rkey: &str) -> Result<(), XrpcError> {
	let body = json!({ "repo": auth.did, "collection": collection, "rkey": rkey });
	let out: Result<Value, _> = auth_procedure(auth, "com.atproto.repo.deleteRecord", &body).await;
	super::listing::forget(&auth.did);
	out.map(|_| ())
}

/// One operation of `applyWrites`.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
	Create { collection: String, rkey: Option<String>, value: Value },
	Update { collection: String, rkey: String, value: Value },
	Delete { collection: String, rkey: String },
}

impl Write {
	fn to_json(&self) -> Value {
		match self {
			Write::Create { collection, rkey, value } => {
				let mut v = json!({
					"$type": "com.atproto.repo.applyWrites#create",
					"collection": collection,
					"value": value,
				});
				if let Some(k) = rkey {
					v["rkey"] = json!(k);
				}
				v
			}
			Write::Update { collection, rkey, value } => json!({
				"$type": "com.atproto.repo.applyWrites#update",
				"collection": collection,
				"rkey": rkey,
				"value": value,
			}),
			Write::Delete { collection, rkey } => json!({
				"$type": "com.atproto.repo.applyWrites#delete",
				"collection": collection,
				"rkey": rkey,
			}),
		}
	}
}

/// Most operations a PDS takes in one `applyWrites`.
pub const MAX_BATCH: usize = 200;

/// Applies the writes atomically (at most [`MAX_BATCH`]).
pub async fn apply_writes(auth: &AuthData, writes: &[Write]) -> Result<(), XrpcError> {
	if writes.is_empty() {
		return Ok(());
	}
	if writes.len() > MAX_BATCH {
		return Err(XrpcError::local("TooManyWrites", format!("{} > {MAX_BATCH}", writes.len())));
	}
	let body = json!({
		"repo": auth.did,
		"writes": writes.iter().map(Write::to_json).collect::<Vec<_>>(),
	});
	let out: Result<Value, _> = auth_procedure(auth, "com.atproto.repo.applyWrites", &body).await;
	super::listing::forget(&auth.did);
	out.map(|_| ())
}

#[derive(Deserialize)]
struct BlobOut {
	blob: Value,
}

/// Uploads a blob to the signed-in account's PDS; returns the blob ref to
/// put in a record.
pub async fn upload_blob(auth: &AuthData, bytes: Vec<u8>, mime: &str) -> Result<Value, XrpcError> {
	let url = super::endpoint(&auth.service, "com.atproto.repo.uploadBlob");
	let text = super::auth_send_text(auth, reqwest::Method::POST, &url, |r| {
		r.header("Content-Type", mime).body(bytes.clone())
	})
	.await?;
	let out: BlobOut = serde_json::from_str(&text).map_err(|e| XrpcError::decode(e.to_string()))?;
	Ok(out.blob)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn write_json_shapes() {
		let w = Write::Create { collection: "a.b.c".into(), rkey: None, value: json!({"x": 1}) };
		assert_eq!(
			w.to_json(),
			json!({"$type": "com.atproto.repo.applyWrites#create", "collection": "a.b.c", "value": {"x": 1}})
		);
		let w = Write::Delete { collection: "a.b.c".into(), rkey: "k".into() };
		assert_eq!(w.to_json()["rkey"], json!("k"));
	}
}
