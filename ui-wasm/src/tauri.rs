//! Tauri IPC from WASM: `invoke` and `listen` through `window.__TAURI__` (`withGlobalTauri`).
//!
//! Arguments are serialized with serde-wasm-bindgen in JSON-compatible mode (maps become plain
//! objects), so commands receive exactly what the JS UI sends. Tauri expects camelCase argument
//! names for snake_case Rust parameters (`sheetIndex` for `sheet_index`), as in the JS UI.

use serde::de::DeserializeOwned;
use serde::Serialize;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["__TAURI__", "core"], js_name = invoke, catch)]
    async fn invoke_raw(cmd: &str, args: JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = ["__TAURI__", "event"], js_name = listen, catch)]
    async fn listen_raw(event: &str, handler: &Closure<dyn FnMut(JsValue)>, options: &JsValue) -> Result<JsValue, JsValue>;
}

fn to_js<A: Serialize>(args: &A) -> Result<JsValue, String> {
    args.serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .map_err(|e| format!("cannot encode arguments: {e}"))
}

fn err_text(e: JsValue) -> String {
    e.as_string().unwrap_or_else(|| format!("{e:?}"))
}

/// Call a Tauri command and decode its JSON result.
pub async fn invoke<A: Serialize, T: DeserializeOwned>(cmd: &str, args: &A) -> Result<T, String> {
    let v = invoke_raw(cmd, to_js(args)?).await.map_err(err_text)?;
    serde_wasm_bindgen::from_value(v).map_err(|e| format!("{cmd}: cannot decode result: {e}"))
}

/// Call a Tauri command whose result is ignored (or `()`).
pub async fn invoke_unit<A: Serialize>(cmd: &str, args: &A) -> Result<(), String> {
    invoke_raw(cmd, to_js(args)?).await.map(|_| ()).map_err(err_text)
}

/// Call a command that returns raw bytes (`tauri::ipc::Response`), e.g. `read_file`.
pub async fn invoke_bytes<A: Serialize>(cmd: &str, args: &A) -> Result<js_sys::Uint8Array, String> {
    let v = invoke_raw(cmd, to_js(args)?).await.map_err(err_text)?;
    Ok(js_sys::Uint8Array::new(&v))
}

/// Store a pasted picture (`add_image` takes the bytes as the request body); returns the
/// Markdown link destination.
pub async fn add_image(root: u32, note: &str, name: &str, bytes: &js_sys::Uint8Array) -> Result<String, String> {
    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = ["__TAURI__", "core"], js_name = invoke, catch)]
        async fn invoke_body(cmd: &str, body: &js_sys::Uint8Array, options: &JsValue) -> Result<JsValue, JsValue>;
    }
    let encode = |s: &str| String::from(js_sys::encode_uri_component(s));
    let headers = serde_json::json!({ "root": root.to_string(), "note": encode(note), "name": encode(name) });
    let opts = to_js(&serde_json::json!({ "headers": headers }))?;
    let link = invoke_body("add_image", bytes, &opts).await.map_err(err_text)?;
    link.as_string().ok_or_else(|| "No link was returned".into())
}

/// Subscribe to a backend event; the handler gets the event's `payload`. The listener lives
/// for the rest of the app (the closure is leaked on purpose, like the JS UI's listeners).
pub async fn listen<F: FnMut(JsValue) + 'static>(event: &str, handler: F) -> Result<(), String> {
    listen_with(event, handler, &JsValue::UNDEFINED).await
}

/// Like `listen`, but only for events aimed at this window (drag and drop): a plain
/// listener also hears those of the other windows.
pub async fn listen_here<F: FnMut(JsValue) + 'static>(event: &str, handler: F) -> Result<(), String> {
    let label = window_target().map(|t| t.label).unwrap_or_else(|| "main".into());
    listen_with(event, handler, &to_js(&serde_json::json!({ "target": { "kind": "Webview", "label": label } }))?).await
}

/// What a window opened by `open_tab_window` was created to show (`window.__ND_OPEN`).
#[derive(serde::Deserialize, Clone)]
pub struct WindowTarget {
    pub label: String,
    pub root: u32,
    pub path: String,
}

/// None in the main window.
pub fn window_target() -> Option<WindowTarget> {
    let v = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("__ND_OPEN")).ok()?;
    if v.is_undefined() {
        return None;
    }
    serde_wasm_bindgen::from_value(v).ok()
}

async fn listen_with<F: FnMut(JsValue) + 'static>(event: &str, mut handler: F, options: &JsValue) -> Result<(), String> {
    let cb = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
        let payload = js_sys::Reflect::get(&ev, &JsValue::from_str("payload")).unwrap_or(JsValue::NULL);
        handler(payload);
    });
    listen_raw(event, &cb, options).await.map_err(err_text)?;
    cb.forget();
    Ok(())
}

/// Empty argument object for commands without parameters.
#[derive(Serialize)]
pub struct NoArgs {}

#[derive(Serialize)]
struct LinkTargetArgs<'a> {
    root: u32,
    query: &'a str,
}

/// Query indexed files matching `query` for `[[wikilink]]` autocomplete.
pub async fn list_link_targets(root: u32, query: &str) -> Result<Vec<notedeck_types::LinkTarget>, String> {
    invoke("list_link_targets", &LinkTargetArgs { root, query }).await
}

#[derive(Serialize)]
struct BacklinkArgs<'a> {
    root: u32,
    path: &'a str,
}

/// Incoming links (backlinks) pointing to `path`.
pub async fn get_backlinks(root: u32, path: &str) -> Result<Vec<notedeck_types::Backlink>, String> {
    invoke("get_backlinks", &BacklinkArgs { root, path }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResolveLinkArgs<'a> {
    root: u32,
    from_path: &'a str,
    raw_target: &'a str,
}

/// Resolve a `[[wikilink]]` target (including optional `#fragment`) relative to `from_path`.
pub async fn resolve_link(
    root: u32,
    from_path: &str,
    raw_target: &str,
) -> Result<Option<notedeck_types::ResolvedLink>, String> {
    invoke("resolve_link", &ResolveLinkArgs { root, from_path, raw_target }).await
}

#[derive(Serialize)]
struct RootArg {
    root: u32,
}

/// Force-directed graph data for all resolved links in `root`.
pub async fn get_graph_data(root: u32) -> Result<notedeck_types::GraphData, String> {
    invoke("get_graph_data", &RootArg { root }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderViewQuery<'a> {
    pub root: u32,
    pub folder_path: &'a str,
    pub include_subfolders: Option<bool>,
    pub filter_ext: Option<&'a str>,
    pub filter_tag: Option<&'a str>,
    pub sort_by: Option<&'a str>,
    pub sort_dir: Option<&'a str>,
}

/// Query folder-as-a-database rows, properties, tags, and extensions.
pub async fn query_folder_view(q: &FolderViewQuery<'_>) -> Result<notedeck_types::FolderViewResult, String> {
    invoke("query_folder_view", q).await
}

#[derive(Serialize)]
struct UpdatePropArgs<'a> {
    root: u32,
    path: &'a str,
    key: &'a str,
    value: &'a str,
}

/// Update (or delete when `value` is blank) a YAML frontmatter / sidecar property.
pub async fn update_note_property(root: u32, path: &str, key: &str, value: &str) -> Result<(), String> {
    invoke_unit("update_note_property", &UpdatePropArgs { root, path, key, value }).await
}

#[derive(Serialize)]
struct RelationArgs<'a> {
    root: u32,
    links: &'a [notedeck_types::RelationLink],
}

/// The files that `[[links]]` in properties lead to, in the order asked.
pub async fn resolve_relations(root: u32, links: &[notedeck_types::RelationLink]) -> Result<Vec<Option<notedeck_types::RelationNote>>, String> {
    invoke("resolve_relations", &RelationArgs { root, links }).await
}

#[derive(Serialize)]
struct SetTagsArgs<'a> {
    root: u32,
    path: &'a str,
    tags: &'a [String],
}

thread_local! {
    /// The end of the last tag or favorite change that was started.
    static LAST_MARK: std::cell::RefCell<Option<crate::util::Receiver<()>>> = const { std::cell::RefCell::new(None) };
}

/// Held while a change of tags or favorites is under way.
struct MarkTurn(Option<crate::util::Sender<()>>);

impl Drop for MarkTurn {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            tx.send(());
        }
    }
}

/// The backend runs commands side by side, and a change of tags replaces the whole list: they
/// are sent one after another, in the order they were asked for.
async fn mark_turn() -> MarkTurn {
    let (tx, rx) = crate::util::oneshot();
    let turn = MarkTurn(Some(tx));
    let before = LAST_MARK.with(|l| l.borrow_mut().replace(rx));
    if let Some(before) = before {
        before.await;
    }
    turn
}

/// Replace the tags on a file. Returns the tags it has then.
pub async fn set_tags(root: u32, path: &str, tags: &[String]) -> Result<Vec<String>, String> {
    let _turn = mark_turn().await;
    invoke("set_tags", &SetTagsArgs { root, path, tags }).await
}

/// Returns whether the file is a favorite now.
pub async fn toggle_favorite(root: u32, path: &str) -> Result<bool, String> {
    let _turn = mark_turn().await;
    invoke("toggle_favorite", &serde_json::json!({"root": root, "path": path})).await
}

#[derive(Serialize)]
struct ResolveEmbedArgs<'a> {
    root: u32,
    target: &'a str,
    fragment: Option<&'a str>,
}

/// Resolve a cross-format `![[target#fragment]]` embed.
pub async fn resolve_embed(
    root: u32,
    target: &str,
    fragment: Option<&str>,
) -> Result<notedeck_types::EmbedContent, String> {
    invoke("resolve_embed", &ResolveEmbedArgs { root, target, fragment }).await
}

/// List non-destructive PDF annotations for `path`.
pub async fn list_pdf_annotations(root: u32, path: &str) -> Result<Vec<notedeck_types::PdfAnnotation>, String> {
    invoke("list_pdf_annotations", &BacklinkArgs { root, path }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddPdfAnnotArgs<'a> {
    root: u32,
    path: &'a str,
    page: i64,
    rect_json: &'a str,
    quote: &'a str,
    comment: &'a str,
    color: &'a str,
}

/// Create a non-destructive PDF annotation and sync `<file>.notes.md`.
pub async fn add_pdf_annotation(
    root: u32,
    path: &str,
    page: i64,
    rect_json: &str,
    quote: &str,
    comment: &str,
    color: &str,
) -> Result<notedeck_types::PdfAnnotation, String> {
    invoke("add_pdf_annotation", &AddPdfAnnotArgs { root, path, page, rect_json, quote, comment, color }).await
}

#[derive(Serialize)]
struct UpdatePdfAnnotArgs<'a> {
    root: u32,
    id: &'a str,
    comment: &'a str,
    color: &'a str,
}

/// Update comment/color on a PDF annotation and sync `<file>.notes.md`.
pub async fn update_pdf_annotation(
    root: u32,
    id: &str,
    comment: &str,
    color: &str,
) -> Result<notedeck_types::PdfAnnotation, String> {
    invoke("update_pdf_annotation", &UpdatePdfAnnotArgs { root, id, comment, color }).await
}

#[derive(Serialize)]
struct DeletePdfAnnotArgs<'a> {
    root: u32,
    id: &'a str,
}

/// Delete a PDF annotation and sync `<file>.notes.md`.
pub async fn delete_pdf_annotation(root: u32, id: &str) -> Result<(), String> {
    invoke_unit("delete_pdf_annotation", &DeletePdfAnnotArgs { root, id }).await
}

#[derive(Serialize)]
struct SheetLatexArgs<'a> {
    root: u32,
    path: &'a str,
    sheet: &'a str,
    range: &'a str,
}

/// Convert a spreadsheet range into a LaTeX `booktabs` tabular block.
pub async fn sheet_range_to_latex(root: u32, path: &str, sheet: &str, range: &str) -> Result<String, String> {
    invoke("sheet_range_to_latex", &SheetLatexArgs { root, path, sheet, range }).await
}

/// Regenerate `% notedeck:table ...` blocks inside a `.tex` file.
pub async fn refresh_latex_tables(
    root: u32,
    path: &str,
) -> Result<notedeck_types::LatexTableRefreshResult, String> {
    invoke("refresh_latex_tables", &BacklinkArgs { root, path }).await
}
