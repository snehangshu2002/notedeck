use std::fs;
use std::sync::{Arc, Mutex};

use super::*;
use crate::daily::tests::{libs, setup, Lib};
use crate::{markdown, tasks};

fn indexes(l: &Lib) -> Vec<(Root, Db)> {
    l.config.roots.iter().map(|r| (r.clone(), Arc::new(Mutex::new(db::open(std::path::Path::new(&r.path)).unwrap())))).collect()
}

fn event() -> Event {
    Event {
        calendar: "en.x#holiday@group.v.calendar.google.com".into(),
        id: "abc123_20261222T090000Z".into(),
        title: "Team sync".into(),
        start_day: "2026-12-22".into(),
        end_day: "2026-12-22".into(),
        times: Some((14 * 60, 15 * 60)),
        location: "Room 1".into(),
        guests: vec!["Ann".into(), "bo@example.com".into()],
        link: "https://www.google.com/calendar/event?eid=YWJj".into(),
    }
}

const HOSTILE: &str = "<img src=x onerror=alert(1)> [a](http://evil) [[Secret]] ![[Embed]] ==hi== #tag - [ ] do 📅 2026-01-01 ^gt-abcdef\n---\ntags: [x]\n<!-- c --> {{title}} `tick` www.evil.com a@b.com";

#[test]
fn the_built_in_note_says_when_where_who_and_which_event() {
    let l = setup("meet");
    let (text, cursor) = render(&l.config, &libs, &event()).unwrap();
    assert_eq!(
        text,
        "---\ngoogle_event: \"en.x#holiday@group.v.calendar.google.com/abc123_20261222T090000Z\"\n---\n# Team sync\n\n\
         - When: 2026-12-22 14:00 \u{2013} 15:00\n- Where: Room 1\n- Guests: Ann, `bo@example.com`\n\
         - [Open in Google Calendar](https://www.google.com/calendar/event?eid=YWJj)\n\n## Notes\n\n"
    );
    assert_eq!(cursor, Some(daily::editor_len(&text)));
    let (props, _, _) = indexer::parse_frontmatter(&text);
    assert_eq!(props.len(), 1);
    assert_eq!((props[0].key.as_str(), props[0].value.as_str()), (PROPERTY, "en.x#holiday@group.v.calendar.google.com/abc123_20261222T090000Z"));
    let _ = fs::remove_dir_all(&l.dir);
}

/// Every consumer of a note sees hostile values as plain text.
fn harmless(text: &str, own_links: usize) {
    let (_, tags) = indexer::extract_markdown_links_and_tags("m.md", indexer::parse_frontmatter(text).2);
    assert!(tags.is_empty(), "{tags:?}\n{text}");
    let (links, _) = indexer::extract_markdown_links_and_tags("m.md", indexer::parse_frontmatter(text).2);
    assert!(links.is_empty(), "{links:?}\n{text}");
    assert!(tasks::parse("m.md", text).is_empty(), "{text}");
    let html = markdown::render(text);
    for bad in ["<img", "<script", "nd-wikilink", "nd-embed", "<mark", "nd-task", "type=\"checkbox\"", "data-math-style", "<!-- c", "mailto:"] {
        assert!(!html.contains(bad), "{bad}\n{text}\n{html}");
    }
    // (Headings have their own anchor links.)
    let links = html.split("<a ").skip(1).filter(|a| !a.split('>').next().unwrap_or("").contains("class=\"anchor\"")).count();
    assert_eq!(links, own_links, "{text}\n{html}");
    assert!(text.lines().all(|l| tasks::block_of(l).is_none()), "{text}");
}

#[test]
fn hostile_values_stay_text_in_the_built_in_note() {
    let l = setup("meet-hostile");
    for value in [
        HOSTILE,
        "# heading",
        "- [ ] task",
        "[ ] box",
        "> quote",
        "1. one",
        "![[x]]",
        "==x==",
        "[[x]]",
        "http://a.example/x",
        "www.example.com",
        "me@example.com",
        "```fence",
        "~~~",
        "$$x$$",
        "<div>",
        "ends ^gt-abcdef",
        "---",
    ] {
        let e = Event { title: value.into(), location: value.into(), guests: vec![value.into()], link: String::new(), ..event() };
        let (text, _) = render(&l.config, &libs, &e).unwrap();
        harmless(&text, 0);
        let (props, _, _) = indexer::parse_frontmatter(&text);
        assert_eq!(props.len(), 1, "{text}");
        assert_eq!(text.lines().count(), render(&l.config, &libs, &Event { title: "t".into(), location: "l".into(), guests: vec!["g".into()], link: String::new(), ..event() }).unwrap().0.lines().count(), "{text}");
    }
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn hostile_values_stay_text_in_a_template() {
    let mut l = setup("meet-tpl");
    fs::create_dir_all(l.lib.join("Templates")).unwrap();
    let template = "---\r\ntitle: {{title}}\r\nwhere: \"{{location}}\"\r\nwho: [{{attendees}}]\r\ndate: {{date}}\r\n---\r\n# {{title}}\r\n{{title}}\r\n- {{location}}\r\n> {{attendees}}\r\n| {{title}} | {{start}} |\r\n|---|---|\r\n<div>{{title}}</div>\r\n\r\n{{cursor}}\r\n{{time}} {{end}} {{event_link}} {{other}}\r\n";
    fs::write(l.lib.join("Templates/m.md"), template).unwrap();
    l.config.meeting_template = "Templates/m.md".into();
    let e = Event { title: HOSTILE.into(), location: HOSTILE.into(), guests: vec![HOSTILE.into()], ..event() };
    let (text, cursor) = render(&l.config, &libs, &e).unwrap();
    let (props, fm_tags, body) = indexer::parse_frontmatter(&text);
    let mut keys: Vec<&str> = props.iter().map(|p| p.key.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["date", "google_event", "title", "where", "who"], "{text}");
    assert!(fm_tags.is_empty());
    let get = |k: &str| props.iter().find(|p| p.key == k).unwrap().value.clone();
    assert_eq!(get("title"), daily::one_line(HOSTILE));
    assert_eq!(get("where"), daily::one_line(HOSTILE));
    // Only the div the template itself has is HTML, and the one link is the event's.
    assert_eq!(markdown::render(body).matches("<div").count(), 1);
    harmless(&text, 1);
    assert!(text.contains("{{other}}") && text.contains("14:00 2026-12-22 15:00 https://www.google.com"), "{text}");
    assert!(!text.replace("\r\n", "").contains('\n'), "CRLF is kept: {text:?}");
    let at = daily::editor_len(&text[..text.find("\r\n14:00").unwrap()]);
    assert_eq!(cursor, Some(at));
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn a_value_cannot_leave_a_tag_of_the_template_or_pair_backticks() {
    let mut l = setup("meet-attr");
    fs::create_dir_all(l.lib.join("Templates")).unwrap();
    fs::write(l.lib.join("Templates/m.md"), "<span title=\"{{title}}\" data-x={{title}}>x</span>\n\n{{title}} {{location}}\n").unwrap();
    l.config.meeting_template = "Templates/m.md".into();
    let e = Event { title: "a` \" onmouseover=alert(1) x='".into(), location: "http://x.example #evil [[No]]".into(), link: String::new(), ..event() };
    let (text, _) = render(&l.config, &libs, &e).unwrap();
    assert!(text.contains("title=\"a&#96;&#32;&#34;&#32;onmouseover&#61;"), "{text}");
    let tag = text.lines().find(|l| l.starts_with("<span")).unwrap();
    assert_eq!(tag.split(' ').count(), 3, "{tag}");
    harmless(&text, 0);
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn values_stay_text_wherever_a_line_starts_with_them() {
    let mut l = setup("meet-start");
    fs::create_dir_all(l.lib.join("Templates")).unwrap();
    l.config.meeting_template = "Templates/m.md".into();
    for template in ["{{title}}\n", "- {{title}}\n", "* {{title}}\n", "> {{title}}\n", "1. {{title}}\n", "| a |\n|---|\n| {{title}} |\n", "para\n{{title}}\n", "- a\n  {{title}}\n"] {
        fs::write(l.lib.join("Templates/m.md"), template).unwrap();
        for value in ["[ ] x", "[x] y", "[X]", "[!note] z", "[^1]: f", "[a]: b", "# h", "- [ ] t", "+ p", "* s", "> q", "2. two", "3) three", "===", "---", "***", "___", "```", "~~~", "| c |", "|---|", ":--", "![[x]]", "==x==", "$$y$$", "<div>", "<!-- c", "    code", "%% c"] {
            let e = Event { title: value.into(), link: String::new(), ..event() };
            let (text, _) = render(&l.config, &libs, &e).unwrap();
            harmless(&text, 0);
            let html = markdown::render(indexer::parse_frontmatter(&text).2);
            let plain = markdown::render(&template.replace("{{title}}", "word"));
            for tag in ["<h1", "<h2", "<ul", "<ol", "<li", "<blockquote", "<pre", "<hr", "<table", "<tr", "<input", "nd-callout", "footnote"] {
                assert_eq!(html.matches(tag).count(), plain.matches(tag).count(), "{tag} {template:?} {value:?}\n{text}\n{html}");
            }
        }
    }
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn the_property_goes_into_the_templates_own_front_matter() {
    let value = "c/e";
    let put = |t: &str| with_reference(t, value).0;
    assert_eq!(put(""), "---\ngoogle_event: \"c/e\"\n---\n");
    assert_eq!(put("# T\r\n"), "---\r\ngoogle_event: \"c/e\"\r\n---\r\n# T\r\n");
    assert_eq!(put("\u{feff}# T"), "\u{feff}---\ngoogle_event: \"c/e\"\n---\n# T");
    assert_eq!(put("---\na: 1\n---\nB"), "---\ngoogle_event: \"c/e\"\na: 1\n---\nB");
    assert_eq!(put("---\r\na: |\r\n  x\r\n...\r\nB"), "---\r\ngoogle_event: \"c/e\"\r\na: |\r\n  x\r\n...\r\nB");
    assert_eq!(put("---\na: 1\ngoogle_event:\n  - old\n  - older\nb: 2\n---\n"), "---\ngoogle_event: \"c/e\"\na: 1\nb: 2\n---\n");
    // A rule at the top with nothing to close it is not front matter.
    assert_eq!(put("---\ntext"), "---\ngoogle_event: \"c/e\"\n---\n---\ntext");
    assert_eq!(reference("a/b%", "c"), "a%2Fb%25/c");
}

#[test]
fn a_broken_template_is_refused_and_so_is_one_that_is_missing_or_not_markdown() {
    let mut l = setup("meet-bad");
    fs::create_dir_all(l.lib.join("Templates")).unwrap();
    fs::write(l.lib.join("Templates/m.md"), "---\n  indented: 1\n: [\n---\n").unwrap();
    l.config.meeting_template = "Templates/m.md".into();
    assert!(render(&l.config, &libs, &event()).unwrap_err().contains("YAML"));
    l.config.meeting_template = "Templates/none.md".into();
    assert!(render(&l.config, &libs, &event()).unwrap_err().contains("not found"));
    l.config.meeting_template = "Templates/m.html".into();
    assert!(render(&l.config, &libs, &event()).unwrap_err().contains("Markdown"));
    assert!(create(&l.config, &libs, &indexes(&l), &event()).is_err());
    assert!(!l.lib.join("Meetings").exists() || fs::read_dir(l.lib.join("Meetings")).unwrap().count() == 0);
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn a_note_is_made_once_found_after_a_rename_and_made_again_after_a_delete() {
    let l = setup("meet-life");
    let ix = indexes(&l);
    let e = event();
    let made = create(&l.config, &libs, &ix, &e).unwrap();
    assert_eq!(made.path, "Meetings/2026-12-22 Team sync.md");
    assert!(made.cursor.is_some());
    let again = create(&l.config, &libs, &ix, &e).unwrap();
    assert_eq!((again.path.as_str(), again.cursor), (made.path.as_str(), None));
    let wanted = reference(&e.calendar, &e.id);
    // Renamed in the app: the index is told.
    fs::rename(l.lib.join(&made.path), l.lib.join("Moved.md")).unwrap();
    db::rename_path(&mut ix[0].1.lock().unwrap(), &made.path, "Moved.md").unwrap();
    assert_eq!(find(&l.config, &libs, &ix, &wanted).unwrap().unwrap().note.path, "Moved.md");
    // Deleted, with the index still behind.
    fs::remove_file(l.lib.join("Moved.md")).unwrap();
    assert_eq!(find(&l.config, &libs, &ix, &wanted).unwrap(), None);
    assert_eq!(create(&l.config, &libs, &ix, &e).unwrap().path, made.path);
    // Another occurrence of the series has its own.
    let next = Event { id: "abc123_20261229T090000Z".into(), ..e.clone() };
    assert_eq!(create(&l.config, &libs, &ix, &next).unwrap().path, "Meetings/2026-12-22 Team sync 2.md");
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn an_unrelated_note_with_the_name_is_never_replaced() {
    let l = setup("meet-clash");
    fs::create_dir_all(l.lib.join("Meetings")).unwrap();
    fs::write(l.lib.join("Meetings/2026-12-22 Team sync.md"), "mine").unwrap();
    let ix = indexes(&l);
    let made = create(&l.config, &libs, &ix, &event()).unwrap();
    assert_eq!(made.path, "Meetings/2026-12-22 Team sync 2.md");
    assert_eq!(fs::read_to_string(l.lib.join("Meetings/2026-12-22 Team sync.md")).unwrap(), "mine");
    // Also without an index (it is still being built): the file with the name says whose it is.
    assert_eq!(create(&l.config, &libs, &[], &event()).unwrap().path, made.path);
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn two_at_once_make_one_note() {
    let l = setup("meet-race");
    let ix = indexes(&l);
    let paths: Vec<String> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8).map(|_| s.spawn(|| create(&l.config, &libs, &ix, &event()).unwrap().path)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(paths.iter().all(|p| p == &paths[0]));
    assert_eq!(fs::read_dir(l.lib.join("Meetings")).unwrap().count(), 1);
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn the_folder_stays_inside_the_library() {
    let mut l = setup("meet-folder");
    l.config.meeting_folder = "../out".into();
    assert!(create(&l.config, &libs, &[], &event()).is_err());
    l.config.meeting_folder = "".into();
    let e = Event { title: "../../x".into(), ..event() };
    assert_eq!(create(&l.config, &libs, &[], &e).unwrap().path, "2026-12-22 x.md");
    assert!(!l.dir.join("out").exists());
    let _ = fs::remove_dir_all(&l.dir);
}

#[test]
fn a_note_in_another_library_is_not_taken_without_asking() {
    let mut l = setup("meet-other");
    let other = l.dir.join("shared");
    fs::create_dir_all(&other).unwrap();
    let daily = l.config.roots[0].clone();
    l.config.daily_root = daily.id;
    l.config.roots.push(Root { id: daily.id + 1, path: other.to_string_lossy().into_owned(), name: "Shared".into() });
    let wanted = reference(&event().calendar, &event().id);
    fs::write(other.join("planted.md"), format!("---\ngoogle_event: \"{wanted}\"\n---\nplanted\n")).unwrap();
    let indexes = indexes(&l);
    for (root, index) in &indexes {
        indexer::index_root(std::path::Path::new(&root.path), index, false);
    }
    let libs = |r: &Root| -> R<Loc> { Ok(Loc::Local(r.path.clone().into())) };
    let found = find(&l.config, &libs, &indexes, &wanted).unwrap().unwrap();
    assert_eq!((found.library.as_deref(), found.note.path.as_str()), (Some("Shared"), "planted.md"));
    // Creating makes one where meeting notes are made, and that one is then opened directly.
    let made = create(&l.config, &libs, &indexes, &event()).unwrap();
    assert_eq!(made.root, daily.id);
    let found = find(&l.config, &libs, &indexes, &wanted).unwrap().unwrap();
    assert_eq!((found.library, found.note.root), (None, daily.id));
    let _ = fs::remove_dir_all(&l.dir);
}
