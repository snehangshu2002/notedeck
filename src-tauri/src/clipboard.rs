//! The picture on the system clipboard, for WebKitGTK, which does not give it to the page.

use tauri::ipc::Response;
use tauri::AppHandle;

/// The clipboard's picture as PNG; empty when there is none (always on other systems, where the
/// page gets pasted pictures itself).
#[tauri::command]
pub async fn clipboard_image(app: AppHandle) -> Result<Response, String> {
    #[cfg(target_os = "linux")]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        app.run_on_main_thread(move || read(tx)).map_err(|e| e.to_string())?;
        let wait = move || rx.recv_timeout(std::time::Duration::from_secs(10)).map_err(|_| "no answer".to_string());
        crate::commands::blocking(wait).await.map(Response::new)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        Ok(Response::new(Vec::<u8>::new()))
    }
}

/// Ask the program that owns the clipboard, without blocking the main thread meanwhile. Its own
/// PNG is taken as it is, so that the same picture pasted twice is stored once.
#[cfg(target_os = "linux")]
fn read(tx: std::sync::mpsc::Sender<Vec<u8>>) {
    let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
    clipboard.request_contents(&gtk::gdk::Atom::intern("image/png"), move |clipboard, selection| {
        let png = selection.data();
        if png.starts_with(b"\x89PNG\r\n\x1a\n") {
            let _ = tx.send(png);
            return;
        }
        clipboard.request_image(move |_, picture| {
            let png = picture.and_then(|p| p.save_to_bufferv("png", &[]).ok());
            let _ = tx.send(png.unwrap_or_default());
        });
    });
}
