//! `/page-edit[?uri=at://…]`: create or edit a topic page (owner only):
//! title, description (its `#tags` become the page's tags), cover, layout,
//! default view, labels, and who may add entries (only you, or you and
//! editors).

use std::collections::HashMap;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{Value, json};
use wasm_bindgen::JsCast;

use crate::core::feed::RawRecord;
use crate::feed::text::blob_thumb_url;
use crate::pagekit::writes::{PageEdit, create_page, delete_page, save_page};
use crate::pagekit::{LABEL_COLORS, new_label_id, page_path, parse_page_uri, tags_in_text};
use crate::pages::nav::Nav;
use crate::resources::auth::{ProfileRes, current_session, use_auth};
use crate::xrpc::{graph, identity, repo};

/// A label as edited (`id` is given when saved).
#[derive(Debug, Clone, PartialEq)]
struct LabelDraft {
	key: u32,
	id: Option<String>,
	name: String,
	color: String,
	description: String,
}

fn drafts_of(labels: &[Value]) -> Vec<LabelDraft> {
	labels
		.iter()
		.enumerate()
		.map(|(i, l)| {
			let s = |k: &str| l.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
			LabelDraft {
				key: i as u32,
				id: Some(s("id")),
				name: s("name"),
				color: s("color"),
				description: s("description"),
			}
		})
		.collect()
}

fn labels_of(drafts: &[LabelDraft]) -> Vec<Value> {
	let mut taken: Vec<String> = drafts.iter().filter_map(|d| d.id.clone()).collect();
	drafts
		.iter()
		.filter(|d| !d.name.trim().is_empty())
		.map(|d| {
			let id = d.id.clone().unwrap_or_else(|| {
				let id = new_label_id(&d.name, &taken);
				taken.push(id.clone());
				id
			});
			let mut o = json!({"id": id, "name": d.name.trim()});
			if !d.color.is_empty() {
				o["color"] = json!(d.color);
			}
			if !d.description.trim().is_empty() {
				o["description"] = json!(d.description.trim());
			}
			o
		})
		.collect()
}

#[component]
pub fn TopicEditPage() -> impl IntoView {
	let auth = use_auth("/page-edit");
	let query = use_query_map();
	let uri = query.with_untracked(|q| q.get("uri"));
	let editing = uri.is_some();
	let navigate = StoredValue::new_local(use_navigate());
	let go = move |path: String| {
		navigate.try_with_value(|n| n(&path, NavigateOptions::default()));
	};

	let edit = RwSignal::new(PageEdit {
		layout: "list".into(),
		mode: "closed".into(),
		discoverable: true,
		..Default::default()
	});
	let labels = RwSignal::new(Vec::<LabelDraft>::new());
	let next_key = StoredValue::new(1000u32);
	let current = RwSignal::new(None::<RawRecord>);
	let names = RwSignal::new(HashMap::<String, ProfileRes>::new());
	let editor_input = RwSignal::new(String::new());
	let error = RwSignal::new(None::<String>);
	let busy = RwSignal::new(false);
	let loaded = RwSignal::new(!editing);

	if let Some(uri) = uri.clone() {
		spawn_local(async move {
			let Some((owner, _)) = parse_page_uri(&uri) else {
				error.set(Some("Not a page link.".into()));
				return;
			};
			if owner != current_session().did {
				error.set(Some("Only the owner can edit this page.".into()));
				return;
			}
			match repo::get_record_by_uri(&uri).await {
				Ok(r) => {
					let e = PageEdit::from_record(&r.value);
					labels.set(drafts_of(&e.labels));
					let got = graph::profiles(&e.editors).await;
					names.set(got);
					edit.set(e);
					current.set(Some(RawRecord { uri: r.uri, cid: r.cid, value: r.value }));
					loaded.set(true);
				}
				Err(e) => error.set(Some(e.to_string())),
			}
		});
	}

	let add_editor = move |_| {
		let who = editor_input.get_untracked();
		if who.trim().is_empty() {
			return;
		}
		busy.set(true);
		spawn_local(async move {
			match identity::resolve_actor(who.trim().trim_start_matches('@')).await {
				Ok(did) if did == current_session().did => {
					error.set(Some("You own the page already.".into()))
				}
				Ok(did) => {
					let got = graph::profiles(std::slice::from_ref(&did)).await;
					names.update(|n| n.extend(got));
					edit.update(|e| {
						if !e.editors.contains(&did) && e.editors.len() < 50 {
							e.editors.push(did);
						}
					});
					editor_input.set(String::new());
					error.set(None);
				}
				Err(e) => error.set(Some(format!("{who}: {e}"))),
			}
			busy.set(false);
		});
	};

	let on_cover = move |ev: leptos::ev::Event| {
		let Some(input) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
		else {
			return;
		};
		let Some(file) = input.files().and_then(|f| f.get(0)) else { return };
		let mime = file.type_();
		if !["image/png", "image/jpeg", "image/webp"].contains(&mime.as_str()) {
			error.set(Some("The cover must be a PNG, JPEG or WebP image.".into()));
			return;
		}
		if file.size() > 1_000_000.0 {
			error.set(Some("The cover must be at most 1 MB.".into()));
			return;
		}
		busy.set(true);
		spawn_local(async move {
			let blob = gloo::file::Blob::from(web_sys::Blob::from(file));
			let res = match gloo::file::futures::read_as_bytes(&blob).await {
				Ok(bytes) => repo::upload_blob(&current_session(), bytes, &mime)
					.await
					.map_err(|e| e.to_string()),
				Err(e) => Err(e.to_string()),
			};
			match res {
				Ok(b) => edit.update(|e| {
					e.cover = Some(b);
					e.remove_cover = false;
				}),
				Err(e) => error.set(Some(e)),
			}
			busy.set(false);
		});
	};

	let save = move |_| {
		let mut e = edit.get_untracked();
		e.labels = labels_of(&labels.get_untracked());
		if e.title.trim().is_empty() {
			error.set(Some("A page needs a title.".into()));
			return;
		}
		let a = current_session();
		let cur = current.get_untracked();
		busy.set(true);
		error.set(None);
		spawn_local(async move {
			let res = match &cur {
				Some(c) => save_page(&a, c, &e).await,
				None => create_page(&a, &e).await,
			};
			busy.set(false);
			match res {
				Ok(out) => {
					let rkey = out.uri.rsplit('/').next().unwrap_or_default().to_string();
					go(page_path(&a.handle, &rkey));
				}
				Err(e) => error.set(Some(if e.error == "InvalidSwap" {
					"The page was changed elsewhere; reload and edit again.".into()
				} else {
					e.to_string()
				})),
			}
		});
	};

	let remove = move |_| {
		let Some(c) = current.get_untracked() else { return };
		if !window()
			.confirm_with_message(
				"Delete this page and your entries and reviews in it? Editors' entries stay in their repos.",
			)
			.unwrap_or(false)
		{
			return;
		}
		busy.set(true);
		spawn_local(async move {
			match delete_page(&current_session(), &c.uri).await {
				Ok(()) => go("/pages".into()),
				Err(e) => {
					error.set(Some(e.to_string()));
					busy.set(false);
				}
			}
		});
	};

	let text = move |label: &'static str,
	                 max: &'static str,
	                 get: fn(&PageEdit) -> String,
	                 set: fn(&mut PageEdit, String)| {
		view! {
			<label class="label">{label}</label>
			<input
				class="input input-bordered w-full"
				maxlength=max
				prop:value=move || edit.with(get)
				on:input=move |ev| edit.update(|e| set(e, event_target_value(&ev)))
			/>
		}
	};
	let select = move |label: &'static str,
	                   options: Vec<(&'static str, &'static str)>,
	                   get: fn(&PageEdit) -> String,
	                   set: fn(&mut PageEdit, String)| {
		view! {
			<label class="flex flex-col gap-1 text-sm">
				{label}
				<select
					class="select select-sm select-bordered"
					on:change=move |ev| edit.update(|e| set(e, event_target_value(&ev)))
				>
					{options
						.into_iter()
						.map(|(v, l)| {
							view! {
								<option value=v selected=move || edit.with(get) == v>
									{l}
								</option>
							}
						})
						.collect_view()}
				</select>
			</label>
		}
	};

	let label_rows = move || {
		labels
			.get()
			.into_iter()
			.map(|d| {
				let key = d.key;
				let upd = move |f: Box<dyn FnOnce(&mut LabelDraft)>| {
					labels.update(|ls| {
						if let Some(l) = ls.iter_mut().find(|l| l.key == key) {
							f(l)
						}
					})
				};
				let color = d.color.clone();
				view! {
					<div class="flex gap-2 items-center">
						<input
							class="input input-sm input-bordered w-auto flex-[2] min-w-0"
							placeholder="Label name"
							maxlength="64"
							prop:value=d.name.clone()
							on:change=move |ev| {
								let v = event_target_value(&ev);
								upd(Box::new(move |l| l.name = v));
							}
						/>
						<select
							class="select select-sm select-bordered w-24 shrink-0"
							on:change=move |ev| {
								let v = event_target_value(&ev);
								upd(Box::new(move |l| l.color = v));
							}
						>
							{LABEL_COLORS
								.iter()
								.map(|(k, _)| {
									view! {
										<option
											value=*k
											selected=color == *k || (color.is_empty() && *k == "gray")
										>
											{*k}
										</option>
									}
								})
								.collect_view()}
						</select>
						<input
							class="input input-sm input-bordered w-auto flex-[3] min-w-0"
							placeholder="Description (optional)"
							maxlength="300"
							prop:value=d.description.clone()
							on:change=move |ev| {
								let v = event_target_value(&ev);
								upd(Box::new(move |l| l.description = v));
							}
						/>
						<button
							class="btn btn-xs btn-ghost text-error shrink-0"
							title="Remove label"
							on:click=move |_| labels.update(|ls| ls.retain(|l| l.key != key))
						>
							"✕"
						</button>
					</div>
				}
			})
			.collect_view()
	};

	let editors = move || {
		edit.with(|e| e.editors.clone())
			.into_iter()
			.map(|did| {
				let name = names
					.with(|n| n.get(&did).map(|p| format!("{} (@{})", p.name(), p.handle)))
					.unwrap_or_else(|| did.clone());
				view! {
					<li class="flex items-center gap-2 text-sm">
						<span class="flex-1 truncate">{name}</span>
						<button
							class="btn btn-xs btn-ghost"
							on:click=move |_| edit.update(|e| e.editors.retain(|d| *d != did))
						>
							"Remove"
						</button>
					</li>
				}
			})
			.collect_view()
	};

	let cover_preview = move || {
		let e = edit.get();
		let did = current_session().did;
		let blob = if e.remove_cover {
			None
		} else {
			e.cover.clone().or_else(|| {
				current.with(|c| c.as_ref().and_then(|c| c.value.get("cover").cloned()))
			})
		};
		blob.and_then(|b| blob_thumb_url(&did, &b)).map(|src| {
			view! {
				<div class="flex items-end gap-2">
					<img class="max-h-32 rounded" src=src />
					<button
						class="btn btn-xs btn-ghost"
						on:click=move |_| {
							edit.update(|e| {
								e.cover = None;
								e.remove_cover = true;
							})
						}
					>
						"Remove cover"
					</button>
				</div>
			}
		})
	};

	view! {
		<Title text=if editing { "Edit page · atpage" } else { "New page · atpage" } />
		<Nav active="/pages" />
		<div class="flex flex-col gap-3 p-2 mx-auto max-w-2xl w-full">
			<h1 class="text-xl font-bold">{if editing { "Edit page" } else { "New page" }}</h1>
			<p class="text-sm opacity-70">
				"Pages are public records in your repo (app.atpage.page), shared with atpage.app."
			</p>
			{move || error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}
			<Show when=move || loaded.get() && auth.with(|a| !a.is_null())>
				<fieldset class="fieldset">
					{text("Title", "300", |e| e.title.clone(), |e, v| e.title = v)}
					<label class="label">"Description (write #tags to tag the page)"</label>
					<textarea
						class="textarea textarea-bordered w-full h-28"
						maxlength="3000"
						prop:value=move || edit.with(|e| e.description.clone())
						on:input=move |ev| edit.update(|e| e.description = event_target_value(&ev))
					/>
					<div class="flex flex-wrap gap-1">
						{move || {
							edit.with(|e| tags_in_text(&e.description))
								.into_iter()
								.take(8)
								.map(|t| {
									view! {
										<span class="badge badge-ghost badge-sm">
											{format!("#{t}")}
										</span>
									}
								})
								.collect_view()
						}}
					</div> <label class="label">"Cover (PNG, JPEG or WebP, at most 1 MB)"</label>
					{cover_preview}
					<input
						type="file"
						accept="image/png,image/jpeg,image/webp"
						class="file-input file-input-sm"
						on:change=on_cover
					/>
				</fieldset>
				<div class="grid grid-cols-2 sm:grid-cols-4 gap-2">
					{select(
						"Layout",
						vec![
							("list", "List"),
							("timeline", "Timeline"),
							("qa", "Q&A"),
							("board", "Board"),
						],
						|e| e.layout.clone(),
						|e, v| e.layout = v,
					)}
					{select(
						"Group by",
						vec![("", "Default (none)"), ("none", "None"), ("label", "Label")],
						|e| e.group_by.clone(),
						|e, v| e.group_by = v,
					)}
					{select(
						"Sort",
						vec![
							("", "Default (collected)"),
							("collectedAt", "Collected"),
							("subjectTime", "Published"),
							("manual", "Manual"),
						],
						|e| e.sort.clone(),
						|e, v| e.sort = v,
					)}
					{select(
						"Order",
						vec![
							("", "Default (newest)"),
							("desc", "Newest first"),
							("asc", "Oldest first"),
						],
						|e| e.direction.clone(),
						|e, v| e.direction = v,
					)}
				</div>
				<label class="flex items-center gap-2 text-sm">
					<input
						type="checkbox"
						class="checkbox checkbox-sm"
						prop:checked=move || edit.with(|e| e.discoverable)
						on:change=move |ev| {
							edit.update(|e| e.discoverable = event_target_checked(&ev))
						}
					/>
					"Show in Discover (atpage.app)"
				</label>

				<h2 class="font-semibold mt-2">"Labels"</h2>
				<div class="flex flex-col gap-2">{label_rows}</div>
				<button
					class="btn btn-xs btn-outline self-start"
					on:click=move |_| {
						let key = next_key.get_value();
						next_key.set_value(key + 1);
						labels
							.update(|ls| {
								ls.push(LabelDraft {
									key,
									id: None,
									name: String::new(),
									color: "gray".into(),
									description: String::new(),
								})
							});
					}
				>
					"Add a label"
				</button>

				<h2 class="font-semibold mt-2">"Who can add entries"</h2>
				<div class="flex flex-col gap-1 text-sm">
					{[("closed", "Only you"), ("editors", "You and editors")]
						.into_iter()
						.map(|(v, l)| {
							view! {
								<label class="flex items-center gap-2">
									<input
										type="radio"
										name="mode"
										class="radio radio-sm"
										prop:checked=move || edit.with(|e| e.mode == v)
										on:change=move |_| edit.update(|e| e.mode = v.into())
									/>
									{l}
								</label>
							}
						})
						.collect_view()} <Show when=move || edit.with(|e| e.mode == "open")>
						<p class="text-warning">
							"This page is open to suggestions (set in atpage.app); its settings are kept."
						</p>
					</Show>
				</div>
				<Show when=move || edit.with(|e| e.mode != "closed")>
					<ul class="flex flex-col gap-1">{editors}</ul>
					<div class="flex gap-2">
						<input
							class="input input-sm input-bordered flex-1"
							placeholder="Add an editor: handle or DID"
							prop:value=move || editor_input.get()
							on:input=move |ev| editor_input.set(event_target_value(&ev))
						/>
						<button class="btn btn-sm" disabled=move || busy.get() on:click=add_editor>
							"Add"
						</button>
					</div>
				</Show>

				<div class="action-bar">
					<button
						class="btn btn-sm btn-primary"
						disabled=move || busy.get()
						on:click=save
					>
						{move || {
							if busy.get() {
								"Working…"
							} else if editing {
								"Save"
							} else {
								"Create page"
							}
						}}
					</button>
					<a class="btn btn-sm btn-ghost" href=crate::helper::base::href("/pages")>
						"Cancel"
					</a>
					<span class="flex-1" />
					<Show when=move || editing>
						<button
							class="btn btn-sm btn-ghost text-error"
							disabled=move || busy.get()
							on:click=remove
						>
							"Delete page"
						</button>
					</Show>
				</div>
			</Show>
		</div>
	}
}
