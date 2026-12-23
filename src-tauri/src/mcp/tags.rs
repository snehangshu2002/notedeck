//! Tools for tags: list them, and rename or merge one everywhere. A rename goes through
//! `bulk`, so it changes what the app's own rename would and keeps the earlier versions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use notedeck_types::{BulkOp, BulkPick, Root};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::Manager;

use super::defs::{def, library, Def, Does};
use super::{args, e, lock, Ctx, Level, Reply, R};
use crate::bulk::{self, BulkState, Lib, Scope};
use crate::tags;

const MAX_TAGS: usize = 2000;
/// Places one rename changes at most, so that a call never does only a part.
const MAX_PLACES: usize = 20_000;

pub fn defs() -> Vec<Def> {
    vec![
        def("list_tags", "List tags", Does::Read, list_tags,
            "List the tags with the number of files that have each, most used first. Without a library, those of all open libraries together.",
            &[], json!({ "library": library() })),
        def("rename_tag", "Rename or merge a tag", Does::Change, rename_tag,
            "Rename a tag in the text, front matter and stored tags of every file you may change. Nested tags follow (work/draft). Renaming to an existing tag merges the two. Set preview to see what would change first. Without a library, all open ones.",
            &["old", "new"], json!({
                "old": { "type": "string", "description": "The tag, without #" },
                "new": { "type": "string", "description": "Its new name, without #" },
                "library": library(),
                "preview": { "type": "boolean", "description": "Only say what would change (default false)" },
            })),
    ]
}

/// The libraries a call is about: the one named, or all open ones.
fn roots(ctx: &Ctx, wanted: &Option<Value>) -> R<Vec<Root>> {
    match wanted {
        None | Some(Value::Null) => match ctx.open_roots() {
            open if open.is_empty() => Err(ctx.library(&None).err().unwrap_or_default()),
            open => Ok(open),
        },
        some => Ok(vec![ctx.library(some)?]),
    }
}

/// The files the client may see that have each tag, over `roots`. Files are counted once, also
/// when they are in two libraries.
fn visible_tags(ctx: &Ctx, roots: &[Root]) -> R<BTreeMap<String, HashSet<(u32, PathBuf)>>> {
    let mut out: BTreeMap<String, HashSet<(u32, PathBuf)>> = BTreeMap::new();
    for root in roots {
        let ssh = ctx.state.is_remote(root.id);
        if ssh && !ctx.has_app() {
            continue;
        }
        ctx.refresh_index(root.id);
        let dir = match ssh {
            true => None,
            false => match Path::new(&root.path).canonicalize() {
                Ok(dir) => Some(dir),
                Err(_) => continue,
            },
        };
        let db = ctx.state.db(root.id)?;
        let rows: Vec<(String, String)> = {
            let conn = lock(&db);
            let mut stmt = conn.prepare("SELECT tag, path FROM tags").map_err(e)?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(e)?;
            rows.collect::<Result<_, _>>().map_err(e)?
        };
        let mut seen: HashMap<String, Option<(u32, PathBuf)>> = HashMap::new();
        for (tag, path) in rows {
            let file = seen.entry(path).or_insert_with_key(|path| {
                if !ctx.visible(root.id, path) {
                    return None;
                }
                match &dir {
                    Some(dir) => {
                        let abs = dir.join(path);
                        abs.symlink_metadata().is_ok().then_some((0, abs))
                    }
                    None => Some((root.id, path.into())),
                }
            });
            if let Some(file) = file {
                out.entry(tag).or_default().insert(file.clone());
            }
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListTags {
    library: Option<Value>,
}

fn list_tags(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: ListTags = args(v)?;
    let roots = roots(ctx, &a.library)?;
    let mut tags: Vec<(String, usize)> = visible_tags(ctx, &roots)?.into_iter().map(|(t, f)| (t, f.len())).collect();
    tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total = tags.len();
    let list: Vec<Value> = tags.into_iter().take(MAX_TAGS).map(|(tag, files)| json!({ "tag": tag, "files": files })).collect();
    let mut answer = json!({ "tags": list });
    if total > MAX_TAGS {
        answer["more"] = format!("{} less used tags are not shown: choose a library.", total - MAX_TAGS).into();
    }
    if !ctx.has_app() && roots.iter().any(|r| ctx.state.is_remote(r.id)) {
        answer["note"] = "Libraries opened over SSH are left out while NoteDeck isn't running.".into();
    }
    Ok(Reply::json(&answer))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameTag {
    old: String,
    new: String,
    library: Option<Value>,
    #[serde(default)]
    preview: bool,
}

fn rename_tag(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: RenameTag = args(v)?;
    if a.old.chars().count() > 200 || a.new.chars().count() > 200 {
        return Err("A tag can be 200 characters at most.".into());
    }
    let old = a.old.trim().trim_start_matches('#').to_lowercase();
    if old.is_empty() {
        return Err("Say which tag to rename: list_tags shows them.".into());
    }
    let new = tags::valid_name(&a.new)?;
    let op = BulkOp::Tag { old: old.clone(), new: new.clone() };
    let roots = roots(ctx, &a.library)?;
    let named = !matches!(a.library, None | Some(Value::Null));
    if named && !a.preview {
        ctx.at_root(roots[0].id, "", Level::Write)?;
    }
    let mut skipped: Vec<Value> = Vec::new();
    let mut libs = Vec::new();
    for root in &roots {
        if ctx.state.is_remote(root.id) {
            if named {
                return Err("Tags can't be renamed in libraries opened over SSH.".into());
            }
            skipped.push(json!({ "library": root.id, "reason": "opened over SSH: tags are not renamed there" }));
            continue;
        }
        let Ok(dir) = Path::new(&root.path).canonicalize() else {
            skipped.push(json!({ "library": root.id, "reason": "its folder is missing" }));
            continue;
        };
        ctx.refresh_index(root.id);
        libs.push(Lib { root: root.id, dir, keeper: ctx.keeper(root.id)?, db: ctx.state.db(root.id).ok() });
    }
    // Held so that the app's own bulk change can't run at the same time. Its Undo record stays:
    // Undo only puts back what is still as it wrote it.
    let bulk_state = ctx.app.as_ref().and_then(|app| app.try_state::<BulkState>());
    let _held = bulk_state.as_ref().map(|s| s.hold());

    let filters: HashMap<u32, _> = libs.iter().map(|l| (l.root, ctx.filter(l.root, Level::Read))).collect();
    let allowed = |root: u32, path: &str| filters.get(&root).is_some_and(|f| f(path));
    let scope = Scope { allowed: &allowed, max_shown: MAX_PLACES, max_per_file: MAX_PLACES };
    let (found, unlisted) = bulk::preview_within(&op, &libs, &scope)?;
    if unlisted > 0 && !a.preview {
        return Err(format!("The tag is written in more than {MAX_PLACES} places. Nothing was changed. Give one library at a time, or ask the user to rename it in NoteDeck."));
    }
    let skip = |root: u32, path: &str, reason: &str| json!({ "library": root, "path": path, "reason": reason });
    skipped.extend(found.skipped.iter().filter(|s| ctx.visible(s.root, &s.path)).map(|s| skip(s.root, &s.path, &s.reason)));
    let mut picks = Vec::new();
    for file in found.files {
        if !ctx.visible(file.root, &file.path) {
            continue;
        }
        match ctx.at_root(file.root, &file.path, Level::Write) {
            Err(_) => skipped.push(skip(file.root, &file.path, "read only for AI clients")),
            Ok(at) if ctx.check_unsaved(&at).is_err() => {
                skipped.push(skip(file.root, &file.path, "it has unsaved changes in a NoteDeck window: ask the user to save it"))
            }
            Ok(_) => picks.push(BulkPick {
                root: file.root,
                path: file.path,
                version: file.version,
                ranges: file.matches.iter().map(|m| (m.start, m.end)).collect(),
                stored: file.stored,
            }),
        }
    }
    let lower = new.to_lowercase();
    let merges = lower != old && visible_tags(ctx, &roots)?.contains_key(&lower);
    let mut answer = json!({ "tag": old, "new_name": new });
    if merges {
        answer["merges"] = format!("#{lower} exists already: the two become one.").into();
    }
    let mut notes = found.notes;
    if a.preview {
        let changes: Vec<Value> = picks
            .iter()
            .map(|p| json!({ "library": p.root, "path": p.path, "places_in_text": p.ranges.len(), "stored_tags": p.stored.len() }))
            .collect();
        answer["would_change"] = changes.into();
    } else {
        let (report, _) = bulk::apply(&op, &libs, &picks, &ctx.unsaved())?;
        skipped.extend(report.skipped.iter().map(|s| skip(s.root, &s.path, &s.reason)));
        notes.extend(report.notes);
        notes.extend(libs.iter().filter_map(|l| l.keeper.take_notice()));
        report.changed.iter().map(|c| c.root).collect::<HashSet<_>>().into_iter().for_each(|root| ctx.details_changed(root));
        let changed: Vec<Value> = report.changed.iter().map(|c| json!({ "library": c.root, "path": c.path, "places": c.count })).collect();
        answer["changed"] = changed.into();
    }
    if picks.is_empty() && skipped.is_empty() {
        answer["hint"] = "No file you may see has this tag. list_tags shows the tags.".into();
    }
    if !skipped.is_empty() {
        answer["skipped"] = skipped.into();
    }
    if !notes.is_empty() {
        answer["notes"] = notes.into();
    }
    Ok(Reply::json(&answer))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::Libs;
    use super::super::lock;

    #[test]
    fn tags_are_counted_only_where_the_client_may_look() {
        let l = Libs::new("mcp-tags-list");
        l.write("one/a.md", "#work #open\n");
        l.write("one/b.md", "---\ntags: [work]\n---\n");
        l.write("one/private/c.md", "#work #secret\n");
        l.write("one/node_modules/d.md", "#work #vendored\n");
        l.write("two/e.md", "#open\n");
        l.write("three/f.md", "#work #closed\n");
        // Stored tags on a closed file, and on one that is gone.
        l.ok("list_tags", json!({}));
        let db = l.state.db(1).unwrap();
        for path in ["private/c.md", "gone.md"] {
            crate::db::set_tags(&lock(&db), path, &["stored".into()]).unwrap();
        }
        let got = l.ok("list_tags", json!({}));
        assert_eq!(got["tags"], json!([{ "tag": "open", "files": 2 }, { "tag": "work", "files": 2 }]));
        assert_eq!(l.ok("list_tags", json!({ "library": 2 }))["tags"], json!([{ "tag": "open", "files": 1 }]));
        l.err("list_tags", json!({ "library": 3 }));
    }

    #[test]
    fn a_rename_changes_text_front_matter_and_stored_tags_and_keeps_versions() {
        let l = Libs::new("mcp-tags-rename");
        l.write("one/a.md", "---\ntags: [work, other]\n---\n#work and #work/draft, not `#work`\n");
        l.write("one/b.md", "#job\n");
        l.write("one/c.pdf", "x");
        l.ok("update_file_info", json!({ "library": 1, "path": "c.pdf", "tags": ["work"] }));
        let shown = l.ok("rename_tag", json!({ "old": "#Work", "new": "job", "library": 1, "preview": true }));
        assert_eq!(shown["would_change"].as_array().unwrap().len(), 2, "{shown}");
        assert!(shown["merges"].is_string());
        assert!(l.read("one/a.md").contains("#work and"));
        let done = l.ok("rename_tag", json!({ "old": "work", "new": "job", "library": 1 }));
        assert_eq!(done["changed"].as_array().unwrap().len(), 2, "{done}");
        assert_eq!(l.read("one/a.md"), "---\ntags: [job, other]\n---\n#job and #job/draft, not `#work`\n");
        let tags = l.ok("list_tags", json!({ "library": 1 })).to_string();
        assert!(tags.contains("job/draft") && !tags.contains("\"work"), "{tags}");
        assert_eq!(l.ok("get_file_info", json!({ "library": 1, "path": "c.pdf" }))["tags"], json!(["job"]));
        assert!(!l.ok("list_versions", json!({ "library": 1, "path": "a.md" }))["earlier_versions"].as_array().unwrap().is_empty());
    }

    #[test]
    fn read_only_closed_and_unsaved_files_stay_and_closed_ones_are_not_named() {
        let mut l = Libs::new("mcp-tags-skip");
        l.write("one/a.md", "#work\n");
        l.write("one/busy.md", "#work\n");
        l.write("one/private/secret.md", "#work #job\n");
        l.write("two/ro.md", "#work\n");
        l.write("three/hidden.md", "#work\n");
        l.unsaved.insert(l.dir.join("one/busy.md"));
        for preview in [true, false] {
            let got = l.ok("rename_tag", json!({ "old": "work", "new": "job", "preview": preview })).to_string();
            assert!(got.contains("unsaved") && got.contains("read only"), "{got}");
            assert!(!got.contains("secret") && !got.contains("private") && !got.contains("hidden") && !got.contains("merges"), "{got}");
        }
        assert_eq!(l.read("one/a.md"), "#job\n");
        for path in ["one/busy.md", "two/ro.md", "one/private/secret.md", "three/hidden.md"] {
            assert!(l.read(path).starts_with("#work"), "{path}");
        }
        assert!(l.err("rename_tag", json!({ "old": "work", "new": "job", "library": 2 })).contains("reading only"));
        l.ok("rename_tag", json!({ "old": "work", "new": "job", "library": 2, "preview": true }));
    }

    #[test]
    fn bad_names_are_refused() {
        let l = Libs::new("mcp-tags-bad");
        l.write("one/a.md", "#work\n");
        for (old, new) in [("", "a"), ("work", ""), ("work", "a b"), ("work", "work"), ("work", "12"), ("work", "a//b"), (&"x".repeat(5000)[..], "a")] {
            l.err("rename_tag", json!({ "old": old, "new": new }));
        }
        l.err("rename_tag", json!({ "old": "work", "new": "x", "extra": 1 }));
        assert!(l.ok("rename_tag", json!({ "old": "nothing", "new": "x" }))["hint"].is_string());
        assert_eq!(l.read("one/a.md"), "#work\n");
    }
}
