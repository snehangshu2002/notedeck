//! What Markdown notes can do besides showing text: follow links, show `![[embeds]]`, tick
//! tasks and keep pasted pictures. Shared by the rendered view and the editor.

use leptos::prelude::*;
use notedeck_types::{BlockItem, BookmarkInfo, EmbedContent, ImageImport, SyncedBlock};
use wasm_bindgen_futures::spawn_local;

use super::text_util::{read_text, render_md};
use crate::dialogs::{confirm_box, toast};
use crate::state::Store;
use crate::tauri::{add_image, invoke, invoke_unit, resolve_embed, resolve_link};
use crate::util::{base_name, esc, ext_of, file_url, fmt_size, parent_path, sleep, toast_err};

/// `page=3` in `#page=3`.
fn page_of(fragment: Option<&str>) -> Option<u32> {
    fragment?.split('&').find_map(|p| p.trim().strip_prefix("page=")?.parse().ok()).filter(|n| *n > 0)
}

fn is_url(target: &str) -> bool {
    let t = target.to_ascii_lowercase();
    ["http://", "https://", "mailto:", "tel:"].iter().any(|s| t.starts_with(s))
}

/// Whether `[[target]]` names a block, `Note#^id`.
fn names_block(target: &str) -> bool {
    target.split('|').next().unwrap_or(target).split_once("#^").is_some_and(|(_, id)| notedeck_types::page::is_block_id(id.trim()))
}

async fn synced_block(root: u32, from: &str, target: &str) -> Result<SyncedBlock, String> {
    invoke("synced_block", &serde_json::json!({ "root": root, "from": from, "target": target })).await
}

/// Open the note a block is in, at the block, which is marked for a moment. `edit`: in the
/// editor, or in the same mode as now.
async fn show_block(store: Store, root: u32, from: &str, target: &str, edit: bool) {
    let block = match synced_block(root, from, target).await {
        Ok(block) => block,
        Err(e) => return toast_err(e),
    };
    if block.path.is_empty() {
        return toast_err(block.error.unwrap_or_default());
    }
    let edit = edit || store.edit.get_untracked();
    let same = store.current_target().is_some_and(|t| t.root == root && t.path == block.path) && store.edit.get_untracked() == edit;
    if !same {
        store.open_entry(root, &block.path, Some(edit)).await;
    }
    if let Some(e) = block.error {
        return toast_err(e);
    }
    // The viewer of the note takes a moment to be there.
    for _ in 0..100 {
        if store.is_current(root, &block.path) {
            if let Some(go) = store.viewer.get_value().and_then(|a| a.goto_line) {
                go(block.line);
                return;
            }
        }
        sleep(50).await;
    }
}

/// "Edit original" of a synced block.
pub fn open_original(store: Store, root: u32, from: String, target: String) {
    spawn_local(async move { show_block(store, root, &from, &target, true).await });
}

/// What synced blocks and bookmarks of the editor of `note` ask for.
pub async fn ask_app(store: Store, root: u32, note: String, what: String, args: serde_json::Value) -> Result<serde_json::Value, String> {
    let text = |key: &str| args.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let json = |v: serde_json::Result<serde_json::Value>| v.map_err(|e| e.to_string());
    match what.as_str() {
        "synced" => json(serde_json::to_value(synced_block(root, &note, &text("target")).await?)),
        "edit-original" => {
            open_original(store, root, note, text("target"));
            Ok(serde_json::Value::Null)
        }
        "blocks" => {
            let list: Vec<BlockItem> = invoke("list_blocks", &serde_json::json!({ "root": root, "path": text("path") })).await?;
            json(serde_json::to_value(list))
        }
        "block-id" => {
            let id: String = invoke("give_block_id", &serde_json::json!({ "root": root, "path": text("path"), "line": args.get("line"), "text": text("text") })).await?;
            Ok(id.into())
        }
        "block-copies" => {
            let count: u32 = invoke("block_copies", &serde_json::json!({ "root": root, "path": note, "id": text("id") })).await?;
            Ok(count.into())
        }
        "bookmark" => {
            let info: BookmarkInfo = invoke("fetch_bookmark", &serde_json::json!({ "url": text("url") })).await?;
            json(serde_json::to_value(info))
        }
        "notice" => {
            toast(text("text"), "info");
            Ok(serde_json::Value::Null)
        }
        _ => Err("Unknown request".into()),
    }
}

/// Follow a link of the note `from`: a web address, `[[wikilink]]` target or relative path.
pub fn open_link(store: Store, root: u32, from: String, target: String) {
    spawn_local(async move {
        if is_url(&target) {
            if let Err(e) = invoke_unit("plugin:opener|open_url", &serde_json::json!({ "url": target })).await {
                toast_err(e);
            }
            return;
        }
        if names_block(&target) {
            return show_block(store, root, &from, &target, false).await;
        }
        match find_target(store, root, &from, &target).await {
            Some((path, page)) => {
                // Reading stays reading and writing stays writing from note to note.
                let note = store.node_info(root, &path).is_some_and(|n| n.kind == "markdown");
                store.open_entry(root, &path, note.then(|| store.edit.get_untracked())).await;
                let Some(page) = page else { return };
                for _ in 0..100 {
                    if let Some(go) = store.viewer.get_value().and_then(|a| a.goto_line) {
                        go(page);
                        break;
                    }
                    sleep(50).await;
                }
            }
            None => offer_to_create(store, root, &from, &target).await,
        }
    });
}

async fn find_target(store: Store, root: u32, from: &str, target: &str) -> Option<(String, Option<u32>)> {
    if let Ok(Some(r)) = resolve_link(root, from, target).await {
        return Some((r.path, page_of(r.fragment.as_deref())));
    }
    // Libraries without an index (SSH) and files the index leaves out: look in the tree.
    let (path, fragment) = match target.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (target, None),
    };
    let path = path.trim();
    let near = join(parent_path(from), path)?;
    [near.clone(), path.to_string(), format!("{near}.md"), format!("{path}.md")]
        .into_iter()
        .find(|p| !p.is_empty() && store.node_info(root, p).is_some())
        .map(|p| (p, page_of(fragment)))
}

/// `dir/rel` with `.` and `..` resolved; None when it leaves the library.
fn join(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

async fn offer_to_create(store: Store, root: u32, from: &str, target: &str) {
    if store.is_loose(root) {
        toast(crate::files::ONLY_THIS_FILE, "info");
        return;
    }
    let path = target.split('#').next().unwrap_or("").trim().trim_matches('/');
    let ext = ext_of(path);
    if path.is_empty() || path.split('/').any(|p| p == "..") || !matches!(ext.as_str(), "" | "md" | "markdown") {
        toast(format!("\u{201c}{target}\u{201d} is not in this folder"), "error");
        return;
    }
    let name = base_name(path).to_string();
    // A folder named in the link is used when it exists; else the note goes next to this one.
    let dir = parent_path(path);
    let parent = if !dir.is_empty() && store.node_info(root, dir).is_some_and(|n| n.is_dir) {
        dir.to_string()
    } else {
        parent_path(from).to_string()
    };
    let place = if parent.is_empty() { "the top folder".to_string() } else { format!("\u{201c}{parent}\u{201d}") };
    let msg = format!("There is no note called \u{201c}{name}\u{201d} yet. Create it in {place}?");
    if !confirm_box("Create note", &msg, "Create", false).await {
        return;
    }
    let args = serde_json::json!({ "root": root, "parent": parent, "name": name, "kind": "md" });
    match invoke::<_, String>("create_note", &args).await {
        Ok(path) => {
            store.load_tree(root).await;
            store.open_entry(root, &path, Some(true)).await;
        }
        Err(e) => toast_err(e),
    }
}

/// Those of `targets` that lead nowhere.
pub async fn missing_links(store: Store, root: u32, from: &str, targets: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for t in targets {
        if find_target(store, root, from, &t).await.is_none() {
            out.push(t);
        }
    }
    out
}

fn missing(text: &str) -> String {
    format!(r#"<span class="nd-embed-missing">{}</span>"#, esc(text))
}

/// Markup for `![[target]]`. `in_app`: for the editor, which is part of the app's own page and
/// so must never get HTML out of a note (it shows the note's text instead).
pub async fn embed_html(root: u32, from: &str, raw: &str, in_app: bool) -> String {
    if names_block(raw) {
        return synced_html(root, from, raw, in_app).await;
    }
    let (target, fragment) = match raw.split_once('#') {
        Some((t, f)) => (t.trim(), Some(f.trim()).filter(|f| !f.is_empty())),
        None => (raw.trim(), None),
    };
    let ec = match resolve_embed(root, target, fragment).await {
        Ok(ec) => ec,
        Err(e) => return missing(&format!("Cannot show {raw}: {e}")),
    };
    if ec.kind == "image" {
        return format!(
            r#"<img class="nd-embed-img" src="{}" alt="{}">"#,
            esc(&file_url(root, &ec.target, "")),
            esc(base_name(&ec.target))
        );
    }
    if matches!(ec.kind.as_str(), "video" | "audio" | "file") {
        return file_card(root, &ec);
    }
    let body = match ec.kind.as_str() {
        "sheet" => format!("<div>{}</div>", ec.html.clone().unwrap_or_default()),
        "latex" => latex(ec.latex.as_deref().unwrap_or_default(), in_app),
        "pdf" => pdf(&ec),
        "html" => {
            let path = ec.iframe_path.as_deref().unwrap_or(&ec.target);
            format!(
                r#"<iframe sandbox="allow-scripts" referrerpolicy="no-referrer" src="{}"></iframe>"#,
                esc(&file_url(root, path, ""))
            )
        }
        "markdown" => match read_text(root, &ec.target).await {
            Ok(text) => note(&text, ec.fragment.as_deref(), in_app).await,
            Err(e) => return missing(&format!("Cannot show {raw}: {e}")),
        },
        _ => {
            let why = ec.error.unwrap_or_else(|| "not found".into());
            return missing(&format!("{raw}: {why}"));
        }
    };
    let title = match &ec.fragment {
        Some(f) if ec.kind != "pdf" && !f.is_empty() => format!("{} \u{203a} {f}", base_name(&ec.target)),
        _ => base_name(&ec.target).to_string(),
    };
    format!(
        r#"<span class="nd-embed-card"><header title="Open {}">{}</header>{body}</span>"#,
        esc(&ec.target),
        esc(&title)
    )
}

/// A copy of a block: drawn for the rendered note; in the editor of a normal note, which may
/// not hold HTML from a file, its Markdown.
async fn synced_html(root: u32, from: &str, target: &str, in_app: bool) -> String {
    let block = match synced_block(root, from, target).await {
        Ok(block) => block,
        Err(e) => return missing(&e),
    };
    if in_app {
        let shown = match &block.error {
            Some(e) => missing(e),
            None => format!("<pre>{}</pre>", esc(&block.markdown)),
        };
        return format!(r#"<span class="nd-embed-card"><header title="Open the original">{}</header>{shown}</span>"#, esc(target));
    }
    format!(
        r##"<div class="nd-synced-body">{}</div><span class="nd-synced-bar"><a href="#" data-edit-original="{}">Edit original</a></span>"##,
        block.html,
        esc(target)
    )
}

/// A player for a video or sound file, or a card with the name and size of any other file.
fn file_card(root: u32, ec: &EmbedContent) -> String {
    let name = esc(base_name(&ec.target));
    let (class, body) = match ec.kind.as_str() {
        // `export.rs` turns exactly this markup into a link.
        kind @ ("video" | "audio") => (
            "nd-media",
            format!(r#"<{kind} class="nd-{kind}" controls preload="metadata" src="{}"></{kind}>"#, esc(&file_url(root, &ec.target, ""))),
        ),
        _ => {
            let ext = ext_of(&ec.target).to_uppercase();
            let kind = if ext.is_empty() { "File".to_string() } else { format!("{ext} file") };
            let size = ec.size.map(|n| format!("{} \u{b7} ", fmt_size(n))).unwrap_or_default();
            ("nd-file", format!(r#"<span class="nd-file-info">{size}{}</span>"#, esc(&kind)))
        }
    };
    format!(r#"<span class="nd-embed-card {class}"><header title="Open {}">{name}</header>{body}</span>"#, esc(&ec.target))
}

fn latex(src: &str, in_app: bool) -> String {
    let t = src.trim();
    let math = ["equation", "align", "gather"].iter().any(|e| t.starts_with(&format!("\\begin{{{e}")));
    if math && !in_app {
        // KaTeX has no \label.
        let mut tex = t.to_string();
        while let Some(a) = tex.find("\\label{") {
            let Some(b) = tex[a..].find('}') else { break };
            tex.replace_range(a..=a + b, "");
        }
        return format!(r#"<div><span data-math-style="display">{}</span></div>"#, esc(&tex));
    }
    format!("<pre>{}</pre>", esc(t))
}

fn pdf(ec: &EmbedContent) -> String {
    let mut out = format!("<div>Page {}", ec.page.unwrap_or(1));
    if let Some(q) = ec.annot_quote.as_deref().filter(|q| !q.is_empty()) {
        out.push_str(&format!("<blockquote>{}</blockquote>", esc(q)));
    }
    if let Some(c) = ec.annot_comment.as_deref().filter(|c| !c.is_empty()) {
        out.push_str(&esc(c));
    }
    out + "</div>"
}

/// A whole note, or the section under one heading.
async fn note(text: &str, heading: Option<&str>, in_app: bool) -> String {
    let mut part = text.to_string();
    if let Some(h) = heading {
        if let Ok(r) = render_md(text).await {
            let at = r.outline.iter().position(|o| o.text.trim().eq_ignore_ascii_case(h) || o.slug == h);
            if let Some(i) = at {
                let from = r.outline[i].line.max(1) - 1;
                let to = r.outline[i + 1..].iter().find(|o| o.level <= r.outline[i].level).map(|o| o.line.max(1) - 1);
                let n = to.unwrap_or(usize::MAX).saturating_sub(from);
                part = text.lines().skip(from).take(n).collect::<Vec<_>>().join("\n");
            }
        }
    }
    if in_app {
        return format!("<pre>{}</pre>", esc(part.trim()));
    }
    match render_md(&part).await {
        // Tasks of another file can't be ticked here.
        Ok(r) => format!("<div>{}</div>", r.html.replace(r#"class="nd-task""#, "")),
        Err(e) => missing(&e),
    }
}

/// `text` with the task on `line` (1-based) ticked or unticked; None when there is no task on
/// that line or it already is in the other state.
pub fn flip_task(text: &str, line: usize, checked: bool) -> Option<String> {
    let start: usize = text.split_inclusive('\n').take(line.checked_sub(1)?).map(str::len).sum();
    let row = text[start..].split_inclusive('\n').next()?;
    let rest = row.trim_start_matches([' ', '\t', '>']);
    let after = match rest.strip_prefix(['-', '*', '+']) {
        Some(r) => r,
        None => rest.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix(['.', ')'])?,
    };
    let inner = after.trim_start_matches([' ', '\t']).strip_prefix('[')?;
    let was = inner.chars().next()?;
    if !inner[was.len_utf8()..].starts_with(']') || (was == ' ') != checked {
        return None;
    }
    let at = start + row.len() - inner.len();
    Some(format!("{}{}{}", &text[..at], if checked { 'x' } else { ' ' }, &text[at + was.len_utf8()..]))
}

/// Store a pasted picture for `note`; returns the link destination, or '' when it failed.
pub async fn save_pasted_image(root: u32, note: &str, ext: &str, bytes: &js_sys::Uint8Array) -> String {
    let d = js_sys::Date::new_0();
    let stem: String = base_name(note)
        .rsplit_once('.')
        .map_or(base_name(note), |(s, _)| s)
        .chars()
        .map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    // The app adds " (2)" and so on when the name is taken.
    let name = format!(
        "{}-{:04}{:02}{:02}-{:02}{:02}{:02}.{ext}",
        stem.trim_matches('-'),
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date(),
        d.get_hours(),
        d.get_minutes(),
        d.get_seconds()
    );
    match add_image(root, note, &name, bytes).await {
        Ok(link) => link,
        Err(e) => {
            toast_err(format!("Cannot save the picture: {e}"));
            String::new()
        }
    }
}

/// Picture files dropped from the file manager: store them for `note`, report what failed and
/// return the link destinations.
pub async fn add_dropped_images(root: u32, note: &str, paths: Vec<String>) -> Vec<String> {
    match invoke::<_, ImageImport>("add_image_files", &serde_json::json!({ "root": root, "note": note, "paths": paths })).await {
        Ok(done) => {
            for e in done.errors {
                toast_err(e);
            }
            done.links
        }
        Err(e) => {
            toast_err(format!("Cannot add the pictures: {e}"));
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flips_only_the_task_on_the_line() {
        let t = "# T\r\n- [ ] a\r\n> 1. [x] b\n- [X] c";
        assert_eq!(flip_task(t, 2, true).unwrap(), t.replace("[ ]", "[x]"));
        assert_eq!(flip_task(t, 3, false).unwrap(), t.replace("[x]", "[ ]"));
        assert_eq!(flip_task(t, 4, false).unwrap(), t.replace("[X]", "[ ]"));
        for (line, on) in [(0, true), (1, true), (2, false), (3, true), (5, true)] {
            assert_eq!(flip_task(t, line, on), None, "{line} {on}");
        }
    }

    #[test]
    fn joins_inside_the_library_only() {
        assert_eq!(join("a/b", "../c.md").as_deref(), Some("a/c.md"));
        assert_eq!(join("", "../c.md"), None);
    }
}
