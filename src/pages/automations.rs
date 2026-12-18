//! `/automations`: the account's automations (status, on/off, Run now), this
//! device's switch, the templates to start from, and the run log.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;

use crate::automations::automation_path;
use crate::automations::describe::summary;
use crate::automations::effects::{notification_permission, request_notification_permission};
use crate::automations::log::{self, RunLogEntry};
use crate::automations::records::set_enabled;
use crate::automations::runner::{self, Idle, Loaded, Phase};
use crate::automations::state::store;
use crate::automations::templates::templates;
use crate::feed::text::js_encode;
use crate::pages::automation_ui::{StepLogs, status_badge};
use crate::pages::nav::Nav;
use crate::resources::auth::{current_session, use_auth};
use crate::xrpc::repo;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
	Mine,
	Templates,
	Log,
	Device,
}

pub fn format_ms(ms: i64) -> String {
	let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
	String::from(d.to_locale_string("default", &wasm_bindgen::JsValue::UNDEFINED))
}

fn record_of(l: &Loaded) -> repo::Record {
	repo::Record { uri: l.uri.clone(), cid: l.cid.clone(), value: l.value.clone() }
}

#[component]
pub fn AutomationsPage() -> impl IntoView {
	use_auth("/automations");
	let tab = RwSignal::new(Tab::Mine);
	let message = RwSignal::new(None::<String>);
	let busy = RwSignal::new(None::<String>);

	let snap = Memo::new(move |_| runner::snapshot());

	let switch = move |on: bool| {
		if let Some(r) = runner::current() {
			r.set_run_here(on);
		}
		if on && notification_permission() == "default" {
			spawn_local(async move {
				request_notification_permission().await;
			});
		}
	};

	let toggle = move |l: Loaded, on: bool| {
		busy.set(Some(l.uri.clone()));
		spawn_local(async move {
			let rec = record_of(&l);
			match set_enabled(&current_session(), &rec, on).await {
				Ok(_) => {
					if let Some(r) = runner::current() {
						r.reload().await;
					}
					let _ = message.try_set(None);
				}
				Err(e) => {
					let _ = message.try_set(Some(e.to_string()));
				}
			}
			let _ = busy.try_set(None);
		});
	};
	let run_now = move |l: Loaded| {
		busy.set(Some(l.uri.clone()));
		let name = l.name();
		spawn_local(async move {
			let Some(r) = runner::current() else { return };
			let text = match r.run_now(&l.uri).await {
				Some(res) => match res.error {
					Some(e) => format!("{name}: {} — {e}", res.status.as_str()),
					None => format!("{name}: {} (see Log)", res.status.as_str()),
				},
				None => format!("{name}: could not run."),
			};
			let _ = message.try_set(Some(text));
			let _ = busy.try_set(None);
		});
	};
	let enable_here = move |uri: String| {
		spawn_local(async move {
			if let Some(r) = runner::current() {
				r.enable(&uri).await;
			}
		});
	};

	let device = move || {
		let s = snap.get();
		let elsewhere = matches!(s.phase, Phase::Elsewhere(_));
		let status = match s.phase {
			Phase::Off => "Off: automations don't run in this browser.".to_string(),
			Phase::Waiting => "Another tab of this browser runs them.".to_string(),
			Phase::Claiming => "Checking which device runs them…".to_string(),
			Phase::Elsewhere(until) => format!(
				"Another device runs them (its turn lasts until {} unless renewed).",
				format_ms(until)
			),
			Phase::Running => match s.stream.as_deref() {
				Some(st) => format!("Running in this tab (stream {st})."),
				None => "Running in this tab.".to_string(),
			},
		};
		let ready = s.ready;
		view! {
			<div class="card bg-base-200 p-3 space-y-1">
				<label class="flex items-center gap-2">
					<input
						type="checkbox"
						class="toggle toggle-primary"
						prop:checked=s.run_here
						disabled=!ready
						on:change=move |ev| switch(event_target_checked(&ev))
					/>
					<span class="font-semibold">"Run automations on this device"</span>
				</label>
				<p class="text-sm opacity-70">{status}</p>
				{elsewhere
					.then(|| {
						view! {
							<button
								class="btn btn-xs w-fit"
								on:click=move |_| {
									if let Some(r) = runner::current() {
										r.take_over();
									}
								}
							>
								"Run here instead"
							</button>
						}
					})}
				<p class="text-xs opacity-60">
					"Automations run in your browser while atpage is open, on one device at a time: the one holding your account's runner lease (a public app.atpage.automationRunner record with a random device id)."
				</p>
			</div>
		}
	};

	let mine = move || {
		let s = snap.get();
		if s.loading && s.loaded.is_empty() {
			return view! { <span class="loading loading-dots" /> }.into_any();
		}
		if let Some(e) = s.error.clone() {
			return view! { <div class="alert alert-error">{e}</div> }.into_any();
		}
		if s.loaded.is_empty() {
			return view! {
				<p class="opacity-70 text-sm">
					"No automations yet. Start from a template, or create one."
				</p>
			}
			.into_any();
		}
		s.loaded
			.into_iter()
			.map(|l| {
				let href = crate::helper::base::href(&automation_path(&l.uri));
				let edit = crate::helper::base::href(&format!(
					"/automation-edit?uri={}",
					js_encode(&l.uri)
				));
				let on = l
					.automation
					.as_ref()
					.map(|a| a.enabled())
					.unwrap_or(l.value.get("enabled") != Some(&serde_json::json!(false)));
				let dry = l.automation.as_ref().is_some_and(|a| a.dry_run());
				let text = l.automation.as_ref().map(summary).unwrap_or_default();
				let issues = l.issues.clone();
				let disabled = l.disabled.clone();
				let manual = l.idle == Some(Idle::Manual);
				let runnable = l.automation.is_some();
				let (l1, l2, uri3) = (l.clone(), l.clone(), l.uri.clone());
				let uri_busy = l.uri.clone();
				let is_busy =
					Signal::derive(move || busy.get().as_deref() == Some(uri_busy.as_str()));
				view! {
					<div class="card bg-base-100 border border-base-300 p-3 space-y-1">
						<div class="flex items-center gap-2">
							<input
								type="checkbox"
								class="toggle toggle-sm"
								prop:checked=on
								disabled=move || !runnable || is_busy.get()
								on:change=move |ev| toggle(l1.clone(), event_target_checked(&ev))
							/>
							<a class="link link-hover font-semibold flex-1" href=href>
								{l.name()}
							</a>
							{dry
								.then(|| {
									view! {
										<span class="badge badge-sm badge-info">"dry run"</span>
									}
								})}
							{manual
								.then(|| {
									view! {
										<span class="badge badge-sm badge-ghost">"manual"</span>
									}
								})}
						</div>
						<p class="text-sm opacity-80">{text}</p>
						{(!issues.is_empty())
							.then(|| {
								view! {
									<div class="alert alert-warning text-sm block">
										<b>"Needs fixing: "</b>
										{issues.join("; ")}
									</div>
								}
							})}
						{disabled
							.map(|d| {
								let uri = uri3.clone();
								view! {
									<div class="alert alert-warning text-sm">
										<span>"Paused on this device: " {d.reason}</span>
										<button
											class="btn btn-xs"
											on:click=move |_| enable_here(uri.clone())
										>
											"Enable"
										</button>
									</div>
								}
							})}
						<div class="flex gap-2">
							<button
								class="btn btn-xs"
								disabled=move || !runnable || is_busy.get()
								on:click=move |_| run_now(l2.clone())
							>
								"Run now"
							</button>
							<a class="btn btn-xs btn-ghost" href=edit>
								"Edit"
							</a>
						</div>
					</div>
				}
			})
			.collect_view()
			.into_any()
	};

	let templates_view = move || {
		templates()
			.into_iter()
			.map(|t| {
				view! {
					<div class="card bg-base-100 border border-base-300 p-3 space-y-1">
						<div class="font-semibold">{t.title}</div>
						<p class="text-sm opacity-80">{t.description}</p>
						<a
							class="btn btn-xs w-fit"
							href=crate::helper::base::href(
								&format!("/automation-edit?template={}", t.id),
							)
						>
							"Use template"
						</a>
					</div>
				}
			})
			.collect_view()
	};

	let log_rev = RwSignal::new(0u32);
	// Read only while the Log tab is open, and again when runs are logged.
	let runs = LocalResource::new(move || {
		log_rev.track();
		log::revision().track();
		let open = tab.get() == Tab::Log;
		let did = crate::resources::auth::session_did().get();
		async move {
			if did.is_empty() || !open { Vec::new() } else { log::list(&did, None, 200).await }
		}
	});
	let log_view = move || {
		let Some(entries) = runs.get() else {
			return view! { <span class="loading loading-dots" /> }.into_any();
		};
		let entries: Vec<RunLogEntry> = entries;
		if entries.is_empty() {
			return view! { <p class="opacity-70 text-sm">"No runs yet."</p> }.into_any();
		}
		let list = entries
			.into_iter()
			.map(|e| {
				let when = format_ms(e.at);
				let count = e.count.filter(|c| *c > 1).map(|c| format!(" ×{c}"));
				view! {
					<details class="border-b border-base-300 py-1">
						<summary class="cursor-pointer text-sm flex flex-wrap gap-2 items-center">
							{status_badge(e.status, e.dry_run)}
							<a
								class="link link-hover"
								href=crate::helper::base::href(&automation_path(&e.automation))
							>
								{e.automation_name}
							</a> <span class="opacity-60">{e.trigger}{count}</span>
							<span class="opacity-60 ml-auto">{when}</span>
						</summary>
						{e.error.map(|x| view! { <p class="text-error text-sm">{x}</p> })}
						{e
							.source_uri
							.map(|u| {
								view! { <p class="text-xs opacity-60 break-all">"On " {u}</p> }
							})}
						<StepLogs steps=e.steps />
						{(!e.wrote.is_empty())
							.then(|| {
								view! {
									<p class="text-xs opacity-60 break-all">
										"Wrote: " {e.wrote.join(", ")}
									</p>
								}
							})}
					</details>
				}
			})
			.collect_view();
		view! {
			<div>
				<button
					class="btn btn-xs btn-ghost mb-2"
					on:click=move |_| {
						spawn_local(async move {
							log::clear(&current_session().did).await;
							let _ = log_rev.try_update(|v| *v += 1);
						});
					}
				>
					"Clear log"
				</button>
				{list}
			</div>
		}
		.into_any()
	};

	let device_view = move || view! { <DeviceSettings /> };

	let tab_link = move |t: Tab, label: &'static str| {
		view! {
			<a
				role="tab"
				class=move || if tab.get() == t { "tab tab-active" } else { "tab" }
				on:click=move |_| tab.set(t)
			>
				{label}
			</a>
		}
	};

	view! {
		<Title text="Automations" />
		<Nav active="/automations" />
		<main class="w-full max-w-2xl mx-auto p-3 space-y-3">
			<div class="flex items-center gap-2">
				<h1 class="text-xl font-bold flex-1">"Automations"</h1>
				<a
					class="btn btn-sm btn-primary"
					href=crate::helper::base::href("/automation-edit")
				>
					"New automation"
				</a>
			</div>
			{device}
			{move || {
				message.get().map(|m| view! { <div class="alert text-sm break-words">{m}</div> })
			}}
			<div role="tablist" class="tabs tabs-border">
				{tab_link(Tab::Mine, "Mine")}
				{tab_link(Tab::Templates, "Templates")}
				{tab_link(Tab::Log, "Log")}
				{tab_link(Tab::Device, "Device")}
			</div>
			<div class="space-y-2">
				{move || match tab.get() {
					Tab::Mine => mine().into_any(),
					Tab::Templates => templates_view().into_any(),
					Tab::Log => log_view().into_any(),
					Tab::Device => device_view().into_any(),
				}}
			</div>
		</main>
	}
}

/// This device's secrets (where each may be sent) and its CORS proxy.
#[component]
fn DeviceSettings() -> impl IntoView {
	let rev = RwSignal::new(0u32);
	let proxy_text = RwSignal::new(store::cors_proxy().unwrap_or_default());
	let proxy_note = RwSignal::new(None::<Result<String, String>>);

	let secrets = move || {
		rev.track();
		let Some(st) = runner::current().map(|r| r.store()) else {
			return view! { <p class="text-sm opacity-70">"Sign in to see this device's secrets."</p> }.into_any();
		};
		let list: Vec<(String, Vec<String>)> = st
			.borrow()
			.secrets
			.0
			.iter()
			.map(|(n, e)| (n.clone(), e.allowed_hosts.clone()))
			.collect();
		if list.is_empty() {
			return view! { <p class="text-sm opacity-70">"No secrets saved on this device."</p> }
				.into_any();
		}
		list.into_iter()
			.map(|(name, hosts)| {
				let st = st.clone();
				let (n_del, st_del) = (name.clone(), st.clone());
				let delete = move |_| {
					let ok = web_sys::window()
						.and_then(|w| {
							w.confirm_with_message(&format!(
								"Delete the secret {n_del} from this device?"
							))
							.ok()
						})
						.unwrap_or(false);
					if ok {
						st_del.borrow_mut().secrets.set(&n_del, None, &[]);
						store::save_secrets(&st_del);
						rev.update(|v| *v += 1);
					}
				};
				let host_list = if hosts.is_empty() {
					view! { <span class="text-xs opacity-60">"not sent anywhere"</span> }.into_any()
				} else {
					hosts
						.into_iter()
						.map(|h| {
							let (st, name, h2) = (st.clone(), name.clone(), h.clone());
							view! {
								<span class="badge badge-sm gap-1">
									{h}
									<button
										class="opacity-60 hover:opacity-100"
										title="Stop sending it to this host"
										on:click=move |_| {
											st.borrow_mut().secrets.revoke_host(&name, &h2);
											store::save_secrets(&st);
											rev.update(|v| *v += 1);
										}
									>
										"✕"
									</button>
								</span>
							}
						})
						.collect_view()
						.into_any()
				};
				view! {
					<div class="flex flex-wrap items-center gap-2 py-1 border-b border-base-300">
						<span class="font-mono text-sm">{name}</span>
						<span class="text-xs opacity-60">"sent to"</span>
						{host_list}
						<span class="flex-1" />
						<button class="btn btn-xs btn-ghost text-error" on:click=delete>
							"Delete"
						</button>
					</div>
				}
			})
			.collect_view()
			.into_any()
	};

	let save_proxy = move |_| {
		proxy_note.set(Some(match store::set_cors_proxy(&proxy_text.get_untracked()) {
			Ok(Some(p)) => {
				proxy_text.set(p);
				Ok("Saved: fetch and webhook steps now go through this proxy.".into())
			}
			Ok(None) => {
				proxy_text.set(String::new());
				Ok("No proxy: requests go straight to each host.".into())
			}
			Err(e) => Err(e),
		}));
	};

	view! {
		<section class="card bg-base-200 p-3 space-y-2">
			<h2 class="font-semibold">"Secrets on this device"</h2>
			<p class="text-xs opacity-70">
				"Values stay in this browser and go only to the hosts listed. Add a secret from an automation's editor."
			</p>
			{secrets}
		</section>
		<section class="card bg-base-200 p-3 space-y-2">
			<h2 class="font-semibold">"CORS proxy (optional)"</h2>
			<p class="text-xs opacity-70">
				"Browsers block requests to hosts that don't allow them (CORS). A proxy you run or trust can carry fetch and webhook requests for you. Write {url} where the target URL goes, or leave it out to append the URL. The proxy sees every request it carries, secrets in headers and URLs included. None is set by default."
			</p>
			<div class="flex gap-2">
				<input
					class="input input-sm input-bordered flex-1"
					placeholder="https://proxy.example/?url={url}"
					prop:value=move || proxy_text.get()
					on:input=move |ev| proxy_text.set(event_target_value(&ev))
				/>
				<button class="btn btn-sm" on:click=save_proxy>
					"Save"
				</button>
			</div>
			{move || {
				proxy_note
					.get()
					.map(|r| match r {
						Ok(m) => view! { <p class="text-xs text-success">{m}</p> }.into_any(),
						Err(e) => view! { <p class="text-xs text-error">{e}</p> }.into_any(),
					})
			}}
		</section>
	}
}
