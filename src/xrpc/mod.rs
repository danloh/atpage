#![allow(dead_code)] // Parts are used by the Feed, Pages and Automations as they land.

//! Shared XRPC client: public queries (AppView, PDS, relay) and authenticated
//! calls with the signed-in session (refreshed once on `ExpiredToken`).
//!
//! Every network read and write of the Feed, Pages and Automations goes
//! through here, so errors, timeouts and session refresh behave the same.

pub mod flight;
pub mod follows;
pub mod gate;
pub mod graph;
pub mod identity;
pub mod jetstream;
pub mod listing;
pub mod relay;
pub mod repo;

use std::fmt;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::resources::auth::{AuthData, refresh_session};
use crate::resources::oauth;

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
	/// OAuth servers say `error_description` instead of `message`.
	#[serde(default)]
	error_description: Option<String>,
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
	into_result(send_raw(req).await?)
}

/// An answer with the headers OAuth needs; only network failures are errors.
#[derive(Debug, Clone)]
pub struct RawResponse {
	pub status: u16,
	pub dpop_nonce: Option<String>,
	pub www_authenticate: Option<String>,
	pub text: String,
}

/// `429` answers retried at most (unauthenticated requests only).
const MAX_429_RETRIES: u32 = 3;
/// Longest wait before a `429` retry.
const MAX_429_WAIT_MS: u32 = 10_000;

/// How long a `429` asks to wait (`Retry-After` in seconds), else a backoff
/// of 1, 2, 4 s; at most [`MAX_429_WAIT_MS`].
fn retry_wait_ms(retry_after: Option<&str>, attempt: u32) -> u32 {
	let asked = retry_after.and_then(|v| v.trim().parse::<u32>().ok()).map(|s| s * 1000);
	asked.unwrap_or(1000 << attempt.min(4)).min(MAX_429_WAIT_MS)
}

/// Sends a request and reads the whole answer, whatever its status. At most
/// [`gate::PER_HOST`] requests go to one host at a time; a `429` is retried
/// after the wait it asks for, unless the request is authorized or carries a
/// DPoP proof (one must not be sent twice).
pub async fn send_raw(req: reqwest::RequestBuilder) -> Result<RawResponse, XrpcError> {
	let req =
		req.timeout(REQUEST_TIMEOUT).build().map_err(|e| XrpcError::network(e.to_string()))?;
	let host = req.url().host_str().unwrap_or_default().to_string();
	let retryable =
		!req.headers().contains_key("authorization") && !req.headers().contains_key("dpop");
	let mut next = Some(req);
	let mut attempt = 0;
	loop {
		let Some(req) = next.take() else {
			return Err(XrpcError::network("request could not be sent again"));
		};
		next = if retryable && attempt < MAX_429_RETRIES { req.try_clone() } else { None };
		let permit = gate::enter(&host).await;
		let res = client().execute(req).await.map_err(|e| XrpcError::network(e.to_string()))?;
		let status = res.status().as_u16();
		let header =
			|name: &str| res.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
		let dpop_nonce = header("dpop-nonce");
		let www_authenticate = header("www-authenticate");
		let retry_after = header("retry-after");
		let text = res.text().await.map_err(|e| XrpcError::network(e.to_string()))?;
		drop(permit);
		if status == 429 && next.is_some() {
			let wait = retry_wait_ms(retry_after.as_deref(), attempt);
			gloo::timers::future::TimeoutFuture::new(wait).await;
			attempt += 1;
			continue;
		}
		return Ok(RawResponse { status, dpop_nonce, www_authenticate, text });
	}
}

/// The body of a 2xx answer, else the XRPC (or OAuth) error it carries.
pub fn into_result(raw: RawResponse) -> Result<String, XrpcError> {
	if (200..300).contains(&raw.status) {
		return Ok(raw.text);
	}
	let status = raw.status;
	let body: ErrorBody = serde_json::from_str(&raw.text).unwrap_or_default();
	Err(XrpcError {
		status,
		error: body.error.unwrap_or_else(|| format!("Http{status}")),
		message: body.message.or(body.error_description).unwrap_or_default(),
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

/// An authenticated request to `url`: adds the session's credentials
/// (Bearer, or DPoP for OAuth), retries once with a new DPoP nonce, and
/// refreshes the session once when the access token is expired.
pub async fn auth_send_text(
	auth: &AuthData,
	method: reqwest::Method,
	url: &str,
	build: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> Result<String, XrpcError> {
	let mut auth = auth.clone();
	let mut refreshed = false;
	if auth.oauth.as_ref().is_some_and(|o| o.expiring()) {
		auth = refresh_session(&auth).await?;
		refreshed = true;
	}
	let mut nonce_retried = false;
	loop {
		let req = build(client().request(method.clone(), url));
		let req = oauth::authorize(req, &auth, method.as_str(), url).await?;
		let raw = send_raw(req).await?;
		let is_oauth = auth.oauth.is_some();
		if is_oauth {
			oauth::remember_nonce(url, &raw);
			if !nonce_retried && oauth::wants_nonce(&raw) {
				nonce_retried = true;
				continue;
			}
		}
		match into_result(raw) {
			Err(e) if !refreshed && (e.is_expired_token() || (is_oauth && e.status == 401)) => {
				auth = refresh_session(&auth).await?;
				refreshed = true;
				nonce_retried = false;
			}
			other => return other,
		}
	}
}

/// An authenticated query against the signed-in account's PDS (which proxies
/// `app.bsky.*` to the AppView).
pub async fn auth_query<T: DeserializeOwned, P: Serialize + ?Sized>(
	auth: &AuthData,
	nsid: &str,
	params: &P,
) -> Result<T, XrpcError> {
	let url = endpoint(&auth.service, nsid);
	let text = auth_send_text(auth, reqwest::Method::GET, &url, |r| r.query(params)).await?;
	serde_json::from_str::<T>(&text).map_err(|e| XrpcError::decode(e.to_string()))
}

/// An authenticated procedure (JSON body) against the signed-in account's PDS.
pub async fn auth_procedure<T: DeserializeOwned, B: Serialize + ?Sized>(
	auth: &AuthData,
	nsid: &str,
	body: &B,
) -> Result<T, XrpcError> {
	let url = endpoint(&auth.service, nsid);
	let text = auth_send_text(auth, reqwest::Method::POST, &url, |r| r.json(body)).await?;
	serde_json::from_str::<T>(&text).map_err(|e| XrpcError::decode(e.to_string()))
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
	fn waits_after_429() {
		assert_eq!(retry_wait_ms(Some("3"), 0), 3_000);
		assert_eq!(retry_wait_ms(Some("120"), 0), MAX_429_WAIT_MS);
		assert_eq!(retry_wait_ms(Some("Wed, 21 Oct 2026 07:28:00 GMT"), 1), 2_000);
		assert_eq!((retry_wait_ms(None, 0), retry_wait_ms(None, 2)), (1_000, 4_000));
	}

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
