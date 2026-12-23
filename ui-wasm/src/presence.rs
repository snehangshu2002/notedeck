//! Who is active in a library (Overleaf style): avatars at the top right of the toolbar.
//!
//! For every SSH library this app joins the relay's presence room (room `""`, see
//! `src-tauri/src/collab.rs`) and announces itself every few seconds: name, colour, the file
//! open in that library and the cursor line. Clicking someone's avatar opens their file in the
//! editor at their cursor, where the live co-editing shows their cursor itself. With nobody
//! else around (or in a local library) nothing is shown.

use std::collections::{HashMap, HashSet};

use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::{CollabIdentity, CollabJoin};
use serde::{Deserialize, Serialize};
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::state::{use_store, Current, Store};
use crate::tauri::{invoke, invoke_unit, listen};
use crate::util::{sleep, toast};

/// Heartbeat period; peers not heard from for `EXPIRE_MS` are dropped.
const BEAT_MS: u64 = 8_000;
const EXPIRE_MS: f64 = 30_000.0;
pub const PRESENCE_ROOM: &str = "";

/// Same palette and hash as `editor/src/collab.js`, so avatar and cursor colours match.
const COLORS: &[&str] = &["#e5484d", "#f76b15", "#ffc53d", "#46a758", "#12a594", "#0090ff", "#3e63dd", "#8e4ec6", "#d6409f", "#ad7f58"];

pub fn color_for(id: &CollabIdentity) -> &'static str {
    let key = if id.email.is_empty() { &id.name } else { &id.email };
    let mut h: u32 = 2166136261;
    for c in key.encode_utf16() {
        h ^= c as u32;
        h = h.wrapping_mul(16777619);
    }
    COLORS[(h as usize) % COLORS.len()]
}

pub fn initials(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().collect();
    let first = parts.first().and_then(|p| p.chars().next()).unwrap_or('?');
    let last = if parts.len() > 1 { parts.last().and_then(|p| p.chars().next()) } else { None };
    format!("{first}{}", last.map(String::from).unwrap_or_default()).to_uppercase()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
struct Beat {
    name: String,
    email: String,
    path: Option<String>,
    line: Option<u32>,
}

/// Sent after saving a co-edited file, so the others don't take the save for an outside change.
#[derive(Deserialize)]
struct SavedMsg {
    saved: Saved,
}

#[derive(Deserialize)]
struct Saved {
    path: String,
    version: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Peer {
    beat: Beat,
    seen: f64,
}

thread_local! {
    /// (library, path) of the files other people have open.
    static OPEN_BY_OTHERS: std::cell::RefCell<Vec<(u32, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn others_have_open(root: u32, path: &str) -> bool {
    OPEN_BY_OTHERS.with_borrow(|l| l.iter().any(|(r, p)| *r == root && p == path))
}

fn now() -> f64 {
    js_sys::Date::now()
}

fn is_remote(store: Store, root: u32) -> bool {
    store.config.with_untracked(|c| c.roots.iter().any(|r| r.id == root && r.path.starts_with("ssh://")))
}

#[component]
pub fn Presence() -> impl IntoView {
    let store = use_store();
    let me = RwSignal::new(None::<CollabIdentity>);
    // (library, relay client id) -> peer
    let peers = RwSignal::new(HashMap::<(u32, u64), Peer>::new());
    let joined = StoredValue::new(HashSet::<u32>::new());
    let joining = StoredValue::new(HashSet::<u32>::new());
    // Last cursor reported by a collaborative editor: (library, path, line).
    let cursor = StoredValue::new(None::<(u32, String, u32)>);

    let beat_for = move |root: u32| -> Option<String> {
        let id = me.get_untracked()?;
        let (path, line) = match store.current.get_untracked() {
            Some(Current::Entry { root: r, path, is_dir: false, .. }) if r == root => {
                let line = cursor.with_value(|c| c.as_ref().filter(|(cr, cp, _)| *cr == root && *cp == path).map(|c| c.2));
                (Some(path), line)
            }
            _ => (None, None),
        };
        serde_json::to_string(&Beat { name: id.name, email: id.email, path, line }).ok()
    };

    let send_beat = move |root: u32| {
        let Some(data) = beat_for(root) else { return };
        spawn_local(async move {
            let _ = invoke_unit("collab_send", &json!({"root": root, "path": PRESENCE_ROOM, "data": data})).await;
        });
    };
    let send_all = move || {
        for r in joined.get_value() {
            send_beat(r);
        }
    };

    let join = move |root: u32| {
        if joined.with_value(|j| j.contains(&root)) || joining.with_value(|j| j.contains(&root)) {
            return;
        }
        joining.update_value(|j| {
            j.insert(root);
        });
        spawn_local(async move {
            let res = invoke::<_, CollabJoin>("collab_join", &json!({"root": root, "path": PRESENCE_ROOM})).await;
            joining.update_value(|j| {
                j.remove(&root);
            });
            if let Ok(j) = res {
                if me.get_untracked().is_none() {
                    me.set(Some(j.identity));
                }
                joined.update_value(|s| {
                    s.insert(root);
                });
                send_beat(root);
            }
        });
    };

    // Messages of the presence rooms.
    spawn_local(async move {
        let _ = listen("collab", move |p: JsValue| {
            let get = |k: &str| js_sys::Reflect::get(&p, &JsValue::from_str(k)).unwrap_or(JsValue::NULL);
            let Some(root) = get("root").as_f64().map(|v| v as u32) else { return };
            let t = get("t").as_string().unwrap_or_default();
            if t == "down" {
                joined.update_value(|j| {
                    j.remove(&root);
                });
                peers.update(|m| m.retain(|(r, _), _| *r != root));
                return;
            }
            if get("path").as_string().as_deref() != Some(PRESENCE_ROOM) {
                return;
            }
            let Some(from) = get("from").as_f64().map(|v| v as u64) else { return };
            match t.as_str() {
                "left" => peers.update(|m| {
                    m.remove(&(root, from));
                }),
                "msg" => {
                    if let Some(m) = get("data").as_string().and_then(|d| serde_json::from_str::<SavedMsg>(&d).ok()) {
                        crate::viewers::disk::note_peer_save(root, m.saved.path, m.saved.version);
                        return;
                    }
                    let Some(beat) = get("data").as_string().and_then(|d| serde_json::from_str::<Beat>(&d).ok()) else { return };
                    let new = !peers.with_untracked(|m| m.contains_key(&(root, from)));
                    peers.update(|m| {
                        m.insert((root, from), Peer { beat, seen: now() });
                    });
                    // Say hello back at once, so a newcomer sees us without waiting.
                    if new {
                        send_beat(root);
                    }
                }
                _ => {}
            }
        })
        .await;
    });

    // Cursor moves in collaborative editors (`nd-cursor` from the editor bundle).
    {
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            let d = js_sys::Reflect::get(&ev, &JsValue::from_str("detail")).unwrap_or(JsValue::NULL);
            let get = |k: &str| js_sys::Reflect::get(&d, &JsValue::from_str(k)).unwrap_or(JsValue::NULL);
            let (Some(root), Some(path), Some(line)) = (get("root").as_f64(), get("path").as_string(), get("line").as_f64()) else { return };
            let next = Some((root as u32, path, line as u32));
            if cursor.with_value(|c| *c != next) {
                cursor.set_value(next);
                send_beat(root as u32);
            }
        });
        if let Some(w) = web_sys::window() {
            let _ = w.add_event_listener_with_callback("nd-cursor", cb.as_ref().unchecked_ref());
        }
        cb.forget();
    }

    Effect::new(move |_| {
        let open = peers.with(|m| m.iter().filter_map(|((root, _), p)| Some((*root, p.beat.path.clone()?))).collect());
        OPEN_BY_OTHERS.set(open);
    });

    // Heartbeat: re-announce, rejoin dropped libraries, forget silent peers. It runs only
    // while there is an SSH library.
    let beating = StoredValue::new(false);
    let start_beating = move || {
        if beating.get_value() {
            return;
        }
        beating.set_value(true);
        spawn_local(async move {
            loop {
                sleep(BEAT_MS).await;
                let roots: Vec<u32> = store.config.with_untracked(|c| c.roots.iter().filter(|r| r.path.starts_with("ssh://")).map(|r| r.id).collect());
                if roots.is_empty() {
                    beating.set_value(false);
                    peers.update(|m| m.clear());
                    return;
                }
                for r in roots {
                    join(r);
                }
                send_all();
                let cutoff = now() - EXPIRE_MS;
                if peers.with_untracked(|m| m.values().any(|p| p.seen < cutoff)) {
                    peers.update(|m| m.retain(|_, p| p.seen >= cutoff));
                }
            }
        });
    };

    // Join SSH libraries as they appear; tell the others when the open file changes.
    Effect::new(move |_| {
        let roots: Vec<u32> = store.config.with(|c| c.roots.iter().filter(|r| r.path.starts_with("ssh://")).map(|r| r.id).collect());
        if !roots.is_empty() {
            start_beating();
        }
        for r in roots {
            join(r);
        }
    });
    Effect::new(move |_| {
        store.current.track();
        send_all();
    });

    let open_peer = move |root: u32, beat: Beat| {
        let Some(path) = beat.path.clone() else {
            toast(format!("{} is browsing the library", beat.name), "info");
            return;
        };
        spawn_local(async move {
            let cur = store.current.get_untracked();
            let same = matches!(&cur, Some(Current::Entry { root: r, path: p, .. }) if *r == root && *p == path);
            if !same || !store.edit.get_untracked() {
                store.reveal_in_tree(root, &path);
                store.open_entry(root, &path, Some(true)).await;
            }
            let Some(line) = beat.line else { return };
            // Jump once the editor is up, and again after the shared text has synced.
            for wait in [0u64, 900] {
                sleep(wait).await;
                for _ in 0..60 {
                    if let Some(f) = store.viewer.get_value().and_then(|a| a.goto_line) {
                        f(line);
                        break;
                    }
                    sleep(50).await;
                }
            }
        });
    };

    let current_root = Memo::new(move |_| match store.current.get() {
        Some(Current::Entry { root, .. }) => Some(root),
        _ => None,
    });

    view! {
        <div class="presence" title="Who is here">
            {move || {
                let Some(root) = current_root.get() else { return ().into_any() };
                if !is_remote(store, root) {
                    return ().into_any();
                }
                let mut list: Vec<Peer> = peers.with(|m| m.iter().filter(|((r, _), _)| *r == root).map(|(_, p)| p.clone()).collect());
                list.sort_by(|a, b| a.beat.name.cmp(&b.beat.name));
                list.into_iter().map(|p| {
                    let id = CollabIdentity { name: p.beat.name.clone(), email: p.beat.email.clone() };
                    let color = color_for(&id);
                    let where_ = p.beat.path.clone().map(|f| format!(" \u{2014} {f}{}", p.beat.line.map(|l| format!(":{l}")).unwrap_or_default())).unwrap_or_else(|| " \u{2014} browsing".into());
                    let title = format!("{}{}{}\nClick to go to their cursor", p.beat.name, if p.beat.email.is_empty() { String::new() } else { format!(" <{}>", p.beat.email) }, where_);
                    let beat = p.beat.clone();
                    view! {
                        <button class="avatar peer" style=format!("background:{color}") title=title on:click=move |_| open_peer(root, beat.clone())>
                            {initials(&p.beat.name)}
                        </button>
                    }
                }).collect_view().into_any()
            }}
            // Yourself only next to others: alone, an avatar says nothing.
            {move || me.get().filter(|_| {
                let root = current_root.get();
                peers.with(|m| m.keys().any(|(r, _)| Some(*r) == root)) && root.is_some_and(|r| is_remote(store, r))
            }).map(|id| {
                let color = color_for(&id);
                let title = format!("You: {}{}", id.name, if id.email.is_empty() { String::new() } else { format!(" <{}>", id.email) });
                view! { <span class="avatar me" style=format!("background:{color}") title=title>{initials(&id.name)}</span> }
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_and_colors() {
        assert_eq!(initials("Ada Lovelace"), "AL");
        assert_eq!(initials("ada"), "A");
        assert_eq!(initials(""), "?");
        let a = CollabIdentity { name: "A".into(), email: "a@x.org".into() };
        assert_eq!(color_for(&a), color_for(&a.clone()));
    }
}
