//! "Remote (SSH)" sidebar panel: connect to a folder on another computer, the SSH libraries
//! that are open, and the recent destinations. Every "over SSH" button leads here
//! (`Store::show_ssh_panel`); the connection itself is `Store::connect_remote`.

use leptos::html::Input;
use leptos::prelude::*;

use crate::actions::SshRecent;
use crate::util::{icon_view, spawn};

#[component]
pub fn SshPanel() -> impl IntoView {
    let store = crate::state::use_store();
    let location = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let (loc_ref, pw_ref) = (NodeRef::<Input>::new(), NodeRef::<Input>::new());

    let connect = move || {
        let loc = location.get_untracked().trim().to_string();
        if busy.get_untracked() {
            return;
        }
        if loc.is_empty() {
            if let Some(i) = loc_ref.get_untracked() {
                let _ = i.focus();
            }
            return;
        }
        let pw = password.get_untracked();
        busy.set(true);
        error.set(None);
        spawn(async move {
            match store.connect_remote(loc, (!pw.is_empty()).then_some(pw)).await {
                Ok(()) => location.set(String::new()),
                Err(e) => error.set(Some(e)),
            }
            // Never keep the password in the form.
            password.set(String::new());
            busy.set(false);
        });
    };
    // A destination that used a password needs it again: fill in the form and ask there.
    let go = move |r: SshRecent| {
        if busy.get_untracked() {
            return;
        }
        error.set(None);
        password.set(String::new());
        location.set(r.spec);
        if r.password {
            if let Some(i) = pw_ref.get_untracked() {
                let _ = i.focus();
            }
        } else {
            connect();
        }
    };

    let open = Memo::new(move |_| {
        store.config.with(|c| c.roots.iter().filter(|r| r.path.starts_with("ssh://")).cloned().collect::<Vec<_>>())
    });

    view! {
        <section class="side-section ssh-panel" id="sec-ssh">
            <h3>"Remote (SSH)"</h3>
            <form class="ssh-form" on:submit=move |ev| {
                ev.prevent_default();
                connect();
            }>
                <label for="ssh-location">"Folder on another computer"</label>
                <input id="ssh-location" type="text" placeholder="user@host:/path/to/folder" autocomplete="off" spellcheck="false"
                    title="user@host:/path, ssh://user@host:port/path, or a host from ~/.ssh/config"
                    node_ref=loc_ref
                    prop:value=move || location.get()
                    on:input=move |ev| location.set(event_target_value(&ev))/>
                <label for="ssh-password">"Password"</label>
                <input id="ssh-password" type="password" placeholder="Empty to use your SSH key" autocomplete="off"
                    node_ref=pw_ref
                    prop:value=move || password.get()
                    on:input=move |ev| password.set(event_target_value(&ev))/>
                {move || error.get().map(|e| view! { <p class="ssh-error" role="alert">{e}</p> })}
                <button type="submit" class="btn small primary" disabled=move || busy.get()>
                    {move || if busy.get() { "Connecting\u{2026}" } else { "Connect" }}
                </button>
                <p class="ssh-hint">"Files stay on the other computer. The password is forgotten when NoteDeck quits."</p>
            </form>
            {move || {
                let list = open.get();
                (!list.is_empty()).then(|| view! {
                    <h4 class="ssh-sub">"Open"</h4>
                    <ul class="ssh-list" id="ssh-open">
                        {list.into_iter().map(|r| {
                            let id = r.id;
                            view! {
                                <li class="ssh-row">
                                    <button class="ssh-go" title=r.path.clone() on:click=move |_| {
                                        store.set_pane("files");
                                        store.reveal_in_tree(id, "");
                                        spawn(async move { store.open_entry(id, "", None).await });
                                    }>{icon_view("server", "")}<span>{r.name.clone()}</span></button>
                                    <button class="icon-btn small" title="Remove from NoteDeck" aria-label="Remove from NoteDeck"
                                        on:click=move |_| spawn(async move { store.remove_root(id).await })>{icon_view("x", "")}</button>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                })
            }}
            {move || {
                let list = store.ssh_recent.get();
                (!list.is_empty()).then(|| view! {
                    <h4 class="ssh-sub">"Recent"</h4>
                    <ul class="ssh-list" id="ssh-recent">
                        {list.into_iter().map(|r| {
                            let (spec, spec2) = (r.spec.clone(), r.spec.clone());
                            let title = if r.password { format!("Connect to {spec} (asks for the password)") } else { format!("Connect to {spec}") };
                            view! {
                                <li class="ssh-row">
                                    <button class="ssh-go" title=title on:click=move |_| go(r.clone())>
                                        {icon_view("clock", "")}<span>{spec}</span>
                                    </button>
                                    <button class="icon-btn small" title="Forget this destination" aria-label="Forget this destination"
                                        on:click=move |_| store.forget_ssh(&spec2)>{icon_view("x", "")}</button>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                })
            }}
        </section>
    }
}
