use std::fs;

use serde_json::json;

use super::*;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("notedeck-export-{name}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn reader(files: &'static [(&'static str, usize)]) -> ImageReader {
    Arc::new(move |rel: &str| files.iter().find(|(n, _)| *n == rel).map(|(_, len)| vec![b'x'; *len]).ok_or_else(|| "missing".into()))
}

/// Every `src=` of the page.
fn sources(html: &str) -> Vec<&str> {
    html.split(" src=\"").skip(1).map(|p| p.split('"').next().unwrap()).collect()
}

#[test]
fn pictures_go_inline_from_the_note_folder() {
    let html = markdown::render("![a](img%20a.png) ![b](../top.JPG) ![c](<sub/ü b.gif>)");
    let read = reader(&[("notes/img a.png", 3), ("top.JPG", 3), ("notes/sub/ü b.gif", 3)]);
    let (out, problems) = clean(&html, 1, "notes", read);
    assert!(problems.is_empty(), "{problems:?}");
    let src = sources(&out);
    assert_eq!(src, ["data:image/png;base64,eHh4", "data:image/jpeg;base64,eHh4", "data:image/gif;base64,eHh4"]);
}

#[test]
fn no_reference_to_the_outside_is_left() {
    let md = "![r](https://example.com/a.png) ![p](//example.com/b.png) ![m](gone.png) ![o](../../../etc/x.png)\n\n\
<img src=\"notefile://localhost/2/x.png\"><img srcset=\"http://e.com/c.png 2x\" src=\"/abs.png\">\n\n\
<video src=\"v.mp4\" poster=\"http://e.com/p.png\"></video><link rel=\"stylesheet\" href=\"http://e.com/s.css\">\n\n\
<div style=\"background:url(http://e.com/d.png)\">d</div><a href=\"notefile://localhost/1/a.md\">l</a><a href=\"data:text/html,<b>\">m</a>\n\n\
<svg><image href=\"http://e.com/i.png\"/></svg>\n";
    let (out, problems) = clean(&markdown::render(md), 1, "notes", reader(&[]));
    for s in sources(&out) {
        assert!(s.starts_with("data:image/"), "{s}");
    }
    for bad in ["notefile", "e.com", "example.com/b", "srcset", "url(", "<video", "<link", "data:text"] {
        assert!(!out.contains(bad), "{bad}: {out}");
    }
    assert!(problems.iter().any(|p| p.starts_with("gone.png")), "{problems:?}");
    assert!(problems.iter().any(|p| p.contains("outside the folder")), "{problems:?}");
    assert!(problems.iter().any(|p| p.contains("not downloaded")), "{problems:?}");
    assert!(problems.iter().any(|p| p.contains("video")), "{problems:?}");
}

#[test]
fn scripts_and_handlers_are_removed() {
    let md = "<script>alert(1)</script>\n\n<img src=x onerror=alert(2)>\n\n<a href=\"javascript:alert(3)\">a</a> \
<iframe srcdoc=\"<script>4</script>\">inner</iframe>\n\n<form action=\"http://e.com\"><button>go</button></form>\n\n\
<meta http-equiv=\"refresh\" content=\"0;url=http://e.com\">\n\n<svg onload=alert(5)><script>6</script><style>*{}</style></svg>\n\n\
<math><mtext><table><mglyph><style><img src=y onerror=alert(7)></style></mglyph></table></mtext></math>\n";
    let (out, _) = clean(&markdown::render(md), 1, "", reader(&[]));
    for bad in ["<script", "onerror", "onload", "javascript:", "<iframe", "<form", "<meta", "alert(", "inner"] {
        assert!(!out.to_ascii_lowercase().contains(bad), "{bad}: {out}");
    }
}

#[test]
fn what_markdown_adds_survives_cleaning() {
    let md = "# Title\n\n> [!WARNING]\n> careful\n\n- [x] done\n\n==mark== $a<b$\n\n```rust\nfn main() {}\n```\n\n\
```mermaid\nflowchart LR\n A-->B\n```\n\n<details><summary>s</summary>\n\nb\n\n</details>\n\n[[Other]] foot[^1]\n\n[^1]: note\n";
    let (out, _) = clean(&markdown::render(md), 1, "", reader(&[]));
    for keep in [
        "nd-callout-warning", "<svg", "<path", "viewBox", "type=\"checkbox\"", "disabled=\"\"", "checked", "<mark>", "data-math-style=\"inline\"",
        "nd-hl", "class=\"", "nd-mermaid", "<details>", "<summary>", "footnotes",
    ] {
        assert!(out.contains(keep), "{keep}: {out}");
    }
    assert_eq!(out.matches("disabled").count(), 1, "{out}");
}

#[test]
fn large_and_wrong_files_are_not_inlined() {
    let mut s = Inlined::default();
    let read = reader(&[("a.png", MAX_IMAGE_BYTES + 1), ("secret.txt", 3), ("b.png", 3)]);
    assert_eq!(s.image("a.png", 1, "", &read), NO_IMAGE);
    assert_eq!(s.image("secret.txt", 1, "", &read), NO_IMAGE);
    assert_eq!(s.image("data:text/html,x", 1, "", &read), NO_IMAGE);
    s.total = MAX_ALL_IMAGE_BYTES;
    assert_eq!(s.image("b.png", 1, "", &read), NO_IMAGE);
    assert_eq!(s.problems.len(), 4);
}

#[test]
fn image_paths_stay_in_the_library() {
    assert_eq!(image_path("a.png?v=1#x", 1, "d"), Ok("d/a.png".into()));
    assert_eq!(image_path("notefile://localhost/1/a%20b/c.png", 1, "d"), Ok("a b/c.png".into()));
    assert_eq!(image_path("http://notefile.localhost/1/c.png", 1, "d"), Ok("c.png".into()));
    assert_eq!(image_path("../c.png", 1, "d"), Ok("c.png".into()));
    for bad in ["../../c.png", "%2e%2e%2f%2e%2e%2fc.png", "..\\..\\c.png", "/etc/c.png", "file:///etc/c.png", "C:/c.png", "notefile://localhost/2/c.png", "notefile://localhost/1/../../c.png", ""] {
        assert!(image_path(bad, 1, "d").is_err(), "{bad}: {:?}", image_path(bad, 1, "d"));
    }
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_library_is_not_followed() {
    let base = folder("link");
    let (lib, out) = (base.join("lib"), base.join("out"));
    fs::create_dir_all(&lib).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("s.png"), "secret").unwrap();
    std::os::unix::fs::symlink(out.join("s.png"), lib.join("s.png")).unwrap();
    assert!(crate::state::safe_join(&lib, "s.png").is_err());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn embeds_are_listed_and_filled() {
    let html = markdown::render("![[a & b.png]] and ![[n|label]] ![[a & b.png]]");
    assert_eq!(embeds_in(&html), ["a & b.png", "n"]);
    let map = HashMap::from([("a & b.png".to_string(), "<b>X</b>".to_string())]);
    let out = fill_embeds(&html, &map);
    assert_eq!(out.matches("<b>X</b>").count(), 2, "{out}");
    assert!(out.contains("data-embed=\"n\""), "{out}");
}

#[test]
fn synced_blocks_are_exported_as_their_text() {
    struct One;
    impl crate::blocks::Sources for One {
        fn resolve(&self, _: &str, name: &str) -> Result<String, String> {
            Ok(format!("{name}.md"))
        }
        fn read(&self, _: &str) -> Result<String, String> {
            Ok("| the **table** |\n|---|\n\n^t1\n".into())
        }
    }
    let html = crate::markdown::render("![[src#^t1]] ^own\n\n![[pic.png]]\n\n```nd-button\nlabel: Go\n---\nx\n```\n");
    let html = crate::blocks::Copies::new(&One, "note.md", crate::markdown::render).fill(&html, "note.md");
    assert_eq!(embeds_in(&html), ["pic.png"]);
    let (clean, _) = clean(&html, 0, "", reader(&[]));
    assert!(clean.contains("<table") && clean.contains("the <strong") && clean.contains("Go"), "{clean}");
    assert!(!clean.contains("^t1") && !clean.contains("^own") && !clean.contains("data-embed=\"src"), "{clean}");
}

#[test]
fn the_document_is_light_escaped_and_locked() {
    let page = document("a</title><script>", "<p>x</p><details><summary>s</summary></details>", false);
    assert!(page.contains("<title>a&lt;/title&gt;&lt;script&gt;</title>"), "{page}");
    assert!(page.contains("data-theme=\"light\"") && page.contains("default-src 'none'"));
    assert!(!page.contains("<script") && !page.contains("<details open"));
    assert!(!page.contains("font/woff2"), "no KaTeX CSS without math");
    let printed = document("t", "<span class=\"katex\"></span><details></details>", true);
    // A page margin here makes WebKitGTK lose the last line of a page.
    assert!(!printed.contains("@page") && page.contains("@page"));
    assert!(printed.contains("font/woff2") && printed.contains("<details open>") && !printed.contains("Content-Security"));
}

#[test]
fn math_becomes_tex_for_word() {
    let html = markdown::render("a $x<1$ b\n\n$$y$$\n\n```math\nz\n```\n");
    let out = math_to_tex(&html);
    assert!(out.contains("\\(x&lt;1\\)") && out.contains("\\[y\\]") && out.contains("\\[z"), "{out}");
    assert!(!out.contains("data-math-style"), "{out}");
}

#[test]
fn a_notebook_becomes_a_page() {
    let nb = json!({"metadata": {"language_info": {"name": "python"}}, "cells": [
        {"cell_type": "markdown", "source": ["# H\n", "![p](attachment:a%20b.png)"], "attachments": {"a b.png": {"image/png": "QUJD"}}},
        {"cell_type": "code", "source": "print('```')", "outputs": [
            {"output_type": "stream", "text": ["10%\r100%\n", "\u{1b}[31mred\u{1b}[0m <b>\n"]},
            {"output_type": "display_data", "data": {"image/png": "QU\nJD", "text/plain": "no"}},
            {"output_type": "execute_result", "data": {"text/html": "<table><tr><td>1</td></tr></table><script>x()</script>"}},
            {"output_type": "display_data", "data": {"application/javascript": "x()"}},
            {"output_type": "error", "ename": "E", "evalue": "v", "traceback": []},
        ]},
        {"cell_type": "raw", "source": "<raw>"},
    ]});
    let mut problems = Vec::new();
    let body = notebook_body(&nb, &mut problems);
    assert!(body.contains("100%\nred &lt;b&gt;") && !body.contains("10%\r"), "{body}");
    assert_eq!(body.matches("data:image/png;base64,QUJD").count(), 2, "{body}");
    assert!(body.contains("E: v") && body.contains("&lt;raw&gt;") && body.contains("nd-hl"), "{body}");
    assert_eq!(problems.len(), 2, "{problems:?}");
    let (out, _) = clean(&body, 1, "", reader(&[]));
    assert!(out.contains("<td>1</td>") && !out.contains("x()"), "{out}");
}

#[test]
fn a_file_is_only_replaced_when_asked_and_kept_first() {
    let dir = folder("write");
    let t = dir.join("a.html");
    let no_keep = |_: &[u8]| -> R<()> { panic!("nothing to keep") };
    write_output(&t, b"one", false, no_keep).unwrap();
    assert!(write_output(&t, b"two", false, no_keep).unwrap_err().contains("already exists"));
    assert_eq!(fs::read(&t).unwrap(), b"one");
    assert!(write_output(&t, b"two", true, |_| Err("no history".into())).is_err());
    assert_eq!(fs::read(&t).unwrap(), b"one");
    let mut kept = Vec::new();
    write_output(&t, b"two", true, |old| {
        kept = old.to_vec();
        Ok(())
    })
    .unwrap();
    assert_eq!((kept.as_slice(), fs::read(&t).unwrap().as_slice()), (&b"one"[..], &b"two"[..]));
    assert_eq!(with_extension(Path::new("/x/a"), "html"), (PathBuf::from("/x/a.html"), true));
    assert_eq!(with_extension(Path::new("/x/a.v2.HTM"), "html"), (PathBuf::from("/x/a.v2.HTM"), false));
    assert_eq!(with_extension(Path::new("/x/note.md"), "html"), (PathBuf::from("/x/note.md.html"), true));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pandoc_is_found_on_the_path_only_in_absolute_folders() {
    let dir = folder("pandoc");
    let name = if cfg!(windows) { "pandoc.exe" } else { "pandoc" };
    let path = std::env::join_paths([PathBuf::from("."), dir.clone()]).unwrap();
    assert_eq!(find_pandoc(Some(&path), &[]), None);
    fs::write(dir.join(name), "").unwrap();
    assert_eq!(find_pandoc(Some(&path), &[]), Some(dir.join(name)));
    assert_eq!(find_pandoc(None, std::slice::from_ref(&dir)), Some(dir.join(name)));
    assert_eq!(find_pandoc(None, &[]), None);
    assert_eq!(pandoc_args(true), ["--from=html+tex_math_single_backslash", "--to=docx", "--output=-", "--sandbox"]);
    assert!(!pandoc_args(false).contains(&"--sandbox"));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_stand_in_pandoc_is_run_retried_and_stopped() {
    let dir = folder("run");
    let sh = Path::new("/bin/sh");
    let echo = run_piped(sh, &["-c", "cat"], &dir, b"PKin".to_vec(), Duration::from_secs(10)).unwrap();
    assert_eq!(echo, b"PKin");
    let err = run_piped(sh, &["-c", "echo boom >&2; exit 3"], &dir, Vec::new(), Duration::from_secs(10)).unwrap_err();
    assert!(err.contains("boom"), "{err}");
    let slow = run_piped(sh, &["-c", "exec sleep 20"], &dir, Vec::new(), Duration::from_millis(100)).unwrap_err();
    assert!(slow.contains("too long"), "{slow}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn page_blocks_are_kept_and_players_become_links() {
    let md = "---\neditor: page\n---\n\n# T\n\n<u>u</u> <span class=\"nd-c-red\">red</span>\n\n<div class=\"nd-bg-blue\">\n\nblue\n\n</div>\n\n<nav class=\"nd-toc\"></nav>\n\n<nav class=\"nd-breadcrumb\"></nav>\n\n<details><summary><h2>Head</h2></summary>\n\nin\n\n</details>\n";
    let body = notedeck_types::page::fill_breadcrumb(&crate::markdown::render(md), &notedeck_types::page::crumbs("Lib", "a/T.md"));
    let player = "<video class=\"nd-video\" controls preload=\"metadata\" src=\"http://notefile.localhost/3/a/assets/my%20clip.mp4\"></video>";
    let read: ImageReader = Arc::new(|_| Err("no".into()));
    let card = format!("<span class=\"nd-embed-card nd-media\"><header title=\"Open x\">CARD</header>{player}</span>");
    let (html, problems) = clean(&format!("{body}{card}"), 3, "a", read);
    assert!(!html.contains("CARD") && !html.contains("nd-embed-card"), "{html}");
    for part in [
        "<u>u</u>", "class=\"nd-c-red\"", "<div class=\"nd-bg-blue\"", "<a href=\"#toggle-head\"", "<span>Lib</span>",
        "<details>", "<h2 id=\"toggle-head\"", "<a class=\"nd-media-link\" href=\"assets/my%20clip.mp4\" rel=\"noopener noreferrer\">my clip.mp4</a>",
    ] {
        assert!(html.contains(part), "{part}: {html}");
    }
    assert!(!html.contains("<video"));
    assert!(problems.iter().any(|p| p.starts_with("my clip.mp4: can't play")), "{problems:?}");
    let page = document("T", &html, false);
    assert!(page.contains(".nd-c-red {") && page.contains("nav.nd-toc"));
    assert_eq!(relative("a/b", "a/c.mp3"), "../c.mp3");
}


#[test]
fn columns_stay_and_tabs_open_one_below_another() {
    let md = "<div class=\"nd-columns\">\n\n<div class=\"nd-column nd-w-40\">\n\nleft\n\n</div>\n\n<div class=\"nd-column\">\n\nright\n\n</div>\n\n</div>\n\n<div class=\"nd-tabs\">\n\n<details>\n<summary>One</summary>\n\n<details>\n<summary>inner</summary>\n\nx\n\n</details>\n\n</details>\n\n<details>\n<summary>Two</summary>\n\ny\n\n</details>\n\n</div>\n";
    let (clean, problems) = clean(&markdown::render(md), 1, "", reader(&[]));
    assert!(problems.is_empty(), "{problems:?}");
    assert!(clean.contains("<div class=\"nd-column nd-w-40\">") && clean.contains("<div class=\"nd-tabs\">"), "{clean}");
    let saved = document("t", &clean, false);
    // The two tabs are open; the toggle inside the first is as it was.
    assert_eq!(saved.matches("<details open>").count(), 2, "{saved}");
    assert!(saved.contains("div.nd-columns {") && !saved.contains("<script"), "{saved}");
    assert_eq!(document("t", &clean, true).matches("<details open").count(), 3);
    let word = tabs_as_headings(&clean);
    assert!(word.contains("<h3>One</h3>") && word.contains("<h3>Two</h3>"), "{word}");
    assert!(word.contains("<summary>inner</summary>"), "{word}");
    assert_eq!(word.matches("<details").count(), 1, "{word}");
    assert_eq!(word.matches("</details>").count(), 1, "{word}");
}
