//! Plain-text matching: no regular expressions, byte ranges in the text as it is.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Find {
    pub match_case: bool,
    /// The match must not continue a word before it.
    pub word_start: bool,
    /// The match must not continue into a word after it.
    pub word_end: bool,
    /// Whether `_` is part of a word (the search index says it is not).
    pub underscore: bool,
}

impl Find {
    /// The options of find and replace.
    #[allow(dead_code)] // find and replace
    pub fn new(match_case: bool, whole_word: bool) -> Find {
        Find { match_case, word_start: whole_word, word_end: whole_word, underscore: true }
    }

    fn is_word(&self, c: char) -> bool {
        // Combining marks belong to the letter before them.
        c.is_alphanumeric() || (self.underscore && c == '_') || ('\u{300}'..='\u{36f}').contains(&c)
    }

    /// Where a match of `needle` that starts at byte `at` ends.
    fn end_at(&self, text: &str, at: usize, needle: &[char]) -> Option<usize> {
        let mut n = 0;
        for (i, c) in text[at..].char_indices() {
            if self.match_case {
                if needle[n] != c {
                    return None;
                }
                n += 1;
            } else {
                // A letter whose lower case is longer (İ) matches as a whole or not at all.
                for l in c.to_lowercase() {
                    if needle.get(n) != Some(&l) {
                        return None;
                    }
                    n += 1;
                }
            }
            if n == needle.len() {
                return Some(at + i + c.len_utf8());
            }
        }
        None
    }

    fn bounded(&self, text: &str, start: usize, end: usize) -> bool {
        let edge = |c: Option<char>| c.is_some_and(|c| self.is_word(c));
        let inside = &text[start..end];
        (!self.word_start || !edge(inside.chars().next()) || !edge(text[..start].chars().next_back()))
            && (!self.word_end || !edge(inside.chars().next_back()) || !edge(text[end..].chars().next()))
    }

    /// Disjoint byte ranges of `needle` in `text`, left to right. A byte order mark at the
    /// start is never part of a match.
    pub fn ranges(&self, text: &str, needle: &str) -> Vec<(usize, usize)> {
        let needle: Vec<char> = if self.match_case { needle.chars().collect() } else { needle.chars().flat_map(char::to_lowercase).collect() };
        let mut out = Vec::new();
        if needle.is_empty() {
            return out;
        }
        let mut at = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
        while at < text.len() {
            match self.end_at(text, at, &needle).filter(|&end| self.bounded(text, at, end)) {
                Some(end) => {
                    out.push((at, end));
                    at = end;
                }
                None => at += text[at..].chars().next().map_or(1, char::len_utf8),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'a>(f: Find, text: &'a str, needle: &str) -> Vec<&'a str> {
        f.ranges(text, needle).into_iter().map(|(a, b)| &text[a..b]).collect()
    }

    #[test]
    fn case_and_whole_word() {
        let text = "Cat cat catalog concat CAT cat_x cat-y";
        assert_eq!(found(Find::new(false, false), text, "cat").len(), 7);
        assert_eq!(found(Find::new(true, false), text, "cat").len(), 5);
        assert_eq!(found(Find::new(false, true), text, "cat"), ["Cat", "cat", "CAT", "cat"]);
        assert_eq!(found(Find::new(true, true), text, "cat").len(), 2);
        // A needle that ends in punctuation needs no boundary there.
        assert_eq!(found(Find::new(true, true), "a (b)c", "(b)").len(), 1);
    }

    #[test]
    fn ranges_are_right_where_lower_case_changes_the_length() {
        let text = "İstanbul ẞ ǅ i̇x É";
        assert_eq!(found(Find::new(false, false), text, "istanbul"), Vec::<&str>::new());
        assert_eq!(found(Find::new(false, false), text, "İSTANBUL"), ["İstanbul"]);
        assert_eq!(found(Find::new(false, false), text, "ß"), ["ẞ"]);
        assert_eq!(found(Find::new(false, false), text, "é"), ["É"]);
        // "i" must not match half of the lower case of İ.
        assert_eq!(found(Find::new(false, false), "İ", "i"), Vec::<&str>::new());
        for (a, b) in Find::new(false, false).ranges("İİabcİ abc", "ABC") {
            assert_eq!(&"İİabcİ abc"[a..b], "abc");
        }
    }

    #[test]
    fn empty_overlap_bom_and_crlf() {
        assert!(Find::default().ranges("abc", "").is_empty());
        assert!(Find::default().ranges("", "a").is_empty());
        assert_eq!(Find::default().ranges("aaaa", "aa"), [(0, 2), (2, 4)]);
        assert_eq!(Find::default().ranges("\u{feff}ab\r\nab", "ab"), [(3, 5), (7, 9)]);
        assert!(Find::default().ranges("\u{feff}ab", "\u{feff}").is_empty());
    }

    #[test]
    fn a_combining_mark_is_part_of_the_word() {
        assert!(Find::new(false, true).ranges("cafe\u{301}", "cafe").is_empty());
    }
}
