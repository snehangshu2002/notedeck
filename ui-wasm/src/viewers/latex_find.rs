//! Finds the word clicked in the PDF in the LaTeX source.
//!
//! SyncTeX only names a line, often the last one of the paragraph. The words around the click are
//! compared with the source near that line to find the exact place.

/// A word of the source: UTF-16 columns on a 1-based line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub line: u32,
    pub col: u32,
    /// 0 when only the line is known.
    pub len: u32,
}

impl Place {
    pub fn line(line: u32) -> Self {
        Place { line, col: 0, len: 0 }
    }
}

/// Lines searched before and after the one SyncTeX gave.
const LINES_BEFORE: u32 = 80;
const LINES_AFTER: u32 = 40;
/// Words compared on each side of the clicked one.
const NEIGHBOURS: usize = 8;
/// Source words that may lie between two neighbours (arguments that are not printed…).
const GAP: usize = 5;
/// Lines SyncTeX is off by at most when little else confirms a match.
const NEAR: u32 = 3;

/// Commands whose first argument is not printed.
const HIDDEN_ARG: &[&str] = &[
    "label", "ref", "eqref", "pageref", "autoref", "cref", "Cref", "nameref", "hyperref", "cite", "citep", "citet", "citeauthor",
    "citeyear", "parencite", "textcite", "autocite", "footcite", "nocite", "begin", "end", "includegraphics", "input", "include",
    "vspace", "hspace", "href", "color", "textcolor", "colorbox", "usepackage", "documentclass", "bibliography",
    "bibliographystyle", "setlength", "setcounter", "pagestyle", "thispagestyle", "hypertarget", "hyperlink", "fontsize",
];

/// Commands that print letters.
const LETTERS: &[(&str, &str)] = &[
    ("ss", "ss"), ("o", "o"), ("O", "o"), ("ae", "ae"), ("AE", "ae"), ("oe", "oe"), ("OE", "oe"), ("aa", "a"), ("AA", "a"),
    ("l", "l"), ("L", "l"), ("i", "i"), ("j", "j"), ("LaTeX", "latex"), ("TeX", "tex"),
];

const FOLD: &[(&str, &str)] = &[
    ("a", "àáâãäåāăą"), ("c", "çćĉċč"), ("d", "ďđð"), ("e", "èéêëēĕėęě"), ("g", "ĝğġģ"), ("h", "ĥħ"), ("i", "ìíîïĩīĭįı"),
    ("j", "ĵȷ"), ("k", "ķ"), ("l", "ĺļľŀł"), ("n", "ñńņňŋ"), ("o", "òóôõöøōŏő"), ("r", "ŕŗř"), ("s", "śŝşšșſ"), ("t", "ţťŧț"),
    ("u", "ùúûüũūŭůűų"), ("w", "ŵ"), ("y", "ýÿŷ"), ("z", "źżž"), ("ae", "æ"), ("oe", "œ"), ("ss", "ß"), ("ff", "ﬀ"),
    ("fi", "ﬁ"), ("fl", "ﬂ"), ("ffi", "ﬃ"), ("ffl", "ﬄ"), ("st", "ﬅﬆ"),
];

/// Add a character to a word: lowercase, without accents, ligatures as letters.
/// False when it is not part of a word.
fn push_folded(word: &mut String, c: char) -> bool {
    if c.is_ascii_alphanumeric() {
        word.push(c.to_ascii_lowercase());
        return true;
    }
    if c.is_ascii() || !c.is_alphanumeric() {
        return false;
    }
    for c in c.to_lowercase() {
        match FOLD.iter().find(|(_, from)| from.contains(c)) {
            Some((to, _)) => word.push_str(to),
            None => word.push(c),
        }
    }
    true
}

/// Accents that stand alone: old TeX fonts print "é" as "´e", others use combining marks.
fn is_accent(c: char) -> bool {
    matches!(c, '`' | '´' | '¨' | 'ˆ' | '˜' | '¯' | '˘' | '˙' | '˚' | '¸' | '˝' | '˛' | 'ˇ' | '\u{300}'..='\u{36f}')
}

fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{ad}' | '\u{2010}' | '\u{2011}')
}

/// Words of the PDF text and the index of the clicked one (the nearest when between two).
fn pdf_words(before: &str, after: &str) -> Option<(Vec<String>, usize)> {
    let at = before.chars().count();
    let text: Vec<char> = before.chars().chain(after.chars()).collect();
    let mut words: Vec<(String, usize, usize)> = Vec::new();
    let mut word = String::new();
    let mut start = 0;
    let mut i = 0;
    while i < text.len() {
        let c = text[i];
        let was_empty = word.is_empty();
        if push_folded(&mut word, c) {
            if was_empty {
                start = i;
            }
        } else if is_hyphen(c) && !was_empty {
            // A word broken at the end of a line goes on in the next.
            let next = (i + 1..text.len()).find(|n| !text[*n].is_whitespace());
            match next {
                Some(n) if text[i + 1..n].contains(&'\n') && text[n].is_alphanumeric() => {
                    i = n;
                    continue;
                }
                _ if c == '\u{ad}' => {}
                _ => words.push((std::mem::take(&mut word), start, i)),
            }
        } else if !is_accent(c) && !was_empty {
            words.push((std::mem::take(&mut word), start, i));
        }
        i += 1;
    }
    if !word.is_empty() {
        words.push((word, start, text.len()));
    }
    let hit = (0..words.len()).min_by_key(|k| {
        let (_, s, e) = &words[*k];
        s.saturating_sub(at).max(at.saturating_sub(*e))
    })?;
    Some((words.into_iter().map(|w| w.0).collect(), hit))
}

#[derive(Debug)]
struct Word {
    text: String,
    line: u32,
    col: u32,
    end: u32,
    /// No white space between the word before and this one: a macro may split a printed word.
    glued: bool,
}

struct Reader {
    /// Character, line, UTF-16 column.
    chars: Vec<(char, u32, u32)>,
    words: Vec<Word>,
    word: String,
    start: usize,
    glued: bool,
}

impl Reader {
    fn at(&self, i: usize) -> Option<char> {
        self.chars.get(i).map(|c| c.0)
    }

    fn close(&mut self, end: usize) {
        if self.word.is_empty() {
            return;
        }
        let (_, line, col) = self.chars[self.start];
        let (c, end_line, end_col) = self.chars[end - 1];
        let end = if end_line == line { end_col + c.len_utf16() as u32 } else { col + 1 };
        self.words.push(Word { text: std::mem::take(&mut self.word), line, col, end, glued: self.glued });
        self.glued = true;
    }

    fn letters(&mut self, from: usize, s: &str) {
        if self.word.is_empty() {
            self.start = from;
        }
        self.word.push_str(s);
    }

    /// Index after the group that opens at `i`, or `i` when there is none.
    fn skip_group(&self, i: usize, open: char, shut: char) -> usize {
        if self.at(i) != Some(open) {
            return i;
        }
        let mut depth = 0;
        let mut n = i;
        while n < self.chars.len().min(i + 2000) {
            match self.chars[n].0 {
                '\\' => n += 1,
                c if c == open => depth += 1,
                c if c == shut => {
                    depth -= 1;
                    if depth == 0 {
                        return n + 1;
                    }
                }
                _ => {}
            }
            n += 1;
        }
        i
    }

    fn skip_spaces(&self, mut i: usize) -> usize {
        while matches!(self.at(i), Some(' ' | '\t')) {
            i += 1;
        }
        i
    }

    /// An accent command at `from`, its letter at `i` (maybe in braces). Index after it.
    fn accent(&mut self, from: usize, i: usize) -> usize {
        let braced = self.at(i) == Some('{');
        let mut n = i + braced as usize;
        let mut s = String::new();
        if self.at(n) == Some('\\') && matches!(self.at(n + 1), Some('i' | 'j')) {
            n += 1;
        }
        while let Some(c) = self.at(n) {
            if !push_folded(&mut s, c) {
                break;
            }
            n += 1;
            if !braced {
                break;
            }
        }
        self.letters(from, &s);
        if s.is_empty() {
            self.close(from);
        }
        n + (braced && self.at(n) == Some('}')) as usize
    }

    /// The command at the backslash `i`. Index after what it hides.
    fn command(&mut self, i: usize) -> usize {
        let Some(c) = self.at(i + 1) else { return i + 1 };
        if !c.is_ascii_alphabetic() {
            return match c {
                '-' => i + 2,
                '\'' | '`' | '^' | '"' | '~' | '=' | '.' => self.accent(i, i + 2),
                _ => {
                    self.close(i);
                    self.glued &= !matches!(c, '\\' | ' ' | ',' | ';' | ':');
                    i + 2
                }
            };
        }
        let mut n = i + 1;
        while self.at(n).is_some_and(|c| c.is_ascii_alphabetic()) {
            n += 1;
        }
        let name: String = self.chars[i + 1..n].iter().map(|c| c.0).collect();
        if let Some((_, s)) = LETTERS.iter().find(|(k, _)| *k == name) {
            self.letters(i, s);
            let end = self.skip_spaces(n);
            return if self.at(n) == Some('{') && self.at(n + 1) == Some('}') { n + 2 } else { end };
        }
        if matches!(name.as_str(), "c" | "v" | "u" | "H" | "k" | "r" | "b" | "d" | "t") {
            let n = self.skip_spaces(n);
            return self.accent(i, n);
        }
        self.close(i);
        if self.at(n) == Some('*') {
            n += 1;
        }
        if name != "item" {
            n = self.skip_group(n, '[', ']');
        }
        if HIDDEN_ARG.contains(&name.as_str()) {
            n = self.skip_group(n, '[', ']');
            n = self.skip_group(n, '{', '}');
        } else {
            n = self.skip_spaces(n);
        }
        n
    }
}

/// Printed words of the lines `first..=last` of the source.
fn source_words(source: &str, first: u32, last: u32) -> Vec<Word> {
    let mut chars = Vec::new();
    for (n, l) in source.split('\n').enumerate().skip(first as usize - 1).take((last - first + 1) as usize) {
        let mut col = 0;
        for c in l.chars().chain(['\n']) {
            chars.push((c, n as u32 + 1, col));
            col += c.len_utf16() as u32;
        }
    }
    let mut r = Reader { chars, words: Vec::new(), word: String::new(), start: 0, glued: false };
    let mut i = 0;
    while let Some(c) = r.at(i) {
        let was_empty = r.word.is_empty();
        if push_folded(&mut r.word, c) {
            if was_empty {
                r.start = i;
            }
            i += 1;
        } else if c == '\\' {
            i = r.command(i);
        } else if c == '%' {
            // A comment also hides the line break and the indent of the next line.
            r.close(i);
            while r.at(i).is_some_and(|c| c != '\n') {
                i += 1;
            }
            i = r.skip_spaces(i + 1);
        } else if ('\u{300}'..='\u{36f}').contains(&c) || c == '\u{ad}' {
            i += 1;
        } else {
            r.close(i);
            if c.is_whitespace() || c == '~' {
                r.glued = false;
            }
            i += 1;
        }
    }
    let end = r.chars.len();
    r.close(end);
    r.words
}

/// How many source words from `i` on make up `word` (0: they don't).
fn match_at(src: &[Word], i: usize, word: &str) -> usize {
    let mut rest = word;
    for (n, s) in src[i..].iter().enumerate() {
        if n > 0 && !s.glued {
            return 0;
        }
        match rest.strip_prefix(s.text.as_str()) {
            Some("") => return n + 1,
            Some(r) => rest = r,
            None => return 0,
        }
    }
    0
}

fn weight(word: &str) -> f64 {
    if word.chars().count() > 2 { 1.0 } else { 0.5 }
}

/// How well the words around `pdf[k]` agree with those around `src[i..i + n]`.
fn agreement(src: &[Word], i: usize, n: usize, pdf: &[String], k: usize) -> f64 {
    let mut sum = 0.0;
    let mut p = i + n;
    for w in pdf[k + 1..].iter().take(NEIGHBOURS) {
        let hit = (p..src.len().min(p + GAP)).find_map(|j| Some((j, match_at(src, j, w))).filter(|h| h.1 > 0));
        if let Some((j, n)) = hit {
            sum += weight(w);
            p = j + n;
        }
    }
    let mut p = i;
    for w in pdf[..k].iter().rev().take(NEIGHBOURS) {
        let hit = (p.saturating_sub(GAP)..p).rev().find(|j| {
            let n = match_at(src, *j, w);
            n > 0 && j + n <= p
        });
        if let Some(j) = hit {
            sum += weight(w);
            p = j;
        }
    }
    sum
}

/// The place in `source` of the text clicked in the PDF, which reads `before` up to the click and
/// `after` from there ("\n" between lines). `line` is what SyncTeX gave. None when nothing there
/// matches well.
pub fn locate(source: &str, line: u32, before: &str, after: &str) -> Option<Place> {
    let (pdf, hit) = pdf_words(before, after)?;
    let line = line.max(1);
    let src = source_words(source, line.saturating_sub(LINES_BEFORE).max(1), line + LINES_AFTER);
    // The clicked word may not be in the source (a number, a macro's text): then the nearest that is.
    for step in [0i64, -1, 1, -2, 2, -3, 3] {
        let Some(k) = usize::try_from(hit as i64 + step).ok().filter(|k| *k < pdf.len()) else { continue };
        let around = pdf[..k].iter().rev().take(NEIGHBOURS).chain(pdf[k + 1..].iter().take(NEIGHBOURS));
        let most: f64 = around.map(|w| weight(w)).sum();
        let found: Vec<(usize, usize, u32)> = (0..src.len())
            .filter_map(|i| Some((i, match_at(&src, i, &pdf[k]), src[i].line.abs_diff(line))).filter(|f| f.1 > 0))
            .collect();
        let mut best: Option<(f64, usize, usize)> = None;
        for &(i, n, off) in &found {
            let sum = agreement(&src, i, n, &pdf, k);
            let near = step == 0 && off <= NEAR;
            let nearest = || found.iter().filter(|f| f.2 <= off).count() == 1;
            let sure = sum >= 2.5 && sum >= most * 0.25
                || near && sum >= 1.0 && sum >= most * 0.25
                || near && pdf[k].chars().count() > 3 && nearest();
            // The distance decides between places with the same words.
            let score = sum - off as f64 * 0.03;
            if sure && best.is_none_or(|b| score > b.0) {
                best = Some((score, i, n));
            }
        }
        if let Some((_, i, n)) = best {
            let (a, b) = (&src[i], &src[i + n - 1]);
            let end = if b.line == a.line { b.end } else { a.end };
            return Some(Place { line: a.line, col: a.col, len: end.saturating_sub(a.col).max(1) });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The source text found when clicking at `|` in `pdf`.
    fn click(src: &str, line: u32, pdf: &str) -> Option<(u32, String)> {
        let (before, after) = pdf.split_once('|').unwrap();
        let p = locate(src, line, before, after)?;
        let l: Vec<u16> = src.split('\n').nth(p.line as usize - 1).unwrap().encode_utf16().collect();
        Some((p.line, String::from_utf16(&l[p.col as usize..(p.col + p.len) as usize]).unwrap()))
    }

    fn at(line: u32, s: &str) -> Option<(u32, String)> {
        Some((line, s.to_string()))
    }

    #[test]
    fn finds_the_word_in_a_long_line() {
        let src = "Intro.\n\nThe cat saw the dog near the old house while the bird sang in the tree.\n";
        assert_eq!(click(src, 3, "The cat saw the dog near the old\nhou|se while the bird"), at(3, "house"));
        // Repeated words: the neighbours tell which one.
        let col = |pdf: &str| {
            let (b, a) = pdf.split_once('|').unwrap();
            locate(src, 3, b, a).unwrap().col as usize
        };
        let l = src.lines().nth(2).unwrap();
        assert_eq!(col("The cat saw t|he dog near the old"), l.find("the dog").unwrap());
        assert_eq!(col("near the old house while t|he bird sang"), l.find("the bird").unwrap());
        assert_eq!(col("the bird sang in |the tree."), l.find("the tree").unwrap());
    }

    #[test]
    fn corrects_the_line_of_a_wrapped_paragraph() {
        let src = "One two three four\nfive six seven eight\nnine ten eleven twelve\n\nOther text";
        assert_eq!(click(src, 4, "One two three four five s|ix seven eight nine"), at(2, "six"));
    }

    #[test]
    fn nearest_of_two_equal_paragraphs() {
        let p = "Alpha beta gamma delta epsilon.\n";
        let src = format!("{p}\n\n\n\n{p}\n\n\n\n{p}");
        assert_eq!(click(&src, 6, "Alpha beta gam|ma delta epsilon"), at(6, "gamma"));
        assert_eq!(click(&src, 11, "Alpha beta gam|ma delta epsilon"), at(11, "gamma"));
    }

    #[test]
    fn ligatures_hyphens_and_accents() {
        let src = "The first efficient computation of a well-known caf\\'e and na\\\"{\\i}ve \\c{c}a, d\u{e9}j\u{e0} vu.";
        assert_eq!(click(src, 1, "The |ﬁrst eﬃcient compu-\ntation of"), at(1, "first"));
        assert_eq!(click(src, 1, "The ﬁrst eﬃ|cient compu-\ntation of"), at(1, "efficient"));
        assert_eq!(click(src, 1, "eﬃcient compu-\nta|tion of a well-known"), at(1, "computation"));
        assert_eq!(click(src, 1, "computation of a well-\nkno|wn café and"), at(1, "well-known"));
        assert_eq!(click(src, 1, "a well-known caf|´e and naïve"), at(1, "caf\\'e"));
        assert_eq!(click(src, 1, "well-known café and na|ïve ça, déjà vu"), at(1, "na\\\"{\\i}ve"));
        assert_eq!(click(src, 1, "naïve ça, déj|à vu."), at(1, "d\u{e9}j\u{e0}"));
    }

    #[test]
    fn text_split_by_macros() {
        let src = "See \\textbf{bold} words in~\\cite[p.~3]{knuth} and Some{\\bf thing} else, % not here\nfor \\href{http://x.y/words}{linked words} too.";
        assert_eq!(click(src, 1, "See bo|ld words in [3] and Something else"), at(1, "bold"));
        assert_eq!(click(src, 1, "in [3, p. 3] and Some|thing else, for"), at(1, "Some{\\bf thing"));
        assert_eq!(click(src, 1, "else, for linked wor|ds too."), at(2, "words"));
        // The number is not in the source: the word before it is.
        assert_eq!(click(src, 1, "See bold words in [1|2] and Something else, for linked"), at(1, "in"));
    }

    #[test]
    fn headings_and_short_text() {
        let src = "\\section{Results}\\label{sec:results}\nText.\n\\caption{Results}";
        assert_eq!(click(src, 1, "3 Res|ults\nText."), at(1, "Results"));
        assert_eq!(click(src, 3, "Figure 1: Res|ults"), at(3, "Results"));
    }

    #[test]
    fn falls_back_when_nothing_matches() {
        assert_eq!(click("Some text of the file.\nMore.", 1, "completely |different words"), None);
        assert_eq!(click("Some text of the file.\nMore.", 1, "completely t|he different words are here now"), None);
        assert_eq!(locate("text", 1, " ", "."), None);
        assert_eq!(locate("", 9, "a", "b"), None);
        assert_eq!(locate("\\", 1, "a", "b"), None);
        assert_eq!(locate("a\\'", 1, "x", "y"), None);
    }

    #[test]
    fn columns_are_utf16() {
        let src = "\u{1d465}\u{1f600} is the smiling variable here";
        let p = locate(src, 1, "is the smi", "ling variable here").unwrap();
        assert_eq!((p.col, p.len), (4 + 8, 7));
    }
}
