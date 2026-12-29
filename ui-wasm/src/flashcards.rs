//! Spaced repetition flashcards review modal (`Q :: A` and `Q:`/`A:` cards, SM-2 scheduling).
//!
//! Renders all card text, tags, deck names, and paths as plain text (never `inner_html`).

use std::cell::Cell;
use std::collections::VecDeque;

use leptos::ev;
use leptos::html;
use leptos::leptos_dom::helpers::window_event_listener;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use wasm_bindgen::JsCast;

use crate::dialogs::{confirm_box, modal_open};
use crate::state::{use_store, Current, Store};
use crate::tauri::invoke;
use crate::util::{icon_view, sleep, spawn, toast, toast_err};

// ------------------------------------------------------------------ shared open signal

thread_local! {
    static FLASHCARDS_OPEN: Cell<Option<RwSignal<bool>>> = const { Cell::new(None) };
}

/// Shared signal controlling the default `FlashcardsModal` visibility.
pub fn flashcards_open_signal() -> RwSignal<bool> {
    FLASHCARDS_OPEN.with(|cell| match cell.get() {
        Some(sig) => sig,
        None => {
            let sig = RwSignal::new(false);
            cell.set(Some(sig));
            sig
        }
    })
}

/// Open the Flashcards Review modal.
pub fn open_flashcards() {
    flashcards_open_signal().set(true);
}

// ------------------------------------------------------------------ IPC types

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct IntervalPreviews {
    pub again: String,
    pub hard: String,
    pub good: String,
    pub easy: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct FlashcardItem {
    pub id: String,
    pub deck: String,
    pub path: String,
    pub line: usize,
    pub question: String,
    pub answer: String,
    pub tags: Vec<String>,
    pub due_date: String,
    pub interval_days: u32,
    pub ease: f64,
    pub reps: u32,
    pub lapses: u32,
    pub is_due: bool,
    pub is_new: bool,
    pub previews: IntervalPreviews,
}

impl Default for FlashcardItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            deck: String::new(),
            path: String::new(),
            line: 1,
            question: String::new(),
            answer: String::new(),
            tags: Vec::new(),
            due_date: String::new(),
            interval_days: 0,
            ease: 2.5,
            reps: 0,
            lapses: 0,
            is_due: true,
            is_new: true,
            previews: IntervalPreviews::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct FlashcardState {
    pub reps: u32,
    pub interval_days: u32,
    pub ease: f64,
    pub due_date: String,
    pub lapses: u32,
    pub last_reviewed: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct FlashcardsSnapshot {
    pub cards: Vec<FlashcardItem>,
    pub decks: Vec<String>,
    pub total: usize,
    pub due: usize,
    pub new_count: usize,
    pub reviewed_today: u32,
    pub today: String,
}

// ------------------------------------------------------------------ helpers

fn local_roots(store: Store) -> Vec<(u32, String)> {
    store.config.with(|c| {
        c.roots
            .iter()
            .filter(|r| !r.is_ssh() && !r.is_loose())
            .map(|r| (r.id, r.name.clone()))
            .collect()
    })
}

fn default_root(store: Store) -> Option<u32> {
    let locals = local_roots(store);
    if let Some(Current::Entry { root, .. }) = store.current.get_untracked() {
        if locals.iter().any(|(id, _)| *id == root) {
            return Some(root);
        }
    }
    locals.first().map(|(id, _)| *id)
}

fn build_queue(cards: &[FlashcardItem], deck_filter: &str, study_all: bool) -> VecDeque<FlashcardItem> {
    cards
        .iter()
        .filter(|c| deck_filter.is_empty() || c.deck == deck_filter)
        .filter(|c| study_all || c.is_due)
        .cloned()
        .collect()
}

fn format_ease(ease: f64) -> String {
    format!("{ease:.2}")
}

fn jump_to_source(store: Store, close: RwSignal<bool>, root: u32, path: String, line: usize) {
    close.set(false);
    store.reveal_in_tree(root, &path);
    let target_line = u32::try_from(line).ok().filter(|&n| n > 0);
    spawn(async move {
        store.open_entry(root, &path, Some(true)).await;
        if let Some(pos) = target_line {
            for _ in 0..80 {
                if let Some(go) = store.viewer.get_value().and_then(|v| v.goto_line) {
                    go(pos);
                    break;
                }
                sleep(50).await;
            }
        }
    });
}

// ------------------------------------------------------------------ component

/// Flashcards Review modal with deck filter, flip card, SM-2 ratings, progress bar, and source jump.
#[component]
pub fn FlashcardsModal(#[prop(optional)] open: Option<RwSignal<bool>>) -> impl IntoView {
    let store = use_store();
    let open = open.unwrap_or_else(flashcards_open_signal);
    // Register provided signal as the shared handle if none existed yet.
    FLASHCARDS_OPEN.with(|cell| {
        if cell.get().is_none() {
            cell.set(Some(open));
        }
    });

    let active_root = RwSignal::new(Option::<u32>::None);
    let snapshot = RwSignal::new(Option::<FlashcardsSnapshot>::None);
    let loading = RwSignal::new(false);
    let error = RwSignal::new(Option::<String>::None);
    let deck_filter = RwSignal::new(String::new()); // "" = all decks
    let queue = RwSignal::new(VecDeque::<FlashcardItem>::new());
    let done_count = RwSignal::new(0usize);
    let flipped = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let study_all = RwSignal::new(false);
    let modal_ref = NodeRef::<html::Div>::new();

    let rebuild_queue = move |snap: &FlashcardsSnapshot, deck: &str, all: bool| {
        queue.set(build_queue(&snap.cards, deck, all));
        done_count.set(0);
        flipped.set(false);
    };

    let load_for_root = move |root_id: u32, keep_study_all: bool| {
        loading.set(true);
        error.set(None);
        flipped.set(false);
        if !keep_study_all {
            study_all.set(false);
        }
        spawn(async move {
            match invoke::<_, FlashcardsSnapshot>("flashcards_list", &json!({ "root": root_id })).await {
                Ok(snap) => {
                    // Keep deck filter if it still exists, otherwise fall back to All decks.
                    let current_deck = deck_filter.get_untracked();
                    let next_deck = if !current_deck.is_empty() && snap.decks.iter().any(|d| d == &current_deck) {
                        current_deck
                    } else {
                        deck_filter.set(String::new());
                        String::new()
                    };
                    let all = study_all.get_untracked();
                    rebuild_queue(&snap, &next_deck, all);
                    snapshot.set(Some(snap));
                    loading.set(false);
                }
                Err(e) => {
                    error.set(Some(e));
                    snapshot.set(None);
                    queue.set(VecDeque::new());
                    loading.set(false);
                }
            }
        });
    };

    // Reload cards whenever the modal opens.
    Effect::new(move |_| {
        if open.get() {
            let root = default_root(store);
            active_root.set(root);
            if let Some(root_id) = root {
                load_for_root(root_id, false);
            } else {
                snapshot.set(None);
                queue.set(VecDeque::new());
                error.set(Some("Open a local library folder to review flashcards.".into()));
                loading.set(false);
            }
            spawn(async move {
                sleep(0).await;
                if let Some(el) = modal_ref.get_untracked() {
                    let _ = el.focus();
                }
            });
        }
    });

    let rate_current = move |rating: u8| {
        if busy.get_untracked() || !flipped.get_untracked() {
            return;
        }
        let Some(root_id) = active_root.get_untracked() else { return };
        let Some(card) = queue.with_untracked(|q| q.front().cloned()) else { return };

        busy.set(true);
        let card_id = card.id.clone();
        spawn(async move {
            let res = invoke::<_, FlashcardState>(
                "flashcards_review",
                &json!({ "root": root_id, "cardId": card_id, "rating": rating }),
            )
            .await;

            busy.set(false);
            match res {
                Ok(new_state) => {
                    let today = snapshot.with_untracked(|s| s.as_ref().map(|x| x.today.clone()).unwrap_or_default());
                    let is_due_now = new_state.due_date.is_empty() || (!today.is_empty() && new_state.due_date <= today);

                    snapshot.update(|opt| {
                        if let Some(snap) = opt.as_mut() {
                            snap.reviewed_today = snap.reviewed_today.saturating_add(1);
                            if let Some(item) = snap.cards.iter_mut().find(|c| c.id == card.id) {
                                item.reps = new_state.reps;
                                item.interval_days = new_state.interval_days;
                                item.ease = new_state.ease;
                                item.due_date = new_state.due_date.clone();
                                item.lapses = new_state.lapses;
                                item.is_new = false;
                                item.is_due = is_due_now;
                            }
                            snap.due = snap.cards.iter().filter(|c| c.is_due).count();
                            snap.new_count = snap.cards.iter().filter(|c| c.is_new).count();
                        }
                    });

                    queue.update(|q| {
                        if let Some(mut front) = q.pop_front() {
                            front.reps = new_state.reps;
                            front.interval_days = new_state.interval_days;
                            front.ease = new_state.ease;
                            front.due_date = new_state.due_date;
                            front.lapses = new_state.lapses;
                            front.is_new = false;
                            front.is_due = is_due_now;
                            if rating == 1 {
                                // Again: keep card in session queue so it returns after the rest.
                                front.previews = IntervalPreviews {
                                    again: "<10m".into(),
                                    hard: "1d".into(),
                                    good: "1d".into(),
                                    easy: "4d".into(),
                                };
                                q.push_back(front);
                            } else {
                                done_count.update(|n| *n += 1);
                            }
                        }
                    });
                    flipped.set(false);
                }
                Err(e) => toast_err(e),
            }
        });
    };

    let on_reset = move |_| {
        let Some(root_id) = active_root.get_untracked() else { return };
        let deck = deck_filter.get_untracked();
        let target_label = if deck.is_empty() {
            "all decks in this library".to_string()
        } else {
            format!("the \"{deck}\" deck")
        };
        spawn(async move {
            let ok = confirm_box(
                "Reset flashcard progress?",
                &format!("This clears saved SM-2 scheduling for {target_label}. Your Markdown notes will not be modified."),
                "Reset progress",
                true,
            )
            .await;
            if !ok {
                return;
            }
            let deck_opt = if deck.is_empty() { None } else { Some(deck.clone()) };
            match invoke::<_, u32>("flashcards_reset", &json!({ "root": root_id, "deck": deck_opt })).await {
                Ok(n) => {
                    toast(format!("Reset progress for {n} card{}.", if n == 1 { "" } else { "s" }), "info");
                    load_for_root(root_id, false);
                }
                Err(e) => toast_err(e),
            }
        });
    };

    // Keyboard shortcuts while the modal is open.
    let key_handle = window_event_listener(ev::keydown, move |e: web_sys::KeyboardEvent| {
        if !open.get_untracked() || modal_open() {
            return;
        }
        let target_is_control = e.target().is_some_and(|t| {
            t.dyn_ref::<web_sys::HtmlSelectElement>().is_some()
                || t.dyn_ref::<web_sys::HtmlInputElement>().is_some()
                || t.dyn_ref::<web_sys::HtmlTextAreaElement>().is_some()
        });
        let key = e.key();
        if key == "Escape" {
            e.prevent_default();
            e.stop_propagation();
            open.set(false);
            return;
        }
        if target_is_control || e.ctrl_key() || e.meta_key() || e.alt_key() {
            return;
        }
        if !flipped.get_untracked() {
            if key == " " || (key == "Enter" && e.target().is_none_or(|t| t.dyn_ref::<web_sys::HtmlButtonElement>().is_none())) {
                if queue.with_untracked(|q| !q.is_empty()) {
                    e.prevent_default();
                    e.stop_propagation();
                    flipped.set(true);
                }
            }
        } else {
            let rating = match key.as_str() {
                "1" => Some(1),
                "2" => Some(2),
                "3" => Some(3),
                "4" => Some(4),
                _ => None,
            };
            if let Some(r) = rating {
                e.prevent_default();
                e.stop_propagation();
                rate_current(r);
            }
        }
    });
    on_cleanup(move || key_handle.remove());

    move || {
        open.get().then(|| {
            let roots = local_roots(store);
            let show_root_picker = roots.len() > 1;
            let close = move || open.set(false);

            view! {
                <div
                    class="modal-backdrop fc-backdrop"
                    on:mousedown=move |ev| {
                        if ev.target() == ev.current_target() {
                            close();
                        }
                    }
                >
                    <div
                        class="modal fc-modal"
                        role="dialog"
                        aria-modal="true"
                        aria-labelledby="fc-title"
                        tabindex="-1"
                        node_ref=modal_ref
                    >
                        <header class="fc-head">
                            <div class="fc-title-wrap">
                                {icon_view("book", "fc-title-icon")}
                                <h2 id="fc-title">"Flashcards"</h2>
                            </div>
                            <div class="fc-controls">
                                {show_root_picker.then(|| view! {
                                    <select
                                        class="fc-select"
                                        aria-label="Library"
                                        on:change=move |ev| {
                                            if let Ok(id) = event_target_value(&ev).parse::<u32>() {
                                                active_root.set(Some(id));
                                                deck_filter.set(String::new());
                                                load_for_root(id, false);
                                            }
                                        }
                                    >
                                        {roots.into_iter().map(|(id, name)| {
                                            let selected = active_root.get() == Some(id);
                                            view! { <option value=id.to_string() selected=selected>{name}</option> }
                                        }).collect_view()}
                                    </select>
                                })}
                                <select
                                    class="fc-select"
                                    aria-label="Deck filter"
                                    prop:value=move || deck_filter.get()
                                    on:change=move |ev| {
                                        let next = event_target_value(&ev);
                                        deck_filter.set(next.clone());
                                        study_all.set(false);
                                        if let Some(snap) = snapshot.get_untracked() {
                                            rebuild_queue(&snap, &next, false);
                                        }
                                    }
                                >
                                    <option value="">"All decks"</option>
                                    {move || snapshot.with(|s| {
                                        s.as_ref().map(|snap| snap.decks.clone()).unwrap_or_default()
                                    }).into_iter().map(|deck| {
                                        let val = deck.clone();
                                        let label = deck.clone();
                                        let selected = deck_filter.get_untracked() == val;
                                        view! { <option value=val selected=selected>{label}</option> }
                                    }).collect_view()}
                                </select>
                                <button
                                    class="icon-btn"
                                    title="Rescan notes"
                                    aria-label="Rescan notes"
                                    on:click=move |_| {
                                        if let Some(id) = active_root.get_untracked() {
                                            load_for_root(id, study_all.get_untracked());
                                        }
                                    }
                                >
                                    {icon_view("refresh", "")}
                                </button>
                                <button
                                    class="icon-btn"
                                    title="Close (Esc)"
                                    aria-label="Close"
                                    on:click=move |_| close()
                                >
                                    {icon_view("x", "")}
                                </button>
                            </div>
                        </header>

                        // Stats & progress bar
                        {move || {
                            let deck = deck_filter.get();
                            let stats = snapshot.with(|opt| {
                                opt.as_ref().map(|snap| {
                                    let matching: Vec<_> = snap.cards.iter().filter(|c| deck.is_empty() || c.deck == deck).collect();
                                    let total = matching.len();
                                    let due = matching.iter().filter(|c| c.is_due).count();
                                    let new_count = matching.iter().filter(|c| c.is_new).count();
                                    (due, new_count, total, snap.reviewed_today)
                                })
                            });
                            stats.map(|(due, new_count, total, reviewed_today)| {
                                let remaining = queue.with(|q| q.len());
                                let done = done_count.get();
                                let denom = done + remaining;
                                let pct = if denom == 0 {
                                    if total > 0 { 100 } else { 0 }
                                } else {
                                    (done * 100 / denom).min(100)
                                };
                                view! {
                                    <div class="fc-stats-wrap">
                                        <div class="fc-stats" aria-label="Deck statistics">
                                            <span class="fc-stat fc-stat-due"><strong>{due}</strong>" due"</span>
                                            <span class="fc-stat fc-stat-new"><strong>{new_count}</strong>" new"</span>
                                            <span class="fc-stat"><strong>{total}</strong>" total"</span>
                                            <span class="fc-stat fc-stat-rev"><strong>{reviewed_today}</strong>" reviewed today"</span>
                                        </div>
                                        <div class="fc-progress" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow=pct>
                                            <div class="fc-progress-fill" style=move || format!("width: {pct}%")></div>
                                        </div>
                                    </div>
                                }
                            })
                        }}

                        // Body
                        <div class="fc-body">
                            {move || {
                                if loading.get() {
                                    return view! {
                                        <div class="fc-empty">
                                            <p class="muted">"Scanning Markdown notes for flashcards\u{2026}"</p>
                                        </div>
                                    }.into_any();
                                }

                                if let Some(err) = error.get() {
                                    return view! {
                                        <div class="fc-empty">
                                            <p class="fc-error">{err}</p>
                                        </div>
                                    }.into_any();
                                }

                                let current_card = queue.with(|q| q.front().cloned());
                                if let Some(card) = current_card {
                                    let root_id = active_root.get_untracked().unwrap_or(0);
                                    let card_path = card.path.clone();
                                    let card_line = card.line;
                                    let source_label = format!("{}:{card_line}", card.path);
                                    let is_flipped = flipped.get();
                                    let is_new = card.is_new;
                                    let deck_name = card.deck.clone();
                                    let question = card.question.clone();
                                    let answer = card.answer.clone();
                                    let tags = card.tags.clone();
                                    let ease_txt = format_ease(card.ease);
                                    let previews = card.previews.clone();
                                    let remaining = queue.with(|q| q.len());
                                    let done = done_count.get();

                                    return view! {
                                        <div class="fc-stage">
                                            <div class="fc-card-meta">
                                                <span class="fc-deck-pill">{deck_name}</span>
                                                <span class="fc-badge" class:is-new=is_new>
                                                    {if is_new { "New" } else { "Review" }}
                                                </span>
                                                <span class="fc-meta-spacer"></span>
                                                <span class="fc-ease muted">{format!("Ease {ease_txt}")}</span>
                                                <span class="fc-count muted">{format!("{} / {}", done + 1, done + remaining)}</span>
                                            </div>

                                            <button
                                                type="button"
                                                class="fc-card"
                                                class:is-flipped=is_flipped
                                                aria-live="polite"
                                                on:click=move |_| flipped.update(|f| *f = !*f)
                                            >
                                                <div class="fc-card-face fc-question-wrap">
                                                    <span class="fc-side-label">"Question"</span>
                                                    <div class="fc-card-text">{question}</div>
                                                </div>
                                                {is_flipped.then(|| view! {
                                                    <div class="fc-card-divider"></div>
                                                    <div class="fc-card-face fc-answer-wrap">
                                                        <span class="fc-side-label">"Answer"</span>
                                                        <div class="fc-card-text fc-answer-text">{answer}</div>
                                                    </div>
                                                })}
                                                {(!tags.is_empty()).then(|| view! {
                                                    <div class="fc-tags">
                                                        {tags.into_iter().map(|t| view! {
                                                            <span class="fc-tag">{format!("#{t}")}</span>
                                                        }).collect_view()}
                                                    </div>
                                                })}
                                            </button>

                                            <div class="fc-card-source">
                                                <button
                                                    type="button"
                                                    class="fc-source-link"
                                                    title="Open source note at this line"
                                                    on:click=move |_| jump_to_source(store, open, root_id, card_path.clone(), card_line)
                                                >
                                                    {icon_view("external", "")}
                                                    <span>{source_label}</span>
                                                </button>
                                            </div>

                                            <div class="fc-actions">
                                                {if !is_flipped {
                                                    view! {
                                                        <button
                                                            type="button"
                                                            class="btn primary big fc-show-btn"
                                                            on:click=move |_| flipped.set(true)
                                                        >
                                                            "Show answer"
                                                            <kbd>"Space"</kbd>
                                                        </button>
                                                    }.into_any()
                                                } else {
                                                    view! {
                                                        <div class="fc-ratings" role="group" aria-label="Rate how well you remembered">
                                                            <button
                                                                type="button"
                                                                class="fc-rate fc-again"
                                                                disabled=move || busy.get()
                                                                on:click=move |_| rate_current(1)
                                                            >
                                                                <span class="fc-rate-name">"Again"</span>
                                                                <span class="fc-rate-int">{previews.again}</span>
                                                                <kbd>"1"</kbd>
                                                            </button>
                                                            <button
                                                                type="button"
                                                                class="fc-rate fc-hard"
                                                                disabled=move || busy.get()
                                                                on:click=move |_| rate_current(2)
                                                            >
                                                                <span class="fc-rate-name">"Hard"</span>
                                                                <span class="fc-rate-int">{previews.hard}</span>
                                                                <kbd>"2"</kbd>
                                                            </button>
                                                            <button
                                                                type="button"
                                                                class="fc-rate fc-good"
                                                                disabled=move || busy.get()
                                                                on:click=move |_| rate_current(3)
                                                            >
                                                                <span class="fc-rate-name">"Good"</span>
                                                                <span class="fc-rate-int">{previews.good}</span>
                                                                <kbd>"3"</kbd>
                                                            </button>
                                                            <button
                                                                type="button"
                                                                class="fc-rate fc-easy"
                                                                disabled=move || busy.get()
                                                                on:click=move |_| rate_current(4)
                                                            >
                                                                <span class="fc-rate-name">"Easy"</span>
                                                                <span class="fc-rate-int">{previews.easy}</span>
                                                                <kbd>"4"</kbd>
                                                            </button>
                                                        </div>
                                                    }.into_any()
                                                }}
                                            </div>
                                        </div>
                                    }.into_any();
                                }

                                // Empty / caught-up states
                                let deck = deck_filter.get();
                                let matching_total = snapshot.with(|opt| {
                                    opt.as_ref()
                                        .map(|s| s.cards.iter().filter(|c| deck.is_empty() || c.deck == deck).count())
                                        .unwrap_or(0)
                                });

                                if matching_total > 0 {
                                    view! {
                                        <div class="fc-empty">
                                            <div class="fc-done-icon">{icon_view("check", "")}</div>
                                            <h3>"All caught up!"</h3>
                                            <p class="muted">
                                                {if deck.is_empty() {
                                                    "No cards are due right now across your decks.".to_string()
                                                } else {
                                                    format!("No cards are due right now in \"{deck}\".")
                                                }}
                                            </p>
                                            <button
                                                type="button"
                                                class="btn"
                                                on:click=move |_| {
                                                    study_all.set(true);
                                                    let d = deck_filter.get_untracked();
                                                    if let Some(snap) = snapshot.get_untracked() {
                                                        rebuild_queue(&snap, &d, true);
                                                    }
                                                }
                                            >
                                                "Practice all cards anyway"
                                            </button>
                                        </div>
                                    }.into_any()
                                } else {
                                    view! {
                                        <div class="fc-empty fc-help">
                                            <h3>"No flashcards found yet"</h3>
                                            <p class="muted">"Add cards directly inside any Markdown note \u{2014} NoteDeck never modifies your notes."</p>
                                            <pre class="fc-syntax">{"What is ATP? :: Adenosine triphosphate #biology\n\nQ: What are the three states of matter?\nA: Solid, liquid, and gas."}</pre>
                                            <p class="muted small">"Folders become decks automatically. Scheduling state is stored in .notedeck/flashcards.json."</p>
                                        </div>
                                    }.into_any()
                                }
                            }}
                        </div>

                        <footer class="fc-foot">
                            <span class="fc-hints muted small">
                                <kbd>"Space"</kbd>" flip \u{b7} "<kbd>"1"</kbd>"\u{2013}"<kbd>"4"</kbd>" rate \u{b7} "<kbd>"Esc"</kbd>" close"
                            </span>
                            <button
                                type="button"
                                class="btn small fc-reset-btn"
                                disabled=move || snapshot.with(|s| s.as_ref().is_none_or(|x| x.total == 0))
                                on:click=on_reset
                            >
                                {icon_view("trash", "")}
                                <span>"Reset progress"</span>
                            </button>
                        </footer>
                    </div>
                </div>
            }
        })
    }
}
