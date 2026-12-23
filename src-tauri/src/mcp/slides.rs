//! Tools for the slides of a PowerPoint file.

use serde::Deserialize;
use serde_json::{json, Value};

use super::content::picture;
use super::defs::{def, file, version, Def, Does};
use super::files::{read_for_change, save, size_of};
use super::{args, At, Ctx, Level, Reply, R};
use crate::fsutil;
use crate::office_write::slide_edit::{self, Change, SlideInfo};

/// Longest answer in characters, as for text files.
const MAX_ANSWER: usize = 60_000;
/// Longest text of one shape or note in an answer.
const MAX_SHAPE: usize = 4_000;
const MAX_FILE: u64 = 200 * 1024 * 1024;

pub fn defs() -> Vec<Def> {
    vec![
        def("read_slides", "Read slides", Does::Read, read_slides,
            "Read the slides of a .pptx in the order they are shown, numbered from 1: title, layout, shapes (each with the `id` that edit_slides takes) and speaker notes, with the file's version and the deck's layouts. Long decks come in parts: go on with `next_slide`.",
            &["path"], file(json!({
                "from": { "type": "integer", "minimum": 1, "description": "First slide to return (default 1)" },
                "limit": { "type": "integer", "minimum": 1, "description": "Most slides to return" },
            }))),
        def("edit_slides", "Edit slides", Does::Change, edit_slides,
            "Change the slides of a .pptx. The changes are made one after another, so slide numbers refer to the deck after the changes before them; all are made, or none. Read it first with read_slides. Actions and their arguments: add (markdown, position?): new slides in the deck's own design, one per # or ## heading, placed so that the first one is slide `position` (default: at the end). delete (slide). move (slide, to). duplicate (slide): the copy follows it. set_text (slide, shape, text): replace all text of a shape, one paragraph per line, formatted like its first paragraph; not for tables (use edit_document). set_notes (slide, text): speaker notes, empty removes them. add_image (slide, image, x?, y?, width?, height?, alt?): image is a path from the presentation's folder, or from the library's top with a leading /; the numbers are percent of the slide; without them the image is fitted and centred. For a slide that looks exactly like an existing one, duplicate that one and set its texts.",
            &["path", "version", "changes"], file(json!({
                "version": version(),
                "changes": { "type": "array", "minItems": 1, "maxItems": slide_edit::MAX_CHANGES, "items": {
                    "type": "object", "required": ["action"], "additionalProperties": false,
                    "properties": {
                        "action": { "enum": ["add", "delete", "move", "duplicate", "set_text", "set_notes", "add_image"] },
                        "slide": { "type": "integer", "minimum": 1 },
                        "markdown": { "type": "string" },
                        "position": { "type": "integer", "minimum": 1 },
                        "to": { "type": "integer", "minimum": 1, "description": "The number the slide has after the move" },
                        "shape": { "type": ["string", "integer"], "description": "`id` of a shape, from read_slides" },
                        "text": { "type": "string" },
                        "image": { "type": "string" },
                        "x": { "type": "number", "minimum": 0, "maximum": 100 },
                        "y": { "type": "number", "minimum": 0, "maximum": 100 },
                        "width": { "type": "number", "minimum": 0, "maximum": 100 },
                        "height": { "type": "number", "minimum": 0, "maximum": 100 },
                        "alt": { "type": "string", "description": "What the image shows" },
                    },
                } },
            }))),
    ]
}

fn bytes_of(at: &At) -> R<()> {
    if at.kind() != "pptx" {
        return Err("These tools work on .pptx files. An old .ppt or an .odp can't be changed here.".into());
    }
    if size_of(at)? > MAX_FILE {
        return Err("The presentation is larger than 200 MB, too large for this.".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadSlides {
    library: Option<Value>,
    path: String,
    from: Option<usize>,
    limit: Option<usize>,
}

fn cut(text: &mut String, max: usize) -> bool {
    match text.char_indices().nth(max) {
        Some((at, _)) => {
            text.truncate(at);
            text.push('…');
            true
        }
        None => false,
    }
}

/// Shorten long texts, and a slide that alone would not fit into an answer. True if it did.
fn shorten(slide: &mut SlideInfo) -> bool {
    let mut short = cut(&mut slide.title, MAX_SHAPE) | cut(&mut slide.notes, MAX_SHAPE);
    for s in &mut slide.shapes {
        short |= cut(&mut s.text, MAX_SHAPE) | cut(&mut s.name, 100);
    }
    while serde_json::to_string_pretty(slide).map_or(0, |s| s.len()) > MAX_ANSWER - 4_000 && !slide.shapes.is_empty() {
        slide.shapes.truncate(slide.shapes.len() * 3 / 4);
        short = true;
    }
    short
}

fn read_slides(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: ReadSlides = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Read)?;
    bytes_of(&at)?;
    let bytes = at.loc.read(&at.rel)?;
    let from = a.from.unwrap_or(1).max(1);
    let (deck, count) = slide_edit::read(&bytes, from, a.limit.unwrap_or(usize::MAX).max(1))?;
    let mut answer = json!({ "library": at.root, "path": at.rel, "version": fsutil::version(&bytes), "slide_count": count, "layouts": deck.layouts });
    // What is left of an answer, with room for `next_slide` and the note.
    let mut left = MAX_ANSWER.saturating_sub(serde_json::to_string_pretty(&answer).map_or(0, |s| s.len()) + 300);
    let mut slides = Vec::new();
    let mut shortened = false;
    let mut next = None;
    let asked = deck.slides.len();
    for mut slide in deck.slides {
        let short = shorten(&mut slide);
        // Indented once more inside the answer.
        let length = serde_json::to_string_pretty(&slide).map_or(0, |s| s.len() + 4 * s.lines().count() + 8);
        if length > left && !slides.is_empty() {
            next = Some(slide.slide);
            break;
        }
        left = left.saturating_sub(length);
        shortened |= short;
        slides.push(serde_json::to_value(slide).map_err(super::e)?);
    }
    if next.is_none() && from - 1 + asked < count {
        next = Some(from + asked);
    }
    answer["slides"] = slides.into();
    if let Some(next) = next {
        answer["next_slide"] = next.into();
    }
    if shortened {
        answer["note"] = "Long texts or slides with very many shapes are shortened (…). Setting such a text replaces all of it.".into();
    }
    Ok(Reply::json(&answer))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Add { markdown: String, position: Option<usize> },
    Delete { slide: usize },
    Move { slide: usize, to: usize },
    Duplicate { slide: usize },
    SetText { slide: usize, shape: Value, text: String },
    SetNotes { slide: usize, text: String },
    AddImage { slide: usize, image: String, x: Option<f64>, y: Option<f64>, width: Option<f64>, height: Option<f64>, alt: Option<String> },
}

impl From<Action> for Change {
    fn from(a: Action) -> Change {
        match a {
            Action::Add { markdown, position } => Change::Add { markdown, position },
            Action::Delete { slide } => Change::Delete { slide },
            Action::Move { slide, to } => Change::Move { slide, to },
            Action::Duplicate { slide } => Change::Duplicate { slide },
            Action::SetText { slide, shape, text } => Change::SetText { slide, shape: shape.as_str().map_or_else(|| shape.to_string(), str::to_string), text },
            Action::SetNotes { slide, text } => Change::SetNotes { slide, text },
            Action::AddImage { slide, image, x, y, width, height, alt } => Change::AddImage { slide, image, frame: [x, y, width, height], alt },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditSlides {
    library: Option<Value>,
    path: String,
    version: String,
    changes: Vec<Action>,
}

fn edit_slides(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: EditSlides = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    bytes_of(&at)?;
    let bytes = read_for_change(ctx, &at, &a.version)?;
    let changes: Vec<Change> = a.changes.into_iter().map(Change::from).collect();
    let folder = at.rel.rsplit_once('/').map_or("", |(p, _)| p);
    let missing = std::cell::RefCell::new(Vec::new());
    let images = |src: &str| -> Option<Vec<u8>> {
        let bytes = picture(ctx, at.root, folder, src);
        if bytes.is_none() {
            missing.borrow_mut().push(src.to_string());
        }
        bytes
    };
    let (new, count) = slide_edit::edit(&bytes, &changes, &images)?;
    let mut answer = save(ctx, &at, &new, &a.version)?;
    answer["slide_count"] = count.into();
    let mut missing = missing.into_inner();
    missing.sort();
    missing.dedup();
    if !missing.is_empty() {
        answer["missing_images"] = json!(missing);
    }
    Ok(Reply::json(&answer))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::super::tests::Libs;
    use crate::fsutil::version;
    use crate::office_write;

    fn deck(t: &Libs, rel: &str, markdown: &str) -> String {
        let bytes = office_write::pptx("Deck", markdown, &|_| None).unwrap();
        fs::create_dir_all(t.dir.join(rel).parent().unwrap()).unwrap();
        fs::write(t.dir.join(rel), &bytes).unwrap();
        version(&bytes)
    }

    fn png() -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(200u32.to_be_bytes());
        b.extend(100u32.to_be_bytes());
        b.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    #[test]
    fn slides_are_read_and_changed() {
        let t = Libs::new("slides");
        deck(&t, "one/sub/d.pptx", "# Start\n\nHello\n\n## Second\n\n- a\n- b\n\n| x | y |\n|---|---|\n| 1 | 2 |\n");
        fs::write(t.dir.join("one/sub/pic.png"), png()).unwrap();
        let read = t.ok("read_slides", json!({ "library": 1, "path": "sub/d.pptx" }));
        assert_eq!(read["slide_count"], 2);
        assert_eq!(read["slides"][0]["title"], "Start");
        assert_eq!(read["slides"][0]["layout"], "Title Slide");
        assert_eq!(read["slides"][1]["slide"], 2);
        assert_eq!(read["layouts"], json!(["Title Slide", "Title and Content", "Title Only"]));
        let shapes = read["slides"][1]["shapes"].as_array().unwrap();
        assert!(shapes.iter().any(|s| s["kind"] == "table" && s["text"] == "x\ty\n1\t2"), "{shapes:?}");
        let body = shapes.iter().find(|s| s["kind"] == "text").unwrap();
        assert_eq!(body["text"], "a\nb");

        let done = t.ok("edit_slides", json!({ "library": 1, "path": "sub/d.pptx", "version": read["version"], "changes": [
            { "action": "set_text", "slide": 2, "shape": body["id"], "text": "one <&>\ntwo" },
            { "action": "set_notes", "slide": 1, "text": "Say hello\nand wave" },
            { "action": "add", "markdown": "## Added\n\n![p](pic.png) and ![q](nothing.png)", "position": 2 },
            { "action": "add_image", "slide": 1, "image": "/sub/pic.png", "width": 20 },
            { "action": "duplicate", "slide": 1 },
            { "action": "move", "slide": 2, "to": 4 },
            { "action": "delete", "slide": 1 },
        ] }));
        assert_eq!(done["slide_count"], 3);
        assert_eq!(done["missing_images"], json!(["nothing.png"]));
        let now = t.ok("read_slides", json!({ "library": 1, "path": "sub/d.pptx" }));
        assert_eq!(now["version"], done["version"]);
        let titles: Vec<&str> = now["slides"].as_array().unwrap().iter().map(|s| s["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Added", "Second", "Start"]);
        assert_eq!(now["slides"][2]["notes"], "Say hello\nand wave");
        assert!(now["slides"][2]["shapes"].as_array().unwrap().iter().any(|s| s["kind"] == "image"));
        assert!(now["slides"][1]["shapes"].as_array().unwrap().iter().any(|s| s["text"] == "one <&>\ntwo"));

        // Parts of a long answer.
        let part = t.ok("read_slides", json!({ "library": 1, "path": "sub/d.pptx", "from": 2, "limit": 1 }));
        assert_eq!((part["slides"].as_array().unwrap().len(), &part["next_slide"]), (1, &json!(3)));
    }

    #[test]
    fn long_decks_come_in_parts() {
        let t = Libs::new("slides-long");
        let long = "word ".repeat(300);
        deck(&t, "one/d.pptx", &(1..=60).map(|i| format!("## S{i}\n\n{long}\n\n")).collect::<String>());
        let mut from = 1;
        let mut seen = 0;
        loop {
            let r = t.call("read_slides", json!({ "library": 1, "path": "d.pptx", "from": from }));
            let super::super::Part::Text(text) = &r.parts[0] else { panic!() };
            assert!(text.chars().count() <= super::MAX_ANSWER, "{}", text.chars().count());
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            seen += v["slides"].as_array().unwrap().len();
            match v["next_slide"].as_u64() {
                Some(n) => from = n,
                None => break assert_eq!(seen as u64, v["slide_count"].as_u64().unwrap()),
            }
        }
        assert!(from > 1);
    }

    #[test]
    fn refusals_leave_the_file_alone() {
        let mut t = Libs::new("slides-no");
        let v = deck(&t, "one/d.pptx", "# A\n\n## B\n");
        let v2 = deck(&t, "two/d.pptx", "# A\n");
        deck(&t, "three/d.pptx", "# A\n");
        deck(&t, "one/private/d.pptx", "# A\n");
        fs::write(t.dir.join("one/bad.pptx"), "not a zip").unwrap();
        fs::write(t.dir.join("one/t.txt"), "x").unwrap();
        fs::write(t.dir.join("three/secret.png"), png()).unwrap();
        let before = fs::read(t.dir.join("one/d.pptx")).unwrap();
        let change = |lib: u32, path: &str, version: &str, changes: serde_json::Value| json!({ "library": lib, "path": path, "version": version, "changes": changes });
        let del = json!([{ "action": "delete", "slide": 1 }]);
        assert!(t.err("edit_slides", change(1, "d.pptx", "0", del.clone())).contains("changed since"));
        assert!(t.err("edit_slides", change(2, "d.pptx", &v2, del.clone())).contains("reading only"));
        for path in ["three/d.pptx", "one/private/d.pptx"] {
            let (lib, rel) = if path.starts_with("three") { (3, "d.pptx") } else { (1, "private/d.pptx") };
            assert!(!t.err("read_slides", json!({ "library": lib, "path": rel })).contains("slide"));
        }
        assert!(t.err("read_slides", json!({ "library": 1, "path": "bad.pptx" })).contains("Not a valid"));
        assert!(t.err("read_slides", json!({ "library": 1, "path": "t.txt" })).contains(".pptx"));
        assert!(t.err("read_slides", json!({ "library": 1, "path": "gone.pptx" })).contains("no "));
        // All or nothing.
        let e = t.err("edit_slides", change(1, "d.pptx", &v, json!([{ "action": "delete", "slide": 1 }, { "action": "delete", "slide": 1 }])));
        assert!(e.contains("Change 2 (delete)") && e.contains("at least one"), "{e}");
        // A closed image is not put in, however it is named.
        for image in ["../three/secret.png", "private/x.png", "/../three/secret.png"] {
            let e = t.err("edit_slides", change(1, "d.pptx", &v, json!([{ "action": "add_image", "slide": 1, "image": image }])));
            assert!(e.contains("can't be put in"), "{e}");
        }
        for bad in [
            json!([]),
            json!([{ "action": "fly", "slide": 1 }]),
            json!([{ "action": "delete", "slide": 1, "text": "x" }]),
            json!([{ "action": "delete", "slide": 0 }]),
            json!([{ "action": "move", "slide": 1, "to": 9 }]),
            json!([{ "action": "add", "markdown": "no heading" }]),
            json!([{ "action": "add", "markdown": "# x", "position": 9 }]),
            json!([{ "action": "set_text", "slide": 1, "shape": "77", "text": "x" }]),
            json!([{ "action": "set_notes", "slide": 1, "text": "x".repeat(60_000) }]),
            serde_json::Value::Array(vec![json!({ "action": "delete", "slide": 1 }); 101]),
        ] {
            t.err("edit_slides", change(1, "d.pptx", &v, bad));
        }
        t.unsaved.insert(t.dir.join("one/d.pptx"));
        assert!(t.err("edit_slides", change(1, "d.pptx", &v, del)).contains("unsaved"));
        assert_eq!(fs::read(t.dir.join("one/d.pptx")).unwrap(), before);
    }
}
