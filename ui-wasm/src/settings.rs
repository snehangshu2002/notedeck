//! Settings panel and custom themes. Every change applies and is saved right away, so there is
//! no "Save" button: the page behind the panel is the preview.

use leptos::prelude::*;
use notedeck_types::shortcuts::names;
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::files::dots;
use crate::dialogs::{confirm_box, focused, prompt_try, refocus, settings_signal, trap_tab, Field};
use crate::state::{use_store, Current, Store, Target};
use crate::tauri::{invoke, invoke_unit, NoArgs};
use crate::theme::custom_themes;
use crate::util::{icon_view, query, shown_path, spawn, timeout, toast, toast_err};
use notedeck_types::{Config, CustomTheme, EngineInfo};

type Section = (&'static str, &'static str, &'static str);

/// The list on the left, in groups: (id, name, icon).
const SECTIONS: &[(&str, &[Section])] = &[
    ("General", &[("appearance", "Appearance", "palette"), ("editor", "Editor", "edit"), ("shortcuts", "Keyboard shortcuts", "keyboard"), ("security", "Security", "sliders")]),
    ("Notes and files", &[
        ("libraries", "Folders", "library"),
        ("daily", "Daily notes", "calendar"),
        ("latex", "LaTeX", "tex"),
        ("history", "History", "history"),
    ]),
    ("Connections", &[("google", "Google", "sync"), ("ai", "AI access", "plug"), ("assistant", "AI assistant", "sparkle"), ("clipper", "Web clipper", "download")]),
    ("NoteDeck", &[("updates", "Updates", "download"), ("help", "Help", "book")]),
];
/// (icon, name, hint, page of the website or full address)
const HELP: &[(&str, &str, &str, &str)] = &[
    ("book", "User guide", "Every part of NoteDeck, step by step, with pictures.", "docs.html"),
    ("users", "Share a folder", "Work on a folder with someone else through GitHub, from the first step.", crate::share::GUIDE),
    ("alert", "Report a problem", "Tell us what went wrong, or what you miss. You need a GitHub account.", "https://github.com/snehangshu2002/notedeck/issues"),
];
const FONT_SIZES: std::ops::RangeInclusive<u32> = 11..=24;
/// A complete theme file; a backend test keeps it in step with the parser.
const THEME_EXAMPLE: &str = include_str!("../../themes/example.json");
/// Every key of `colors` and what it paints.
const THEME_COLORS: &[(&str, &str)] = &[
    ("bg", "Page background"),
    ("sidebar", "Sidebar, top bar and status bar"),
    ("surface", "Menus, windows and text boxes"),
    ("sunken", "Area behind PDF pages and slides, and code boxes"),
    ("hover", "Row or button under the mouse"),
    ("active", "Chosen search result or task tab"),
    ("selected", "The open file in the sidebar, and buttons that are switched on"),
    ("text", "Main text"),
    ("textMuted", "Less important text"),
    ("textFaint", "Faint text, such as hints"),
    ("border", "Thin lines"),
    ("borderStrong", "Stronger lines, such as box edges"),
    ("accent", "Main buttons and the outline of the active box"),
    ("accentText", "Text on main buttons"),
    ("accentSoft", "Light tint of the accent colour"),
    ("danger", "Errors and delete buttons"),
    ("warn", "Warnings, such as unsaved changes"),
    ("ok", "Success messages, such as saved"),
    ("highlight", "Search results"),
    ("highlightText", "Text of search results"),
    ("highlightActive", "The search result you are on"),
];

thread_local! {
    static OPENER: std::cell::RefCell<Option<web_sys::HtmlElement>> = const { std::cell::RefCell::new(None) };
}

pub fn is_open() -> bool {
    settings_signal().get_untracked().is_some()
}

pub fn close() {
    if is_open() {
        settings_signal().set(None);
        refocus(OPENER.with(|o| o.borrow_mut().take()));
    }
}

/// Save one setting (`{"theme": …}`) in the backend.
fn save(patch: serde_json::Value) {
    spawn(async move {
        if let Err(e) = invoke_unit("set_settings", &patch).await {
            toast(format!("Could not save the setting: {e}"), "error");
        }
    });
}

impl Store {
    pub async fn open_settings(self) {
        self.open_settings_at("appearance");
    }

    /// Open the settings on one section (an id of `SECTIONS`).
    pub fn open_settings_at(self, section: &'static str) {
        if !is_open() {
            OPENER.with(|o| *o.borrow_mut() = focused());
        }
        settings_signal().set(Some(section));
        timeout(0, || {
            if let Some(b) = query(".settings-nav .active").and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = b.focus();
            }
        });
    }

    pub async fn select_theme(self, value: &str) {
        self.config.update(|c| c.theme = value.to_string());
        self.apply_theme();
        save(json!({"theme": value}));
    }

    async fn reload_config(self) {
        if let Ok(cfg) = invoke::<_, Config>("get_config", &NoArgs {}).await {
            self.config.set(cfg);
        }
    }

    async fn import_theme(self) {
        match invoke::<_, Option<CustomTheme>>("import_theme", &NoArgs {}).await {
            Ok(Some(t)) => {
                self.reload_config().await;
                self.select_theme(&format!("custom:{}", t.id)).await;
                toast(format!("Theme \u{201c}{}\u{201d} imported", t.name), "info");
            }
            Ok(None) => {}
            Err(e) => toast_err(e),
        }
    }

    async fn save_theme_example(self) {
        match invoke::<_, Option<String>>("save_theme_example", &NoArgs {}).await {
            Ok(Some(path)) => toast(format!("Saved {path}. Edit it, then import it."), "info"),
            Ok(None) => {}
            Err(e) => toast_err(e),
        }
    }

    async fn remove_theme(self, t: CustomTheme) {
        let msg = format!("Remove the theme \u{201c}{}\u{201d}? The JSON file it came from is not touched.", t.name);
        if confirm_box("Remove theme?", &msg, "Remove theme", true).await {
            if let Err(e) = invoke_unit("remove_theme", &json!({"id": t.id})).await {
                toast_err(e);
            }
            self.reload_config().await;
            self.apply_theme();
        }
    }

    pub async fn rename_root(self, id: u32) {
        let field = Field::text("v", "Name shown in NoteDeck", &self.root_name(id)).hint("The folder on disk keeps its name.");
        let done = prompt_try("Rename folder", field, "Rename", move |name| async move {
            if name.is_empty() {
                return Err("Enter a name".into());
            }
            invoke_unit("rename_root", &json!({"id": id, "name": name})).await
        })
        .await;
        if done.is_some() {
            self.refresh_all().await;
        }
    }
}

#[component]
pub fn SettingsPanel() -> impl IntoView {
    let section = settings_signal();
    let open = Memo::new(move |_| section.get().is_some());
    move || open.get().then(|| view! { <Panel section=section/> })
}

/// A setting: its name and hint on the left, the control on the right.
#[component]
pub fn SetRow(label: &'static str, #[prop(optional, into)] hint: String, children: Children) -> impl IntoView {
    view! {
        <div class="set-row">
            <div class="set-text">
                <span class="set-label">{label}</span>
                {(!hint.is_empty()).then(|| view! { <small>{hint.clone()}</small> })}
            </div>
            <div class="set-control">{children()}</div>
        </div>
    }
}

/// A row of buttons of which one is chosen.
pub fn choice_seg(
    label: impl Into<String>,
    options: &[(&'static str, &'static str)],
    value: impl Fn() -> String + Copy + Send + Sync + 'static,
    pick: impl Fn(&'static str) + Copy + 'static,
) -> impl IntoView {
    view! {
        <div class="seg" role="radiogroup" aria-label=label.into()>
            {options.iter().map(|&(v, l)| view! {
                <button class="seg-btn" role="radio" aria-checked=move || (value() == v).to_string()
                    class:active=move || value() == v on:click=move |_| pick(v)>{l}</button>
            }).collect_view()}
        </div>
    }
}

pub fn toggle(label: &'static str, on: impl Fn() -> bool + Send + Sync + 'static, set: impl Fn(bool) + 'static) -> impl IntoView {
    view! {
        <label class="switch"><input type="checkbox" aria-label=label prop:checked=on on:change=move |ev| set(event_target_checked(&ev))/><span></span></label>
    }
}

#[component]
fn Panel(section: RwSignal<Option<&'static str>>) -> impl IntoView {
    let engines = RwSignal::new(Vec::<EngineInfo>::new());
    spawn(async move {
        engines.set(invoke::<_, Vec<EngineInfo>>("latex_engines", &NoArgs {}).await.unwrap_or_default());
    });
    let title = move || SECTIONS.iter().flat_map(|g| g.1).find(|s| Some(s.0) == section.get()).map_or("", |s| s.1);
    view! {
        <div class="settings-backdrop" on:mousedown=move |ev| if ev.target() == ev.current_target() { close() }>
            <div class="settings" role="dialog" aria-modal="true" aria-label="Settings" on:keydown=move |ev| trap_tab(&ev, ".settings")>
                <nav class="settings-nav" aria-label="Settings sections">
                    <h2>"Settings"</h2>
                    {SECTIONS.iter().map(|&(group, entries)| view! {
                        <div class="settings-group" role="group" aria-label=group>
                            <span aria-hidden="true">{group}</span>
                            {entries.iter().map(|&(id, label, icon)| view! {
                                <button class="settings-tab" class:active=move || section.get() == Some(id)
                                    aria-current=move || (section.get() == Some(id)).then_some("true")
                                    on:click=move |_| section.set(Some(id))>{icon_view(icon, "")}<span>{label}</span></button>
                            }).collect_view()}
                        </div>
                    }).collect_view()}
                </nav>
                <div class="settings-page">
                    <header>
                        <h3>{title}</h3>
                        <button class="icon-btn" title="Close settings (Esc)" aria-label="Close settings" on:click=move |_| close()>{icon_view("x", "")}</button>
                    </header>
                    <div class="settings-body">
                        {move || match section.get() {
                            Some("editor") => view! { <EditorPage/> }.into_any(),
                            Some("shortcuts") => view! { <crate::shortcuts_page::ShortcutsPage/> }.into_any(),
                            Some("security") => view! { <crate::applock::AppLockSettings/> }.into_any(),
                            Some("latex") => view! { <LatexPage engines=engines/> }.into_any(),
                            Some("daily") => view! { <crate::daily::DailyPage/> }.into_any(),
                            Some("libraries") => view! { <LibrariesPage/> }.into_any(),
                            Some("history") => view! { <HistoryPage/> }.into_any(),
                            Some("google") => view! { <crate::google::GooglePage/> }.into_any(),
                            Some("ai") => view! { <crate::ai_access::AiPage/> }.into_any(),
                            Some("assistant") => view! { <crate::ai_panel::AiSettingsPage/> }.into_any(),
                            Some("clipper") => view! { <crate::clipper_settings::ClipperPage/> }.into_any(),
                            Some("updates") => view! { <crate::updates::UpdatesPage/> }.into_any(),
                            Some("help") => view! { <HelpPage/> }.into_any(),
                            _ => view! { <AppearancePage/> }.into_any(),
                        }}
                    </div>
                </div>
            </div>
        </div>
    }
}

/// Where to read more; everything here opens in the browser.
#[component]
fn HelpPage() -> impl IntoView {
    view! {
        <p class="set-intro">"These pages open in your browser."</p>
        <div class="set-list">
            {HELP.iter().map(|&(icon, label, hint, page)| view! {
                <button class="set-item set-link" on:click=move |_| crate::dialogs::open_help(page)>
                    {icon_view(icon, "")}
                    <span class="set-text"><span class="set-label">{label}</span><small>{hint}</small></span>
                    {icon_view("external", "")}
                </button>
            }).collect_view()}
        </div>
    }
}

#[component]
fn AppearancePage() -> impl IntoView {
    let store = use_store();
    let theme = move || store.config.with(|c| c.theme.clone());
    let pick = move |v: String| spawn(async move { store.select_theme(&v).await });
    view! {
        <SetRow label="Theme" hint="Applies to the whole app.">
            {choice_seg("Theme", &[("system", "Follow system"), ("light", "Light"), ("dark", "Dark")], theme, move |v| pick(v.into()))}
        </SetRow>
        <SetRow label="Dim document pages in the dark theme" hint="PDF, LaTeX, Word and PowerPoint pages get a dark paper colour.">
            {toggle("Dim document pages", move || store.paper_dim.get(), move |on| store.set_paper_dim(on))}
        </SetRow>
        <h4>"Custom themes"</h4>
        <div class="set-list">
            {move || store.config.with(custom_themes).into_iter().map(|t| {
                let value = format!("custom:{}", t.id);
                let (v1, t2) = (value.clone(), t.clone());
                let on = theme() == value;
                view! {
                    <div class="set-item">
                        <div class="set-text"><span class="set-label">{t.name.clone()}</span><small>{format!("Based on the {} theme", t.base)}</small></div>
                        <button class="btn small" disabled=on on:click=move |_| pick(v1.clone())>{if on { "In use" } else { "Use" }}</button>
                        <button class="icon-btn" title="Remove theme" aria-label="Remove theme" on:click=move |_| {
                            let t = t2.clone();
                            spawn(async move { store.remove_theme(t).await });
                        }>{icon_view("trash", "")}</button>
                    </div>
                }
            }).collect_view()}
        </div>
        <div class="set-actions">
            <button class="btn small" on:click=move |_| spawn(async move { store.import_theme().await })>{icon_view("import", "")}"Import theme\u{2026}"</button>
            <small>"A small text file (JSON) that sets your own colours and fonts."</small>
        </div>
        <ThemeHelp/>
    }
}

/// What a theme file looks like, shown on request.
#[component]
fn ThemeHelp() -> impl IntoView {
    let store = use_store();
    let open = RwSignal::new(false);
    view! {
        <div class="set-actions">
            <button class="btn small" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                {move || if open.get() { "Hide the JSON file help" } else { "What the JSON file looks like" }}
            </button>
        </div>
        {move || open.get().then(|| view! {
            <div class="theme-help">
                <div class="set-actions">
                    <button class="btn small" on:click=move |_| spawn(async move { store.save_theme_example().await })>"Save example file\u{2026}"</button>
                    <small>"Save the example, change the colours in any text editor, then use Import theme. Change the name too, because a theme with the same name is replaced."</small>
                </div>
                {crate::ai_access::code_box("Example theme", "A complete file that you can use as it is.", "Copy the example theme", "Example theme copied", THEME_EXAMPLE.to_string())}
                <dl>
                    <dt><code>"name"</code></dt><dd>"Needed. The name shown in this list, up to 48 characters."</dd>
                    <dt><code>"base"</code></dt><dd>"\"light\" or \"dark\". The built-in theme that yours starts from. Without it, dark."</dd>
                    <dt><code>"colors"</code></dt><dd>"The colours, listed below. Leave one out to keep the colour of the base theme."</dd>
                    <dt><code>"fonts.ui"</code></dt><dd>"Font of menus and buttons. Names separated by commas; the first one on your computer is used."</dd>
                    <dt><code>"fonts.mono"</code></dt><dd>"Font of code, where all letters are equally wide."</dd>
                    <dt><code>"radius"</code></dt><dd>"How round the corners are: a number from 0 (square) to 16."</dd>
                </dl>
                <p>"A colour can be written as \"#8a4b2a\" (also #rgb, #rgba or #rrggbbaa), as rgb(), rgba(), hsl() or hsla() with numbers, or as one of these words: transparent, black, white, gray, grey, silver, red, maroon, orange, gold, yellow, green, olive, teal, navy, blue, purple, brown, tan, beige, ivory, linen, wheat."</p>
                <h4>"Keys inside \"colors\""</h4>
                <dl>
                    {THEME_COLORS.iter().map(|&(key, what)| view! { <dt><code>{key}</code></dt><dd>{what}</dd> }).collect_view()}
                </dl>
            </div>
        })}
    }
}

#[component]
fn EditorPage() -> impl IntoView {
    let store = use_store();
    let size = move || store.config.with(|c| c.font_size);
    let set_size = move |n: u32| {
        let n = n.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        store.config.update(|c| c.font_size = n);
        store.apply_chrome_vars();
        save(json!({"fontSize": n}));
    };
    view! {
        <SetRow label="Text size" hint="Used where you edit notes, LaTeX and text files.">
            <div class="stepper">
                <button class="icon-btn small" title="Smaller" aria-label="Smaller text" disabled={move || size() <= *FONT_SIZES.start()}
                    on:click=move |_| set_size(store.config.with_untracked(|c| c.font_size) - 1)>{icon_view("minus", "")}</button>
                <span>{move || format!("{} px", size())}</span>
                <button class="icon-btn small" title="Larger" aria-label="Larger text" disabled={move || size() >= *FONT_SIZES.end()}
                    on:click=move |_| set_size(store.config.with_untracked(|c| c.font_size) + 1)>{icon_view("plus", "")}</button>
            </div>
        </SetRow>
        <p class="set-sample" aria-hidden="true">"The quick brown fox jumps over the lazy dog, 0123456789"</p>
        <SetRow label="Open files for" hint=match store.key_of_untracked("view-edit") {
            Some(k) => format!("LaTeX always opens as source next to the PDF. {k} switches."),
            None => "LaTeX always opens as source next to the PDF.".to_string(),
        }>
            {choice_seg(
                "Open files for",
                &[("view", "Reading"), ("edit", "Editing")],
                move || store.config.with(|c| if c.default_editor_mode == "edit" { "edit".into() } else { "view".into() }),
                move |v| {
                    store.config.update(|c| c.default_editor_mode = v.into());
                    save(json!({"defaultEditorMode": v}));
                },
            )}
        </SetRow>
        <SetRow label="Pictures you paste or drop" hint="Where they are saved, next to the note they are added to.">
            {choice_seg(
                "Pictures you paste or drop",
                &[("assets", "In an assets folder"), ("beside", "Beside the note")],
                move || if store.config.with(|c| c.images_beside_note) { "beside".into() } else { "assets".into() },
                move |v| {
                    store.config.update(|c| c.images_beside_note = v == "beside");
                    save(json!({"imagesBesideNote": v == "beside"}));
                },
            )}
        </SetRow>
        <SetRow label="Save automatically" hint=match store.key_of_untracked("save") {
            Some(k) => format!("Changes are saved 1.5 seconds after you stop typing. Otherwise press {k}."),
            None => "Changes are saved 1.5 seconds after you stop typing. Otherwise use the Save button.".to_string(),
        }>
            {toggle("Save automatically", move || store.config.with(|c| c.autosave), move |on| {
                store.config.update(|c| c.autosave = on);
                save(json!({"autosave": on}));
            })}
        </SetRow>
    }
}

#[component]
fn LatexPage(engines: RwSignal<Vec<EngineInfo>>) -> impl IntoView {
    let store = use_store();
    let missing = move |name: &str| engines.with(|l| l.iter().any(|e| e.name == name && !e.available));
    let current = move || store.config.with(|c| if c.latex_engine.is_empty() { "auto".to_string() } else { c.latex_engine.clone() });
    let options = [
        ("auto", "Automatic"),
        ("tectonic", "Tectonic (bundled)"),
        ("pdflatex", "pdfLaTeX"),
        ("xelatex", "XeLaTeX"),
        ("lualatex", "LuaLaTeX"),
    ];
    let change = move |v: String| {
        store.config.update(|c| c.latex_engine = v.clone());
        spawn(async move {
            if let Err(e) = invoke_unit("set_settings", &json!({"latexEngine": v})).await {
                toast_err(e);
                return;
            }
            // Compile the open document again with the new engine.
            let latex_open = matches!(store.current.get_untracked(), Some(Current::Entry { ref kind, .. }) if kind == "latex");
            if latex_open && !store.dirty.get_untracked() {
                store.rerender_view();
            }
        });
    };
    view! {
        <SetRow label="Engine" hint="Automatic uses the bundled Tectonic if there is one, else your TeX installation.">
            <select aria-label="LaTeX engine" on:change=move |ev| change(event_target_value(&ev))>
                {move || options.into_iter().map(|(v, l)| {
                    let label = if missing(v) { format!("{l} \u{2014} not installed") } else { l.to_string() };
                    view! { <option value=v selected=current() == v>{label}</option> }
                }).collect_view()}
            </select>
        </SetRow>
        <SetRow label="Show build files" hint="Files such as .aux, .log and .synctex.gz next to a .tex file of the same name, in the file lists.">
            {toggle("Show build files", move || store.show_build.get(), move |on| store.set_show_build(on))}
        </SetRow>
    }
}

/// Longest history and largest, as the backend clamps them.
const MAX_HISTORY_DAYS: u32 = 3650;
const MAX_HISTORY_MB: u32 = 1024 * 1024;

/// The size limit as number and unit (MB per unit): GB only when it is a whole number of them.
fn size_shown(mb: u32) -> (String, u32) {
    if mb % 1024 == 0 { ((mb / 1024).to_string(), 1024) } else { (mb.to_string(), 1) }
}

/// The limits the fields stand for, or `None` when one is empty or out of range.
fn typed_limits(days: &str, size: &str, unit: u32) -> Option<(u32, u32)> {
    let days = days.trim().parse::<u32>().ok().filter(|d| *d <= MAX_HISTORY_DAYS)?;
    let size = size.trim().parse::<f64>().ok().filter(|n| *n >= 0.0)?;
    // Rounded up: a small size must not become 0, which means no limit.
    let mb = (size * f64::from(unit)).ceil();
    (mb <= f64::from(MAX_HISTORY_MB)).then_some((days, mb as u32))
}

/// Whether going from limit `old` to `new` removes versions (0: no limit).
fn lower(new: u32, old: u32) -> bool {
    new != 0 && (old == 0 || new < old)
}

/// The history limits change only with "Apply": lowering one deletes versions for good.
#[component]
fn HistoryPage() -> impl IntoView {
    let store = use_store();
    let usage = RwSignal::new(None::<u64>);
    let measure = move || {
        spawn(async move {
            let used = invoke::<_, u64>("history_usage", &NoArgs {}).await.ok();
            if usage.try_get_untracked().is_some() {
                usage.set(used);
            }
        });
    };
    measure();
    let saved = move || store.config.with_untracked(|c| (c.history_days, c.history_max_mb));
    let (saved_days, saved_mb) = saved();
    let (first_size, first_unit) = size_shown(saved_mb);
    let days = RwSignal::new(saved_days.to_string());
    let size = RwSignal::new(first_size);
    let unit = RwSignal::new(first_unit);
    let change_unit = move |ev: web_sys::Event| {
        let to: u32 = event_target_value(&ev).parse().unwrap_or(1);
        let from = unit.get_untracked();
        let mb = saved().1;
        // A number that was not typed stays the saved size in the new unit, or is left empty
        // when that size is no whole number of GB. A typed number is what the user means.
        let untouched = size.with_untracked(|s| typed_limits("0", s, from).is_some_and(|l| l.1 == mb));
        if untouched {
            size.set(if mb % to == 0 { (mb / to).to_string() } else { String::new() });
        }
        unit.set(to);
    };
    let typed = move || typed_limits(&days.get(), &size.get(), unit.get());
    let unchanged = move || {
        let now = store.config.with(|c| (c.history_days, c.history_max_mb));
        typed().is_none_or(|t| t == now)
    };
    let busy = RwSignal::new(false);
    let apply = move |_| {
        let Some((new_days, new_mb)) = typed_limits(&days.get_untracked(), &size.get_untracked(), unit.get_untracked()) else { return };
        let (old_days, old_mb) = saved();
        busy.set(true);
        spawn(async move {
            let ask = "Older versions that are over the new limit are deleted now. This cannot be undone.";
            if !(lower(new_days, old_days) || lower(new_mb, old_mb)) || confirm_box("Delete older versions?", ask, "Apply", true).await {
                match invoke_unit("set_settings", &json!({"historyDays": new_days, "historyMaxMb": new_mb})).await {
                    Ok(()) => {
                        store.config.update(|c| {
                            c.history_days = new_days;
                            c.history_max_mb = new_mb;
                        });
                        // Versions are removed in the background: look again after that.
                        timeout(1500, measure);
                    }
                    Err(e) => toast(format!("Could not save the setting: {e}"), "error"),
                }
            }
            if busy.try_get_untracked().is_some() {
                busy.set(false);
            }
        });
    };
    view! {
        <p class="set-intro">"NoteDeck keeps earlier versions of the files it changes, outside your folders. Open them with \"Version history\" in the menu of a file."</p>
        <SetRow label="Keep versions for (days)" hint="0 keeps them whatever their age. Lowering this deletes older versions.">
            <input type="number" class="set-number" id="history-days" min="0" max="3650" step="1" aria-label="Days to keep versions"
                prop:value=days on:input=move |ev| days.set(event_target_value(&ev))/>
        </SetRow>
        <SetRow label="Largest total size" hint="0 is no limit. Lowering this deletes the oldest versions.">
            <input type="number" class="set-number" id="history-size" min="0" step="any" aria-label="Largest total size of the history"
                prop:value=size on:input=move |ev| size.set(event_target_value(&ev))/>
            <select id="history-unit" aria-label="Unit" on:change=change_unit>
                <option value="1" selected=move || unit.get() == 1>"MB"</option>
                <option value="1024" selected=move || unit.get() == 1024>"GB"</option>
            </select>
        </SetRow>
        <div class="set-actions">
            <button class="btn small" id="history-apply" disabled=move || busy.get() || unchanged() on:click=apply>"Apply"</button>
        </div>
        <p class="set-intro" id="history-usage">{move || match usage.get() {
            None => "Measuring the history\u{2026}".to_string(),
            Some(0) => "The history is empty.".to_string(),
            Some(n) => format!("The history uses {} now.", crate::util::fmt_size(n)),
        }}</p>
    }
}

#[component]
fn LibrariesPage() -> impl IntoView {
    let store = use_store();
    let roots = move || store.config.with(|c| c.roots.clone());
    view! {
        <p class="set-intro">"NoteDeck shows and searches the files of the folders you open. The files stay where they are."</p>
        <div class="set-list">
            {move || roots().into_iter().map(|r| {
                let id = r.id;
                let icon = if r.is_ssh() { "server" } else { "library" };
                view! {
                    <div class="set-item">
                        {icon_view(icon, "")}
                        <div class="set-text"><span class="set-label">{r.name.clone()}</span><small class="set-path" title=shown_path(&r.path)>{shown_path(&r.path)}</small></div>
                        <button class="btn small" on:click=move |_| spawn(async move { store.rename_root(id).await })>"Rename\u{2026}"</button>
                        <button class="btn small" title="Files on disk are not deleted" on:click=move |_| spawn(async move { store.remove_root(id).await })>"Close\u{2026}"</button>
                        <button class="icon-btn" title="More" aria-label="More" on:click=move |ev: web_sys::MouseEvent| {
                            let t = Target { root: id, path: String::new(), kind: "folder".into(), is_dir: true };
                            store.entry_menu(ev.client_x() as f64, ev.client_y() as f64, t, true);
                        }>{icon_view("more", "")}</button>
                    </div>
                }
            }).collect_view()}
            {move || roots().is_empty().then(|| view! { <p class="set-empty">"No folder open."</p> })}
        </div>
        <div class="set-actions">
            <button class="btn small" on:click=move |_| { close(); spawn(async move { store.add_root().await }) }>{icon_view("folderOpen", "")}{dots(names::OPEN_FOLDER)}</button>
        </div>
    }
}
