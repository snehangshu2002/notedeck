use std::fs;
use std::sync::{Arc, Mutex};

use super::*;
use crate::fsutil::tests::temp_dir;
use crate::keep;

/// A PDF of `pages` blank pages, as a scan looks to the text reader. `mark` makes files differ.
fn blank_pdf(path: &Path, pages: usize, mark: i64) {
    use lopdf::{dictionary, Document, Object};
    let mut doc = Document::with_version("1.5");
    let tree = doc.new_object_id();
    let kids: Vec<Object> = (0..pages)
        .map(|_| {
            let page = dictionary! { "Type" => "Page", "Parent" => tree, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()] };
            doc.add_object(page).into()
        })
        .collect();
    doc.objects.insert(tree, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => pages as i64 }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree, "Mark" => mark });
    doc.trailer.set("Root", catalog);
    doc.save(path).unwrap();
}

fn said(page: u32, words: &str) -> OcrPage {
    let line = words.split(' ').map(|t| OcrWord { t: t.into(), x: 0.1, y: 0.1, w: 0.1, h: 0.02 }).collect();
    OcrPage { page, lines: vec![line] }
}

fn store(root: &Path, rel: &str, page: OcrPage) {
    let version = key(&root.join(rel)).unwrap();
    save_page(root, rel, &version, page).unwrap();
}

/// What search knows of the text of `file`.
fn text_of(root: &Path, file: &str) -> String {
    with_recognized(&root.join(file), Vec::new()).join("|")
}

fn found(db: &Mutex<rusqlite::Connection>, q: &str) -> Vec<String> {
    db::search(&db.lock().unwrap(), 1, q, 10).unwrap().into_iter().map(|h| h.path).collect()
}

#[test]
fn tesseract_is_preferred_and_needs_a_language() {
    let tess = |langs: &[&str]| Some((PathBuf::from("/t"), langs.iter().map(|l| l.to_string()).collect::<Vec<_>>()));
    let windows = vec!["de-DE".to_string(), "en-US".to_string()];
    let got = pick_engine(tess(&["deu", "eng"]), windows.clone(), "en-US".into()).unwrap();
    assert_eq!((got.name(), got.default_language()), ("Tesseract", "eng".to_string()));
    let got = pick_engine(tess(&[]), windows.clone(), "en-US".into()).unwrap();
    assert_eq!((got.name(), got.default_language()), ("Windows", "en-US".to_string()));
    let got = pick_engine(None, windows, "fr-FR".into()).unwrap();
    assert_eq!(got.default_language(), "de-DE");
    assert_eq!(pick_engine(None, Vec::new(), String::new()), None);
    assert_eq!(pick_engine(tess(&[]), Vec::new(), String::new()), None);
}

#[test]
fn tesseract_is_only_taken_from_full_folders() {
    let dir = temp_dir("ocr-find");
    let name = if cfg!(windows) { "tesseract.exe" } else { "tesseract" };
    fs::write(dir.join(name), "x").unwrap();
    let folders = vec![PathBuf::from("."), PathBuf::new(), dir.join("none"), dir.clone()];
    assert_eq!(find_in(folders.into_iter()), Some(dir.join(name)));
    assert_eq!(find_in(std::iter::once(PathBuf::from("."))), None);
}

#[test]
fn languages_are_read_from_the_list_and_checked() {
    let out = "List of available languages in \"C:\\Program Files\\Tesseract-OCR\\tessdata/\" (4):\r\ndeu\r\neng\r\nosd\r\nscript/Latin\r\n";
    let languages = parse_languages(out);
    assert_eq!(languages, ["deu", "eng", "script/Latin"]);
    let engine = Engine::Tesseract { exe: "t".into(), languages };
    assert_eq!(engine.language("").unwrap(), "eng");
    assert_eq!(engine.language("deu").unwrap(), "deu");
    for bad in ["fra", "-psm", "eng+deu", "../x", "osd"] {
        assert!(engine.language(bad).is_err(), "{bad}");
    }
}

#[test]
fn tsv_words_are_grouped_into_lines() {
    let head = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext";
    let rows = [
        "4\t1\t1\t1\t1\t0\t0\t0\t200\t20\t-1\t",
        "5\t1\t1\t1\t1\t1\t100\t50\t200\t20\t96.5\tHello",
        "5\t1\t1\t1\t1\t2\t320\t50\t100\t20\t91\tworld",
        "5\t1\t1\t1\t2\t1\t100\t90\t50\t20\t80\tagain",
        "5\t1\t1\t1\t2\t2\t160\t90\t50\t20\t-1\tnoise",
        "5\t1\t1\t1\t2\t3\t220\t90\t50\t20\t80\t ",
        "broken row",
    ];
    let lines = parse_tsv(&format!("{head}\n{}\n", rows.join("\n")), 1000, 500);
    let texts: Vec<Vec<&str>> = lines.iter().map(|l| l.iter().map(|w| w.t.as_str()).collect()).collect();
    assert_eq!(texts, [vec!["Hello", "world"], vec!["again"]]);
    assert_eq!(lines[0][0], OcrWord { t: "Hello".into(), x: 0.1, y: 0.1, w: 0.2, h: 0.04 });
}

#[test]
fn only_pages_without_their_own_text_are_filled() {
    let stored = BTreeMap::from([(1, said(1, "from picture")), (2, said(2, "second page")), (4, said(4, "fourth")), (5, OcrPage { page: 5, lines: vec![] })]);
    let merged = merge(vec!["its own text".into(), " \n\u{c}".into()], &stored);
    assert_eq!(merged, ["its own text", "second page", "", "fourth"]);
    let cjk = OcrPage { page: 1, lines: vec![said(1, "日 本 語 OCR").lines.remove(0)] };
    assert_eq!(page_text(&cjk), "日本語 OCR");
}

#[test]
fn page_pictures_are_limited() {
    let png = |w: u32, h: u32| {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
        b
    };
    assert_eq!(png_size(&png(1700, 2200)).unwrap(), (1700, 2200));
    for bad in [png(0, 10), png(20_000, 10), png(4000, 4000), b"GIF89a".to_vec(), png(1, 1)[..20].to_vec()] {
        assert!(png_size(&bad).is_err());
    }
    let mut huge = png(10, 10);
    huge.resize(MAX_PNG_BYTES + 1, 0);
    assert!(png_size(&huge).is_err());

    let dir = temp_dir("ocr-limits");
    blank_pdf(&dir.join("a.pdf"), 1, 0);
    fs::write(dir.join("a.txt"), "x").unwrap();
    let state = AppState::for_test(&dir, &[&dir]);
    let try_page = |rel: &str, n: u32| page(&state, 1, rel, n, "", "v", &png(10, 10)).unwrap_err();
    assert_eq!(try_page("a.pdf", 0), "There is no such page");
    assert_eq!(try_page("a.pdf", MAX_PAGE + 1), "There is no such page");
    assert_eq!(try_page("a.txt", 1), "Not a PDF file");
    assert!(try_page("../a.pdf", 1).contains("Invalid"));
    assert!(try_page("a.pdf", 1).contains("changed"));
}

#[test]
fn recognized_text_follows_the_file_and_not_its_name() {
    let root = temp_dir("ocr-follow");
    fs::create_dir_all(root.join("sub")).unwrap();
    blank_pdf(&root.join("sub/scan.pdf"), 2, 1);
    let version = key(&root.join("sub/scan.pdf")).unwrap();
    store(&root, "sub/scan.pdf", said(2, "zebra"));
    store(&root, "sub/scan.pdf", said(1, "apple"));
    assert_eq!(text_of(&root, "sub/scan.pdf"), "apple|zebra");

    // Renamed or moved, also by another program.
    fs::rename(root.join("sub/scan.pdf"), root.join("moved.pdf")).unwrap();
    assert_eq!(text_of(&root, "moved.pdf"), "apple|zebra");

    // To the trash and back.
    let bin = temp_dir("ocr-bin");
    fs::rename(root.join("moved.pdf"), bin.join("moved.pdf")).unwrap();
    blank_pdf(&root.join("moved.pdf"), 2, 2); // a namesake gets nothing
    assert_eq!(text_of(&root, "moved.pdf"), "");
    fs::rename(bin.join("moved.pdf"), root.join("moved.pdf")).unwrap();
    assert_eq!(text_of(&root, "moved.pdf"), "apple|zebra");

    // Changed: what was read no longer applies, and pages drawn from the old file are refused.
    blank_pdf(&root.join("moved.pdf"), 3, 3);
    assert_eq!(text_of(&root, "moved.pdf"), "");
    assert!(save_page(&root, "moved.pdf", &version, said(1, "old")).unwrap_err().contains("changed"));
}

#[test]
fn text_goes_only_long_after_its_pdf() {
    const DAY: i64 = 86_400;
    let root = temp_dir("ocr-unused");
    let dir = root.join(STORE);
    let texts = || fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name() != UNUSED).count();
    remove_unused(&root, 0); // no store yet
    fs::create_dir_all(root.join("build")).unwrap();
    blank_pdf(&root.join("kept.pdf"), 1, 1);
    blank_pdf(&root.join("build/hidden.pdf"), 2, 1);
    blank_pdf(&root.join("changed.pdf"), 3, 1);
    blank_pdf(&root.join("back.pdf"), 4, 1);
    for f in ["kept.pdf", "build/hidden.pdf", "changed.pdf", "back.pdf"] {
        store(&root, f, said(1, "word"));
    }
    fs::write(dir.join("notes.json"), "not ours").unwrap();
    remove_unused(&root, 0);
    assert!(texts() == 5 && !dir.join(UNUSED).exists());

    // Renaming is no reason; changing and trashing are, but not at once.
    fs::rename(root.join("kept.pdf"), root.join("renamed.pdf")).unwrap();
    blank_pdf(&root.join("changed.pdf"), 5, 1);
    let bin = temp_dir("ocr-unused-bin");
    fs::rename(root.join("back.pdf"), bin.join("back.pdf")).unwrap();
    remove_unused(&root, 10 * DAY);
    remove_unused(&root, (9 + KEEP_UNUSED) * DAY);
    assert_eq!(texts(), 5);

    // Back from the trash in time: the text is there, and the days count from zero again.
    fs::rename(bin.join("back.pdf"), root.join("back.pdf")).unwrap();
    remove_unused(&root, (10 + KEEP_UNUSED) * DAY);
    assert_eq!((texts(), text_of(&root, "back.pdf").as_str(), text_of(&root, "renamed.pdf").as_str()), (4, "word", "word"));
    assert!(dir.join("notes.json").exists() && !dir.join(UNUSED).exists());
    fs::remove_file(root.join("back.pdf")).unwrap();
    remove_unused(&root, 300 * DAY);
    remove_unused(&root, 20 * DAY); // the clock was wrong
    remove_unused(&root, (19 + KEEP_UNUSED) * DAY);
    assert_eq!(texts(), 4);
    remove_unused(&root, (20 + KEEP_UNUSED) * DAY);
    assert_eq!(texts(), 3);
    assert_eq!(text_of(&root, "build/hidden.pdf"), "word");
}

#[test]
fn search_finds_it_through_a_reindex_and_the_trash() {
    let root = temp_dir("ocr-search");
    blank_pdf(&root.join("scan.pdf"), 2, 7);
    let db: crate::state::Db = Arc::new(Mutex::new(db::open(&root).unwrap()));
    indexer::index_root(&root, &db, false);
    assert!(found(&db, "zebra").is_empty());

    store(&root, "scan.pdf", said(2, "zebra"));
    let state = AppState::for_test(&temp_dir("ocr-state"), &[&root]);
    refresh_index(&state, 1, "scan.pdf").unwrap();
    assert_eq!(found(&state.db(1).unwrap(), "zebra"), ["scan.pdf"]);
    assert_eq!(indexer::locate_terms(&root.join("scan.pdf"), &["zebra".to_string()]).0, Some(2));
    state.close_dbs();

    // A lost index is built again with the text.
    drop(db);
    for f in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = fs::remove_file(root.join(".notedeck").join(f));
    }
    let db: crate::state::Db = Arc::new(Mutex::new(db::open(&root).unwrap()));
    indexer::index_root(&root, &db, false);
    assert_eq!(found(&db, "zebra"), ["scan.pdf"]);

    let bin = temp_dir("ocr-search-bin");
    let items = keep::before_trash(&db.lock().unwrap(), "scan.pdf", |p| keep::local_stamp(&root, p)).unwrap();
    fs::rename(root.join("scan.pdf"), bin.join("scan.pdf")).unwrap();
    db::remove_index(&db.lock().unwrap(), "scan.pdf").unwrap();
    keep::after_trash(&mut db.lock().unwrap(), &root, "scan.pdf", &items, false).unwrap();
    assert!(found(&db, "zebra").is_empty());
    fs::rename(bin.join("scan.pdf"), root.join("scan.pdf")).unwrap();
    indexer::index_root(&root, &db, false);
    assert_eq!(found(&db, "zebra"), ["scan.pdf"]);
}

#[test]
fn opening_a_pdf_only_reads_what_is_there() {
    let root = temp_dir("ocr-status");
    blank_pdf(&root.join("scan.pdf"), 1, 4);
    let state = AppState::for_test(&temp_dir("ocr-status-state"), &[&root]);
    assert_eq!(status(&state, 1, "scan.pdf", false).unwrap(), OcrStatus::default());
    store(&root, "scan.pdf", said(1, "otter"));
    let got = status(&state, 1, "scan.pdf", false).unwrap();
    assert_eq!((got.pages, got.engine, got.problem), (vec![said(1, "otter")], None, None));
    assert_eq!(got.version, key(&root.join("scan.pdf")).unwrap());
}

#[test]
fn a_move_to_another_library_takes_the_text_along() {
    let (a, b) = (temp_dir("ocr-from"), temp_dir("ocr-to"));
    fs::create_dir_all(a.join("d")).unwrap();
    blank_pdf(&a.join("d/scan.pdf"), 1, 9);
    store(&a, "d/scan.pdf", said(1, "walrus"));
    let state = AppState::for_test(&temp_dir("ocr-carry"), &[&a, &b]);
    fs::rename(a.join("d"), b.join("d")).unwrap();
    indexer::index_root(&b, &state.db(2).unwrap(), false);
    assert_eq!(text_of(&b, "d/scan.pdf"), "");
    carry(&state, 1, 2, "d");
    assert_eq!(text_of(&b, "d/scan.pdf"), "walrus");
    assert_eq!(found(&state.db(2).unwrap(), "walrus"), ["d/scan.pdf"]);
    state.close_dbs();
}

/// The recognition Windows brings along, on a picture of two lines of print.
#[cfg(windows)]
#[test]
fn windows_reads_a_page_picture() {
    let (languages, preferred) = windows_ocr::languages();
    let Some(engine) = pick_engine(None, languages, preferred) else {
        println!("skipped: Windows has no text recognition language installed");
        return;
    };
    let language = engine.language("en-US").unwrap_or_else(|_| engine.default_language());
    let png = include_bytes!("../../testdata/ocr-sample.png");
    let lines = recognize(&engine, png, &language, &temp_dir("ocr-win")).unwrap();
    let page = OcrPage { page: 1, lines };
    println!("languages {:?}, used {language}", engine.languages());
    println!("max side {:?}", ::windows::Media::Ocr::OcrEngine::MaxImageDimension());
    println!("read:\n{}", page_text(&page));
    println!("first word {:?}", page.lines.first().and_then(|l| l.first()));
    let text = page_text(&page).to_lowercase();
    assert!(text.contains("quick brown fox") && text.contains("lazy dog"), "{text}");
    let w = &page.lines[0][0];
    assert!(w.x > 0.0 && w.x < 0.2 && w.y > 0.0 && w.y < 0.5 && w.w > 0.0 && w.h > 0.0, "{w:?}");
}
