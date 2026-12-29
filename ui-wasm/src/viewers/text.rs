//! Text and code viewer/editor (viewers.js `textView`). OWNER: text-viewers agent.
//!
//! View mode: syntect-highlighted code (`highlight_code`) for code files, a plain `<pre>`
//! otherwise, with DOM find. Edit mode: a full-size textarea.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use notedeck_types::WordStats;
use serde::Serialize;
use wasm_bindgen::JsCast;
use web_sys::Element;

use super::common::{show_load_error, show_message, DomFinder};
use super::editor_bridge::{EditorCallbacks, ensure_editor_loaded, EditorConfig, EditorHandle};
use super::disk::{Disk, DiskApi};
use super::text_util::{read_text, typing_delay, word_stats, Local, NOT_UTF8};
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::invoke;
use crate::util::{base_name, ext_of};

const CODE_EXTS: &[&str] = &[
    "rs", "py", "js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "json", "jsonc", "toml", "yaml", "yml", "xml",
    "sql", "sh", "bash", "zsh", "fish", "ps1", "bat", "cmd", "c", "h", "cpp", "cc", "cxx", "hpp", "cs", "go", "java",
    "kt", "kts", "swift", "rb", "php", "lua", "r", "scala", "zig", "nim", "ex", "exs", "erl", "hs", "ml", "clj", "dart",
    "vue", "svelte", "css", "scss", "sass", "less", "html", "htm", "svg", "ini", "cfg", "conf", "env", "cmake",
    "graphql", "proto", "diff", "patch", "tex", "vim", "awk", "sed",
];
const CODE_NAMES: &[&str] =
    &["makefile", "dockerfile", "cmakelists.txt", "cargo.lock", "gemfile", "rakefile", ".gitignore", ".env", ".editorconfig"];

fn is_code_file(path: &str) -> bool {
    CODE_EXTS.contains(&ext_of(path).as_str()) || CODE_NAMES.contains(&base_name(path).to_lowercase().as_str())
}

#[derive(Serialize)]
struct HlArgs<'a> {
    path: &'a str,
    text: &'a str,
    theme: &'a str,
}

async fn highlight(path: &str, text: &str, theme: &str) -> Result<String, String> {
    invoke("highlight_code", &HlArgs { path, text, theme }).await
}

/// Latest word stats from `word_stats`, reported through `on_stats` (viewers.js `refreshStats`).
#[derive(Clone)]
struct StatsRefresher {
    ctx: ViewerCtx,
    seq: Rc<Cell<u64>>,
    destroyed: Rc<Cell<bool>>,
}

impl StatsRefresher {
    fn refresh(&self, text: String) {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let me = self.clone();
        spawn_local(async move {
            if let Ok(s) = word_stats(&text, false).await {
                if seq == me.seq.get() && !me.destroyed.get() {
                    let s: WordStats = s;
                    (me.ctx.on_stats)(s);
                }
            }
        });
    }
}

/// Code files above this are shown as plain text while they are coloured.
const PLAIN_FIRST: usize = 100_000;

/// `scrolls_as_code`: in the box that highlighted code scrolls in, so the place survives.
fn show_plain(el: &Element, text: &str, scrolls_as_code: bool) {
    el.set_inner_html(if scrolls_as_code { r#"<div class="code-view"></div>"# } else { "" });
    let into = el.query_selector(".code-view").ok().flatten().unwrap_or_else(|| el.clone());
    let doc = web_sys::window().and_then(|w| w.document()).expect("document");
    if let Ok(pre) = doc.create_element("pre") {
        pre.set_class_name("text-view");
        pre.set_text_content(Some(text));
        let _ = into.append_child(&pre);
    }
}

#[component]
pub fn TextView(ctx: ViewerCtx) -> impl IntoView {
    if ctx.edit {
        view! { <TextEditor ctx=ctx/> }.into_any()
    } else {
        view! { <TextReader ctx=ctx/> }.into_any()
    }
}

#[component]
fn TextReader(ctx: ViewerCtx) -> impl IntoView {
    let host = NodeRef::<html::Div>::new();
    let destroyed = Rc::new(Cell::new(false));
    let path = Rc::new(RefCell::new(ctx.path.clone()));
    let text = Rc::new(RefCell::new(String::new()));
    let loaded = Rc::new(Cell::new(false));
    let last_theme = Rc::new(RefCell::new(ctx.theme.get_untracked()));
    let finder_slot: Rc<RefCell<Option<DomFinder>>> = Rc::new(RefCell::new(None));
    let render_seq = Rc::new(Cell::new(0u64));
    let store = crate::state::use_store();

    // viewers.js `renderView`: highlighted code, else plain text. Failures fall back to plain.
    let render = {
        let (path, text, destroyed, render_seq) = (path.clone(), text.clone(), destroyed.clone(), render_seq.clone());
        let theme_sig = ctx.theme;
        let finder = finder_slot.clone();
        Rc::new(move |el: Element| {
            let (path, text, destroyed, render_seq) = (path.clone(), text.clone(), destroyed.clone(), render_seq.clone());
            let finder = finder.clone();
            let seq = render_seq.get() + 1;
            render_seq.set(seq);
            spawn_local(async move {
                let p = path.borrow().clone();
                let t = text.borrow().clone();
                if t.is_empty() {
                    let how = store.key_of_untracked("view-edit").map_or("Use the Edit button".to_string(), |k| format!("Press {k}"));
                    show_message(&el, "text", "This file is empty", &format!("{how} to write in it."));
                    return;
                }
                if is_code_file(&p) {
                    let theme = theme_sig.get_untracked();
                    let how = format!("{p}\n{theme}");
                    let kept = super::recent::code(&how, &t);
                    // Colouring a large file takes a while: its text is there meanwhile.
                    let early = kept.is_none() && t.len() > PLAIN_FIRST && !destroyed.get();
                    if early {
                        show_plain(&el, &t, true);
                    }
                    let html = match kept {
                        Some(html) => Ok(html),
                        None => highlight(&p, &t, &theme).await.inspect(|html| super::recent::keep_code(&how, &t, html)),
                    };
                    if let Ok(html) = html {
                        if destroyed.get() || seq != render_seq.get() {
                            return;
                        }
                        if !html.is_empty() {
                            // Stay where the user has scrolled to meanwhile.
                            let at = early.then(|| el.query_selector(".code-view").ok().flatten()).flatten().map(|v| (v.scroll_top(), v.scroll_left()));
                            if early {
                                if let Some(f) = finder.borrow().as_ref() {
                                    f.clear();
                                }
                            }
                            el.set_inner_html(&format!(r#"<div class="code-view">{html}</div>"#));
                            if let (Some((top, left)), Ok(Some(v))) = (at, el.query_selector(".code-view")) {
                                v.set_scroll_top(top);
                                v.set_scroll_left(left);
                            }
                            return;
                        }
                    }
                    if early {
                        return; // the plain text stays
                    }
                }
                if destroyed.get() || seq != render_seq.get() {
                    return;
                }
                show_plain(&el, &t, false);
            });
        })
    };

    // Theme change: re-highlight.
    {
        let (render, finder_slot, last_theme, loaded) = (render.clone(), finder_slot.clone(), last_theme.clone(), loaded.clone());
        Effect::new(move |_| {
            let t = ctx.theme.get();
            if *last_theme.borrow() == t {
                return;
            }
            *last_theme.borrow_mut() = t;
            if !loaded.get() {
                return;
            }
            if let Some(f) = finder_slot.borrow().as_ref() {
                f.clear();
            }
            if let Some(el) = host.get_untracked() {
                render(el.unchecked_into());
            }
        });
    }

    {
        let (destroyed, path, text, loaded, finder_slot, render, ctx) = (
            destroyed.clone(),
            path.clone(),
            text.clone(),
            loaded.clone(),
            finder_slot.clone(),
            render.clone(),
            ctx.clone(),
        );
        host.on_load(move |el| {
            let el: Element = el.unchecked_into();
            spawn_local(async move {
                let p = path.borrow().clone();
                let t = match read_text(ctx.root, &p).await {
                    Ok(t) => t,
                    Err(e) => {
                        show_load_error(&el, &e);
                        return;
                    }
                };
                if destroyed.get() {
                    return;
                }
                *text.borrow_mut() = t.clone();
                loaded.set(true);
                StatsRefresher { ctx: ctx.clone(), seq: Rc::new(Cell::new(0)), destroyed: destroyed.clone() }.refresh(t);
                render(el.clone());

                let host_el = el.clone();
                let finder = DomFinder::new(move || Some(host_el.clone()));
                *finder_slot.borrow_mut() = Some(finder.clone());

                let (f1, ctx1) = (finder.clone(), ctx.clone());
                let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |q, fwd, again| {
                    let c = f1.find(&q, fwd, again);
                    (ctx1.on_find_count)(c);
                    Box::pin(async move { c })
                });
                let (f2, ctx2) = (finder.clone(), ctx.clone());
                let clear: Rc<dyn Fn()> = Rc::new(move || {
                    let c = f2.clear();
                    (ctx2.on_find_count)(c);
                });
                let (path3, render3, el3, finder3) = (path.clone(), render.clone(), el.clone(), finder.clone());
                let set_path: Rc<dyn Fn(String)> = Rc::new(move |np| {
                    let was_code = is_code_file(&path3.borrow());
                    *path3.borrow_mut() = np.clone();
                    if was_code != is_code_file(&np) || is_code_file(&np) {
                        finder3.clear();
                        render3(el3.clone());
                    }
                });
                (ctx.register)(ViewerApi {
                    can_edit: true,
                    find: Some(find),
                    clear_find: Some(clear),
                    focus_find: None,
                    save: None,
                    jump_to_heading: None,
                    set_path: Some(set_path),
                    goto_line: None,
                    disk: None,
                });
            });
        });
    }

    {
        let cleanup = Local::new(destroyed);
        on_cleanup(move || cleanup.take().set(true));
    }

    view! { <div class="text-view-host" node_ref=host></div> }
}

/// `DiskApi` of a CodeMirror editor whose saved text is kept in `original`.
pub fn editor_disk_api(ctx: &ViewerCtx, disk: Rc<Disk>, path: Rc<RefCell<String>>, original: Rc<RefCell<String>>, ed: EditorHandle) -> DiskApi {
    let on_dirty = ctx.on_dirty.clone();
    let ed_get = ed.clone();
    let now = path.clone();
    crate::daily::editor_mounted(ctx.root, Rc::new(move || now.borrow().clone()), disk.clone(), ed.clone());
    let absorb = crate::daily::absorber(ctx, disk.clone(), path.clone(), original.clone(), ed.clone());
    let mut api = DiskApi::text(
        ctx.root,
        disk,
        Rc::new(move || path.borrow().clone()),
        Rc::new(move || ed_get.get_value()),
        Rc::new(move |text| {
            // The editor counts in \n.
            let text = text.replace("\r\n", "\n");
            *original.borrow_mut() = text.clone();
            ed.set_value(&text, true);
            on_dirty(false);
        }),
    );
    api.absorb = Some(absorb);
    api
}

#[component]
fn TextEditor(ctx: ViewerCtx) -> impl IntoView {
    let host_ref = NodeRef::<html::Div>::new();
    let destroyed = Rc::new(Cell::new(false));
    let path = Rc::new(RefCell::new(ctx.path.clone()));
    let original = Rc::new(RefCell::new(String::new()));
    let disk = Disk::new(ctx.root, String::new(), ctx.remote);
    let editor_slot: Rc<RefCell<Option<EditorHandle>>> = Rc::new(RefCell::new(None));
    let stats_debounce = Rc::new(crate::util::Timer::default());
    let refresher = StatsRefresher { ctx: ctx.clone(), seq: Rc::new(Cell::new(0)), destroyed: destroyed.clone() };

    {
        let editor_slot = editor_slot.clone();
        Effect::new(move |_| {
            let theme = ctx.theme.get();
            if let Some(ed) = editor_slot.borrow().as_ref() {
                ed.set_theme(&theme);
            }
        });
    }

    {
        let (destroyed, path, original, editor_slot, ctx, refresher, stats_debounce) = (
            destroyed.clone(),
            path.clone(),
            original.clone(),
            editor_slot.clone(),
            ctx.clone(),
            refresher.clone(),
            stats_debounce.clone(),
        );
        host_ref.on_load(move |el| {
            let el: Element = el.unchecked_into();
            // Fetched while the file is read; awaited below.
            spawn_local(async move {
                let _ = ensure_editor_loaded(false).await;
            });
            spawn_local(async move {
                let p = path.borrow().clone();
                let t = match disk.read_text(&p).await {
                    Ok(t) => t,
                    Err(e) => {
                        show_load_error(&el, &e);
                        return;
                    }
                };
                if let Err(e) = ensure_editor_loaded(false).await {
                    (ctx.set_status)(format!("Editor failed to load: {e}"));
                    return;
                }
                if destroyed.get() {
                    return;
                }
                *original.borrow_mut() = t.clone();
                refresher.refresh(t.clone());

                let ext = ext_of(&p);
                let lang = if ext.is_empty() { base_name(&p).to_lowercase() } else { ext };
                let cfg = EditorConfig {
                    value: t,
                    mode: "code".into(),
                    lang: Some(lang),
                    line_numbers: true,
                    wrap: false,
                    read_only: !disk.editable(),
                    theme: ctx.theme.get_untracked(),
                    page: false,
                    collab: (ctx.remote && disk.editable()).then(|| (ctx.root, p.clone())),
                    ..Default::default()
                };

                if !disk.editable() {
                    (ctx.set_status)(NOT_UTF8.into());
                }

                let (orig_c, ctx_c, ref_c, sdb_c) = (
                    original.clone(),
                    ctx.clone(),
                    refresher.clone(),
                    stats_debounce.clone(),
                );
                let do_save = {
                    let (orig_s, path_s, ctx_s, slot_s, disk_s) =
                        (original.clone(), path.clone(), ctx.clone(), editor_slot.clone(), disk.clone());
                    Rc::new(move || -> LocalFuture<Result<bool, String>> {
                        let (orig, path, ctx, slot) = (orig_s.clone(), path_s.clone(), ctx_s.clone(), slot_s.clone());
                        let disk = disk_s.clone();
                        Box::pin(async move {
                            if !disk.editable() {
                                return Ok(false);
                            }
                            let _turn = disk.turn().await;
                            let Some(ed) = slot.borrow().clone() else { return Ok(false) };
                            let content = ed.get_value();
                            let p = path.borrow().clone();
                            disk.write_text(&p, &content).await?;
                            *orig.borrow_mut() = content;
                            (ctx.on_dirty)(ed.get_value() != *orig.borrow());
                            Ok(true)
                        })
                    })
                };
                let cbs = EditorCallbacks {
                    on_change: Some(Rc::new(move |value: String| {
                        let dirty = value != *orig_c.borrow();
                        (ctx_c.on_dirty)(dirty);
                        let r = ref_c.clone();
                        let wait = typing_delay(value.len(), 180);
                        sdb_c.set(wait, move || r.refresh(value));
                    })),
                    ..Default::default()
                };

                let ed = match EditorHandle::mount(&el, cfg, cbs) {
                    Ok(ed) => ed,
                    Err(e) => {
                        (ctx.set_status)(format!("Editor failed to load: {e}"));
                        return;
                    }
                };
                *editor_slot.borrow_mut() = Some(ed.clone());
                ctx.track_editor(&ed);

                let ed_focus = ed.clone();
                let d_focus = destroyed.clone();
                crate::util::timeout(0, move || {
                    if !d_focus.get() {
                        ed_focus.focus();
                    }
                });

                let ed_find = ed.clone();
                let find: Rc<dyn Fn(String, bool, bool) -> LocalFuture<FindCount>> = Rc::new(move |_q, _fwd, _again| {
                    ed_find.open_search();
                    Box::pin(async move { FindCount::default() })
                });
                let clear: Rc<dyn Fn()> = Rc::new(|| {});
                let path4 = path.clone();
                let set_path: Rc<dyn Fn(String)> = Rc::new(move |np| *path4.borrow_mut() = np);
                let ed_goto = ed.clone();
                let goto_line: Rc<dyn Fn(u32)> = Rc::new(move |line| ed_goto.reveal_line(line));
                (ctx.register)(ViewerApi {
                    can_edit: true,
                    find: Some(find),
                    clear_find: Some(clear),
                    focus_find: None,
                    save: Some(do_save),
                    jump_to_heading: None,
                    set_path: Some(set_path),
                    goto_line: Some(goto_line),
                    disk: Some(editor_disk_api(&ctx, disk, path, original, ed)),
                });
            });
        });
    }

    {
        let cleanup = Local::new((destroyed, stats_debounce, editor_slot));
        on_cleanup(move || {
            let (d, sdb, slot) = cleanup.take();
            d.set(true);
            sdb.clear();
            let ed = slot.borrow_mut().take();
            if let Some(ed) = ed {
                ed.destroy();
            }
        });
    }

    view! { <div class="editor full nd-cm-host" node_ref=host_ref></div> }
}
