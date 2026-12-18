//! `/automation?uri=`: one automation in plain language, its steps and JSON.
//! The owner can edit, run or delete it; others can copy it ("Use this
//! automation") after seeing what it may do.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_query_map};

use crate::automations::describe::{Permissions, permissions, summary, trigger_text};
use crate::automations::engine::matching::duplicate_automation;
use crate::automations::engine::types::{Automation, StrongRef};
use crate::automations::engine::validate::{ValidateOptions, validate_automation};
use crate::automations::log;
use crate::automations::records::{create_automation, delete_automation, get_automation};
use crate::automations::runner;
use crate::feed::text::js_encode;
use crate::pagekit::now_iso;
use crate::pages::automation_ui::{StepLogs, status_badge, step_tree};
use crate::pages::automations::format_ms;
use crate::pages::nav::Nav;
use crate::resources::auth::{current_session, session};
use crate::xrpc::{repo, split_at_uri};

fn permissions_view(p: Permissions) -> impl IntoView {
	let mut lines: Vec<String> = vec![format!("Trigger: {}", p.trigger)];
	if !p.writes.is_empty() {
		for (what, fixed) in &p.writes {
			let note =
				if *fixed { " (always the same target, whatever starts the run)" } else { "" };
			lines.push(format!("Writes to your account: {what}{note}"));
		}
	}
	if p.posts {
		lines.push("Posts to Bluesky as you".into());
	}
	if p.notifies {
		lines.push("Shows notifications on this device".into());
	}
	for h in &p.hosts {
		lines.push(format!("Sends requests to {h}"));
	}
	if p.any_host {
		lines.push("Sends requests to addresses taken from the run".into());
	}
	for (name, hosts) in &p.secrets {
		let to = hosts.iter().cloned().collect::<Vec<_>>().join(", ");
		lines.push(format!("Uses your secret {name} (sent to {to})"));
	}
	view! {
		<ul class="list-disc ml-5 text-sm space-y-1">
			{lines.into_iter().map(|l| view! { <li>{l}</li> }).collect_view()}
		</ul>
	}
}

#[component]
pub fn AutomationPage() -> impl IntoView {
	let query = use_query_map();
	let auth = session();
	let navigate = StoredValue::new_local(use_navigate());
	let go = move |path: String| {
		navigate.try_with_value(|n| n(&path, NavigateOptions::default()));
	};

	let record = RwSignal::new(None::<repo::Record>);
	let parsed = RwSignal::new(None::<Result<Automation, Vec<String>>>);
	let error = RwSignal::new(None::<String>);
	let message = RwSignal::new(None::<String>);
	let busy = RwSignal::new(false);
	let confirm_copy = RwSignal::new(false);
	let show_json = RwSignal::new(false);

	Effect::new(move |_| {
		let Some(uri) = query.with(|q| q.get("uri")) else {
			error.set(Some("No automation given.".into()));
			return;
		};
		spawn_local(async move {
			// Someone else's automation stays hidden when it, or its author,
			// is labelled to hide, or the viewer blocked or muted the author.
			let own = split_at_uri(&uri)
				.is_some_and(|(d, _, _)| d == crate::resources::auth::current_session().did);
			let list = [uri.clone()];
			let (got, hidden) = futures::join!(get_automation(&uri), async {
				if own {
					Default::default()
				} else {
					crate::feed::moderation::hidden_records(&list).await
				}
			});
			if hidden.contains(&uri) {
				let _ = error.try_set(Some(
					"This automation is hidden: it or its author is labelled by the moderation service, or you blocked or muted its author.".into(),
				));
				return;
			}
			match got {
				Ok(r) => {
					let p = validate_automation(&r.value, &ValidateOptions::default())
						.map_err(|issues| issues.iter().map(|i| i.to_string()).collect());
					let _ = parsed.try_set(Some(p));
					let _ = record.try_set(Some(r));
				}
				Err(e) => {
					let _ = error.try_set(Some(e.to_string()));
				}
			}
		});
	});

	let owner = move || {
		record
			.with(|r| r.as_ref().and_then(|r| split_at_uri(&r.uri).map(|(d, _, _)| d.to_string())))
			.unwrap_or_default()
	};
	let is_owner = move || {
		let did = crate::resources::auth::session_did().get();
		!did.is_empty() && did == owner()
	};

	let run_now = move |_| {
		let Some(uri) = record.with_untracked(|r| r.as_ref().map(|r| r.uri.clone())) else {
			return;
		};
		busy.set(true);
		spawn_local(async move {
			let text = match runner::current() {
				Some(r) => match r.run_now(&uri).await {
					Some(res) => match res.error {
						Some(e) => format!("{} — {e}", res.status.as_str()),
						None => format!("Run: {}", res.status.as_str()),
					},
					None => "Could not run (fix its issues first).".into(),
				},
				None => "Sign in first.".into(),
			};
			let _ = message.try_set(Some(text));
			let _ = busy.try_set(false);
		});
	};
	let remove = move |_| {
		let Some(uri) = record.with_untracked(|r| r.as_ref().map(|r| r.uri.clone())) else {
			return;
		};
		if !window().confirm_with_message("Delete this automation?").unwrap_or(false) {
			return;
		}
		busy.set(true);
		spawn_local(async move {
			match delete_automation(&current_session(), &uri).await {
				Ok(()) => {
					if let Some(r) = runner::current() {
						r.reload().await;
					}
					go("/automations".into());
				}
				Err(e) => {
					let _ = message.try_set(Some(e.to_string()));
					let _ = busy.try_set(false);
				}
			}
		});
	};
	let copy = move |_| {
		let Some(r) = record.get_untracked() else { return };
		let Some(Ok(a)) = parsed.get_untracked() else { return };
		busy.set(true);
		spawn_local(async move {
			let source = StrongRef { uri: r.uri.clone(), cid: r.cid.clone() };
			let copy = duplicate_automation(&a, &source, &now_iso());
			let value = serde_json::to_value(&copy).unwrap_or_default();
			match create_automation(&current_session(), &value).await {
				Ok(out) => {
					if let Some(r) = runner::current() {
						r.reload().await;
					}
					go(format!("/automation-edit?uri={}", js_encode(&out.uri)));
				}
				Err(e) => {
					let _ = message.try_set(Some(e.to_string()));
					let _ = busy.try_set(false);
				}
			}
		});
	};

	let recent_runs = LocalResource::new(move || {
		log::revision().track();
		let did = crate::resources::auth::session_did().get();
		let uri = record.with(|r| r.as_ref().map(|r| r.uri.clone()));
		async move {
			match uri {
				Some(uri) if !did.is_empty() => log::list(&did, Some(&uri), 10).await,
				_ => Vec::new(),
			}
		}
	});
	let recent = move || {
		record.get()?;
		if !is_owner() {
			return None;
		}
		let runs: Vec<_> = recent_runs.get().unwrap_or_default();
		Some(view! {
			<section class="space-y-1">
				<h2 class="font-semibold">"Recent runs on this device"</h2>
				{if runs.is_empty() {
					view! { <p class="text-sm opacity-70">"None yet."</p> }.into_any()
				} else {
					runs.into_iter()
						.map(|e| {
							view! {
								<details class="border-b border-base-300 py-1">
									<summary class="cursor-pointer text-sm flex gap-2 items-center">
										{status_badge(e.status, e.dry_run)}
										<span class="opacity-60">{e.trigger}</span>
										<span class="opacity-60 ml-auto">{format_ms(e.at)}</span>
									</summary>
									{e
										.error
										.map(|x| view! { <p class="text-error text-sm">{x}</p> })}
									<StepLogs steps=e.steps />
								</details>
							}
						})
						.collect_view()
						.into_any()
				}}
			</section>
		})
	};

	let body = move || {
		let r = record.get()?;
		let p = parsed.get()?;
		let name = r.value.get("name").and_then(|v| v.as_str()).unwrap_or("(unnamed)").to_string();
		let description = r.value.get("description").and_then(|v| v.as_str()).map(str::to_string);
		let json = serde_json::to_string_pretty(&r.value).unwrap_or_default();
		let edit_href =
			crate::helper::base::href(&format!("/automation-edit?uri={}", js_encode(&r.uri)));
		let main = match &p {
			Ok(a) => {
				let perms = StoredValue::new(permissions(a));
				let off = !a.enabled();
				let dry = a.dry_run();
				view! {
					<p class="opacity-80">{summary(a)}</p>
					<div class="flex gap-2">
						{off.then(|| view! { <span class="badge badge-ghost">"off"</span> })}
						{dry.then(|| view! { <span class="badge badge-info">"dry run"</span> })}
					</div>
					<section class="setup-section">
						<h2 class="setup-h">"When"</h2>
						<p class="text-sm">{trigger_text(&a.trigger)}</p>
					</section>
					<section class="setup-section">
						<h2 class="setup-h">"Steps"</h2>
						<div class="text-sm">{step_tree(&a.steps)}</div>
					</section>
					<Show when=move || !is_owner() && !auth.get().is_null()>
						<section class="card bg-base-200 p-3 space-y-2">
							<Show
								when=move || confirm_copy.get()
								fallback=move || {
									view! {
										<button
											class="btn btn-sm btn-primary w-fit"
											on:click=move |_| confirm_copy.set(true)
										>
											"Use this automation"
										</button>
									}
								}
							>
								<h2 class="font-semibold">"It may"</h2>
								{permissions_view(perms.get_value())}
								<p class="text-xs opacity-70">
									"The copy is saved to your account turned off and in dry run, so you can check and test it first."
								</p>
								<div class="flex gap-2">
									<button
										class="btn btn-sm btn-primary"
										disabled=move || busy.get()
										on:click=copy
									>
										"Copy to my automations"
									</button>
									<button
										class="btn btn-sm btn-ghost"
										on:click=move |_| confirm_copy.set(false)
									>
										"Cancel"
									</button>
								</div>
							</Show>
						</section>
					</Show>
				}
				.into_any()
			}
			Err(issues) => view! {
				<div class="alert alert-warning block text-sm">
					<b>"This automation can't run: "</b>
					{issues.join("; ")}
				</div>
			}
			.into_any(),
		};
		Some(view! {
			<h1 class="text-xl font-bold">{name.clone()}</h1>
			<Title text=name />
			{description.map(|d| view! { <p class="whitespace-pre-wrap">{d}</p> })}
			{main}
			<Show when=is_owner>
				<div class="flex gap-2">
					<a class="btn btn-sm btn-primary" href=edit_href.clone()>
						"Edit"
					</a>
					<button class="btn btn-sm" disabled=move || busy.get() on:click=run_now>
						"Run now"
					</button>
					<button
						class="btn btn-sm btn-error btn-outline"
						disabled=move || busy.get()
						on:click=remove
					>
						"Delete"
					</button>
				</div>
			</Show>
			<section>
				<button
					class="btn btn-xs btn-ghost"
					on:click=move |_| show_json.update(|v| *v = !*v)
				>
					{move || if show_json.get() { "Hide JSON" } else { "Show JSON" }}
				</button>
				<Show when=move || show_json.get()>
					<pre class="text-xs whitespace-pre-wrap break-all bg-base-200 p-2 rounded">
						{json.clone()}
					</pre>
				</Show>
			</section>
		})
	};

	view! {
		<Nav active="/automations" />
		<main class="w-full max-w-2xl mx-auto p-3 space-y-3">
			<a
				class="link link-hover text-sm opacity-70 hover:opacity-100"
				href=crate::helper::base::href("/automations")
			>
				"← Automations"
			</a>
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			{move || {
				message.get().map(|m| view! { <div class="alert text-sm break-words">{m}</div> })
			}}
			{move || {
				if record.with(|r| r.is_none()) && error.with(|e| e.is_none()) {
					Some(view! { <span class="loading loading-dots" /> })
				} else {
					None
				}
			}}
			{body}
			{recent}
		</main>
	}
}
