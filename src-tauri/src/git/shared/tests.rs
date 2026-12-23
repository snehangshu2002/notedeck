use super::*;
use crate::history::testing::Kept;

struct Two {
    _tmp: Scratch,
    a: PathBuf,
    b: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = command_output(local_git(&dir.to_path_buf(), Mode::User, args), NO_GIT).map(decoded).unwrap();
    assert!(out.ok, "git {args:?}: {}", out.stderr);
    out.stdout
}

fn configure(dir: &Path) {
    for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("core.autocrlf", "false"), ("commit.gpgsign", "false")] {
        git(dir, &["config", k, v]);
    }
}

fn write(dir: &Path, rel: &str, bytes: impl AsRef<[u8]>) {
    fs::write(dir.join(rel), bytes).unwrap();
}

fn read(dir: &Path, rel: &str) -> String {
    fs::read_to_string(dir.join(rel)).unwrap()
}

/// Two clones of a bare repository that holds `files`.
fn two(files: &[(&str, &str)]) -> Two {
    let tmp = Scratch::new().unwrap();
    let (bare, a, b) = (tmp.0.join("remote.git"), tmp.0.join("a"), tmp.0.join("b"));
    git(&tmp.0, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(&tmp.0, &["init", "-q", "-b", "main", "a"]);
    configure(&a);
    for (name, text) in files {
        write(&a, name, text);
    }
    git(&a, &["add", "-A"]);
    git(&a, &["commit", "-q", "-m", "start"]);
    git(&a, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&a, &["push", "-q", "-u", "origin", "main"]);
    git(&tmp.0, &["clone", "-q", "remote.git", "b"]);
    configure(&b);
    Two { _tmp: tmp, a, b }
}

fn sync(dir: &Path) -> Option<MergeQuestion> {
    let mut ask = None;
    let kept = Kept::new(dir);
    let result = round(&Loc::Local(dir.to_path_buf()), &kept.keeper, &mut false, &mut ask);
    assert!(result.is_ok() || ask.is_some(), "{result:?}");
    ask
}

fn choose(dir: &Path, q: &MergeQuestion, choice: &str) -> Option<MergeQuestion> {
    let choices: Choices = q.files.iter().map(|f| (f.path.clone(), choice.to_string())).collect();
    answer(&Loc::Local(dir.to_path_buf()), &Kept::new(dir).keeper, q, &choices).unwrap()
}

/// A sends, B joins, A receives: both end up the same.
fn exchange(t: &Two) {
    assert_eq!(sync(&t.a), None);
    assert_eq!(sync(&t.b), None);
    assert_eq!(sync(&t.a), None);
    assert_eq!(git(&t.a, &["rev-parse", "HEAD"]), git(&t.b, &["rev-parse", "HEAD"]));
}

/// A question in B about what A and B did to `f`.
fn clash(t: &Two) -> MergeQuestion {
    assert_eq!(sync(&t.a), None);
    sync(&t.b).expect("a question")
}

#[test]
fn words_round_trip_exactly() {
    for text in ["", "a", "a b\n", "  lead\tand trail  \r\n\r\nno end", "\n\n", "né 漢字 — ok\r\nlast", "x\ry", "=======\n"] {
        assert_eq!(from_tokens(&to_tokens(text)), text, "{text:?}");
        assert_eq!(assemble(&word_merge(text, text, text).unwrap(), "both"), text, "{text:?}");
    }
    assert_eq!(to_tokens("a  b\r\n"), "a  \nb\u{2}\n\u{1}\n");
}

#[test]
fn different_places_and_different_words_are_joined() {
    let t = two(&[("f", "one\ntwo\nthree\nfour\nfive\n"), ("g", "the quick brown fox jumps\r\nend")]);
    write(&t.a, "f", "ONE\ntwo\nthree\nfour\nfive\n");
    write(&t.b, "f", "one\ntwo\nthree\nfour\nFIVE\n");
    write(&t.a, "g", "the slow brown fox jumps\r\nend");
    write(&t.b, "g", "the quick brown fox sleeps\r\nend");
    exchange(&t);
    for dir in [&t.a, &t.b] {
        assert_eq!(read(dir, "f"), "ONE\ntwo\nthree\nfour\nFIVE\n");
        assert_eq!(read(dir, "g"), "the slow brown fox sleeps\r\nend");
    }
}

#[test]
fn same_words_ask_and_change_nothing_and_each_answer_works() {
    for (choice, expected) in [("mine", "a blue hat\nB only\n"), ("theirs", "a red hat\nB only\n"), ("both", "a blue red hat\nB only\n")] {
        let t = two(&[("f", "a green hat\nrest\n")]);
        write(&t.a, "f", "a red hat\nrest\n");
        // The second line, which B alone changed, comes through whatever is chosen.
        write(&t.b, "f", "a blue hat\nB only\n");
        let q = clash(&t);
        assert_eq!((q.files.len(), q.files[0].path.as_str(), q.files[0].kind.as_str()), (1, "f", "text"));
        assert!(q.files[0].passages[0].0.contains("blue") && q.files[0].passages[0].1.contains("red"), "{q:?}");
        assert_eq!(read(&t.a, "f"), "a red hat\nrest\n");
        assert_eq!(read(&t.b, "f"), "a blue hat\nB only\n");
        assert_eq!(git(&t.b, &["status", "--porcelain"]), "");
        assert_eq!(choose(&t.b, &q, choice), None);
        assert_eq!(read(&t.b, "f"), expected, "{choice}");
        assert_eq!(sync(&t.a), None);
        assert_eq!(read(&t.a, "f"), expected, "{choice}");
    }
}

#[test]
fn binary_both_keeps_two_files() {
    let t = two(&[("p.bin", "\0base")]);
    write(&t.a, "p.bin", "\0theirs");
    write(&t.b, "p.bin", "\0mine");
    let q = clash(&t);
    assert_eq!(q.files[0].kind, "binary");
    assert_eq!(choose(&t.b, &q, "both"), None);
    assert_eq!(read(&t.b, "p.bin"), "\0mine");
    assert_eq!(read(&t.b, "p (other copy).bin"), "\0theirs");
}

#[test]
fn edit_against_delete() {
    for (choice, stays) in [("mine", false), ("theirs", true), ("both", true)] {
        let t = two(&[("f", "one\n"), ("g", "g\n")]);
        write(&t.a, "f", "edited\n");
        fs::remove_file(t.b.join("f")).unwrap();
        let q = clash(&t);
        assert_eq!(q.files[0].kind, "deleted by me");
        assert_eq!(choose(&t.b, &q, choice), None);
        assert_eq!(t.b.join("f").exists(), stays, "{choice}");
    }
}

#[test]
fn rename_against_edit_and_rename() {
    let text = "one\ntwo\nthree\nfour\nfive\nsix\n";
    let t = two(&[("f", text)]);
    write(&t.a, "f", text.replace("two", "TWO"));
    fs::rename(t.b.join("f"), t.b.join("new")).unwrap();
    exchange(&t);
    assert_eq!(read(&t.a, "new"), text.replace("two", "TWO"));
    assert!(!t.a.join("f").exists());

    let t = two(&[("f", text)]);
    fs::rename(t.a.join("f"), t.a.join("theirs")).unwrap();
    fs::rename(t.b.join("f"), t.b.join("mine")).unwrap();
    let q = clash(&t);
    assert_eq!(choose(&t.b, &q, "both"), None);
    assert!(!t.b.join("f").exists());
    assert_eq!(read(&t.b, "mine"), text);
    assert_eq!(read(&t.b, "theirs"), text);
}

#[test]
fn several_commits_offline_on_both_sides() {
    let t = two(&[("f", "one\ntwo\nthree\nfour\nfive\n")]);
    for (dir, name) in [(&t.a, "a"), (&t.b, "b")] {
        for i in 0..3 {
            write(dir, &format!("{name}{i}"), "x\n");
            commit_saved(&Loc::Local(dir.clone())).unwrap();
        }
    }
    assert_eq!(git(&t.a, &["log", "-1", "--format=%s"]).trim(), "Edit a2");
    exchange(&t);
    assert!(t.a.join("b2").exists() && t.b.join("a2").exists());
}

#[test]
fn a_file_saved_meanwhile_is_not_overwritten() {
    for diverged in [false, true] {
        let t = two(&[("f", "one\n"), ("g", "g\n")]);
        write(&t.a, "f", "theirs\n");
        assert_eq!(sync(&t.a), None);
        let loc = Loc::Local(t.b.clone());
        if diverged {
            write(&t.b, "g", "mine\n");
            commit_saved(&loc).unwrap();
        }
        git(&t.b, &["fetch", "-q"]);
        write(&t.b, "f", "saved just now\n");
        let mut ask = None;
        assert_eq!(catch_up(&loc, &Kept::new(&t.b).keeper, &mut false, &mut ask), Ok(None));
        assert_eq!(read(&t.b, "f"), "saved just now\n");
        // The next round commits it and finds the clash.
        assert!(sync(&t.b).is_some());
        assert_eq!(read(&t.b, "f"), "saved just now\n");
    }
}

#[test]
fn stale_answer_changes_nothing() {
    let t = two(&[("f", "one\n")]);
    write(&t.a, "f", "theirs\n");
    write(&t.b, "f", "mine\n");
    let q = clash(&t);
    write(&t.b, "f", "mine again\n");
    let again = choose(&t.b, &q, "theirs").expect("a fresh question");
    assert_ne!(again.head, q.head);
    assert_eq!(read(&t.b, "f"), "mine again\n");
    // Something saved elsewhere leaves the question as it was: the answer counts.
    write(&t.b, "other", "saved after the question\n");
    assert_eq!(choose(&t.b, &again, "theirs"), None);
    assert_eq!(read(&t.b, "f"), "theirs\n");
    assert_eq!(read(&t.b, "other"), "saved after the question\n");
}

#[test]
fn rows_of_equals_signs_are_not_taken_for_markers() {
    for n in [7, 8, 31, 32] {
        let row = "=".repeat(n);
        let (mine, theirs) = (format!("Mine\n{row}\nend\n"), format!("Theirs\n{row}{row}\nend\n"));
        let parts = word_merge("Old\n-\nend\n", &mine, &theirs).unwrap();
        assert!(parts.iter().any(|p| matches!(p, Part::Clash(..))));
        assert_eq!(assemble(&parts, "mine"), mine);
        assert_eq!(assemble(&parts, "theirs"), theirs);
    }
}

#[test]
fn without_the_setting_nothing_is_committed() {
    let t = two(&[("f", "one\n")]);
    write(&t.a, "f", "edited\n");
    let head = git(&t.a, &["rev-parse", "HEAD"]);
    auto_sync(&Loc::Local(t.a.clone()), &[], &Kept::new(&t.a).keeper, &mut false).unwrap();
    assert_eq!(git(&t.a, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&t.a, &["status", "--porcelain"]), " M f\n");
}

#[test]
fn nested_repository_is_not_committed() {
    let t = two(&[("f", "one\n")]);
    git(&t.a, &["init", "-q", "inner"]);
    write(&t.a, "inner/x", "x");
    write(&t.a, "f", "edited\n");
    let head = git(&t.a, &["rev-parse", "HEAD"]);
    assert!(commit_saved(&Loc::Local(t.a.clone())).unwrap_err().contains("inner"));
    assert_eq!(git(&t.a, &["rev-parse", "HEAD"]), head);
}
