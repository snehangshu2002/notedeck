//! "Share folder" and "Join shared folder" (the work is in the backend's `share.rs`).

use std::collections::HashMap;

use notedeck_types::{MergeQuestion, Root, ShareCheck};
use serde_json::json;

use crate::util::copy_text;
use crate::dialogs::{modal, modal_try, toast_action, Btn, Field, ModalSpec};
use crate::state::Store;
use crate::tauri::invoke;
use notedeck_types::shortcuts::names;
use crate::util::{esc, spawn, toast, toast_err};

/// The page of the website about shared folders.
pub const GUIDE: &str = "share.html";

const BY_ITSELF: &str = "NoteDeck commits and sends your saved edits by itself in this folder. \
    Everyone with access can also see old versions of the files.";

fn size(bytes: u64) -> String {
    match bytes {
        0..=999_999 => format!("{} KB", bytes.div_ceil(1000)),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    }
}

impl Store {
    /// A shared folder has a new question.
    pub async fn tell_question(self, root: u32) {
        let Some(question) = open_question(root).await else { return };
        let Some(first) = question.files.first() else { return };
        toast_action(format!("You and someone else changed the same text in {}", first.path), "Choose", move || {
            spawn(self.choose_versions(root))
        });
    }

    /// Ask what to keep of the files that clash.
    pub async fn choose_versions(self, root: u32) {
        let Some(mut question) = open_question(root).await else { return };
        let mut changed = false;
        loop {
            let mut spec = ModalSpec::new("Choose what to keep");
            spec.help = Some(GUIDE);
            spec.message = describe(&question, changed);
            spec.fields = question
                .files
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let options = [("both", "Keep both"), ("mine", "Keep mine"), ("theirs", "Keep theirs")];
                    let options = options.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
                    Field::select(&format!("f{i}"), &f.path, "both", options)
                })
                .collect();
            spec.buttons = vec![Btn::cancel(), Btn::primary("Save choices", "save")];
            spec.wide = true;
            spec.sticky = true;
            let asked = question.clone();
            let next = modal_try::<Option<MergeQuestion>, _>(spec, move |r| {
                let choices: HashMap<String, String> =
                    asked.files.iter().enumerate().map(|(i, f)| (f.path.clone(), r.text(&format!("f{i}")))).collect();
                let args = json!({"root": root, "asked": asked, "choices": choices});
                async move { invoke::<_, Option<MergeQuestion>>("git_answer", &args).await }
            })
            .await;
            match next {
                Some(Some(again)) => (question, changed) = (again, true),
                Some(None) => return toast("Your choices were saved", "info"),
                None => return,
            }
        }
    }

    /// Share the folder `path` of the local library `root` ("" for the whole library).
    pub async fn share_folder(self, root: u32, path: String) {
        let check = match invoke::<_, ShareCheck>("share_check", &json!({"root": root, "path": path})).await {
            Ok(c) => c,
            Err(e) => return toast_err(e),
        };
        if let Some(link) = check.link {
            return show_link(link, false).await;
        }
        let mut spec = ModalSpec::new("Share folder");
        spec.help = Some(GUIDE);
        let files = if check.files == 1 { "1 file".to_string() } else { format!("{} files", check.files) };
        let notes = if check.notes > 0 {
            format!("<p>{} companion note file(s) are saved next to your files, so they are sent too.</p>", check.notes)
        } else {
            String::new()
        };
        spec.message = format!(
            "<ol><li>On GitHub, make a new <b>private</b> repository. Leave it empty.</li>\
             <li>Paste its address below and press <b>Share</b>.</li>\
             <li>On GitHub, add the other person under Settings &gt; Collaborators.</li></ol>\
             <p>{files} ({}) will be sent. The <code>.notedeck</code> folder (tags, companion notes) is not sent.</p>{notes}<p>{BY_ITSELF}</p>",
            size(check.bytes)
        );
        spec.fields = vec![Field::text("address", "Repository address", "").placeholder("https://github.com/you/name")];
        spec.buttons = vec![Btn::cancel(), Btn::primary("Share", "share")];
        spec.sticky = true;
        let shared = modal_try::<String, _>(spec, move |r| {
            let args = json!({"root": root, "path": path, "address": r.text("address")});
            async move { invoke::<_, String>("share_folder", &args).await }
        })
        .await;
        if let Some(link) = shared {
            self.refresh_all().await;
            show_link(link, true).await;
        }
    }

    pub async fn join_shared(self) {
        let mut spec = ModalSpec::new(names::JOIN_SHARED);
        spec.help = Some(GUIDE);
        spec.message = format!(
            "<p>Paste the link you got. First accept the invitation that GitHub sent you. \
             Then choose where on this computer to put the folder.</p><p>{BY_ITSELF}</p>"
        );
        spec.fields = vec![Field::text("address", "Link", "").placeholder("https://github.com/owner/name")];
        spec.buttons = vec![Btn::cancel(), Btn::primary("Choose place and join", "join")];
        spec.sticky = true;
        let joined = modal_try::<Root, _>(spec, |r| {
            let address = r.text("address");
            async move {
                let parent = invoke::<_, Option<String>>("pick_folder", &json!({"title": "Choose where to put the folder"})).await?.ok_or("No folder was chosen.")?;
                invoke::<_, Root>("join_folder", &json!({"address": address, "parent": parent})).await
            }
        })
        .await;
        if let Some(root) = joined {
            self.refresh_all().await;
            toast(format!("Joined \u{201c}{}\u{201d}", root.name), "info");
            self.open_entry(root.id, "", None).await;
        }
    }
}

/// `just_shared`: committing by itself was switched on with it.
async fn show_link(link: String, just_shared: bool) {
    let note = if just_shared {
        BY_ITSELF
    } else {
        "To send your edits automatically, tick \u{201c}Commit my changes automatically\u{201d} in the Source control panel."
    };
    let mut spec = ModalSpec::new("Folder shared");
    spec.help = Some(GUIDE);
    spec.message = format!(
        "<p><code>{}</code></p><p>Send this link to the other person. They choose <b>Join Shared Folder</b> and paste it.</p><p>{note}</p>",
        esc(&link)
    );
    spec.buttons = vec![Btn { label: "Close".into(), ..Default::default() }, Btn::primary("Copy link", "copy")];
    if modal(spec).await.is_some() {
        spawn(async move { copy_text(&link, "Link copied") });
    }
}

async fn open_question(root: u32) -> Option<MergeQuestion> {
    invoke::<_, Option<MergeQuestion>>("git_question", &json!({"root": root})).await.ok().flatten()
}

/// The dialog's text: each file with what both sides wrote.
fn describe(question: &MergeQuestion, changed: bool) -> String {
    let mut html = String::new();
    if changed {
        html.push_str("<p><b>The files changed meanwhile. Please choose again.</b></p>");
    }
    html.push_str("<p>Your choice applies only to the parts shown. Everything else from both of you is kept.</p>");
    for file in &question.files {
        let about = match file.kind.as_str() {
            "binary" => "Both changed this file. \u{201c}Keep both\u{201d} saves theirs as a second copy.",
            "deleted by me" => "You deleted it, they changed it. \u{201c}Keep both\u{201d} keeps the file.",
            "deleted by them" => "They deleted it, you changed it. \u{201c}Keep both\u{201d} keeps the file.",
            _ => "",
        };
        html.push_str(&format!("<h4>{}</h4><p>{about}</p>", esc(&file.path)));
        for (mine, theirs) in &file.passages {
            html.push_str(&format!(
                "<p class=\"muted\">Mine</p><pre class=\"clash\">{}</pre><p class=\"muted\">Theirs</p><pre class=\"clash\">{}</pre>",
                esc(mine),
                esc(theirs)
            ));
        }
    }
    html
}
