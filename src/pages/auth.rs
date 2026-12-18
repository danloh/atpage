use leptos::html::Input;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::hooks::use_query_map;
use phosphor_leptos::{AT, CLOUD, Icon, KEY, USER};

use crate::resources::auth::login;
use crate::resources::oauth;

/// `to` from the URL, kept to same-site app paths: no `//host` or `/\host`
/// (browsers read both as another site) and no control characters.
fn safe_to(to: &str) -> String {
	let ok = to.starts_with('/')
		&& !to.starts_with("//")
		&& !to.starts_with("/\\")
		&& !to.chars().any(char::is_control);
	if ok { to.to_string() } else { "/".to_string() }
}

fn go(path: &str) {
	let _ = window().location().set_href(&crate::helper::base::href(&safe_to(path)));
}

/// endpoint `/login?to=`
#[component]
pub fn LogIn() -> impl IntoView {
	let querys = use_query_map();
	let redirect: RwSignal<String> =
		RwSignal::new(querys.read().get("to").unwrap_or_else(|| "/".to_string()));

	// Loopback redirect URIs must use an IP: move localhost to 127.0.0.1 so
	// the sign-in state and the callback share one origin.
	if let Some(url) = oauth::loopback_ip_url() {
		let _ = window().location().replace(&url);
	}

	let oauth_ref = NodeRef::<Input>::new();
	let oauth_busy = RwSignal::new(false);
	let oauth_error = RwSignal::new(String::new());
	let on_oauth = move || {
		let input = oauth_ref.get().map(|h| h.value()).unwrap_or_default();
		oauth_busy.set(true);
		oauth_error.set(String::new());
		spawn_local(async move {
			match oauth::begin(&input, &safe_to(&redirect.get_untracked())).await {
				// Stay busy: the browser is leaving for the sign-in page.
				Ok(url) => {
					let _ = window().location().set_href(&url);
				}
				Err(e) => {
					oauth_error.set(format!("Could not sign in: {e}"));
					oauth_busy.set(false);
				}
			}
		});
	};

	let handle_ref = NodeRef::<Input>::new();
	let pass_ref = NodeRef::<Input>::new();
	let host_ref = NodeRef::<Input>::new();

	let disable_btn = RwSignal::new(false);
	let error = RwSignal::new(String::new());
	let on_login = move |handle: String, password: String, host: String| async move {
		error.set(String::new());
		match login(handle, password, host).await {
			Ok(_) => go(&redirect.get_untracked()),
			Err(e) => error.set(format!("Could not log in: {e}")),
		}
	};

	view! {
		<Title text="Log in | ATPage" />
		<div class="min-h-screen flex flex-col items-center px-4 pt-16 sm:pt-24 pb-12">
			<a href=crate::helper::base::href("/") class="flex flex-col items-center gap-3 mb-8">
				<img
					class="h-12 w-12 rounded-xl shadow-lg shadow-primary/30"
					src=crate::helper::base::href("/favicon.svg")
					alt=""
				/>
				<span class="text-2xl font-bold tracking-tight">
					"atpage"<span class="text-secondary">".one"</span>
				</span>
			</a>
			<div class="w-full max-w-sm rounded-box bg-base-200/70 border border-base-content/10 shadow-xl p-6 sm:p-7">
				<h1 class="text-lg font-semibold mb-1">"Sign in"</h1>
				<p class="text-sm opacity-65 mb-5">"Use your Bluesky or any ATProto account."</p>
				<form
					class="flex flex-col gap-4"
					on:submit=move |event| {
						event.prevent_default();
						on_oauth();
					}
				>
					<label for="oauth-handle" class="w-full input flex items-center gap-2">
						<Icon icon=AT size="20" attr:class="opacity-60" />
						<input
							node_ref=oauth_ref
							type="text"
							name="oauth-handle"
							id="oauth-handle"
							autocomplete="username"
							placeholder="your handle, e.g. alice.bsky.social"
							class="grow"
							required
						/>
					</label>
					<Show when=move || !oauth_error.get().is_empty()>
						<p class="text-sm text-error">{move || oauth_error.get()}</p>
					</Show>
					<button
						type="submit"
						class="btn btn-primary w-full"
						disabled=move || oauth_busy.get()
					>
						{move || {
							if oauth_busy.get() { "Going to your server…" } else { "Sign in" }
						}}
					</button>
					<p class="text-xs opacity-70">
						"You sign in on your own server; ATPage never sees your password."
					</p>
				</form>
				<details class="mt-6 pt-4 border-t border-base-content/10">
					<summary class="cursor-pointer text-sm opacity-70 hover:opacity-100">
						"Use an app password instead"
					</summary>
					<form
						class="flex flex-col gap-4 mt-4"
						on:submit=move |event| {
							event.prevent_default();
							spawn_local(async move {
								disable_btn.set(true);
								on_login(
										handle_ref.get().map(|h| h.value()).unwrap_or_default(),
										pass_ref.get().map(|p| p.value()).unwrap_or_default(),
										host_ref
											.get()
											.map(|h| h.value())
											.unwrap_or_else(|| String::from("bsky.social")),
									)
									.await;
								disable_btn.set(false);
							});
						}
					>
						<label for="host" class="w-full input flex items-center gap-2">
							<Icon icon=CLOUD size="18" attr:class="opacity-60 shrink-0" />
							<span class="text-sm opacity-60 whitespace-nowrap">"Service"</span>
							<input
								node_ref=host_ref
								type="text"
								name="host"
								id="host"
								placeholder="such as: bsky.social"
								value="bsky.social"
								class="grow"
							/>
						</label>
						<label for="handle" class="w-full input flex items-center gap-2">
							<Icon icon=USER size="18" attr:class="opacity-60 shrink-0" />
							<span class="text-sm opacity-60 whitespace-nowrap">"Handle@"</span>
							<input
								node_ref=handle_ref
								type="text"
								name="handle"
								id="handle"
								placeholder="e.g. my.bsky.social"
								class="grow"
								required
							/>
						</label>
						<label for="pass" class="w-full input flex items-center gap-2">
							<Icon icon=KEY size="18" attr:class="opacity-60 shrink-0" />
							<span class="text-sm opacity-60 whitespace-nowrap">"Password"</span>
							<input
								node_ref=pass_ref
								type="password"
								name="pass"
								id="pass"
								class="grow"
								placeholder="App Password"
								required
							/>
						</label>
						<a
							class="link link-hover text-sm text-secondary"
							href="https://bsky.app/settings/app-passwords"
							target="_blank"
						>
							"Go to generate the app password"
						</a>
						<Show when=move || !error.get().is_empty()>
							<p class="text-sm text-error">{move || error.get()}</p>
						</Show>
						<button type="submit" class="btn btn-neutral" disabled={disable_btn}>
							"Log In"
						</button>
					</form>
				</details>
			</div>
		</div>
	}
}

/// endpoint `/oauth/callback`: where the authorization server sends the
/// browser back after signing in.
#[component]
pub fn OAuthCallback() -> impl IntoView {
	let querys = use_query_map();
	let error = RwSignal::new(None::<String>);
	let q = querys.get_untracked();
	let cb = oauth::Callback {
		code: q.get("code"),
		state: q.get("state"),
		iss: q.get("iss"),
		error: q.get("error"),
		error_description: q.get("error_description"),
	};
	// Drop the code from the address bar and history.
	let _ = window().history().and_then(|h| {
		h.replace_state_with_url(
			&wasm_bindgen::JsValue::NULL,
			"",
			Some(&crate::helper::base::href(oauth::CALLBACK_PATH)),
		)
	});
	spawn_local(async move {
		match oauth::finish(cb).await {
			Ok((_, to)) => go(&to),
			Err(e) => error.set(Some(e)),
		}
	});

	view! {
		<Title text="Signing in | ATPage" />
		<div class="mx-auto mt-24 px-4 w-full max-w-sm text-center">
			{move || match error.get() {
				None => {
					view! {
						<div class="flex flex-col items-center gap-3 opacity-80">
							<span class="loading loading-dots" />
							<p>"Signing in…"</p>
						</div>
					}
						.into_any()
				}
				Some(e) => {
					view! {
						<div class="flex flex-col gap-4">
							<p class="text-error">{format!("Could not sign in: {e}")}</p>
							<a class="btn btn-neutral" href=crate::helper::base::href("/login")>
								"Try again"
							</a>
						</div>
					}
						.into_any()
				}
			}}
		</div>
	}
}

#[cfg(test)]
mod tests {
	use super::safe_to;

	#[test]
	fn safe_to_keeps_app_paths_only() {
		assert_eq!(safe_to("/pages?tab=mine"), "/pages?tab=mine");
		for bad in ["//evil.com", "/\\evil.com", "/\t/evil.com", "https://evil.com", "pages"] {
			assert_eq!(safe_to(bad), "/", "{bad:?}");
		}
	}
}
