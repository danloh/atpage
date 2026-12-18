//! "Add to page" from a Feed card: picks one of the pages the account may
//! add to (its own, or ones it edits) and writes an entry for the record,
//! with an optional heading, note and labels (on one's own pages, new
//! labels too).

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

use crate::core::lexicon::PageLabel;
use crate::feed::card::CardView;
use crate::pagekit::mine::{MyPage, Role, my_pages};
use crate::pagekit::writes::{ItemInput, StrongRef, add_item, record_subject};
use crate::pages::topic_page::{LabelPicker, picked_labels};
use crate::resources::auth::current_session;

#[component]
pub fn AddToPage(target: RwSignal<Option<CardView>>) -> impl IntoView {
	let pages = RwSignal::new(None::<Vec<MyPage>>);
	let chosen = RwSignal::new(None::<usize>);
	let selected = RwSignal::new(Vec::<String>::new());
	let drafts = RwSignal::new(Vec::<String>::new());
	let title = RwSignal::new(String::new());
	let note = RwSignal::new(String::new());
	let error = RwSignal::new(None::<String>);
	let done = RwSignal::new(None::<String>);
	let busy = RwSignal::new(false);

	Effect::new(move |_| {
		if target.with(Option::is_some) && pages.with_untracked(Option::is_none) {
			let did = current_session().did;
			spawn_local(async move {
				match my_pages(&did).await {
					Ok(list) => pages.set(Some(
						list.into_iter()
							.filter(|p| matches!(p.role, Role::Owner | Role::Editor))
							.collect(),
					)),
					Err(e) => error.set(Some(e.to_string())),
				}
			});
		}
	});

	let close = move || {
		// After an add the pages may have new labels: read them again next time.
		if done.get_untracked().is_some() {
			pages.set(None);
		}
		target.set(None);
		chosen.set(None);
		selected.set(Vec::new());
		drafts.set(Vec::new());
		title.set(String::new());
		note.set(String::new());
		error.set(None);
		done.set(None);
	};

	let add = move |_| {
		let (Some(c), Some(i)) = (target.get_untracked(), chosen.get_untracked()) else { return };
		let Some(p) = pages.with_untracked(|l| l.as_ref().and_then(|l| l.get(i).cloned())) else {
			return;
		};
		let (sel, dr) = (selected.get_untracked(), drafts.get_untracked());
		let (t, n) = (title.get_untracked(), note.get_untracked());
		busy.set(true);
		error.set(None);
		spawn_local(async move {
			let res = async {
				let labels = picked_labels(&p.record.uri, sel, dr).await?;
				let input = ItemInput {
					page: p.record.uri.clone(),
					subject: record_subject(&StrongRef { uri: c.uri.clone(), cid: c.cid.clone() }),
					labels,
					title: t,
					note: n,
				};
				add_item(&current_session(), &input).await.map_err(|e| e.to_string())
			}
			.await;
			match res {
				Ok(_) => done.set(Some(format!("Added to \u{201c}{}\u{201d}.", p.title()))),
				Err(e) => error.set(Some(e)),
			}
			busy.set(false);
		});
	};

	// The chosen page's labels, and whether it is one's own (new labels allowed).
	let labels_of = move |i: usize| -> (Vec<PageLabel>, bool) {
		pages.with(|l| {
			let Some(p) = l.as_ref().and_then(|l| l.get(i)) else { return (Vec::new(), false) };
			let labels = p
				.record
				.value
				.get("labels")
				.and_then(Value::as_array)
				.into_iter()
				.flatten()
				.filter_map(|x| serde_json::from_value::<PageLabel>(x.clone()).ok())
				.collect();
			(labels, matches!(p.role, Role::Owner))
		})
	};

	view! {
		<Show when=move || target.with(Option::is_some)>
			<div
				class="fixed inset-0 bg-black/55 backdrop-blur-[2px] z-50 flex items-end sm:items-center justify-center p-2 sm:p-4"
				on:click=move |_| close()
			>
				<div
					class="bg-base-200 border border-base-content/10 shadow-2xl rounded-box p-5 w-full max-w-md max-h-[90dvh] overflow-y-auto flex flex-col gap-3"
					role="dialog"
					aria-modal="true"
					on:click=|ev| ev.stop_propagation()
				>
					<h2 class="font-bold text-lg">"Add to page"</h2>
					<p class="text-sm opacity-80 truncate">
						{move || {
							target
								.with(|t| {
									t.as_ref().and_then(|c| c.title.clone()).unwrap_or_default()
								})
						}}
					</p>
					{move || {
						error
							.get()
							.map(|e| view! { <div class="alert alert-error text-sm">{e}</div> })
					}}
					{move || match done.get() {
						Some(msg) => {
							view! {
								<div class="alert alert-success text-sm">{msg}</div>
								<button class="btn btn-sm" on:click=move |_| close()>
									"Close"
								</button>
							}
								.into_any()
						}
						None => {
							view! {
								{move || match pages.get() {
									None => {
										view! { <span class="loading loading-dots" /> }.into_any()
									}
									Some(l) if l.is_empty() => {
										view! {
											<p class="text-sm">
												"You have no pages yet. "
												<a
													class="link"
													href=crate::helper::base::href("/page-edit")
												>
													"Create one"
												</a>
											</p>
										}
											.into_any()
									}
									Some(l) => {
										view! {
											<select
												class="select select-sm select-bordered w-full"
												on:change=move |ev| {
													chosen.set(event_target_value(&ev).parse().ok());
													selected.set(Vec::new());
													drafts.set(Vec::new());
												}
											>
												<option value="" selected=true disabled=true>
													"Choose a page"
												</option>
												{l
													.into_iter()
													.enumerate()
													.map(|(i, p)| {
														view! { <option value=i.to_string()>{p.title()}</option> }
													})
													.collect_view()}
											</select>
										}
											.into_any()
									}
								}}
								{move || {
									chosen
										.get()
										.map(|i| {
											let (labels, own) = labels_of(i);
											view! {
												<LabelPicker
													labels=labels
													selected=selected
													drafts=own.then_some(drafts)
												/>
											}
										})
								}}
								<input
									class="input input-sm input-bordered w-full"
									placeholder="Heading (optional; the question on a Q&A page)"
									maxlength="300"
									prop:value=move || title.get()
									on:input=move |ev| title.set(event_target_value(&ev))
								/>
								<textarea
									class="textarea textarea-bordered text-sm w-full min-h-20"
									placeholder="Your note (optional)"
									maxlength="1000"
									prop:value=move || note.get()
									on:input=move |ev| note.set(event_target_value(&ev))
								/>
								<div class="flex gap-2 justify-end">
									<button class="btn btn-sm btn-ghost" on:click=move |_| close()>
										"Cancel"
									</button>
									<button
										class="btn btn-sm btn-primary"
										disabled=move || busy.get() || chosen.get().is_none()
										on:click=add
									>
										"Add"
									</button>
								</div>
							}
								.into_any()
						}
					}}
				</div>
			</div>
		</Show>
	}
}
