//! atproto OAuth for a browser-only app: a public client (no secret, no
//! backend) using PAR, PKCE (S256) and DPoP-bound tokens, as the atproto
//! OAuth profile requires.
//!
//! - `client_id`: on a loopback host (`trunk serve`) the special
//!   `http://localhost?…` development client; elsewhere the URL of the static
//!   `oauth-client-metadata.json` written at build time (`scripts/oauth-metadata.sh`).
//! - The DPoP key is a non-extractable WebCrypto ES256 key kept in IndexedDB;
//!   tokens live in the `auth` session in localStorage like app-password ones.
//! - Server nonces (`DPoP-Nonce`) are remembered per origin, in memory.

use std::cell::RefCell;
use std::collections::HashMap;

use gloo::storage::{LocalStorage, Storage};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use web_sys::CryptoKey;

use super::auth::AuthData;
use crate::core::encoding::base64url_encode;
use crate::helper::{base, webcrypto};
use crate::xrpc::{self, RawResponse, XrpcError, client, identity};

/// What the app asks for: the account identity and its repo/AppView calls.
pub const SCOPE: &str = "atproto transition:generic";
/// Where the authorization server sends the browser back.
pub const CALLBACK_PATH: &str = "/oauth/callback";
/// Static client metadata, served next to `index.html`.
pub const METADATA_PATH: &str = "/oauth-client-metadata.json";

/// Pending sign-ins (by `state`), kept until the callback or for an hour.
const PENDING_KEY: &str = "atpage.oauth.pending";
const PENDING_TTL_MS: i64 = 60 * 60 * 1000;
/// Refresh this long before the access token expires.
const EXPIRY_MARGIN_MS: i64 = 60 * 1000;

/// The OAuth half of a session (absent for app-password sessions).
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthSession {
	pub issuer: String,
	pub token_endpoint: String,
	#[serde(default)]
	pub revocation_endpoint: Option<String>,
	/// The client id the tokens were issued to.
	pub client_id: String,
	/// IndexedDB id of the DPoP key pair.
	pub key_id: String,
	/// When the access token expires (epoch ms; 0 = unknown).
	#[serde(default)]
	pub expires_at: i64,
	#[serde(default)]
	pub scope: String,
}

impl OAuthSession {
	pub fn expiring(&self) -> bool {
		self.expires_at > 0 && self.expires_at - xrpc::now_ms() < EXPIRY_MARGIN_MS
	}
}

// ---- Client identity ----

fn location() -> web_sys::Location {
	leptos::prelude::window().location()
}

fn origin() -> String {
	location().origin().unwrap_or_default()
}

fn hostname() -> String {
	location().hostname().unwrap_or_default()
}

/// Served from a loopback address, where the development client applies.
pub fn is_loopback() -> bool {
	matches!(hostname().as_str(), "127.0.0.1" | "[::1]" | "localhost")
}

/// On `localhost`, the same URL on `127.0.0.1` (loopback redirect URIs must
/// use an IP); `None` elsewhere.
pub fn loopback_ip_url() -> Option<String> {
	(hostname() == "localhost")
		.then(|| location().href().unwrap_or_default().replacen("://localhost", "://127.0.0.1", 1))
}

pub fn redirect_uri() -> String {
	format!("{}{}{}", origin(), base::base(), CALLBACK_PATH)
}

pub fn client_id() -> String {
	if is_loopback() {
		let enc = |s: &str| String::from(js_sys::encode_uri_component(s));
		format!("http://localhost?redirect_uri={}&scope={}", enc(&redirect_uri()), enc(SCOPE))
	} else {
		format!("{}{}{}", origin(), base::base(), METADATA_PATH)
	}
}

// ---- Discovery ----

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ServerMeta {
	issuer: String,
	authorization_endpoint: String,
	token_endpoint: String,
	pushed_authorization_request_endpoint: String,
	#[serde(default)]
	revocation_endpoint: Option<String>,
	#[serde(default)]
	dpop_signing_alg_values_supported: Vec<String>,
}

#[derive(Deserialize)]
struct ResourceMeta {
	#[serde(default)]
	authorization_servers: Vec<String>,
}

fn trim_url(u: &str) -> String {
	u.trim().trim_end_matches('/').to_string()
}

/// The authorization server named by a PDS (resource server).
async fn issuer_of_pds(pds: &str) -> Result<String, XrpcError> {
	let url = format!("{}/.well-known/oauth-protected-resource", trim_url(pds));
	let meta: ResourceMeta = xrpc::send(client().get(url)).await?;
	meta.authorization_servers
		.first()
		.map(|s| trim_url(s))
		.filter(|s| crate::helper::utils::https_or_loopback(s))
		.ok_or_else(|| {
			XrpcError::local("NoAuthServer", format!("{pds} names no authorization server"))
		})
}

async fn server_meta(issuer: &str) -> Result<ServerMeta, XrpcError> {
	let url = format!("{}/.well-known/oauth-authorization-server", trim_url(issuer));
	let meta: ServerMeta = xrpc::send(client().get(url)).await?;
	if trim_url(&meta.issuer) != trim_url(issuer) {
		return Err(XrpcError::local(
			"BadIssuer",
			format!("{issuer} claims to be {}", meta.issuer),
		));
	}
	if !meta.dpop_signing_alg_values_supported.is_empty()
		&& !meta.dpop_signing_alg_values_supported.iter().any(|a| a == "ES256")
	{
		return Err(XrpcError::local(
			"NoEs256",
			format!("{issuer} does not accept ES256 DPoP keys"),
		));
	}
	for e in [
		&meta.authorization_endpoint,
		&meta.token_endpoint,
		&meta.pushed_authorization_request_endpoint,
	] {
		if !crate::helper::utils::https_or_loopback(e) {
			return Err(XrpcError::local("BadEndpoint", format!("insecure endpoint {e}")));
		}
	}
	Ok(meta)
}

// ---- DPoP ----

thread_local! {
	static NONCES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
	static KEYS: RefCell<HashMap<String, (CryptoKey, Value)>> = RefCell::new(HashMap::new());
}

fn url_origin(url: &str) -> String {
	url::Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_default()
}

/// Notes a server's `DPoP-Nonce` for later proofs to its origin.
pub fn remember_nonce(url: &str, raw: &RawResponse) {
	if let Some(n) = raw.dpop_nonce.as_ref().filter(|n| !n.is_empty()) {
		NONCES.with(|m| m.borrow_mut().insert(url_origin(url), n.clone()));
	}
}

/// The server asks for a (new) nonce: try once more with it.
pub fn wants_nonce(raw: &RawResponse) -> bool {
	(raw.status == 400 || raw.status == 401)
		&& (raw.www_authenticate.as_deref().is_some_and(|w| w.contains("use_dpop_nonce"))
			|| raw.text.contains("use_dpop_nonce"))
}

async fn key(id: &str) -> Result<(CryptoKey, Value), String> {
	if let Some(k) = KEYS.with(|m| m.borrow().get(id).cloned()) {
		return Ok(k);
	}
	let pair = webcrypto::load_key(id).await?.ok_or("the sign-in key is missing on this device")?;
	let jwk = webcrypto::public_jwk(&pair).await?;
	let k = (pair.get_private_key(), jwk);
	KEYS.with(|m| m.borrow_mut().insert(id.to_string(), k.clone()));
	Ok(k)
}

/// A DPoP proof JWT for `method url`, bound to `access` when given.
pub async fn dpop_proof(
	key_id: &str,
	method: &str,
	url: &str,
	access: Option<&str>,
) -> Result<String, String> {
	let (private, jwk) = key(key_id).await?;
	let htu = url.split(['?', '#']).next().unwrap_or(url);
	let mut claims = json!({
		"jti": base64url_encode(&webcrypto::random_bytes(16)?),
		"htm": method,
		"htu": htu,
		"iat": xrpc::now_ms() / 1000,
	});
	if let Some(n) = NONCES.with(|m| m.borrow().get(&url_origin(url)).cloned()) {
		claims["nonce"] = json!(n);
	}
	if let Some(token) = access {
		claims["ath"] = json!(base64url_encode(&webcrypto::sha256(token.as_bytes()).await?));
	}
	let header = json!({ "typ": "dpop+jwt", "alg": "ES256", "jwk": jwk });
	let input = format!(
		"{}.{}",
		base64url_encode(header.to_string().as_bytes()),
		base64url_encode(claims.to_string().as_bytes())
	);
	let sig = webcrypto::sign_es256(&private, input.as_bytes()).await?;
	Ok(format!("{input}.{}", base64url_encode(&sig)))
}

/// Adds the session's credentials to a request for `method url`.
pub async fn authorize(
	req: reqwest::RequestBuilder,
	auth: &AuthData,
	method: &str,
	url: &str,
) -> Result<reqwest::RequestBuilder, XrpcError> {
	let Some(o) = auth.oauth.as_ref() else {
		return Ok(req.bearer_auth(&auth.access));
	};
	let proof = dpop_proof(&o.key_id, method, url, Some(&auth.access))
		.await
		.map_err(|e| XrpcError::local("DpopError", e))?;
	Ok(req.header("Authorization", format!("DPoP {}", auth.access)).header("DPoP", proof))
}

/// A form POST to the authorization server, with a DPoP proof (and one
/// retry when it hands out a new nonce).
async fn server_post<T: DeserializeOwned>(
	key_id: &str,
	url: &str,
	form: &[(&str, &str)],
) -> Result<T, XrpcError> {
	let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
	let mut retried = false;
	loop {
		let proof = dpop_proof(key_id, "POST", url, None)
			.await
			.map_err(|e| XrpcError::local("DpopError", e))?;
		let req = client()
			.post(url)
			.header("Content-Type", "application/x-www-form-urlencoded")
			.header("DPoP", proof)
			.body(body.clone());
		let raw = xrpc::send_raw(req).await?;
		remember_nonce(url, &raw);
		if !retried && wants_nonce(&raw) {
			retried = true;
			continue;
		}
		let text = xrpc::into_result(raw)?;
		return serde_json::from_str(&text).map_err(|e| XrpcError::decode(e.to_string()));
	}
}

// ---- Sign-in ----

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
	verifier: String,
	key_id: String,
	issuer: String,
	token_endpoint: String,
	#[serde(default)]
	revocation_endpoint: Option<String>,
	client_id: String,
	redirect_uri: String,
	/// The account the user named, when they named one.
	#[serde(default)]
	did: Option<String>,
	#[serde(default)]
	handle: Option<String>,
	/// App path to open afterwards.
	to: String,
	at_ms: i64,
}

fn load_pending() -> HashMap<String, Pending> {
	let now = xrpc::now_ms();
	let mut m: HashMap<String, Pending> = LocalStorage::get(PENDING_KEY).unwrap_or_default();
	// Abandoned sign-ins: forget their keys too.
	let stale: Vec<String> =
		m.values().filter(|p| now - p.at_ms >= PENDING_TTL_MS).map(|p| p.key_id.clone()).collect();
	if !stale.is_empty() {
		m.retain(|_, p| now - p.at_ms < PENDING_TTL_MS);
		save_pending(&m);
		leptos::task::spawn_local(async move {
			for id in stale {
				let _ = webcrypto::delete_key(&id).await;
			}
		});
	}
	m
}

fn save_pending(m: &HashMap<String, Pending>) {
	if m.is_empty() {
		LocalStorage::delete(PENDING_KEY);
	} else {
		let _ = LocalStorage::set(PENDING_KEY, m);
	}
}

fn take_pending(state: &str) -> Option<Pending> {
	let mut m = load_pending();
	let p = m.remove(state);
	save_pending(&m);
	p
}

#[derive(Deserialize)]
struct ParRes {
	request_uri: String,
}

fn random_token(n: usize) -> Result<String, String> {
	Ok(base64url_encode(&webcrypto::random_bytes(n)?))
}

/// Starts a sign-in for `input` (a handle, a DID, or a server URL such as
/// `https://bsky.social`): returns the authorization page to send the
/// browser to. `to` is the app path to open after signing in.
pub async fn begin(input: &str, to: &str) -> Result<String, String> {
	let input = input.trim().trim_start_matches('@');
	if input.is_empty() {
		return Err("enter your handle, e.g. alice.bsky.social".into());
	}
	let (issuer, did, handle) = if input.starts_with("https://") || input.starts_with("http://") {
		// A PDS names its authorization server; an entryway is one itself.
		let issuer = match issuer_of_pds(input).await {
			Ok(i) => i,
			Err(_) => trim_url(input),
		};
		(issuer, None, None)
	} else {
		if !input.contains('.') && !input.starts_with("did:") {
			return Err("enter your full handle, e.g. alice.bsky.social".into());
		}
		let did = identity::resolve_actor(input)
			.await
			.map_err(|e| format!("cannot find {input}: {e}"))?;
		let pds = identity::pds_for(&did)
			.await
			.map_err(|e| format!("cannot find the server of {input}: {e}"))?;
		let issuer = issuer_of_pds(&pds)
			.await
			.map_err(|e| format!("{pds} does not support OAuth sign-in: {e}"))?;
		let handle = (!input.starts_with("did:")).then(|| input.to_lowercase());
		(issuer, Some(did), handle)
	};
	let meta = server_meta(&issuer).await.map_err(|e| e.to_string())?;

	let key_id = random_token(16)?;
	let pair = webcrypto::generate_es256().await?;
	webcrypto::save_key(&key_id, &pair).await?;

	let verifier = random_token(32)?;
	let challenge = base64url_encode(&webcrypto::sha256(verifier.as_bytes()).await?);
	let state = random_token(16)?;
	let (cid, ruri) = (client_id(), redirect_uri());

	let mut form = vec![
		("client_id", cid.as_str()),
		("response_type", "code"),
		("code_challenge", challenge.as_str()),
		("code_challenge_method", "S256"),
		("state", state.as_str()),
		("redirect_uri", ruri.as_str()),
		("scope", SCOPE),
	];
	if let Some(h) = handle.as_deref().or(did.as_deref()) {
		form.push(("login_hint", h));
	}
	let par: ParRes =
		match server_post(&key_id, &meta.pushed_authorization_request_endpoint, &form).await {
			Ok(p) => p,
			Err(e) => {
				let _ = webcrypto::delete_key(&key_id).await;
				return Err(if e.message.is_empty() { e.to_string() } else { e.message });
			}
		};

	let mut pending = load_pending();
	pending.insert(
		state,
		Pending {
			verifier,
			key_id,
			issuer: meta.issuer.clone(),
			token_endpoint: meta.token_endpoint.clone(),
			revocation_endpoint: meta.revocation_endpoint.clone(),
			client_id: cid.clone(),
			redirect_uri: ruri,
			did,
			handle,
			to: to.to_string(),
			at_ms: xrpc::now_ms(),
		},
	);
	save_pending(&pending);

	let mut url = url::Url::parse(&meta.authorization_endpoint).map_err(|e| e.to_string())?;
	url.query_pairs_mut()
		.append_pair("client_id", &cid)
		.append_pair("request_uri", &par.request_uri);
	Ok(url.to_string())
}

#[derive(Deserialize)]
struct TokenRes {
	access_token: String,
	#[serde(default)]
	token_type: String,
	#[serde(default)]
	refresh_token: Option<String>,
	#[serde(default)]
	expires_in: Option<i64>,
	#[serde(default)]
	scope: String,
	#[serde(default)]
	sub: String,
}

fn expires_at(t: &TokenRes) -> i64 {
	t.expires_in.map(|s| xrpc::now_ms() + s * 1000).unwrap_or(0)
}

/// What the authorization server sent back to the callback URL.
pub struct Callback {
	pub code: Option<String>,
	pub state: Option<String>,
	pub iss: Option<String>,
	pub error: Option<String>,
	pub error_description: Option<String>,
}

/// Completes a sign-in from the callback: returns the new session and the
/// app path to open.
pub async fn finish(cb: Callback) -> Result<(AuthData, String), String> {
	let state = cb.state.ok_or("the sign-in answer has no state")?;
	let p = take_pending(&state)
		.ok_or("this sign-in has expired or was already used; please start again")?;
	let fail = |key_id: String, msg: String| async move {
		let _ = webcrypto::delete_key(&key_id).await;
		Err::<(AuthData, String), String>(msg)
	};
	if let Some(err) = cb.error {
		let msg = cb.error_description.unwrap_or(err);
		return fail(p.key_id, msg).await;
	}
	// atproto authorization servers must send `iss` (RFC 9207): a missing or
	// different one may be a mix-up attack.
	match cb.iss.as_deref() {
		Some(iss) if trim_url(iss) == trim_url(&p.issuer) => {}
		Some(iss) => return fail(p.key_id, format!("unexpected issuer {iss}")).await,
		None => return fail(p.key_id, "the sign-in answer names no issuer".into()).await,
	}
	let Some(code) = cb.code else {
		return fail(p.key_id, "the sign-in answer has no code".into()).await;
	};

	let form = [
		("grant_type", "authorization_code"),
		("code", code.as_str()),
		("redirect_uri", p.redirect_uri.as_str()),
		("client_id", p.client_id.as_str()),
		("code_verifier", p.verifier.as_str()),
	];
	let tok: TokenRes = match server_post(&p.key_id, &p.token_endpoint, &form).await {
		Ok(t) => t,
		Err(e) => return fail(p.key_id, format!("could not get tokens: {e}")).await,
	};
	match check_tokens(&p, &tok).await {
		Ok(auth) => {
			super::auth::set_session(auth.clone());
			Ok((auth, p.to))
		}
		Err(e) => {
			// Best effort: the tokens are not used.
			revoke_with(
				&p.key_id,
				p.revocation_endpoint.as_deref(),
				&p.client_id,
				&tok.access_token,
			)
			.await;
			fail(p.key_id, e).await
		}
	}
}

/// Checks the token answer and that its issuer really speaks for the
/// account (the account's PDS names it), then builds the session.
async fn check_tokens(p: &Pending, tok: &TokenRes) -> Result<AuthData, String> {
	if !tok.token_type.eq_ignore_ascii_case("DPoP") {
		return Err(format!("unexpected token type {}", tok.token_type));
	}
	if !tok.scope.split(' ').any(|s| s == "atproto") {
		return Err("the server did not grant the atproto scope".into());
	}
	let refresh = tok.refresh_token.clone().ok_or("the server gave no refresh token")?;
	let did = tok.sub.clone();
	if !did.starts_with("did:") {
		return Err("the server named no account".into());
	}
	if let Some(want) = &p.did
		&& want != &did
	{
		return Err("signed in to a different account than the one named".into());
	}
	identity::forget(&did);
	let pds = identity::pds_for(&did).await.map_err(|e| e.to_string())?;
	let issuer = issuer_of_pds(&pds).await.map_err(|e| e.to_string())?;
	if trim_url(&issuer) != trim_url(&p.issuer) {
		return Err(format!("{issuer} is not the sign-in server of {did}"));
	}
	let handle = match &p.handle {
		Some(h) if p.did.as_deref() == Some(did.as_str()) => h.clone(),
		_ => identity::handle_for(&did).await.unwrap_or_else(|| did.clone()),
	};
	Ok(AuthData {
		host: trim_url(&p.issuer),
		did,
		handle,
		access: tok.access_token.clone(),
		refresh,
		service: pds,
		oauth: Some(OAuthSession {
			issuer: trim_url(&p.issuer),
			token_endpoint: p.token_endpoint.clone(),
			revocation_endpoint: p.revocation_endpoint.clone(),
			client_id: p.client_id.clone(),
			key_id: p.key_id.clone(),
			expires_at: expires_at(tok),
			scope: tok.scope.clone(),
		}),
	})
}

/// Exchanges the refresh token of an OAuth session for new tokens.
pub async fn refresh(stale: &AuthData) -> Result<AuthData, XrpcError> {
	let o =
		stale.oauth.as_ref().ok_or_else(|| XrpcError::local("NotOAuth", "not an OAuth session"))?;
	let form = [
		("grant_type", "refresh_token"),
		("refresh_token", stale.refresh.as_str()),
		("client_id", o.client_id.as_str()),
	];
	let tok: TokenRes = server_post(&o.key_id, &o.token_endpoint, &form).await?;
	if tok.sub != stale.did {
		return Err(XrpcError::local(
			"WrongAccount",
			"the refreshed tokens are for another account",
		));
	}
	let mut fresh = stale.clone();
	fresh.access = tok.access_token.clone();
	if let Some(r) = tok.refresh_token.clone() {
		fresh.refresh = r;
	}
	if let Some(fo) = fresh.oauth.as_mut() {
		fo.expires_at = expires_at(&tok);
		if !tok.scope.is_empty() {
			fo.scope = tok.scope.clone();
		}
	}
	Ok(fresh)
}

async fn revoke_with(key_id: &str, endpoint: Option<&str>, client_id: &str, token: &str) {
	if let Some(url) = endpoint {
		let _: Result<Value, _> =
			server_post(key_id, url, &[("token", token), ("client_id", client_id)]).await;
	}
}

/// Revokes an OAuth session's tokens and forgets its key (best effort).
pub async fn revoke(auth: &AuthData) {
	let Some(o) = auth.oauth.as_ref() else { return };
	revoke_with(&o.key_id, o.revocation_endpoint.as_deref(), &o.client_id, &auth.refresh).await;
	KEYS.with(|m| m.borrow_mut().remove(&o.key_id));
	let _ = webcrypto::delete_key(&o.key_id).await;
}
