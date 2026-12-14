#![allow(dead_code)] // Parts are used by the Feed, Pages and Automations as they land.

//! Shared XRPC client: public queries (AppView, PDS, relay) and authenticated
//! calls with the signed-in session (refreshed once on `ExpiredToken`).
//!
//! Every network read and write of the Feed, Pages and Automations goes
//! through here, so errors, timeouts and session refresh behave the same.

pub mod follows;
pub mod graph;
pub mod identity;
pub mod jetstream;
pub mod relay;
pub mod repo;

use std::fmt;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::resources::auth::{refresh_session, AuthData};

/// Public Bluesky AppView (CORS-enabled, no auth).
pub const APPVIEW: &str = "https://public.api.bsky.app";
/// PLC directory for `did:plc` documents.
pub const PLC: &str = "https://plc.directory";

/// Per-request timeout.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// An XRPC or network failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrpcError {
	/// HTTP status; 0 for network errors and undecodable answers.
	pub status: u16,
	/// XRPC error name (`RecordNotFound`, `ExpiredToken`, …) or a local kind.
	pub error: String,
	pub message: String,
}

impl XrpcError {
	pub fn network(message: impl Into<String>) -> Self {
		Self { status: 0, error: "NetworkError".into(), message: message.into() }
	}

	pub fn decode(message: impl Into<String>) -> Self {
		Self { status: 0, error: "DecodeError".into(), message: message.into() }
	}

	pub fn local(error: &str, message: impl Into<String>) -> Self {
		Self { status: 0, error: error.into(), message: message.into() }
	}

	/// The record or repo does not exist (deleted, never written).
	pub fn is_not_found(&self) -> bool {
		self.error == "RecordNotFound" || self.error == "NotFound" || self.status == 404
	}

	pub fn is_expired_token(&self) -> bool {
		self.error == "ExpiredToken"
	}

	/// Worth trying again later (network, rate limit, server side).
	pub fn is_transient(&self) -> bool {
		self.status == 0 && self.error == "NetworkError"
			|| self.status == 408
			|| self.status == 429
			|| self.status >= 500
	}
}

impl fmt::Display for XrpcError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if self.status == 0 {
			write!(f, "{}: {}", self.error, self.message)
		} else {
			write!(f, "{} {}: {}", self.status, self.error, self.message)
		}
	}
}

impl std::error::Error for XrpcError {}

#[derive(Deserialize, Default)]
struct ErrorBody {
	#[serde(default)]
	error: Option<String>,
	#[serde(default)]
	message: Option<String>,
}

thread_local! {
	static CLIENT: reqwest::Client = reqwest::Client::new();
}

pub fn client() -> reqwest::Client {
	CLIENT.with(|c| c.clone())
}

/// `https://host/xrpc/<nsid>`; `base` may carry a trailing slash.
pub fn endpoint(base: &str, nsid: &str) -> String {
	format!("{}/xrpc/{}", base.trim_end_matches('/'), nsid)
}

/// Sends a request and decodes a JSON answer, mapping non-2xx to [`XrpcError`].
pub async fn send<T: DeserializeOwned>(req: reqwest::RequestBuilder) -> Result<T, XrpcError> {
	let text = send_text(req).await?;
	serde_json::from_str::<T>(&text).map_err(|e| XrpcError::decode(e.to_string()))
}

/// Like [`send`], returning the body as text.
pub async fn send_text(req: reqwest::RequestBuilder) -> Result<String, XrpcError> {
	let res = req
		.timeout(REQUEST_TIMEOUT)
		.send()
		.await
		.map_err(|e| XrpcError::network(e.to_string()))?;
	let status = res.status().as_u16();
	let text = res.text().await.map_err(|e| XrpcError::network(e.to_string()))?;
	if (200..300).contains(&status) {
		return Ok(text);
	}
	let body: ErrorBody = serde_json::from_str(&text).unwrap_or_default();
	Err(XrpcError {
		status,
		error: body.error.unwrap_or_else(|| format!("Http{status}")),
		message: body.message.unwrap_or_default(),
	})
}

/// A public (unauthenticated) query.
pub async fn query<T: DeserializeOwned, P: Serialize + ?Sized>(
	base: &str,
	nsid: &str,
	params: &P,
) -> Result<T, XrpcError> {
	send(client().get(endpoint(base, nsid)).query(params)).await
}

/// An authenticated query against the signed-in account's PDS (which proxies
/// `app.bsky.*` to the AppView). Refreshes the session once if it expired.
pub async fn auth_query<T: DeserializeOwned, P: Serialize + ?Sized>(
	auth: &AuthData,
	nsid: &str,
	params: &P,
) -> Result<T, XrpcError> {
	let url = endpoint(&auth.service, nsid);
	let first = send(client().get(&url).query(params).bearer_auth(&auth.access)).await;
	match first {
		Err(e) if e.is_expired_token() => {
			let fresh = refresh_session(auth).await?;
			send(client().get(&url).query(params).bearer_auth(&fresh.access)).await
		}
		other => other,
	}
}

/// An authenticated procedure (JSON body) against the signed-in account's PDS.
pub async fn auth_procedure<T: DeserializeOwned, B: Serialize + ?Sized>(
	auth: &AuthData,
	nsid: &str,
	body: &B,
) -> Result<T, XrpcError> {
	let url = endpoint(&auth.service, nsid);
	let first = send(client().post(&url).json(body).bearer_auth(&auth.access)).await;
	match first {
		Err(e) if e.is_expired_token() => {
			let fresh = refresh_session(auth).await?;
			send(client().post(&url).json(body).bearer_auth(&fresh.access)).await
		}
		other => other,
	}
}

/// Current time in UTC epoch milliseconds (browser clock).
pub fn now_ms() -> i64 {
	js_sys::Date::now() as i64
}

/// Splits `at://<did>/<collection>/<rkey>`.
pub fn split_at_uri(uri: &str) -> Option<(&str, &str, &str)> {
	let rest = uri.strip_prefix("at://")?;
	let mut it = rest.splitn(3, '/');
	let did = it.next()?;
	let col = it.next()?;
	let rkey = it.next()?;
	if did.is_empty() || col.is_empty() || rkey.is_empty() || rkey.contains('/') {
		return None;
	}
	Some((did, col, rkey))
}

/// Runs `jobs` with at most `n` in flight, keeping the input order in the output.
pub async fn pool<J, R, F, Fut>(jobs: Vec<J>, n: usize, run: F) -> Vec<R>
where
	F: Fn(J) -> Fut,
	Fut: std::future::Future<Output = R>,
{
	use futures::stream::{self, StreamExt};
	let mut out: Vec<(usize, R)> = stream::iter(jobs.into_iter().enumerate())
		.map(|(i, j)| {
			let fut = run(j);
			async move { (i, fut.await) }
		})
		.buffer_unordered(n.max(1))
		.collect()
		.await;
	out.sort_by_key(|(i, _)| *i);
	out.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn splits_at_uris() {
		assert_eq!(
			split_at_uri("at://did:plc:abc/app.atpage.page/3l2aaaaaaaaaa"),
			Some(("did:plc:abc", "app.atpage.page", "3l2aaaaaaaaaa"))
		);
		assert_eq!(split_at_uri("at://did:plc:abc/app.atpage.page"), None);
		assert_eq!(split_at_uri("https://x/y/z"), None);
		assert_eq!(split_at_uri("at://did:plc:abc/c/r/extra"), None);
	}

	#[test]
	fn transient_errors() {
		assert!(XrpcError::network("x").is_transient());
		assert!(!XrpcError::decode("x").is_transient());
		let e = XrpcError { status: 503, error: "Http503".into(), message: String::new() };
		assert!(e.is_transient());
		let e = XrpcError { status: 400, error: "RecordNotFound".into(), message: String::new() };
		assert!(!e.is_transient() && e.is_not_found());
	}
}
