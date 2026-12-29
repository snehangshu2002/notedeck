//! Notion-style floating right-edge heading minimap / TOC for Markdown & Page notes.
//! Reuses `store.outline_items` (`HeadingItem`) and `ViewerApi::jump_to_heading`.

use leptos::prelude::*;
use notedeck_types::HeadingItem;

use crate::state::use_store;

/// Milliseconds to keep a clicked heading highlighted while smooth-scroll / `revealLine` settles.
const JUMP_PIN_MS: f64 = 600.0;

/// Scroll-spy state shared between a Markdown viewer/editor and its `HeadingMinimap`.
#[derive(Clone, Copy)]
pub struct ScrollSpy {
    pub active: RwSignal<Option<usize>>,
    last_line: StoredValue<Option<f64>>,
    last_ratio: StoredValue<Option<f64>>,
    pinned_until: StoredValue<f64>,
}

impl ScrollSpy {
    pub fn new(initial_line: Option<f64>) -> Self {
        Self {
            active: RwSignal::new(None),
            last_line: StoredValue::new(initial_line),
            last_ratio: StoredValue::new(None),
            pinned_until: StoredValue::new(0.0),
        }
    }

    fn set_active(&self, next: Option<usize>) {
        if self.active.get_untracked() != next {
            self.active.set(next);
        }
    }

    /// Update the active heading from a scroll event (`line_1based` is fractional 1-based source
    /// line; `ratio` is optional 0.0..=1.0 scroll progress).
    pub fn on_scroll(&self, items: &[HeadingItem], line_1based: f64, ratio: Option<f64>) {
        if line_1based >= 1.0 {
            self.last_line.set_value(Some(line_1based));
        }
        if ratio.is_some() {
            self.last_ratio.set_value(ratio);
        }
        if js_sys::Date::now() < self.pinned_until.get_value() {
            return;
        }
        self.set_active(active_heading_index(items, line_1based, ratio));
    }

    /// Re-sync the active heading after the outline changes (load, edit, task toggle).
    pub fn refresh(&self, items: &[HeadingItem]) {
        if items.is_empty() {
            self.set_active(None);
            return;
        }
        if js_sys::Date::now() < self.pinned_until.get_value() {
            if let Some(cur) = self.active.get_untracked() {
                if items.iter().any(|it| it.index == cur) {
                    return;
                }
            }
        }
        let line = self.last_line.get_value().unwrap_or(0.0);
        let ratio = self.last_ratio.get_value();
        self.set_active(active_heading_index(items, line, ratio));
    }

    /// Immediately highlight a clicked heading and briefly suppress scroll-spy flicker while
    /// the view scrolls to it.
    pub fn pin(&self, idx: usize) {
        self.pinned_until.set_value(js_sys::Date::now() + JUMP_PIN_MS);
        self.set_active(Some(idx));
    }
}

/// Compute the active `HeadingItem::index` for a 1-based fractional source line and optional
/// scroll progress ratio (0.0..=1.0).
pub fn active_heading_index(items: &[HeadingItem], line_1based: f64, ratio: Option<f64>) -> Option<usize> {
    let first = items.first()?;
    if let Some(r) = ratio {
        if r >= 0.995 {
            return items.last().map(|it| it.index);
        }
    }
    if line_1based < 1.0 {
        if let Some(r) = ratio {
            if r > 0.0 && items.len() > 1 {
                let pos = ((items.len() - 1) as f64 * r.clamp(0.0, 1.0)).round() as usize;
                return items.get(pos).map(|it| it.index);
            }
        }
        return Some(first.index);
    }
    // `HeadingItem::line` is 0-based; allow a tiny sub-line tolerance for fractional rounding.
    let cur_0based = line_1based - 1.0;
    let mut active = first.index;
    for it in items {
        if (it.line as f64) <= cur_0based + 0.25 {
            active = it.index;
        } else {
            break;
        }
    }
    Some(active)
}

#[component]
pub fn HeadingMinimap(spy: ScrollSpy) -> impl IntoView {
    let store = use_store();

    let jump = move |idx: usize| {
        spy.pin(idx);
        if let Some(f) = store.viewer.get_value().and_then(|a| a.jump_to_heading) {
            f(idx);
        }
    };

    view! {
        {move || {
            let items: Vec<HeadingItem> = store
                .outline_items
                .get()
                .into_iter()
                .filter(|it| (1..=4).contains(&it.level))
                .collect();
            if items.len() < 2 {
                return None;
            }
            let ticks = items.clone();
            let popover_items = items;
            Some(view! {
                <nav
                    class="nd-minimap"
                    class:is-suppressed=move || store.outline_open.get()
                    aria-label="Document headings"
                >
                    <div class="nd-minimap-rail">
                        {ticks.into_iter().map(|it| {
                            let lvl = it.level.clamp(1, 4);
                            let idx = it.index;
                            let label = it.text.clone();
                            let is_active = move || spy.active.get() == Some(idx);
                            view! {
                                <button
                                    type="button"
                                    class=format!("nd-minimap-tick lvl-{lvl}")
                                    class:active=is_active
                                    title=label.clone()
                                    aria-label=label
                                    aria-current=move || is_active().then_some("true")
                                    on:click=move |_| jump(idx)
                                >
                                    <span class="nd-minimap-bar"></span>
                                </button>
                            }
                        }).collect_view()}
                    </div>
                    <div class="nd-minimap-popover-wrap">
                        <div class="nd-minimap-popover" role="list">
                            {popover_items.into_iter().map(|it| {
                                let lvl = it.level.clamp(1, 4);
                                let idx = it.index;
                                let label = it.text.clone();
                                let title = label.clone();
                                let is_active = move || spy.active.get() == Some(idx);
                                view! {
                                    <button
                                        type="button"
                                        role="listitem"
                                        class=format!("nd-minimap-item lvl-{lvl}")
                                        class:active=is_active
                                        title=title
                                        aria-current=move || is_active().then_some("true")
                                        on:click=move |_| jump(idx)
                                    >
                                        {label}
                                    </button>
                                }
                            }).collect_view()}
                        </div>
                    </div>
                </nav>
            })
        }}
    }
}
