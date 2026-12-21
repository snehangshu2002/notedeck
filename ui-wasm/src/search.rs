//! Search palette & Command Palette (`Ctrl+K` / `Ctrl+P`): unified Rust `search` command,
//! facet filter chips, `>` command mode, and recent files when the query is empty.

use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::state::{use_store, Current, MainView, SearchRow, Store};
use notedeck_types::{MatchLocation, SearchResult};
use crate::tauri::invoke;
use crate::util::{by_id, icon_view, kind_icon_static, parent_path, query, sleep, spawn, storage_set, timeout, toast, toast_err};

const SEARCH_CHIPS: &[&str] = &["ext:pdf", "ext:md", "ext:tex", "ext:xlsx", "in:note", "tag:"];

struct CmdDef {
    id: &'static str,
    label: &'static str,
    icon: &'static str,
    shortcut: &'static str,
}

const COMMANDS: &[CmdDef] = &[
    CmdDef { id: "new-note", label: "New Note", icon: "plus", shortcut: "Ctrl+N" },
    CmdDef { id: "open-ssh", label: "Open Folder over SSH", icon: "server", shortcut: "" },
    CmdDef { id: "toggle-theme", label: "Toggle Theme", icon: "eye", shortcut: "" },
    CmdDef { id: "toggle-paper-dim", label: "Toggle Night Paper", icon: "file", shortcut: "" },
    CmdDef { id: "open-graph", label: "Open Knowledge Graph", icon: "link", shortcut: "" },
    CmdDef { id: "open-folder-table", label: "Open Folder as Table", icon: "sheet", shortcut: "" },
    CmdDef { id: "open-folder-kanban", label: "Open Folder as Kanban", icon: "split", shortcut: "" },
    CmdDef { id: "toggle-sidebar", label: "Toggle Sidebar", icon: "panelLeft", shortcut: "Ctrl+\\" },
    CmdDef { id: "reindex", label: "Reindex Library", icon: "refresh", shortcut: "" },
];

fn has_chip_token(q: &str, token: &str) -> bool {
    let tok = token.to_ascii_lowercase();
    q.split_whitespace().any(|t| {
        let tl = t.to_ascii_lowercase();
        if tok == "tag:" {
            tl.starts_with("tag:")
        } else {
            tl == tok
        }
    })
}

fn toggle_chip_token(q: &str, token: &str) -> String {
    let tok = token.to_ascii_lowercase();
    let mut parts: Vec<&str> = q.split_whitespace().collect();
    let pos = parts.iter().position(|t| {
        let tl = t.to_ascii_lowercase();
        if tok == "tag:" {
            tl.starts_with("tag:")
        } else {
            tl == tok
        }
    });
    if let Some(p) = pos {
        parts.remove(p);
    } else {
        parts.push(token);
    }
    let out = parts.join(" ");
    if out.is_empty() {
        out
    } else if token == "tag:" && pos.is_none() {
        out
    } else {
        format!("{out} ")
    }
}

fn current_folder(store: Store) -> Option<(u32, String)> {
    match store.current.get_untracked() {
        Some(Current::Entry { root, path, is_dir: true, .. }) => Some((root, path)),
        Some(Current::Entry { root, path, is_dir: false, .. }) => Some((root, parent_path(&path).to_string())),
        _ => store.config.with_untracked(|c| c.roots.first().map(|r| (r.id, String::new()))),
    }
}

fn run_command(store: Store, id: &str) {
    match id {
        "new-note" => {
            if let Some((root, dir)) = current_folder(store) {
                spawn(async move { store.new_note(root, &dir).await });
            } else {
                spawn(async move { store.add_root().await });
            }
        }
        "open-ssh" => store.show_ssh_panel(),
        "toggle-theme" => {
            let next = if store.theme.get_untracked() == "dark" { "light" } else { "dark" };
            store.config.update(|c| c.theme = next.to_string());
            store.apply_theme();
            spawn(async move {
                let _ = crate::tauri::invoke_unit("set_settings", &json!({"theme": next})).await;
            });
        }
        "toggle-paper-dim" => {
            let on = store.toggle_paper_dim();
            toast(if on { "Night Paper enabled" } else { "Night Paper disabled" }, "info");
        }
        "open-graph" => {
            store.viewer_class.set("viewer kind-graph".into());
            store.main.set(MainView::Graph);
        }
        "open-folder-table" => {
            storage_set("ndFolderMode", "table");
            if let Some((root, dir)) = current_folder(store) {
                store.reveal_in_tree(root, &dir);
                spawn(async move { store.open_entry(root, &dir, None).await });
            }
        }
        "open-folder-kanban" => {
            storage_set("ndFolderMode", "kanban");
            if let Some((root, dir)) = current_folder(store) {
                store.reveal_in_tree(root, &dir);
                spawn(async move { store.open_entry(root, &dir, None).await });
            }
        }
        "toggle-sidebar" => store.toggle_sidebar(),
        "reindex" => {
            let root = current_folder(store).map(|(r, _)| r);
            if let Some(r) = root {
                spawn(async move {
                    if let Err(e) = crate::tauri::invoke_unit("reindex", &json!({"root": r})).await {
                        toast_err(e);
                    } else {
                        toast("Re-indexing in the background\u{2026}", "info");
                    }
                });
            }
        }
        _ => {}
    }
}

fn cmd_rows(filter: &str) -> Vec<SearchRow> {
    let f = filter.trim().to_ascii_lowercase();
    COMMANDS
        .iter()
        .filter(|c| f.is_empty() || c.label.to_ascii_lowercase().contains(&f) || c.id.contains(&f))
        .map(|c| SearchRow {
            root: 0,
            path: c.id.to_string(),
            name: c.label.to_string(),
            kind: c.icon.to_string(),
            is_dir: false,
            snippet: (!c.shortcut.is_empty()).then(|| c.shortcut.to_string()),
            source: "cmd".to_string(),
            section: "Commands",
            match_kind: String::new(),
            page: None,
            sheet: None,
            line: None,
        })
        .collect()
}

fn input_el() -> Option<web_sys::HtmlInputElement> {
    by_id("search-input").and_then(|e| e.dyn_into().ok())
}

fn ext_badge(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    let e = ext.to_ascii_uppercase();
    (!e.is_empty() && e.len() <= 5).then_some(e)
}

impl Store {
    pub fn open_search(self) {
        self.search_open.set(true);
        timeout(0, move || {
            if let Some(i) = input_el() {
                i.select();
                let _ = i.focus();
            }
        });
        self.run_search();
    }

    pub fn close_search(self) {
        if self.search_open.get_untracked() {
            self.search_open.set(false);
        }
    }

    /// Debounced (120 ms) search of the current input value.
    pub fn run_search(self) {
        self.search_timer.with_value(|t| {
            t.set(120, move || spawn(async move { self.search_now().await }))
        });
    }

    async fn search_now(self) {
        let q = self.search_query.get_untracked().trim().to_string();
        let rows: Vec<SearchRow> = if let Some(cmd_q) = q.strip_prefix('>') {
            cmd_rows(cmd_q)
        } else if q.is_empty() {
            let mut out = cmd_rows("");
            out.extend(self.overview
                .with_untracked(|o| o.recent.clone())
                .into_iter()
                .map(|e| SearchRow {
                    root: e.root,
                    path: e.path,
                    name: e.name,
                    is_dir: e.kind == "folder",
                    kind: e.kind,
                    snippet: None,
                    source: String::new(),
                    section: "Recent",
                    match_kind: String::new(),
                    page: None,
                    sheet: None,
                    line: None,
                }));
            out
        } else {
            let mut out = Vec::new();
            let hits = invoke::<_, Vec<SearchResult>>("search", &json!({"query": q})).await.unwrap_or_default();
            if self.search_query.get_untracked().trim() != q {
                return;
            }
            out.extend(hits.into_iter().map(|h| SearchRow {
                section: if h.match_kind == "annotation" {
                    "PDF Highlights"
                } else {
                    match h.source.as_str() {
                        "name" => "Files & folders",
                        "note" => "Companion notes",
                        _ => "In notes",
                    }
                },
                root: h.root,
                path: h.path,
                name: h.name,
                kind: h.kind,
                is_dir: h.is_dir,
                snippet: h.snippet,
                source: h.source,
                match_kind: h.match_kind,
                page: h.page,
                sheet: h.sheet,
                line: h.line,
            }));
            // Also append matching commands when query has no facet token.
            if !q.contains(':') {
                out.extend(cmd_rows(&q));
            }
            out
        };
        self.search_sel.set(0);
        self.search_results.set(rows);
    }

    pub fn pick_search(self, i: usize) {
        let Some(r) = self.search_results.with_untracked(|v| v.get(i).cloned()) else { return };
        let query = self.search_query.get_untracked();
        self.close_search();
        if r.source == "cmd" {
            run_command(self, &r.path);
            return;
        }
        self.reveal_in_tree(r.root, &r.path);
        let mut target_jump = r.page.or(r.line).filter(|&n| n > 0).map(|n| n as u32);
        let open_notes = r.source == "note" || r.match_kind == "annotation";
        spawn(async move {
            // A match inside the file: ask where it is. Lines are only addressable in the
            // editor, so they are looked up before opening. A large PDF takes a while to
            // search, so it opens first and jumps when the page is known.
            let wants_match = target_jump.is_none() && r.source == "file" && !r.is_dir;
            let pdf = r.kind == "pdf";
            let args = serde_json::json!({"root": r.root, "path": r.path, "query": query});
            let mut edit = None;
            if wants_match && !pdf {
                if let Ok(at) = invoke::<_, MatchLocation>("locate_match", &args).await {
                    target_jump = at.line;
                    edit = at.line.map(|_| true);
                }
            }
            self.open_entry(r.root, &r.path, edit).await;
            if wants_match && pdf {
                if let Ok(at) = invoke::<_, MatchLocation>("locate_match", &args).await {
                    if !self.is_current(r.root, &r.path) {
                        return;
                    }
                    target_jump = at.page;
                }
            }
            if open_notes {
                self.toggle_notes(Some(true));
            }
            if let Some(pos) = target_jump {
                for _ in 0..80 {
                    if let Some(go) = self.viewer.get_value().and_then(|v| v.goto_line) {
                        go(pos);
                        break;
                    }
                    sleep(50).await;
                }
            }
        });
    }
}

#[component]
pub fn SearchOverlay() -> impl IntoView {
    let store = use_store();
    let on_key = move |ev: web_sys::KeyboardEvent| {
        let n = store.search_results.with_untracked(|r| r.len());
        match ev.key().as_str() {
            "ArrowDown" | "ArrowUp" => {
                ev.prevent_default();
                let d: i64 = if ev.key() == "ArrowDown" { 1 } else { -1 };
                let cur = store.search_sel.get_untracked() as i64;
                store.search_sel.set(((cur + d + n as i64) % (n.max(1) as i64)) as usize);
                timeout(0, || {
                    if let Some(el) = query(".sr.sel") {
                        crate::util::scroll_nearest(&el);
                    }
                });
            }
            "Enter" => {
                ev.prevent_default();
                store.pick_search(store.search_sel.get_untracked());
            }
            "Escape" => store.close_search(),
            _ => {}
        }
    };
    let list = move || {
        let rows = store.search_results.get();
        if rows.is_empty() {
            let msg = if store.search_query.with(|q| q.trim().is_empty()) {
                "Type to search files, notes, or prefix with > for commands."
            } else {
                "No results."
            };
            return view! { <div class="sr-empty">{msg}</div> }.into_any();
        }
        let mut last = "";
        let mut out = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            if r.section != last {
                out.push(view! { <div class="sr-section">{r.section}</div> }.into_any());
                last = r.section;
            }
            if r.source == "cmd" {
                let shortcut = r.snippet.clone().filter(|s| !s.is_empty()).map(|s| view! { <kbd class="sr-shortcut">{s}</kbd> });
                out.push(
                    view! {
                        <div class="sr sr-cmd" class:sel=move || store.search_sel.get() == i data-i=i>
                            {icon_view(&r.kind, "")}
                            <div class="sr-body">
                                <div class="sr-name">{r.name.clone()}{shortcut}</div>
                            </div>
                        </div>
                    }
                    .into_any(),
                );
                continue;
            }
            let path = if r.path.contains('/') { format!("{} / {}", store.root_name(r.root), parent_path(&r.path)) } else { store.root_name(r.root) };
            let ext_pill = (!r.is_dir).then(|| ext_badge(&r.name)).flatten().map(|e| view! { <span class="search-ext-badge">{e}</span> });
            let jump_pill = if let Some(p) = r.page.filter(|&p| p > 0) {
                Some(view! { <span class="search-jump-pill">{format!("p. {p}")}</span> })
            } else if let Some(sh) = r.sheet.as_ref().filter(|s| !s.is_empty()) {
                Some(view! { <span class="search-jump-pill">{sh.clone()}</span> })
            } else if let Some(l) = r.line.filter(|&l| l > 0) {
                Some(view! { <span class="search-jump-pill">{format!("L{l}")}</span> })
            } else {
                None
            };
            let badge = if r.match_kind == "annotation" {
                Some(view! { <span class="sr-badge search-match-badge">{"highlight"}</span> })
            } else if r.source == "note" || r.match_kind == "note" {
                Some(view! { <span class="sr-badge search-match-badge">{"note"}</span> })
            } else {
                None
            };
            let snip = r.snippet.clone().filter(|s| !s.is_empty()).map(|s| view! { <div class="sr-snip" inner_html=s></div> });
            out.push(
                view! {
                    <div class="sr" class:sel=move || store.search_sel.get() == i data-i=i>
                        {kind_icon_static(&r.kind)}
                        <div class="sr-body">
                            <div class="sr-name">{r.name.clone()}{ext_pill}{jump_pill}{badge}<span class="sr-path">{path}</span></div>
                            {snip}
                        </div>
                    </div>
                }
                .into_any(),
            );
        }
        out.collect_view().into_any()
    };
    view! {
        <div id="search-overlay" class:open=move || store.search_open.get()
            on:mousedown=move |ev: web_sys::MouseEvent| { if ev.target() == ev.current_target() { store.close_search(); } }>
            <div class="search-panel">
                <div class="search-head">
                    <svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" inner_html=r##"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>"##></svg>
                    <input id="search-input" placeholder="Search files, notes, or type > for commands" spellcheck="false" autocomplete="off"
                        prop:value=move || store.search_query.get()
                        on:input=move |ev| { store.search_query.set(event_target_value(&ev)); store.run_search(); }
                        on:keydown=on_key/>
                    <kbd>"Esc"</kbd>
                </div>
                <div class="search-chips" role="group" aria-label="Search filters">
                    {SEARCH_CHIPS.iter().map(|&tok| {
                        view! {
                            <button
                                class="search-chip"
                                class:active=move || has_chip_token(&store.search_query.get(), tok)
                                on:click=move |_| {
                                    let cur = store.search_query.get_untracked();
                                    store.search_query.set(toggle_chip_token(&cur, tok));
                                    store.run_search();
                                    if let Some(el) = input_el() {
                                        let _ = el.focus();
                                    }
                                }
                            >{tok}</button>
                        }
                    }).collect_view()}
                </div>
                <div id="search-results" on:click=move |ev: web_sys::MouseEvent| {
                    let e: web_sys::Event = ev.into();
                    if let Some(r) = crate::util::closest(&e, ".sr") {
                        if let Ok(i) = crate::util::attr(&r, "data-i").parse::<usize>() { store.pick_search(i); }
                    }
                }>{list}</div>
            </div>
        </div>
    }
}
