//! The Timeline folder view: one bar per file on a day axis.

use leptos::prelude::*;
use notedeck_types::{date_of, day_number, weekday, FolderViewRow};

use crate::folder_groups::{bar, day_range, month_marks, parse_day, span_text, spans, Span, Zoom};
use crate::folder_views::{row_title, sentence, ViewCtx};
use crate::util::kind_icon_static;

/// Width of the column of names, as in the CSS.
const NAMES: i64 = 220;
/// Rows added at a time, so thousands of files stay quick.
const PAGE: usize = 300;

/// Properties that hold at least one date.
fn date_keys(rows: &[FolderViewRow], keys: &[String]) -> Vec<String> {
    keys.iter().filter(|k| rows.iter().any(|r| r.props.get(*k).is_some_and(|v| parse_day(v).is_some()))).cloned().collect()
}

#[component]
pub fn TimelineView(ctx: ViewCtx, rows: Vec<FolderViewRow>, keys: Vec<String>) -> impl IntoView {
    let cfg = ctx.cfg.get_untracked();
    let dates = date_keys(&rows, &keys);
    if dates.is_empty() {
        return view! {
            <div class="fdb-empty">"Give some files a date property, such as due: 2026-05-01, to see them on a timeline."</div>
        }
        .into_any();
    }
    // The first of `names` that is there.
    let guess = |names: &[&str]| names.iter().find_map(|n| dates.iter().find(|k| k.eq_ignore_ascii_case(n))).cloned();
    let start = Some(cfg.date_start.clone())
        .filter(|k| dates.contains(k))
        .or_else(|| guess(&["start", "start_date", "date", "due"]))
        .unwrap_or_else(|| dates[0].clone());
    // "-" is the choice of no end date; nothing chosen yet means a guess.
    let end = match cfg.date_end.as_str() {
        "-" => String::new(),
        k if dates.iter().any(|d| d == k) => k.to_string(),
        _ => guess(&["end", "end_date", "due"]).filter(|k| *k != start).unwrap_or_default(),
    };
    let zoom = Zoom::from_key(&cfg.zoom);
    let px = zoom.day_px();

    let (dated, undated) = spans(&rows, &start, &end);
    let today = day_number(&crate::tasks::local_today()).unwrap_or_default();
    let range = day_range(&dated, today);
    let width = (range.1 - range.0 + 1) * px;
    let today_x = (range.0..=range.1).contains(&today).then(|| (today - range.0) * px);

    let scroller = NodeRef::<leptos::html::Div>::new();
    let to_today = move || {
        if let (Some(el), Some(x)) = (scroller.get_untracked(), today_x) {
            el.set_scroll_left((x - i64::from(el.client_width() - NAMES as i32) / 3).max(0) as i32);
        }
    };
    Effect::new(move |_| {
        if let Some(el) = scroller.get() {
            let saved = ctx.scroll.get_value().1;
            crate::util::request_frame(move || match saved {
                Some(left) => el.set_scroll_left(left),
                None => to_today(),
            });
        }
    });

    let shown = RwSignal::new(PAGE);
    let rows = StoredValue::new(rows);
    let dated = StoredValue::new(dated);
    let undated = StoredValue::new(undated);

    let months = month_marks(range)
        .into_iter()
        .map(|m| {
            view! {
                <span class="fdb-tl-month" style=format!("left:{}px;width:{}px", m.offset * px, m.days * px)>
                    {(m.days * px >= 50).then(|| view! { <span>{m.label}</span> })}
                </span>
            }
        })
        .collect_view();
    // Day numbers when there is room, Mondays at the middle zoom.
    let days = (zoom != Zoom::Quarter).then(|| {
        (range.0..=range.1)
            .filter(|d| zoom == Zoom::Week || weekday(*d) == 0)
            .map(|d| {
                let number = date_of(d).rsplit('-').next().unwrap_or_default().trim_start_matches('0').to_string();
                view! { <span class="fdb-tl-day" style=format!("left:{}px", (d - range.0) * px)>{number}</span> }
            })
            .collect_view()
    });

    let line = move |span: Span| {
        let (title, path, kind) = rows.with_value(|r| {
            let row = &r[span.row];
            (row_title(row), row.path.clone(), row.kind.clone())
        });
        let (open_name, open_bar) = (path.clone(), path);
        let mut text = format!("{title}: {}", span_text(&span));
        if span.swapped {
            text.push_str(" (the end date is before the start date)");
        }
        let drawn = match bar(&span, range) {
            Some((offset, len)) => view! {
                <button class="fdb-tl-bar" class:fdb-tl-swapped=span.swapped title=text.clone() aria-label=text
                    style=format!("left:{}px;width:{}px", offset * px, (len * px).max(6))
                    on:click=move |_| ctx.open(open_bar.clone())></button>
            }
            .into_any(),
            None => view! { <span class="fdb-tl-outside muted">{format!("{} (outside the days shown)", span_text(&span))}</span> }.into_any(),
        };
        view! {
            <div class="fdb-tl-line">
                <button class="fdb-tl-name" title=title.clone() on:click=move |_| ctx.open(open_name.clone())>
                    {kind_icon_static(&kind)}<span>{title.clone()}</span>
                </button>
                <div class="fdb-tl-track">{drawn}</div>
            </div>
        }
    };

    let property_select = move |label: &'static str, chosen: String, none: bool, set: fn(&mut crate::table_formulas::TableConfig, String)| {
        let options = dates
            .iter()
            .map(|k| view! { <option value=k.clone() selected=*k == chosen>{sentence(k)}</option> })
            .collect_view();
        view! {
            <label class="fdb-pick">
                <span>{label}</span>
                <select class="fdb-select" on:change=move |ev| {
                    let value = event_target_value(&ev);
                    ctx.update(|c| set(c, value));
                }>
                    {none.then(|| view! { <option value="-" selected=chosen.is_empty()>"None"</option> })}
                    {options}
                </select>
            </label>
        }
    };

    let total = dated.with_value(Vec::len);
    let undated_count = undated.with_value(Vec::len);
    view! {
        <div class="fdb-toolbar">
            {property_select("Start", start.clone(), false, |c, v| c.date_start = v)}
            {property_select("End", end.clone(), true, |c, v| c.date_end = v)}
            <div class="fdb-type-pills" role="group" aria-label="Zoom">
                {Zoom::ALL.iter().map(|(z, key, label)| {
                    let on = *z == zoom;
                    view! {
                        <button class="fdb-type-pill" class:active=on aria-pressed=on.to_string()
                            on:click=move |_| {
                                // The new scale starts at today again.
                                ctx.scroll.update_value(|s| s.1 = None);
                                ctx.update(|c| c.zoom = (*key).to_string());
                            }>{*label}</button>
                    }
                }).collect_view()}
            </div>
            <button class="btn small" disabled=today_x.is_none()
                title=if today_x.is_some() { "Scroll to today" } else { "Today is outside the days shown" }
                on:click=move |_| to_today()>"Today"</button>
        </div>
        {(total > 0).then(|| view! {
            <div class="fdb-tl" node_ref=scroller
                on:scroll=move |_| if let Some(el) = scroller.get_untracked() {
                    ctx.scroll.update_value(|s| s.1 = Some(el.scroll_left()));
                }>
                <div class="fdb-tl-canvas" style=format!("width:{}px", NAMES + width)>
                    <div class="fdb-tl-head">
                        <div class="fdb-tl-corner">"Name"</div>
                        <div class="fdb-tl-axis">{months}{days}</div>
                    </div>
                    {today_x.map(|x| view! { <div class="fdb-tl-today" style=format!("left:{}px", NAMES + x + px / 2) title="Today"></div> })}
                    {move || dated.with_value(|d| d.iter().take(shown.get()).map(|s| line(*s)).collect_view())}
                </div>
            </div>
        })}
        {move || (total > shown.get()).then(|| view! {
            <button class="btn small fdb-more" on:click=move |_| shown.update(|n| *n += PAGE)>
                {format!("Show more ({} of {total})", shown.get())}
            </button>
        })}
        {(undated_count > 0).then(|| {
            let limit = RwSignal::new(PAGE);
            view! {
                <section class="fdb-group fdb-undated">
                    <h3>"No date "<span class="fdb-count">{undated_count}</span></h3>
                    {move || undated.with_value(|u| u.iter().take(limit.get()).map(|&i| {
                        let (title, path, kind) = rows.with_value(|r| (row_title(&r[i]), r[i].path.clone(), r[i].kind.clone()));
                        view! {
                            <button class="fdb-row" title=path.clone() on:click=move |_| ctx.open(path.clone())>
                                {kind_icon_static(&kind)}<span class="fdb-row-title">{title}</span>
                            </button>
                        }
                    }).collect_view())}
                    {move || (undated_count > limit.get()).then(|| view! {
                        <button class="btn small fdb-more" on:click=move |_| limit.update(|n| *n += PAGE)>"Show more"</button>
                    })}
                </section>
            }
        })}
    }
    .into_any()
}
