use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos::html::Input;
use leptos_meta::Title;
use leptos_router::hooks::use_query_map;
use phosphor_leptos::{Icon, CLOUD, KEY, USER};

use crate::resources::auth::login;

/// endpoint `/login?to=`
#[component]
pub fn LogIn() -> impl IntoView {
  let querys = use_query_map();
	let redirect: RwSignal<String> = RwSignal::new(
    querys.read().get("to").unwrap_or_else(|| "/".to_string())
  ); 

  let handle_ref = NodeRef::<Input>::new();
  let pass_ref = NodeRef::<Input>::new();
  let host_ref = NodeRef::<Input>::new();

  let disable_btn = RwSignal::new(false);
  let error = RwSignal::new(String::new());
  let on_login = move |handle: String, password: String, host: String| async move {
    error.set(String::new());
    match login(handle, password, host).await {
      Ok(_) => {
        // Only same-site paths: `to` comes from the URL.
        let to = redirect.get_untracked();
        let to = if to.starts_with('/') && !to.starts_with("//") { to } else { "/".to_string() };
        let _ = window().location().set_href(&crate::helper::base::href(&to));
      }
      Err(e) => error.set(format!("Could not log in: {e}")),
    }
  };
  
  view! {
    <Title text="Log in | ATPage" />
    <div class="card mx-auto py-8 px-4 w-full mx-auto max-w-md">
      <h1 class="title text-center text-2xl mb-4">"Welcome to ATPage"</h1>
      <form
        class="flex flex-col gap-4"
        on:submit=move |event| {
          event.prevent_default();
          spawn_local(async move {
            disable_btn.set(true);
            on_login(
              handle_ref.get().map(|h| h.value()).unwrap_or_default(),
              pass_ref.get().map(|p| p.value()).unwrap_or_default(),
              host_ref.get().map(|h| h.value()).unwrap_or_else(|| String::from("bsky.social")),
            )
            .await;
            disable_btn.set(false);
          });
        }
      >
        <label for="host" class="w-full input flex items-center gap-2">
          <Icon icon=CLOUD size="24" /><span class="text-accent">"Service"</span> 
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
          <Icon icon=USER size="24" /><span class="text-accent">"Handle@"</span>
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
          <Icon icon=KEY size="24" /><span class="text-accent">"Password"</span>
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
          class="text-sm text-success" 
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
    </div>
  }
}
