//! What automation runs do in the world, in the browser: reads from PDSes and the AppView,
//! writes to the signed-in account's own repo, posts with facets, direct
//! `fetch` for `fetchUrl` and webhooks (only hosts that allow browser
//! requests, CORS), and Web Notifications.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Map, Value, json};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

use super::engine::run::{
	EffectError, EffectResult, Effects, FoundRecord, HttpRequest, HttpResponse, NotifyRequest,
	PostRequest, SearchRequest,
};
use super::engine::types::StrongRef;
use super::engine::validate::{is_denied_collection, miscased_atpage_collection};
use super::facets::{Facet, clip_chars, detect};
use crate::core::lexicon::{PageFollow, PageReview, Validate, nsid};
use crate::resources::auth::{AuthData, current_session};
use crate::xrpc::{APPVIEW, XrpcError, auth_query, client, identity, query, repo, split_at_uri};

/// Bluesky's post text limit.
pub const POST_MAX_CHARS: usize = 300;
/// Largest response body kept.
const MAX_BODY: usize = 256 * 1024;

const PASSING_STATUS: [u16; 4] = [401, 408, 425, 429];
const PASSING_CODES: [&str; 5] =
	["ExpiredToken", "InvalidToken", "AuthRequired", "RateLimitExceeded", "NotConfigured"];

/// Whether an XRPC error would come back on every retry.
pub fn is_permanent(e: &XrpcError) -> bool {
	(400..500).contains(&e.status)
		&& !PASSING_STATUS.contains(&e.status)
		&& !PASSING_CODES.contains(&e.error.as_str())
		|| e.error == "InvalidInput"
}

fn effect_err(e: XrpcError) -> EffectError {
	EffectError::Failed { permanent: is_permanent(&e), message: e.to_string() }
}

/// Checks `app.atpage.*` records against their lexicon before writing.
fn check_atpage(collection: &str, record: &Value, rkey: &str) -> EffectResult<()> {
	let bad = |e: String| EffectError::permanent(format!("{collection}: {e}"));
	match collection {
		nsid::PAGE => crate::pagekit::writes::check_page(record, rkey).map_err(|e| bad(e.message)),
		nsid::PAGE_ITEM => {
			crate::pagekit::writes::check_item(record, rkey).map_err(|e| bad(e.message))
		}
		nsid::PAGE_REVIEW => {
			let r: PageReview =
				serde_json::from_value(record.clone()).map_err(|e| bad(e.to_string()))?;
			r.validate(rkey).map_err(|e| bad(e.0))
		}
		nsid::PAGE_FOLLOW => {
			let r: PageFollow =
				serde_json::from_value(record.clone()).map_err(|e| bad(e.to_string()))?;
			r.validate(rkey).map_err(|e| bad(e.0))
		}
		c if c.starts_with("app.atpage.") => Err(bad("this app cannot check these records".into())),
		_ => Ok(()),
	}
}

fn writable(collection: &str) -> EffectResult<()> {
	if is_denied_collection(collection) {
		return Err(EffectError::permanent(format!("automations cannot write {collection}")));
	}
	if let Some(exact) = miscased_atpage_collection(collection) {
		return Err(EffectError::permanent(format!("write {exact} with its exact name")));
	}
	Ok(())
}

fn parse_uri(uri: &str) -> EffectResult<(String, String, String)> {
	split_at_uri(uri)
		.map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
		.ok_or_else(|| EffectError::permanent(format!("not a record AT-URI: {uri}")))
}

/// Where a notification's link opens: an in-app path or an external URL.
pub fn notification_target(link: Option<&str>) -> Option<String> {
	let l = link?.trim();
	if l.is_empty() {
		return None;
	}
	if l.starts_with("at://") {
		let (did, col, rkey) = split_at_uri(l)?;
		return match col {
			"app.bsky.feed.post" => Some(format!("https://bsky.app/profile/{did}/post/{rkey}")),
			nsid::PAGE => Some(crate::pagekit::page_path(did, rkey)),
			nsid::AUTOMATION => Some(super::automation_path(l)),
			_ => None,
		};
	}
	super::engine::template::is_https_url(l).then(|| l.to_string())
}

/// The browser's notification permission: `granted`, `denied` or `default`.
pub fn notification_permission() -> String {
	let Ok(ctor) = js_sys::Reflect::get(&js_sys::global(), &"Notification".into()) else {
		return "unsupported".into();
	};
	if ctor.is_undefined() {
		return "unsupported".into();
	}
	js_sys::Reflect::get(&ctor, &"permission".into())
		.ok()
		.and_then(|p| p.as_string())
		.unwrap_or_default()
}

/// Asks for permission to show notifications (call from a click).
pub async fn request_notification_permission() -> String {
	if notification_permission() == "unsupported" {
		return "unsupported".into();
	}
	let promise = web_sys::Notification::request_permission().ok();
	if let Some(p) = promise {
		let _ = wasm_bindgen_futures::JsFuture::from(p).await;
	}
	notification_permission()
}

pub struct WebEffects {
	pub did: String,
}

impl WebEffects {
	fn auth(&self) -> EffectResult<AuthData> {
		let a = current_session();
		if a.is_null() || a.did != self.did {
			return Err(EffectError::transient("not signed in as the automation's owner"));
		}
		Ok(a)
	}

	async fn existing(&self, collection: &str, rkey: &str) -> Option<StrongRef> {
		let pds = identity::pds_for(&self.did).await.ok()?;
		let r = repo::get_record(&pds, &self.did, collection, rkey).await.ok()?;
		Some(StrongRef { uri: r.uri, cid: r.cid })
	}

	async fn create(
		&self,
		collection: &str,
		rkey: &str,
		record: &Value,
	) -> EffectResult<StrongRef> {
		writable(collection)?;
		check_atpage(collection, record, rkey)?;
		let auth = self.auth()?;
		match repo::create_record(&auth, collection, Some(rkey), record).await {
			Ok(out) => Ok(StrongRef { uri: out.uri, cid: out.cid }),
			Err(e) => {
				// The key exists: written before (another device, a replay).
				if let Some(existing) = self.existing(collection, rkey).await {
					return Err(EffectError::Duplicate {
						uri: format!("at://{}/{collection}/{rkey}", self.did),
						existing: Some(existing),
					});
				}
				Err(effect_err(e))
			}
		}
	}

	async fn http(&self, req: &HttpRequest) -> EffectResult<(u16, String, Option<String>)> {
		let method = reqwest::Method::from_bytes(req.method.as_bytes())
			.map_err(|_| EffectError::permanent(format!("bad method {}", req.method)))?;
		// The secret host check ran on the target URL; a proxy, when set,
		// only carries the request.
		let proxy = crate::automations::state::store::cors_proxy();
		let url = match &proxy {
			Some(p) => crate::automations::state::proxied_url(p, &req.url),
			None => req.url.clone(),
		};
		let mut b = client().request(method, &url);
		for (k, v) in &req.headers {
			b = b.header(k, v);
		}
		if let Some(body) = &req.body {
			b = b.body(body.clone());
		}
		let res = b.timeout(std::time::Duration::from_secs(15)).send().await.map_err(|e| {
			let host = crate::feed::text::host_of(&req.url).unwrap_or_default();
			EffectError::transient(match &proxy {
				None => format!(
					"request to {host} failed ({e}). Likely CORS: the host does not accept browser requests. Use a host that allows them, or set a CORS proxy on the Automations screen (Device tab)"
				),
				Some(p) => format!(
					"request to {host} through the CORS proxy {} failed ({e}); check that the proxy is up and allows this request",
					crate::feed::text::host_of(p).unwrap_or_default()
				),
			})
		})?;
		let status = res.status().as_u16();
		let ct =
			res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(str::to_string);
		let mut text = res.text().await.map_err(|e| EffectError::transient(e.to_string()))?;
		if text.len() > MAX_BODY {
			let mut cut = MAX_BODY;
			while !text.is_char_boundary(cut) {
				cut -= 1;
			}
			text.truncate(cut);
		}
		Ok((status, text, ct))
	}

	async fn post_record(&self, req: &PostRequest) -> EffectResult<Value> {
		let text = clip_chars(req.text.trim(), POST_MAX_CHARS);
		let mut facets = Vec::new();
		for (start, end, f) in detect(&text) {
			let feature = match f {
				Facet::Link(uri) => json!({"$type": "app.bsky.richtext.facet#link", "uri": uri}),
				Facet::Tag(tag) => json!({"$type": "app.bsky.richtext.facet#tag", "tag": tag}),
				Facet::Mention(handle) => match identity::resolve_handle(&handle).await {
					Ok(did) => json!({"$type": "app.bsky.richtext.facet#mention", "did": did}),
					Err(_) => continue,
				},
			};
			facets.push(
				json!({"index": {"byteStart": start, "byteEnd": end}, "features": [feature]}),
			);
		}
		let mut record = Map::new();
		record.insert("$type".into(), json!("app.bsky.feed.post"));
		record.insert("text".into(), json!(text));
		record.insert("createdAt".into(), json!(crate::pagekit::now_iso()));
		if !facets.is_empty() {
			record.insert("facets".into(), json!(facets));
		}
		if let Some(l) = req.langs.as_ref().filter(|l| !l.is_empty()) {
			record.insert("langs".into(), json!(l));
		}
		if let Some(parent_uri) = &req.reply_to {
			#[derive(serde::Deserialize)]
			struct Posts {
				posts: Vec<Value>,
			}
			let out: Posts =
				query(APPVIEW, "app.bsky.feed.getPosts", &[("uris", parent_uri.as_str())])
					.await
					.map_err(effect_err)?;
			let parent = out.posts.into_iter().next().ok_or_else(|| {
				EffectError::permanent(format!("cannot reply: {parent_uri} not found"))
			})?;
			let parent_ref = json!({"uri": parent["uri"], "cid": parent["cid"]});
			let root = parent["record"]["reply"]["root"].clone();
			let root = if root.get("uri").is_some() { root } else { parent_ref.clone() };
			record.insert("reply".into(), json!({"root": root, "parent": parent_ref}));
		}
		if let Some(q) = &req.quote {
			let r = repo::get_record_by_uri(q).await.map_err(|e| {
				if e.is_not_found() {
					EffectError::permanent(format!("record not found: {q}"))
				} else {
					effect_err(e)
				}
			})?;
			record.insert(
				"embed".into(),
				json!({"$type": "app.bsky.embed.record", "record": {"uri": r.uri, "cid": r.cid}}),
			);
		} else if let Some(link) = &req.embed_link {
			let (title, description, _) =
				crate::pagekit::resolve::link_meta(link).await.unwrap_or_default();
			record.insert(
				"embed".into(),
				json!({"$type": "app.bsky.embed.external", "external": {"uri": link, "title": title, "description": description}}),
			);
		}
		Ok(Value::Object(record))
	}
}

fn response(status: u16, text: String, ct: Option<String>, format: &str) -> HttpResponse {
	let looks_json = ct.as_deref().is_some_and(|c| c.contains("json"));
	let body = if format == "json" || looks_json && format != "text" {
		serde_json::from_str(&text).unwrap_or(Value::String(text))
	} else {
		Value::String(text)
	};
	HttpResponse { status, body }
}

impl Effects for WebEffects {
	async fn get_record(&self, uri: &str) -> EffectResult<FoundRecord> {
		match repo::get_record_by_uri(uri).await {
			Ok(r) => Ok(FoundRecord { uri: r.uri, cid: r.cid, value: r.value }),
			Err(e) if e.is_not_found() || e.error == "InvalidUri" => {
				Err(EffectError::permanent(format!("record not found: {uri}")))
			}
			Err(e) => Err(effect_err(e)),
		}
	}

	async fn get_profile(&self, actor: &str) -> EffectResult<Value> {
		let p: Value = query(APPVIEW, "app.bsky.actor.getProfile", &[("actor", actor)])
			.await
			.map_err(effect_err)?;
		let mut out = Map::new();
		for k in [
			"did",
			"handle",
			"displayName",
			"description",
			"avatar",
			"followersCount",
			"followsCount",
			"postsCount",
		] {
			if let Some(v) = p.get(k) {
				out.insert(k.into(), v.clone());
			}
		}
		Ok(Value::Object(out))
	}

	async fn search(&self, req: &SearchRequest) -> EffectResult<Vec<FoundRecord>> {
		match req {
			SearchRequest::Repo { repo: who, collection, limit } => {
				let did = identity::resolve_actor(who).await.map_err(effect_err)?;
				let pds = identity::pds_for(&did).await.map_err(effect_err)?;
				let page = repo::list_records(&pds, &did, collection, *limit as u32, None, false)
					.await
					.map_err(effect_err)?;
				Ok(page
					.records
					.into_iter()
					.map(|r| FoundRecord { uri: r.uri, cid: r.cid, value: r.value })
					.collect())
			}
			// No backlink index here: say so rather than find nothing.
			SearchRequest::Backlinks { .. } => Err(EffectError::permanent(
				"searchRecords: the backlinks source is not available in this app",
			)),
			SearchRequest::Posts { query: q, limit } => {
				let auth = self.auth()?;
				let limit = limit.to_string();
				let out: Value = auth_query(
					&auth,
					"app.bsky.feed.searchPosts",
					&[("q", q.as_str()), ("limit", limit.as_str())],
				)
				.await
				.map_err(effect_err)?;
				Ok(out["posts"]
					.as_array()
					.into_iter()
					.flatten()
					.map(|p| FoundRecord {
						uri: p["uri"].as_str().unwrap_or_default().into(),
						cid: p["cid"].as_str().unwrap_or_default().into(),
						value: p["record"].clone(),
					})
					.collect())
			}
		}
	}

	async fn fetch_url(&self, req: &HttpRequest, format: &str) -> EffectResult<HttpResponse> {
		if format == "linkMeta" {
			let (title, description, image) = crate::pagekit::resolve::link_meta(&req.url)
				.await
				.map_err(|e| EffectError::transient(format!("link preview failed: {e}")))?;
			return Ok(HttpResponse {
				status: 200,
				body: json!({"url": req.url, "title": title, "description": description, "image": image}),
			});
		}
		let (status, text, ct) = self.http(req).await?;
		Ok(response(status, text, ct, format))
	}

	async fn create_record(
		&self,
		collection: &str,
		rkey: &str,
		record: &Map<String, Value>,
	) -> EffectResult<StrongRef> {
		self.create(collection, rkey, &Value::Object(record.clone())).await
	}

	async fn update_record(
		&self,
		uri: &str,
		patch: &Map<String, Value>,
		swap: bool,
	) -> EffectResult<StrongRef> {
		let (did, collection, rkey) = parse_uri(uri)?;
		if did != self.did {
			return Err(EffectError::permanent(format!("not your record: {uri}")));
		}
		writable(&collection)?;
		let pds = identity::pds_for(&did).await.map_err(effect_err)?;
		let current = repo::get_record(&pds, &did, &collection, &rkey).await.map_err(|e| {
			if e.is_not_found() {
				EffectError::permanent(format!("record not found: {uri}"))
			} else {
				effect_err(e)
			}
		})?;
		let mut record = current.value.as_object().cloned().unwrap_or_default();
		for (k, v) in patch {
			record.insert(k.clone(), v.clone());
		}
		let record = Value::Object(record);
		check_atpage(&collection, &record, &rkey)?;
		let auth = self.auth()?;
		let swap = (swap && !current.cid.is_empty()).then_some(current.cid.as_str());
		let out =
			repo::put_record(&auth, &collection, &rkey, &record, swap).await.map_err(effect_err)?;
		Ok(StrongRef { uri: out.uri, cid: out.cid })
	}

	async fn delete_record(&self, uri: &str) -> EffectResult<()> {
		let (did, collection, rkey) = parse_uri(uri)?;
		if did != self.did {
			return Err(EffectError::permanent(format!("not your record: {uri}")));
		}
		writable(&collection)?;
		let auth = self.auth()?;
		repo::delete_record(&auth, &collection, &rkey).await.map_err(effect_err)
	}

	async fn post(&self, req: &PostRequest) -> EffectResult<StrongRef> {
		let record = self.post_record(req).await?;
		self.create("app.bsky.feed.post", &req.rkey, &record).await
	}

	async fn webhook(
		&self,
		req: &HttpRequest,
		idempotency_key: &str,
	) -> EffectResult<HttpResponse> {
		let mut r = req.clone();
		r.headers.insert("idempotency-key".into(), idempotency_key.into());
		let (status, text, ct) = self.http(&r).await?;
		let out = response(status, text, ct, "json");
		if !(200..300).contains(&status) {
			let snippet = match &out.body {
				Value::String(s) => s.chars().take(120).collect::<String>(),
				v => v
					.get("message")
					.and_then(Value::as_str)
					.unwrap_or_default()
					.chars()
					.take(120)
					.collect(),
			};
			let message = if snippet.is_empty() {
				format!("webhook HTTP {status}")
			} else {
				format!("webhook HTTP {status} ({snippet})")
			};
			let permanent = (400..500).contains(&status) && !PASSING_STATUS.contains(&status);
			return Err(EffectError::Failed { message, permanent });
		}
		Ok(out)
	}

	async fn notify(&self, req: &NotifyRequest) -> EffectResult<()> {
		match notification_permission().as_str() {
			"granted" => {}
			"unsupported" => {
				return Err(EffectError::permanent("this browser shows no notifications"));
			}
			_ => {
				return Err(EffectError::permanent(
					"notifications are not allowed for this site (turn them on in Automations)",
				));
			}
		}
		let opts = web_sys::NotificationOptions::new();
		if let Some(b) = &req.body {
			opts.set_body(&clip_chars(b, 300));
		}
		let n = web_sys::Notification::new_with_options(&req.title, &opts)
			.map_err(|e| EffectError::transient(format!("notification failed: {e:?}")))?;
		if let Some(target) = notification_target(req.link.as_deref()) {
			// The handlers live until the notification is clicked or closed.
			type Handlers = Rc<RefCell<Vec<Closure<dyn FnMut()>>>>;
			let handlers: Handlers = Rc::default();
			let release = {
				let (n, handlers) = (n.clone(), handlers.clone());
				move || {
					n.set_onclick(None);
					n.set_onclose(None);
					// Not while one of them runs: drop them on the next tick.
					let handlers = handlers.clone();
					gloo::timers::callback::Timeout::new(0, move || handlers.borrow_mut().clear())
						.forget();
				}
			};
			let on_close = release.clone();
			let onclick = Closure::<dyn FnMut()>::new(move || {
				release();
				let Some(w) = web_sys::window() else { return };
				let _ = w.focus();
				if target.starts_with('/') {
					open_in_app(&w, &crate::helper::base::href(&target));
				} else {
					let _ = w.open_with_url_and_target(&target, "_blank");
				}
			});
			let onclose = Closure::<dyn FnMut()>::new(on_close);
			n.set_onclick(Some(onclick.as_ref().unchecked_ref()));
			n.set_onclose(Some(onclose.as_ref().unchecked_ref()));
			handlers.borrow_mut().extend([onclick, onclose]);
		}
		Ok(())
	}
}

/// Opens an app path without reloading the page (a reload would restart the
/// automations and their live streams): the router follows `popstate`.
fn open_in_app(w: &web_sys::Window, url: &str) {
	let pushed = w.history().and_then(|h| h.push_state_with_url(&JsValue::NULL, "", Some(url)));
	let event = web_sys::Event::new("popstate");
	match (pushed, event) {
		(Ok(()), Ok(ev)) => {
			let _ = w.dispatch_event(&ev);
		}
		_ => {
			let _ = w.location().set_href(url);
		}
	}
}

/// One page of the owner's notifications of `reasons`, newest first.
pub async fn list_notifications(
	reasons: &[String],
	cursor: Option<&str>,
	limit: usize,
) -> Result<(Vec<Value>, Option<String>), XrpcError> {
	let auth = current_session();
	if auth.is_null() {
		return Err(XrpcError::local("AuthRequired", "signed out"));
	}
	let limit = limit.to_string();
	let mut params: Vec<(&str, &str)> = vec![("limit", &limit)];
	for r in reasons {
		params.push(("reasons", r));
	}
	if let Some(c) = cursor {
		params.push(("cursor", c));
	}
	let out: Value = auth_query(&auth, "app.bsky.notification.listNotifications", &params).await?;
	let list = out["notifications"].as_array().cloned().unwrap_or_default();
	Ok((list, out["cursor"].as_str().map(str::to_string)))
}
