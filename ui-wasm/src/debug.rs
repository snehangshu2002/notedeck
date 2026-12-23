//! Debug-only `window.__ndw`, the Leptos counterpart of the JS UI's `window.__nd`, so the
//! `NOTEDECK_EVAL_FILE` probes can drive the app. Keep these entry points working (agents'
//! probes rely on them); add more as needed:
//! - `openEntry(root, path)`  open a file or folder -> Promise
//! - `setEdit(bool)`          switch view/edit mode for the open file -> Promise
//! - `find(q, forward, again)` -> Promise<{current,total}> through the viewer's API
//! - `clearFind()`, `save()` -> Promise<"ok"|error>   (`save` calls the viewer's save directly)
//! - `jump(index)`            outline heading jump through the viewer's API
//! - `openSearch()`, `closeSearch()`, `revealInTree(root, path)`, `toggleNotes(on)`,
//!   `openTag(tag)`, `closeTab(i)`, `back()`, `forward()`, `home()`
//! - `openSettings()`, `openUpdateSettings()`, `openGoogleSettings()`, `openTasks()`, `openCalendar()`, `googleQuestions()`
//! - `openHistory(root, path, note)`  the version history of a file or its companion note
//! - `state()`                -> JSON string of the main store values

use leptos::prelude::*;
use wasm_bindgen::prelude::*;

use crate::state::{Current, Store};

/// Route panics, window errors and unhandled rejections to the app's stdout (`debug_log`).
pub fn install_error_hooks() {
    fn log(msg: String) {
        wasm_bindgen_futures::spawn_local(async move {
            let _ = crate::tauri::invoke_unit("debug_log", &serde_json::json!({ "msg": msg })).await;
        });
    }
    std::panic::set_hook(Box::new(|info| {
        console_error_panic_hook::hook(info);
        log(format!("PANIC {info}"));
    }));
    let Some(win) = web_sys::window() else { return };
    let on_err = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
        let msg = js_sys::Reflect::get(&e, &"message".into()).ok().and_then(|v| v.as_string()).unwrap_or_default();
        log(format!("ERROR {msg}"));
    });
    let _ = win.add_event_listener_with_callback("error", on_err.as_ref().unchecked_ref());
    on_err.forget();
    let on_rej = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
        let r = js_sys::Reflect::get(&e, &"reason".into()).map(|v| format!("{v:?}")).unwrap_or_default();
        log(format!("REJECTION {r}"));
    });
    let _ = win.add_event_listener_with_callback("unhandledrejection", on_rej.as_ref().unchecked_ref());
    on_rej.forget();
    log("ui-ready (leptos)".into());
}

fn set(obj: &js_sys::Object, name: &str, f: &Closure<dyn Fn()>) {
    let _ = js_sys::Reflect::set(obj, &name.into(), f.as_ref());
}

macro_rules! export {
    ($obj:expr, $name:expr, $ty:ty, $f:expr) => {{
        let c = Closure::<$ty>::new($f);
        let _ = js_sys::Reflect::set($obj, &$name.into(), c.as_ref());
        c.forget();
    }};
}

fn promise(fut: impl std::future::Future<Output = JsValue> + 'static) -> js_sys::Promise {
    wasm_bindgen_futures::future_to_promise(async move { Ok(fut.await) })
}

pub fn install(store: Store) {
    let Some(win) = web_sys::window() else { return };
    let obj = js_sys::Object::new();
    let _ = set; // helper kept for ad-hoc probes

    export!(&obj, "openEntry", dyn Fn(u32, String) -> js_sys::Promise, move |root: u32, path: String| {
        promise(async move {
            store.reveal_in_tree(root, &path);
            store.open_entry(root, &path, None).await;
            JsValue::UNDEFINED
        })
    });

    export!(&obj, "openHistory", dyn Fn(u32, String, bool), move |root: u32, path: String, note: bool| {
        store.show_versions(root, path, note)
    });

    export!(&obj, "state", dyn Fn() -> JsValue, move || {
        let cur = store.current.get_untracked();
        let s = serde_json::json!({
            "roots": store.config.with_untracked(|c| c.roots.len()),
            "trees": store.trees.with_untracked(|t| t.len()),
            "current": format!("{:?}", cur),
            "main": format!("{:?}", store.main.get_untracked()),
            "status": store.status.get_untracked(),
            "dirty": store.dirty.get_untracked(),
            "edit": store.edit.get_untracked(),
            "tabs": store.tabs.with_untracked(|t| t.iter().map(|x| format!("{}:{}", x.root, x.path)).collect::<Vec<_>>()),
            "history": store.hist_idx.get_untracked(),
            "historyLen": store.history.with_untracked(|h| h.len()),
            "theme": store.theme.get_untracked(),
            "configTheme": store.config.with_untracked(|c| c.theme.clone()),
            "notesOpen": store.notes_open.get_untracked(),
            "notesStatus": store.notes_status.get_untracked(),
            "notesBody": store.notes_body.get_untracked(),
            "findOpen": store.find_open.get_untracked(),
            "findCount": store.find_count.get_untracked().map(|c| format!("{}/{}", c.current, c.total)),
            "outlineOpen": store.outline_open.get_untracked(),
            "outlineItems": store.outline_items.with_untracked(|o| o.len()),
            "words": store.words.get_untracked().map(|w| w.words),
            "searchOpen": store.search_open.get_untracked(),
            "searchResults": store.search_results.with_untracked(|r| r.iter().map(|x| format!("{}:{}", x.section, x.path)).collect::<Vec<_>>()),
            "hasViewer": store.viewer.get_value().is_some(),
            "meta": format!("{:?}", store.meta.get_untracked()),
            "overview": format!("{:?}", store.overview.with_untracked(|o| (o.favorites.len(), o.recent.len(), o.tags.len()))),
        });
        JsValue::from_str(&s.to_string())
    });

    export!(&obj, "setEdit", dyn Fn(bool) -> js_sys::Promise, move |on: bool| {
        promise(async move {
            store.set_edit(on).await;
            JsValue::UNDEFINED
        })
    });

    export!(&obj, "find", dyn Fn(String, bool, bool) -> js_sys::Promise, move |q: String, fwd: bool, again: bool| {
        let api = store.viewer.get_value();
        wasm_bindgen_futures::future_to_promise(async move {
            let Some(f) = api.and_then(|a| a.find) else { return Ok(JsValue::NULL) };
            let c = f(q, fwd, again).await;
            Ok(JsValue::from_str(&format!("{{\"current\":{},\"total\":{}}}", c.current, c.total)))
        })
    });

    export!(&obj, "clearFind", dyn Fn(), move || {
        if let Some(f) = store.viewer.get_value().and_then(|a| a.clear_find) {
            f();
        }
    });

    export!(&obj, "save", dyn Fn() -> js_sys::Promise, move || {
        let api = store.viewer.get_value();
        wasm_bindgen_futures::future_to_promise(async move {
            let Some(f) = api.and_then(|a| a.save) else { return Ok(JsValue::from_str("no-save")) };
            match f().await {
                Ok(_) => Ok(JsValue::from_str("ok")),
                Err(e) => Ok(JsValue::from_str(&e)),
            }
        })
    });

    export!(&obj, "jump", dyn Fn(usize), move |i: usize| {
        if let Some(f) = store.viewer.get_value().and_then(|a| a.jump_to_heading) {
            f(i);
        }
    });

    export!(&obj, "openSearch", dyn Fn(), move || store.open_search());
    export!(&obj, "closeSearch", dyn Fn(), move || store.close_search());
    export!(&obj, "revealInTree", dyn Fn(u32, String), move |root: u32, path: String| store.reveal_in_tree(root, &path));
    export!(&obj, "toggleNotes", dyn Fn(bool), move |on: bool| store.toggle_notes(Some(on)));
    export!(&obj, "openFind", dyn Fn() -> bool, move || store.open_find());
    export!(&obj, "closeFind", dyn Fn(), move || store.close_find(false));
    export!(&obj, "toggleOutline", dyn Fn(), move || store.toggle_outline());
    export!(&obj, "openTag", dyn Fn(String) -> js_sys::Promise, move |t: String| promise(async move {
        store.open_tag(&t).await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "closeTab", dyn Fn(usize) -> js_sys::Promise, move |i: usize| promise(async move {
        store.close_tab(i).await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "back", dyn Fn() -> js_sys::Promise, move || promise(async move {
        store.nav_history(-1).await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "forward", dyn Fn() -> js_sys::Promise, move || promise(async move {
        store.nav_history(1).await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "home", dyn Fn(), move || store.show_home());
    export!(&obj, "refresh", dyn Fn() -> js_sys::Promise, move || promise(async move {
        store.refresh_all().await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "applyTheme", dyn Fn(String) -> js_sys::Promise, move |t: String| promise(async move {
        store.select_theme(&t).await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "openSettings", dyn Fn(), move || {
        wasm_bindgen_futures::spawn_local(async move { store.open_settings().await });
    });
    export!(&obj, "openUpdateSettings", dyn Fn(), move || store.open_settings_at("updates"));
    export!(&obj, "openGoogleSettings", dyn Fn(), move || store.open_settings_at("google"));
    export!(&obj, "openTasks", dyn Fn() -> js_sys::Promise, move || promise(async move {
        store.open_tasks().await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "openCalendar", dyn Fn() -> js_sys::Promise, move || promise(async move {
        store.open_calendar().await;
        JsValue::UNDEFINED
    }));
    export!(&obj, "googleQuestions", dyn Fn(), move || {
        wasm_bindgen_futures::spawn_local(crate::google_tasks::answer_questions());
    });
    export!(&obj, "isEntry", dyn Fn() -> bool, move || matches!(store.current.get_untracked(), Some(Current::Entry { .. })));

    // Probe helpers: a fake viewer API (find / save / jump) so shell wiring can be tested while
    // the real viewers are still stubs.
    let saves = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let saves2 = saves.clone();
    export!(&obj, "fakeViewer", dyn Fn(), move || {
        use crate::viewers::{FindCount, ViewerApi};
        let saves = saves2.clone();
        let api = ViewerApi {
            can_edit: true,
            find: Some(std::rc::Rc::new(|q: String, _f: bool, _a: bool| {
                Box::pin(async move { FindCount { current: 1, total: q.len() } }) as crate::viewers::LocalFuture<FindCount>
            })),
            clear_find: Some(std::rc::Rc::new(|| {})),
            save: Some(std::rc::Rc::new(move || {
                saves.set(saves.get() + 1);
                Box::pin(async move {
                    store.set_dirty(false);
                    Ok(true)
                }) as crate::viewers::LocalFuture<Result<bool, String>>
            })),
            jump_to_heading: Some(std::rc::Rc::new(move |i| store.status.set(format!("jumped {i}")))),
            ..Default::default()
        };
        store.viewer.set_value(Some(api));
        store.outline_items.set(vec![
            notedeck_types::HeadingItem { level: 1, text: "One".into(), slug: "one".into(), line: 0, index: 0 },
            notedeck_types::HeadingItem { level: 2, text: "Two".into(), slug: "two".into(), line: 3, index: 1 },
        ]);
    });
    export!(&obj, "fakeDirty", dyn Fn(), move || store.set_dirty(true));
    export!(&obj, "saveCount", dyn Fn() -> u32, move || saves.get());

    let _ = js_sys::Reflect::set(&win, &"__ndw".into(), &obj);
}
