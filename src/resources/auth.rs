//! Sessions, kept in localStorage under `auth` and shared by every screen
//! through one signal: OAuth (see [`super::oauth`]) or app-password
//! (`com.atproto.server.createSession`).

use std::cell::RefCell;
use std::rc::Rc;

use codee::string::JsonSerdeCodec;
use futures::future::{FutureExt, LocalBoxFuture, Shared};
use leptos::{prelude::*, task::spawn_local};
use leptos_use_storage::use_local_storage;
use serde::{Deserialize, Serialize};

use super::oauth::OAuthSession;
use crate::xrpc::{self, APPVIEW, XrpcError, identity};

#[derive(Deserialize)]
#[allow(non_snake_case)]
pub struct AuthToken {
	pub did: String,
	pub handle: String,
	pub accessJwt: String,
	pub refreshJwt: String,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthData {
	/// The service signed in at (entryway, e.g. `bsky.social`), without scheme.
	pub host: String,
	pub did: String,
	pub handle: String,
	pub access: String,
	pub refresh: String,
	/// The account's PDS (`https://…`), where its repo is written.
	pub service: String,
	/// Set for OAuth sessions (DPoP-bound tokens); `None` for app passwords.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub oauth: Option<OAuthSession>,
}

impl AuthData {
	pub fn is_null(&self) -> bool {
		self.did.is_empty()
			|| self.handle.is_empty()
			|| self.access.is_empty()
			|| self.refresh.is_empty()
			|| self.host.is_empty()
			|| self.service.is_empty()
	}

	/// Builds a session from a `createSession` / `refreshSession` answer.
	pub async fn new(host: &str, resp: &str) -> Result<Self, String> {
		let json: AuthToken =
			serde_json::from_str(resp).map_err(|e| format!("unexpected answer: {e}"))?;
		let service = identity::pds_for(&json.did).await.map_err(|e| e.to_string())?;
		Ok(AuthData {
			host: host.to_string(),
			did: json.did,
			handle: json.handle,
			access: json.accessJwt,
			refresh: json.refreshJwt,
			service,
			oauth: None,
		})
	}
}

struct Store {
	auth: Signal<AuthData>,
	/// The account alone: unchanged when tokens are refreshed.
	did: Memo<String>,
	set_auth: WriteSignal<AuthData>,
	del_auth: Rc<dyn Fn()>,
}

type Refreshing = Shared<LocalBoxFuture<'static, Result<AuthData, XrpcError>>>;

thread_local! {
	static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
	static REFRESHING: RefCell<Option<Refreshing>> = const { RefCell::new(None) };
}

/// Sets up the shared session store; call once at the top of the app.
pub fn provide_session() {
	STORE.with(|s| {
		if s.borrow().is_none() {
			let (auth, set_auth, del_auth) = use_local_storage::<AuthData, JsonSerdeCodec>("auth");
			let did = Memo::new(move |_| auth.with(|a| a.did.clone()));
			*s.borrow_mut() = Some(Store { auth, did, set_auth, del_auth: Rc::new(del_auth) });
		}
	});
}

/// The signed-in session (empty when signed out).
pub fn session() -> Signal<AuthData> {
	provide_session();
	STORE.with(|s| s.borrow().as_ref().map(|s| s.auth)).unwrap_or_default()
}

/// The signed-in account's DID (empty when signed out). Unlike [`session`],
/// it does not change when the tokens are refreshed: track this, not the
/// session, to load data or fill forms.
pub fn session_did() -> Memo<String> {
	provide_session();
	STORE.with(|s| s.borrow().as_ref().map(|s| s.did)).expect("session store")
}

/// The current session without tracking.
pub fn current_session() -> AuthData {
	session().get_untracked()
}

pub(crate) fn set_session(data: AuthData) {
	provide_session();
	STORE.with(|s| {
		if let Some(s) = s.borrow().as_ref() {
			s.set_auth.set(data);
		}
	});
}

/// Signs out on this device (and revokes an OAuth session's tokens).
pub fn logout() {
	provide_session();
	let auth = current_session();
	// Stop the automations first: their lease is given up with this session,
	// so it must not be revoked before that write.
	let release =
		(!auth.is_null()).then(|| crate::automations::runner::release_for_logout(auth.clone()));
	// The Feed's live channel streams this account's follows.
	crate::feed::index::channel::stop();
	STORE.with(|s| {
		if let Some(s) = s.borrow().as_ref() {
			(s.del_auth)();
		}
	});
	spawn_local(async move {
		if let Some(release) = release {
			release.await;
		}
		if auth.oauth.is_some() {
			super::oauth::revoke(&auth).await;
		}
	});
}

/// Requires a session: sends signed-out visitors to `/login?to=<to>`, and
/// checks (and refreshes) the stored session in the background.
pub fn use_auth(to: &str) -> Signal<AuthData> {
	let auth = session();
	let to = to.to_owned();
	spawn_local(async move {
		check_session(&to).await;
	});
	auth
}

fn redirect_to_login(to: &str) {
	let url = format!("/login?to={}", js_sys::encode_uri_component(to));
	let _ = window().location().set_href(&crate::helper::base::href(&url));
}

/// Validates the stored session, refreshing it once; signs out and redirects
/// to the login page when it cannot be used.
pub async fn check_session(to: &str) {
	let auth = current_session();
	if auth.is_null() {
		logout();
		redirect_to_login(to);
		return;
	}
	let ok: Result<serde_json::Value, _> =
		xrpc::auth_query(&auth, "com.atproto.server.getSession", &[] as &[(&str, &str)]).await;
	match ok {
		Ok(_) => {}
		// Offline or the server is down: keep the session for now.
		Err(e) if e.is_transient() => {}
		Err(_) => {
			if refresh_session(&auth).await.is_err() {
				logout();
				redirect_to_login(to);
			}
		}
	}
}

/// Signs in with an app password at `host` (e.g. `bsky.social`).
pub async fn login(handle: String, pass: String, host: String) -> Result<AuthData, String> {
	let host = normalize_host(&host);
	if host.is_empty() {
		return Err("enter the service, e.g. bsky.social".into());
	}
	let url = format!("https://{host}/xrpc/com.atproto.server.createSession");
	let body = serde_json::json!({
		"identifier": handle.trim().trim_start_matches('@'),
		"password": pass,
	});
	let res = xrpc::send_text(xrpc::client().post(url).json(&body)).await.map_err(|e| {
		if e.status == 401 {
			"wrong handle or app password".to_string()
		} else if e.message.is_empty() {
			e.to_string()
		} else {
			e.message
		}
	})?;
	let data = AuthData::new(&host, &res).await?;
	set_session(data.clone());
	Ok(data)
}

/// `bsky.social` from `https://bsky.social/`.
pub fn normalize_host(host: &str) -> String {
	host.trim()
		.trim_start_matches("https://")
		.trim_start_matches("http://")
		.trim_end_matches('/')
		.to_string()
}

/// Exchanges the refresh token for a new session and stores it. Concurrent
/// callers share one refresh (refresh tokens are single use); a caller whose
/// token was already replaced gets the stored session.
pub async fn refresh_session(stale: &AuthData) -> Result<AuthData, XrpcError> {
	let stored = current_session();
	if !stored.is_null() && stored.did == stale.did && stored.access != stale.access {
		return Ok(stored);
	}
	let fut = REFRESHING.with(|r| {
		if let Some(f) = r.borrow().as_ref() {
			return f.clone();
		}
		let stale = stale.clone();
		let f = async move {
			let out = do_refresh(&stale).await;
			REFRESHING.with(|r| *r.borrow_mut() = None);
			out
		}
		.boxed_local()
		.shared();
		*r.borrow_mut() = Some(f.clone());
		f
	});
	fut.await
}

/// Stores a refreshed session, unless the account signed out or switched
/// while the refresh was in flight (that would bring the old session back).
fn store_refreshed(stale: &AuthData, fresh: AuthData) -> Result<AuthData, XrpcError> {
	let cur = current_session();
	if cur.is_null() || cur.did != stale.did {
		return Err(XrpcError::local("SignedOut", "signed out during the session refresh"));
	}
	set_session(fresh.clone());
	Ok(fresh)
}

async fn do_refresh(stale: &AuthData) -> Result<AuthData, XrpcError> {
	if stale.oauth.is_some() {
		return match super::oauth::refresh(stale).await {
			Ok(fresh) => store_refreshed(stale, fresh),
			// Another tab may have used the (single-use) refresh token first.
			Err(e) => {
				let stored = current_session();
				if !stored.is_null() && stored.did == stale.did && stored.refresh != stale.refresh {
					Ok(stored)
				} else {
					Err(e)
				}
			}
		};
	}
	let url = format!("https://{}/xrpc/com.atproto.server.refreshSession", stale.host);
	let text = xrpc::send_text(xrpc::client().post(url).bearer_auth(&stale.refresh)).await?;
	let fresh = AuthData::new(&stale.host, &text).await.map_err(XrpcError::decode)?;
	store_refreshed(stale, fresh)
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct ResolveDid {
	pub service: String,
}

/// The PDS of a DID (empty when it cannot be resolved).
pub async fn resolve_did(did: &str) -> ResolveDid {
	let did = match identity::resolve_actor(did).await {
		Ok(d) => d,
		Err(_) => return ResolveDid::default(),
	};
	ResolveDid { service: identity::pds_for(&did).await.unwrap_or_default() }
}

/// A label on an account or record, as the AppView returns it.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct Label {
	#[serde(default)]
	pub src: String,
	#[serde(default)]
	pub uri: String,
	#[serde(default)]
	pub val: String,
	#[serde(default)]
	pub neg: Option<bool>,
}

/// The typed return of `getProfile` as per atproto api
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
#[allow(non_snake_case)]
pub struct ProfileRes {
	pub did: String,
	pub handle: String,
	pub displayName: Option<String>,
	pub avatar: Option<String>,
	pub description: Option<String>,
	#[serde(default)]
	pub labels: Vec<Label>,
}

impl ProfileRes {
	/// The display name, else the handle.
	pub fn name(&self) -> String {
		self.displayName
			.clone()
			.filter(|n| !n.trim().is_empty())
			.unwrap_or_else(|| self.handle.clone())
	}

	/// The account asked logged-out viewers not to see its content.
	pub fn no_unauthenticated(&self) -> bool {
		self.labels.iter().any(|l| l.val == "!no-unauthenticated" && l.neg != Some(true))
	}
}

/// fetch did or handle's profile
pub async fn get_profile(did: String) -> Result<ProfileRes, String> {
	xrpc::query(APPVIEW, "app.bsky.actor.getProfile", &[("actor", did.as_str())])
		.await
		.map_err(|e| e.to_string())
}
