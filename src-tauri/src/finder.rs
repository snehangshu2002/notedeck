//! Search in one library's index. Every match of the words and filters is found before the
//! list is cut to what is shown.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::db::{escape_html, file_name_of, highlight_terms, is_markdown, plain_markdown, snippet_html, Hit};
use crate::query::{Expr, Filters, Query, Term};
use crate::textmatch::Find;

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub match_case: bool,
    pub whole_word: bool,
}

impl Options {
    fn exact(self) -> bool {
        self.match_case || self.whole_word
    }

    /// Whether `text` really holds `term`: the index ignores case and accents.
    pub fn holds(self, text: &str, term: &Term) -> bool {
        // The index only matches from the start of a word.
        let find = Find { match_case: self.match_case, word_start: true, word_end: self.whole_word, underscore: self.whole_word };
        if term.phrase {
            let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            !find.ranges(&words(text), &words(&term.text)).is_empty()
        } else {
            !find.ranges(text, &term.text).is_empty()
        }
    }
}

/// The FTS5 expression for one term. Everything the user typed is inside quotes, so none of
/// it is read as syntax.
fn fts_term(term: &Term, opts: Options) -> String {
    let quoted = term.text.replace('"', "\"\"");
    if term.phrase || opts.whole_word {
        format!("\"{quoted}\"")
    } else {
        format!("\"{quoted}\"*")
    }
}

fn any_fts(terms: &[&Term], opts: Options) -> Option<String> {
    (!terms.is_empty()).then(|| terms.iter().map(|t| fts_term(t, opts)).collect::<Vec<_>>().join(" OR "))
}

/// The documents that satisfy `expr`; `leaf` gives those that hold one term.
fn eval<K: std::hash::Hash + Eq + Clone>(
    expr: &Expr,
    all: &HashSet<K>,
    leaf: &mut dyn FnMut(&Term) -> rusqlite::Result<HashSet<K>>,
) -> rusqlite::Result<HashSet<K>> {
    Ok(match expr {
        Expr::Term(t) => leaf(t)?,
        Expr::Not(e) => {
            let not = eval(e, all, leaf)?;
            all.difference(&not).cloned().collect()
        }
        Expr::Or(v) => {
            let mut out = HashSet::new();
            for e in v {
                out.extend(eval(e, all, leaf)?);
            }
            out
        }
        Expr::And(v) => {
            let mut out: Option<HashSet<K>> = None;
            for e in v {
                let one = eval(e, all, leaf)?;
                out = Some(match out {
                    Some(o) => o.intersection(&one).cloned().collect(),
                    None => one,
                });
            }
            out.unwrap_or_default()
        }
    })
}

/// What the filters need to know about each file.
struct Facets {
    tags: HashMap<String, HashSet<String>>,
    props: HashMap<String, HashMap<String, String>>,
}

impl Facets {
    fn load(conn: &Connection, q: &Query) -> rusqlite::Result<Facets> {
        let mut f = Facets { tags: HashMap::new(), props: HashMap::new() };
        if !q.require.tags.is_empty() || !q.exclude.tags.is_empty() {
            let mut stmt = conn.prepare("SELECT path, tag FROM tags")?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (path, tag) = row?;
                f.tags.entry(path).or_default().insert(tag.to_lowercase());
            }
        }
        if !q.require.props.is_empty() || !q.exclude.props.is_empty() {
            let mut stmt = conn.prepare("SELECT path, key, value FROM note_props")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
            for row in rows {
                let (path, key, value) = row?;
                f.props.entry(path).or_default().insert(key.to_lowercase(), value.to_lowercase());
            }
        }
        Ok(f)
    }

    fn has_tag(&self, path: &str, tag: &str) -> bool {
        self.tags.get(path).is_some_and(|t| t.contains(tag))
    }

    fn has_prop(&self, path: &str, (k, v): &(String, String)) -> bool {
        self.props.get(path).and_then(|p| p.get(k)) == Some(v)
    }

    fn passes(&self, path: &str, q: &Query) -> bool {
        let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let lower = path.to_lowercase();
        let inside = |f: &String| lower == *f || lower.starts_with(&format!("{f}/"));
        let Filters { exts, tags, folders, props } = &q.require;
        let not = &q.exclude;
        (exts.is_empty() || exts.contains(&ext))
            && folders.iter().all(inside)
            && tags.iter().all(|t| self.has_tag(path, t))
            && props.iter().all(|p| self.has_prop(path, p))
            && !not.exts.contains(&ext)
            && !not.folders.iter().any(inside)
            && !not.tags.iter().any(|t| self.has_tag(path, t))
            && !not.props.iter().any(|p| self.has_prop(path, p))
    }
}

/// A snippet around the first exact match of one of `terms`, marked like an FTS snippet.
fn exact_snippet(body: &str, terms: &[&Term], opts: Options) -> Option<String> {
    let find = Find { match_case: opts.match_case, word_start: true, word_end: opts.whole_word, underscore: opts.whole_word };
    let (start, end) = terms.iter().filter_map(|t| find.ranges(body, &t.text).first().copied()).min()?;
    let before: String = {
        let tail: Vec<char> = body[..start].chars().rev().take(60).collect();
        tail.into_iter().rev().collect()
    };
    let after: String = body[end..].chars().take(100).collect();
    let dots = |cut: bool| if cut { "\u{2026}" } else { "" };
    Some(format!(
        "{}{before}\u{1}{}\u{2}{after}{}",
        dots(before.len() < start),
        &body[start..end],
        dots(end + after.len() < body.len())
    ))
}

fn hit(root: u32, path: String, snippet: String, score: f64, note: bool, page: Option<i64>) -> Hit {
    Hit {
        root,
        name: file_name_of(&path).to_string(),
        path,
        snippet,
        score,
        source: if note { "note" } else { "file" },
        match_kind: match (note, page) {
            (true, Some(_)) => "annotation",
            (true, None) => "note",
            _ => "file",
        },
        page,
        sheet: None,
        line: None,
    }
}

/// Matching files of the library, companion notes and PDF highlights: at most `limit` of them,
/// best first, and how many there are in all.
#[cfg(test)]
pub fn search(conn: &Connection, root: u32, q: &Query, opts: Options, limit: usize) -> rusqlite::Result<(Vec<Hit>, usize)> {
    search_in(conn, root, q, opts, limit, &|_| true)
}

/// `search` among the files that `visible` accepts. The others leave no trace, also not in the
/// number of matches.
pub fn search_in(conn: &Connection, root: u32, q: &Query, opts: Options, limit: usize, visible: &dyn Fn(&str) -> bool) -> rusqlite::Result<(Vec<Hit>, usize)> {
    if q.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let facets = Facets::load(conn, q)?;
    let terms = q.positive_terms();
    let ranked = any_fts(&terms, opts);
    let mut hits = Vec::new();
    let mut total = 0;

    if !q.in_note {
        total += search_files(conn, root, q, opts, limit, &facets, visible, &mut hits)?;
    }
    // Notes and highlights: for words, or when asked for.
    if q.in_note || !terms.is_empty() {
        let mut found = search_notes(conn, root, q, opts, &facets, ranked.as_deref())?;
        found.retain(|h| visible(&h.path));
        total += found.len();
        hits.extend(found);
    }
    hits.sort_by(|a, b| a.score.partial_cmp(&b.score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(limit);
    Ok((hits, total))
}

#[allow(clippy::too_many_arguments)]
fn search_files(
    conn: &Connection,
    root: u32,
    q: &Query,
    opts: Options,
    limit: usize,
    facets: &Facets,
    visible: &dyn Fn(&str) -> bool,
    hits: &mut Vec<Hit>,
) -> rusqlite::Result<usize> {
    let mut paths: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, path FROM files")?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (id, path) = row?;
            paths.insert(id, path);
        }
    }
    let all: HashSet<i64> = paths.keys().copied().collect();
    let matched = match &q.expr {
        None => all,
        Some(expr) => {
            let mut matching = conn.prepare("SELECT rowid FROM fts WHERE fts MATCH ?1")?;
            let mut content = conn.prepare("SELECT name, body FROM fts WHERE rowid = ?1")?;
            eval(expr, &all, &mut |term| {
                let ids: Vec<i64> = matching.query_map([fts_term(term, opts)], |r| r.get(0))?.collect::<Result<_, _>>()?;
                let mut out = HashSet::new();
                for id in ids.into_iter().filter(|id| all.contains(id)) {
                    let real = !opts.exact()
                        || content
                            .query_row([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                            .optional()?
                            .is_some_and(|(name, body)| opts.holds(&name, term) || opts.holds(&body, term));
                    if real {
                        out.insert(id);
                    }
                }
                Ok(out)
            })?
        }
    };
    let terms = q.positive_terms();
    let ranked = any_fts(&terms, opts);
    let mut scores: HashMap<i64, f64> = HashMap::new();
    if let Some(m) = &ranked {
        let mut stmt = conn.prepare("SELECT rowid, bm25(fts, 8.0, 1.0) FROM fts WHERE fts MATCH ?1")?;
        for row in stmt.query_map([m], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (id, score) = row?;
            scores.insert(id, score);
        }
    }
    let mut found: Vec<(f64, &String, i64)> = matched
        .iter()
        .filter_map(|id| paths.get(id).map(|p| (scores.get(id).copied().unwrap_or(0.0), p, *id)))
        .filter(|(_, path, _)| facets.passes(path, q) && visible(path))
        .collect();
    found.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.1.cmp(b.1)));
    let total = found.len();

    let mut snippet = conn.prepare("SELECT snippet(fts, 1, char(1), char(2), '…', 24) FROM fts WHERE fts MATCH ?1 AND rowid = ?2")?;
    let mut body = conn.prepare("SELECT body FROM fts WHERE rowid = ?1")?;
    // Snippets only for what is shown: they are the slow part.
    for (score, path, id) in found.into_iter().take(limit) {
        let text = match &ranked {
            Some(_) if opts.exact() => {
                body.query_row([id], |r| r.get::<_, String>(0)).optional()?.and_then(|b| exact_snippet(&b, &terms, opts))
            }
            Some(m) => snippet.query_row(params![m, id], |r| r.get::<_, String>(0)).optional()?,
            None => None,
        };
        let text = text.map_or_else(|| escape_html(path), |s| snippet_html(&s, is_markdown(path)));
        hits.push(hit(root, path.clone(), text, score, false, None));
    }
    Ok(total)
}

fn search_notes(
    conn: &Connection,
    root: u32,
    q: &Query,
    opts: Options,
    facets: &Facets,
    ranked: Option<&str>,
) -> rusqlite::Result<Vec<Hit>> {
    let terms = q.positive_terms();
    let mut hits = Vec::new();

    // Companion notes.
    let notes: Vec<(String, String)> = conn
        .prepare("SELECT path, body FROM file_notes ORDER BY updated DESC")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let bodies: HashMap<&String, &String> = notes.iter().map(|(p, b)| (p, b)).collect();
    let all: HashSet<String> = notes.iter().map(|(p, _)| p.clone()).collect();
    let matched = match &q.expr {
        None => all.clone(),
        Some(expr) => {
            let mut matching = conn.prepare("SELECT path FROM notes_fts WHERE notes_fts MATCH ?1")?;
            eval(expr, &all, &mut |term| {
                let found: Vec<String> = matching.query_map([fts_term(term, opts)], |r| r.get(0))?.collect::<Result<_, _>>()?;
                Ok(found
                    .into_iter()
                    .filter(|p| bodies.get(p).is_some_and(|b| !opts.exact() || opts.holds(file_name_of(p), term) || opts.holds(b, term)))
                    .collect())
            })?
        }
    };
    let mut snippet = conn.prepare(
        "SELECT snippet(notes_fts, 2, char(1), char(2), '…', 24), bm25(notes_fts, 0.0, 4.0, 1.5)
         FROM notes_fts WHERE notes_fts MATCH ?1 AND path = ?2",
    )?;
    for (path, body) in notes.iter().filter(|(p, _)| matched.contains(p) && facets.passes(p, q)) {
        let marked = match ranked {
            Some(m) => snippet.query_row(params![m, path], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))).optional()?,
            None => None,
        };
        let (text, score) = match marked {
            Some((s, score)) => {
                let s = if opts.exact() { exact_snippet(body, &terms, opts).unwrap_or(s) } else { s };
                (snippet_html(&s, true), score)
            }
            None => (highlight_terms(&plain_markdown(body), &[]), 0.0),
        };
        hits.push(hit(root, path.clone(), text, score, true, None));
    }

    // PDF highlights, with a jump to their page.
    let marks: Vec<(String, i64, String, String)> = conn
        .prepare("SELECT path, page, quote, comment FROM pdf_annotations ORDER BY updated DESC")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let all: HashSet<usize> = (0..marks.len()).collect();
    let text_of = |i: usize| format!("{} {}", marks[i].2, marks[i].3);
    let matched = match &q.expr {
        None => all.clone(),
        Some(expr) => eval(expr, &all, &mut |term| {
            let needle = term.text.to_lowercase();
            Ok((0..marks.len())
                .filter(|&i| if opts.exact() { opts.holds(&text_of(i), term) } else { text_of(i).to_lowercase().contains(&needle) })
                .collect())
        })?,
    };
    let words: Vec<String> = terms.iter().map(|t| t.text.clone()).collect();
    for (i, (path, page, quote, comment)) in marks.iter().enumerate() {
        if !matched.contains(&i) || !facets.passes(path, q) {
            continue;
        }
        let raw = match (quote.trim().is_empty(), comment.trim().is_empty()) {
            (false, false) => format!("{quote} — {comment}"),
            (true, false) => comment.clone(),
            _ => quote.clone(),
        };
        let score = if ranked.is_some() { -0.5 } else { 0.1 };
        hits.push(hit(root, path.clone(), highlight_terms(&raw, &words), score, true, Some(*page)));
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::query::parse;

    fn library(files: &[(&str, &str)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::init_schema(&conn).unwrap();
        for (path, body) in files {
            db::upsert_file(&conn, path, 1, 1, file_name_of(path), body).unwrap();
        }
        conn
    }

    fn paths(conn: &Connection, q: &str, opts: Options) -> Vec<String> {
        let mut v: Vec<String> = search(conn, 1, &parse(q), opts, 1000).unwrap().0.into_iter().map(|h| h.path).collect();
        v.sort();
        v
    }

    const PLAIN: Options = Options { match_case: false, whole_word: false };

    fn sample() -> Connection {
        library(&[
            ("a.md", "The quick brown fox"),
            ("b.md", "A brown quick dog"),
            ("c.md", "Foxes and Dogs"),
            ("d/e.md", "nothing here"),
        ])
    }

    #[test]
    fn phrases_or_and_not() {
        let c = sample();
        assert_eq!(paths(&c, "quick brown", PLAIN), ["a.md", "b.md"]);
        assert_eq!(paths(&c, "\"quick brown\"", PLAIN), ["a.md"]);
        assert_eq!(paths(&c, "fox OR dog", PLAIN), ["a.md", "b.md", "c.md"]);
        assert_eq!(paths(&c, "brown -fox", PLAIN), ["b.md"]);
        assert_eq!(paths(&c, "brown NOT dog", PLAIN), ["a.md"]);
        assert_eq!(paths(&c, "(fox OR dog) brown", PLAIN), ["a.md", "b.md"]);
        assert_eq!(paths(&c, "-brown", PLAIN), ["c.md", "d/e.md"]);
        assert_eq!(paths(&c, "-brown -folder:d", PLAIN), ["c.md"]);
    }

    #[test]
    fn no_query_is_an_sql_error() {
        let c = sample();
        db::upsert_note_prop(&c, "a.md", "k", "v", "string").unwrap();
        for q in [
            "", "\"", "\"\"", "(", ")", "OR", "NOT", "-", "a OR", "OR a", "()", "*", "\"*\"", "a*", "^a", "a:b", "{a b}", "a+b",
            "NEAR(a b)", "a \u{0} b", "'; DROP TABLE files; --", "\"a\"\"", "body:x", "name : x", "日本", "💥", "x\"y", "- - -", "AND AND",
            "NOT NOT NOT", "col:(x)", "\\", "%", "_",
        ] {
            for opts in [PLAIN, Options { match_case: true, whole_word: true }] {
                search(&c, 1, &parse(q), opts, 10).unwrap_or_else(|e| panic!("{q:?}: {e}"));
            }
        }
    }

    #[test]
    fn match_case_and_whole_word() {
        let c = library(&[("a.md", "Cat sat"), ("b.md", "a cat"), ("c.md", "catalog"), ("d.md", "my_cat")]);
        let case = Options { match_case: true, whole_word: false };
        let word = Options { match_case: false, whole_word: true };
        assert_eq!(paths(&c, "cat", PLAIN), ["a.md", "b.md", "c.md", "d.md"]);
        assert_eq!(paths(&c, "cat", case), ["b.md", "c.md", "d.md"]);
        assert_eq!(paths(&c, "Cat", case), ["a.md"]);
        assert_eq!(paths(&c, "cat", word), ["a.md", "b.md"]);
        assert_eq!(paths(&c, "-Cat", case), ["b.md", "c.md", "d.md"]);
        assert_eq!(paths(&c, "\"Cat sat\"", case), ["a.md"]);
        assert!(paths(&c, "\"cat sat\"", case).is_empty());
        let (hits, _) = search(&c, 1, &parse("Cat"), case, 10).unwrap();
        assert_eq!(hits[0].snippet, "<mark>Cat</mark> sat");
    }

    #[test]
    fn a_filter_finds_the_last_ranked_match_and_the_total_is_right() {
        let mut files: Vec<(String, String)> = (0..1300).map(|i| (format!("n{i:04}.md"), "apple apple apple".to_string())).collect();
        files.push(("last.md".into(), format!("apple {}", "filler ".repeat(500))));
        let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let c = library(&refs);
        db::set_tags(&c, "last.md", &["rare".into()]).unwrap();
        for q in ["apple tag:rare", "apple tag:rare ext:md", "tag:rare"] {
            assert_eq!(paths(&c, q, PLAIN), ["last.md"], "{q}");
        }
        let (hits, total) = search(&c, 1, &parse("apple"), PLAIN, 50).unwrap();
        assert_eq!((hits.len(), total), (50, 1301));
        let (hits, total) = search(&c, 1, &parse("ext:md"), PLAIN, 50).unwrap();
        assert_eq!((hits.len(), total), (50, 1301));
    }

    #[test]
    fn notes_and_highlights_follow_the_same_rules() {
        let mut c = library(&[("p.pdf", "")]);
        db::save_file_note(&mut c, "p.pdf", "Alpha beta remark").unwrap();
        assert_eq!(paths(&c, "\"alpha beta\"", PLAIN), ["p.pdf"]);
        assert!(paths(&c, "alpha -beta", PLAIN).is_empty());
        assert!(paths(&c, "alpha", Options { match_case: true, whole_word: false }).is_empty());
        assert_eq!(paths(&c, "in:note zeta OR beta", PLAIN), ["p.pdf"]);
    }
}
