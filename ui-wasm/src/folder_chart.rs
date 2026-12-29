//! The Chart folder view: a bar, line or donut chart of the grouped files, drawn as SVG.

use leptos::prelude::*;
use notedeck_types::FolderViewRow;

use crate::folder_groups::{bar_step, groups, label_lines, short, slices, Measure, Slice};
use crate::folder_views::{group_control, row_formula_ctx, sentence, ViewCtx};
use crate::table_formulas::{eval_formula, format_number, parse_formula, parse_number};

const KINDS: [(&str, &str); 4] = [("bar", "Bar"), ("hbar", "Horizontal bar"), ("line", "Line"), ("donut", "Donut")];

const COLORS: [&str; 12] = [
    "var(--accent)",
    "var(--dot-pdf)",
    "var(--dot-md)",
    "var(--dot-tex)",
    "var(--fav)",
    "var(--fg-muted)",
    "color-mix(in srgb, var(--accent) 50%, var(--bg))",
    "color-mix(in srgb, var(--dot-pdf) 50%, var(--bg))",
    "color-mix(in srgb, var(--dot-md) 50%, var(--bg))",
    "color-mix(in srgb, var(--dot-tex) 50%, var(--bg))",
    "color-mix(in srgb, var(--fav) 50%, var(--bg))",
    "var(--border-strong)",
];

fn shown(v: f64) -> String {
    format_number((v * 100.0).round() / 100.0)
}

/// Upright bars or a line, around a zero line.
fn upright(data: &[Slice], line: bool) -> AnyView {
    const PLOT: f64 = 220.0;
    let (step, max) = bar_step(data);
    let labels: Vec<Vec<String>> = data.iter().map(|s| label_lines(&s.label, max)).collect();
    let height = PLOT + if labels.iter().any(|l| l.len() > 1) { 80.0 } else { 66.0 };
    let bar = (step * 0.625).min(64.0);
    let width = (data.len() as f64 * step).max(384.0);
    let hi = data.iter().map(|s| s.value).fold(0.0, f64::max);
    let lo = data.iter().map(|s| s.value).fold(0.0, f64::min);
    let span = if hi - lo > 0.0 { hi - lo } else { 1.0 };
    let y = move |v: f64| 20.0 + (hi - v) / span * PLOT;
    let x = |i: usize| i as f64 * step + step / 2.0;
    let points = data.iter().enumerate().map(|(i, s)| format!("{},{}", x(i), y(s.value))).collect::<Vec<_>>().join(" ");
    let marks = data
        .iter()
        .zip(labels)
        .enumerate()
        .map(|(i, (s, label))| {
            let (cx, top) = (x(i), y(s.value.max(0.0)));
            let text = format!("{}: {}", s.label, shown(s.value));
            let label_y = if s.value < 0.0 { y(s.value) + 14.0 } else { y(s.value) - 6.0 };
            view! {
                <g class="fdb-mark">
                    <title>{text}</title>
                    {if line {
                        view! { <circle cx=cx cy=y(s.value) r="4" class="fdb-fill"/> }.into_any()
                    } else {
                        view! { <rect x=cx - bar / 2.0 y=top width=bar height=(s.value.abs() / span * PLOT).max(1.0) rx="3" class="fdb-fill"/> }.into_any()
                    }}
                    <text x=cx y=label_y class="fdb-value" text-anchor="middle">{shown(s.value)}</text>
                    <text y=PLOT + 56.0 class="fdb-axis" text-anchor="middle">
                        {label.into_iter().enumerate().map(|(n, l)| view! { <tspan x=cx dy=if n == 0 { 0 } else { 14 }>{l}</tspan> }).collect_view()}
                    </text>
                </g>
            }
        })
        .collect_view();
    view! {
        <svg viewBox=format!("0 0 {width} {height}") style=format!("width:{width}px") aria-hidden="true">
            <line x1="0" x2=width y1=y(0.0) y2=y(0.0) class="fdb-zero"/>
            {(line && data.len() > 1).then(|| view! { <polyline points=points class="fdb-line"/> })}
            {marks}
        </svg>
    }
    .into_any()
}

fn sideways(data: &[Slice]) -> AnyView {
    const ROW: f64 = 30.0;
    const LABEL: f64 = 130.0;
    const PLOT: f64 = 390.0;
    let hi = data.iter().map(|s| s.value).fold(0.0, f64::max);
    let lo = data.iter().map(|s| s.value).fold(0.0, f64::min);
    let span = if hi - lo > 0.0 { hi - lo } else { 1.0 };
    // Room for the value at both ends of the zero line.
    let left = if lo < 0.0 { 50.0 } else { 0.0 };
    let x = move |v: f64| LABEL + left + (v - lo) / span * (PLOT - left - 50.0);
    let height = data.len() as f64 * ROW + 8.0;
    let marks = data
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let top = i as f64 * ROW + 6.0;
            let text = format!("{}: {}", s.label, shown(s.value));
            let (from, to) = (x(s.value.min(0.0)), x(s.value.max(0.0)));
            let (value_x, anchor) = if s.value < 0.0 { (from - 6.0, "end") } else { (to + 6.0, "start") };
            view! {
                <g class="fdb-mark">
                    <title>{text}</title>
                    <text x=LABEL - 8.0 y=top + 14.0 class="fdb-axis" text-anchor="end">{short(&s.label, 18)}</text>
                    <rect x=from y=top width=(to - from).max(1.0) height="19" rx="3" class="fdb-fill"/>
                    <text x=value_x y=top + 14.0 class="fdb-value" text-anchor=anchor>{shown(s.value)}</text>
                </g>
            }
        })
        .collect_view();
    view! {
        <svg class="fdb-hbar" viewBox=format!("0 0 {} {height}", LABEL + PLOT) aria-hidden="true">
            <line x1=x(0.0) x2=x(0.0) y1="0" y2=height class="fdb-zero"/>
            {marks}
        </svg>
    }
    .into_any()
}

/// A donut with its values in a list beside it. Only values above zero have a share.
fn donut(data: &[Slice]) -> AnyView {
    let data: Vec<&Slice> = data.iter().filter(|s| s.value > 0.0).collect();
    let total: f64 = data.iter().map(|s| s.value).sum();
    if total <= 0.0 {
        return view! { <div class="fdb-empty">"A donut needs values above zero."</div> }.into_any();
    }
    let point = |turn: f64, r: f64| {
        let a = turn * std::f64::consts::TAU;
        (100.0 + r * a.sin(), 100.0 - r * a.cos())
    };
    let mut before = 0.0;
    let arcs = data
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let from = before / total;
            before += s.value;
            // A whole circle can't be drawn as one arc, so stop just short of it.
            let to = (before / total).min(from + 0.99999);
            let large = u8::from(to - from > 0.5);
            let ((x1, y1), (x2, y2), (x3, y3), (x4, y4)) = (point(from, 90.0), point(to, 90.0), point(to, 55.0), point(from, 55.0));
            let d = format!("M{x1} {y1}A90 90 0 {large} 1 {x2} {y2}L{x3} {y3}A55 55 0 {large} 0 {x4} {y4}Z");
            let text = format!("{}: {}", s.label, shown(s.value));
            view! { <path d=d style=format!("fill:{}", COLORS[i % COLORS.len()]) class="fdb-slice"><title>{text}</title></path> }
        })
        .collect_view();
    let legend = data
        .iter()
        .enumerate()
        .map(|(i, s)| {
            view! {
                <li>
                    <span class="fdb-swatch" style=format!("background:{}", COLORS[i % COLORS.len()]) aria-hidden="true"></span>
                    <span class="fdb-legend-name">{s.label.clone()}</span>
                    <strong>{shown(s.value)}</strong>
                    <span class="muted">{format!("{}%", shown(s.value / total * 100.0))}</span>
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="fdb-donut">
            <svg viewBox="0 0 200 200" aria-hidden="true">
                {arcs}
                <text x="100" y="106" class="fdb-total" text-anchor="middle">{shown(total)}</text>
            </svg>
            <ul>{legend}</ul>
        </div>
    }
    .into_any()
}

#[component]
pub fn ChartView(ctx: ViewCtx, rows: Vec<FolderViewRow>, keys: Vec<String>, prop: String) -> impl IntoView {
    let cfg = ctx.cfg.get_untracked();
    let kind = KINDS.iter().find(|k| k.0 == cfg.chart).map_or("bar", |k| k.0);
    let measure = Measure::from_key(&cfg.chart_measure);
    // The numbers that can be measured: properties, then formulas.
    let choices: Vec<(String, String)> = keys
        .iter()
        .map(|k| (k.clone(), sentence(k)))
        .chain(cfg.formulas.iter().map(|f| (format!("formula:{}", f.id), f.name.clone())))
        .collect();
    let is_number = |key: &str| rows.iter().any(|r| r.props.get(key).is_some_and(|v| parse_number(v).is_some()));
    let value = choices
        .iter()
        .find(|c| c.0 == cfg.chart_value)
        .or_else(|| choices.iter().find(|c| is_number(&c.0)))
        .or_else(|| choices.first())
        .cloned()
        .unwrap_or_default();
    let values: Vec<String> = match value.0.strip_prefix("formula:") {
        Some(id) => {
            let expr = cfg.formulas.iter().find(|f| f.id == id).and_then(|f| parse_formula(&f.expr).ok());
            rows.iter()
                .map(|r| expr.as_ref().and_then(|e| eval_formula(e, &row_formula_ctx(r)).ok()).map(|v| v.to_display()).unwrap_or_default())
                .collect()
        }
        None => rows.iter().map(|r| r.props.get(&value.0).cloned().unwrap_or_default()).collect(),
    };
    let grouped = groups(&rows, &prop, &[], cfg.empty_last, false);
    let data = slices(&grouped, &prop, &values, measure);

    let what = match measure {
        Measure::Count => "Number of files".to_string(),
        Measure::Sum => format!("Sum of {}", value.1),
        Measure::Avg => format!("Average of {}", value.1),
    };
    let summary = format!(
        "{what} by {prop}. {}",
        data.iter().map(|s| format!("{}: {}", s.label, shown(s.value))).collect::<Vec<_>>().join(", ")
    );
    let chart = if data.is_empty() {
        view! { <div class="fdb-empty">"There are no numbers to draw."</div> }.into_any()
    } else {
        match kind {
            "hbar" => sideways(&data),
            "line" => upright(&data, true),
            "donut" => donut(&data),
            _ => upright(&data, false),
        }
    };

    view! {
        <div class="fdb-toolbar">
            {group_control(ctx, &keys, &prop)}
            <label class="fdb-pick">
                <span>"Chart"</span>
                <select class="fdb-select" on:change=move |ev| {
                    let v = event_target_value(&ev);
                    ctx.update(|c| c.chart = v);
                }>
                    {KINDS.iter().map(|(k, l)| view! { <option value=*k selected=*k == kind>{*l}</option> }).collect_view()}
                </select>
            </label>
            <label class="fdb-pick">
                <span>"Show"</span>
                <select class="fdb-select" on:change=move |ev| {
                    let v = event_target_value(&ev);
                    ctx.update(|c| c.chart_measure = v);
                }>
                    {Measure::ALL.iter().map(|(m, k, l)| view! { <option value=*k selected=*m == measure>{*l}</option> }).collect_view()}
                </select>
            </label>
            {(measure != Measure::Count).then(|| view! {
                <label class="fdb-pick">
                    <span>"Of"</span>
                    <select class="fdb-select" on:change=move |ev| {
                        let v = event_target_value(&ev);
                        ctx.update(|c| c.chart_value = v);
                    }>
                        {choices.into_iter().map(|(k, l)| {
                            let on = k == value.0;
                            view! { <option value=k selected=on>{l}</option> }
                        }).collect_view()}
                    </select>
                </label>
            })}
        </div>
        <figure class="fdb-chart">
            <figcaption>{format!("{what} by {prop}")}</figcaption>
            <div class="fdb-chart-plot" role="img" aria-label=summary>{chart}</div>
        </figure>
    }
}
