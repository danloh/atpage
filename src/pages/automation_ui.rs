//! Pieces shared by the automation screens: run logs and the step tree.

use leptos::prelude::*;

use crate::automations::describe::{Permissions, step_text};
use crate::automations::engine::run::{RunStatus, StepLog, StepStatus};
use crate::automations::engine::types::Step;

/// A run's status, named as in the atpage app (`runStatusText`): a dry run
/// that went through reads "Dry run" rather than "Done".
pub fn status_badge(s: RunStatus, dry_run: bool) -> impl IntoView {
	let (class, text) = match s {
		RunStatus::Ok if dry_run => ("badge badge-sm badge-warning", "Dry run"),
		RunStatus::Ok => ("badge badge-sm badge-success", "Done"),
		RunStatus::Gated => ("badge badge-sm badge-ghost", "Skipped (condition)"),
		RunStatus::Stopped => ("badge badge-sm badge-ghost", "Stopped"),
		RunStatus::Duplicate => ("badge badge-sm badge-ghost", "Already done"),
		RunStatus::Limited => ("badge badge-sm badge-error", "Limit reached"),
		RunStatus::Failed => ("badge badge-sm badge-error", "Failed"),
	};
	view! { <span class=class>{text}</span> }
}

fn step_status_text(s: StepStatus) -> &'static str {
	match s {
		StepStatus::Ok => "ok",
		StepStatus::True => "true",
		StepStatus::False => "false",
		StepStatus::Skipped => "skipped",
		StepStatus::DryRun => "dry run",
		StepStatus::Failed => "failed",
	}
}

/// What each step of a run did.
#[component]
pub fn StepLogs(steps: Vec<StepLog>) -> impl IntoView {
	if steps.is_empty() {
		return view! { <p class="text-sm opacity-70">"No steps ran."</p> }.into_any();
	}
	view! {
		<ul class="text-sm space-y-1">
			{steps
				.into_iter()
				.map(|s| {
					let failed = s.status == StepStatus::Failed;
					let detail = s
						.detail
						.as_ref()
						.map(|d| serde_json::to_string_pretty(d).unwrap_or_default());
					view! {
						<li
							class="border-l-2 pl-2"
							class:border-error=failed
							class:border-base-300=!failed
						>
							<span class="font-mono">{s.id}</span>
							" "
							<span class="opacity-60">{s.type_}</span>
							" · "
							<span class:text-error=failed>{step_status_text(s.status)}</span>
							{s
								.error
								.map(|e| view! { <div class="text-error break-words">{e}</div> })}
							{detail
								.map(|d| {
									view! {
										<details>
											<summary class="cursor-pointer opacity-60">
												"details"
											</summary>
											<pre class="text-xs whitespace-pre-wrap break-all bg-base-200 p-1 rounded">
												{d}
											</pre>
										</details>
									}
								})}
						</li>
					}
				})
				.collect_view()}
		</ul>
	}
	.into_any()
}

/// The steps in plain language, nested.
pub fn step_tree(steps: &[Step]) -> AnyView {
	view! {
		<ol class="list-decimal ml-5 space-y-1 text-sm">
			{steps
				.iter()
				.map(|s| {
					let branches: Vec<(&'static str, AnyView)> = match s {
						Step::Condition(c) => {
							let mut v = Vec::new();
							if let Some(t) = &c.then && !t.is_empty() {
								v.push(("Then", step_tree(t)));
							}
							if let Some(e) = &c.else_ && !e.is_empty() {
								v.push(("Otherwise", step_tree(e)));
							}
							v
						}
						Step::ForEach(f) => vec![("For each", step_tree(&f.steps))],
						_ => vec![],
					};
					view! {
						<li>
							{step_text(s)}
							{s
								.comment()
								.map(|c| {
									view! {
										<span class="opacity-60">" — " {c.to_string()}</span>
									}
								})}
							{branches
								.into_iter()
								.map(|(label, tree)| {
									view! {
										<div class="mt-1">
											<span class="text-xs opacity-60">{label}</span>
											{tree}
										</div>
									}
								})
								.collect_view()}
						</li>
					}
				})
				.collect_view()}
		</ol>
	}
	.into_any()
}

/// What an automation may do, shown before using a copy of it ("Use this
/// automation", "Import an automation").
pub fn permissions_view(p: Permissions) -> impl IntoView {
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
