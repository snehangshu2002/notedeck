//! The search query language: words, `"exact phrases"`, `OR`, `-word` / `NOT`, brackets, and
//! the filters `ext:`, `tag:`, `folder:`, `prop:key=value` and `in:note`.
//!
//! Parsing never fails: what makes no sense is left out or taken as a word. Filters apply to
//! the whole query, wherever they are written; a negated one (`-tag:old`) excludes.

/// Longest query looked at, in pieces.
const MAX_TOKENS: usize = 200;
/// Brackets deeper than this are ignored.
const MAX_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub text: String,
    /// Written in quotes: these words, whole and in this order.
    pub phrase: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Term(Term),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    pub exts: Vec<String>,
    pub tags: Vec<String>,
    pub folders: Vec<String>,
    pub props: Vec<(String, String)>,
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        *self == Filters::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// The words to look for. `None`: only filters (or nothing at all).
    pub expr: Option<Expr>,
    pub require: Filters,
    pub exclude: Filters,
    pub in_note: bool,
}

impl Query {
    pub fn has_filters(&self) -> bool {
        self.in_note || !self.require.is_empty() || !self.exclude.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.expr.is_none() && !self.has_filters()
    }

    /// The words and phrases that a result may contain (not the negated ones).
    pub fn positive_terms(&self) -> Vec<&Term> {
        fn walk<'a>(e: &'a Expr, out: &mut Vec<&'a Term>) {
            match e {
                Expr::Term(t) => out.push(t),
                Expr::And(v) | Expr::Or(v) => v.iter().for_each(|e| walk(e, out)),
                Expr::Not(_) => {}
            }
        }
        let mut out = Vec::new();
        if let Some(e) = &self.expr {
            walk(e, &mut out);
        }
        out
    }

    /// Words only: every one of them must be there. Such a query also searches file names.
    pub fn plain_words(&self) -> Option<Vec<&str>> {
        if self.has_filters() {
            return None;
        }
        let word = |e: &'_ Expr| match e {
            Expr::Term(t) if !t.phrase => Some(()),
            _ => None,
        };
        match self.expr.as_ref()? {
            Expr::And(v) => v.iter().all(|e| word(e).is_some()).then(|| self.positive_terms().iter().map(|t| t.text.as_str()).collect()),
            e => word(e).map(|_| self.positive_terms().iter().map(|t| t.text.as_str()).collect()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Open,
    Close,
    Not,
    Or,
    And,
    Word(String),
    Phrase(String),
}

/// Whether the index could find anything for `s`.
fn searchable(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

fn is_filter_start(word: &str) -> bool {
    let w = word.to_lowercase();
    ["ext:", "tag:", "folder:", "prop:"].iter().any(|p| w.starts_with(p))
}

fn tokens(raw: &str) -> Vec<Token> {
    let chars: Vec<char> = raw.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let closing_quote = |from: usize| (from..chars.len()).find(|&i| chars[i] == '"');
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() && out.len() < MAX_TOKENS {
        let c = chars[i];
        let next_is_text = chars.get(i + 1).is_some_and(|n| !n.is_whitespace());
        if c.is_whitespace() {
            i += 1;
        } else if c == '(' {
            if depth < MAX_DEPTH {
                depth += 1;
                out.push(Token::Open);
            }
            i += 1;
        } else if c == ')' {
            if depth > 0 {
                depth -= 1;
                out.push(Token::Close);
            }
            i += 1;
        } else if c == '-' && next_is_text {
            out.push(Token::Not);
            i += 1;
        } else if c == '"' {
            match closing_quote(i + 1) {
                Some(end) => {
                    out.push(Token::Phrase(chars[i + 1..end].iter().collect()));
                    i = end + 1;
                }
                None => i += 1, // still being typed: its words are searched like any others
            }
        } else {
            let mut word = String::new();
            while i < chars.len() && !chars[i].is_whitespace() {
                if chars[i] == '"' {
                    // folder:"My notes"
                    match closing_quote(i + 1).filter(|_| is_filter_start(&word)) {
                        Some(end) => {
                            word.extend(&chars[i + 1..end]);
                            i = end + 1;
                        }
                        None => i += 1,
                    }
                } else {
                    word.push(chars[i]);
                    i += 1;
                }
            }
            // "b)" closes a group; "f(x)" keeps its own bracket.
            let mut extra = word.matches(')').count().saturating_sub(word.matches('(').count());
            let mut closes = 0;
            while extra > 0 && word.ends_with(')') {
                word.pop();
                extra -= 1;
                closes += usize::from(closes < depth);
            }
            match word.as_str() {
                "" => {}
                "OR" => out.push(Token::Or),
                "AND" => out.push(Token::And),
                "NOT" => out.push(Token::Not),
                _ => out.push(Token::Word(word)),
            }
            depth -= closes;
            out.extend(std::iter::repeat_n(Token::Close, closes));
        }
    }
    out
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    query: Query,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn any_of(&mut self, negated: bool) -> Option<Expr> {
        let mut alternatives: Vec<Expr> = self.all_of(negated).into_iter().collect();
        while self.peek() == Some(&Token::Or) {
            self.at += 1;
            alternatives.extend(self.all_of(negated));
        }
        match alternatives.len() {
            0 | 1 => alternatives.pop(),
            _ => Some(Expr::Or(alternatives)),
        }
    }

    fn all_of(&mut self, negated: bool) -> Option<Expr> {
        let mut parts = Vec::new();
        loop {
            match self.peek() {
                None | Some(Token::Or) | Some(Token::Close) => break,
                Some(Token::And) => self.at += 1,
                _ => parts.extend(self.one(negated)),
            }
        }
        match parts.len() {
            0 | 1 => parts.pop(),
            _ => Some(Expr::And(parts)),
        }
    }

    fn one(&mut self, negated: bool) -> Option<Expr> {
        let mut nots = 0;
        while self.peek() == Some(&Token::Not) {
            self.at += 1;
            nots += 1;
        }
        let odd = nots % 2 == 1;
        let negated = negated != odd;
        let token = self.peek().cloned()?;
        let inner = match token {
            // A NOT with nothing to negate.
            Token::Or | Token::Close | Token::And | Token::Not => return None,
            Token::Open => {
                self.at += 1;
                let inner = self.any_of(negated);
                if self.peek() == Some(&Token::Close) {
                    self.at += 1;
                }
                inner
            }
            Token::Phrase(text) => {
                self.at += 1;
                searchable(&text).then(|| Expr::Term(Term { text, phrase: true }))
            }
            Token::Word(word) => {
                self.at += 1;
                if self.filter(&word, negated) {
                    return None;
                }
                searchable(&word).then(|| Expr::Term(Term { text: word, phrase: false }))
            }
        };
        inner.map(|e| if odd { Expr::Not(Box::new(e)) } else { e })
    }

    /// Take `word` as a filter if it is one.
    fn filter(&mut self, word: &str, negated: bool) -> bool {
        let lower = word.to_lowercase();
        if matches!(lower.as_str(), "in:note" | "in:notes" | "in:annotation" | "in:annotations") {
            self.query.in_note |= !negated;
            return true;
        }
        let to = if negated { &mut self.query.exclude } else { &mut self.query.require };
        let (list, value) = if let Some(v) = lower.strip_prefix("ext:") {
            (&mut to.exts, v.trim().trim_start_matches('.'))
        } else if let Some(v) = lower.strip_prefix("tag:") {
            (&mut to.tags, v.trim().trim_start_matches('#'))
        } else if let Some(v) = lower.strip_prefix("folder:") {
            (&mut to.folders, v.trim().trim_matches('/'))
        } else if let Some(kv) = lower.strip_prefix("prop:") {
            match kv.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                Some((k, v)) if !k.is_empty() && !v.is_empty() => {
                    to.props.push((k.to_string(), v.to_string()));
                    return true;
                }
                _ => return false,
            }
        } else {
            return false;
        };
        if value.is_empty() {
            return false;
        }
        list.push(value.to_string());
        true
    }
}

pub fn parse(raw: &str) -> Query {
    let mut p = Parser { tokens: tokens(raw), at: 0, query: Query::default() };
    let mut parts = Vec::new();
    while p.at < p.tokens.len() {
        let before = p.at;
        parts.extend(p.any_of(false));
        if p.at == before {
            p.at += 1; // a stray closing bracket
        }
    }
    p.query.expr = match parts.len() {
        0 | 1 => parts.pop(),
        _ => Some(Expr::And(parts)),
    };
    p.query
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(e: &Expr) -> String {
        match e {
            Expr::Term(t) if t.phrase => format!("\"{}\"", t.text),
            Expr::Term(t) => t.text.clone(),
            Expr::And(v) => format!("({})", v.iter().map(show).collect::<Vec<_>>().join(" & ")),
            Expr::Or(v) => format!("({})", v.iter().map(show).collect::<Vec<_>>().join(" | ")),
            Expr::Not(e) => format!("!{}", show(e)),
        }
    }

    fn expr(q: &str) -> String {
        parse(q).expr.as_ref().map(show).unwrap_or_default()
    }

    #[test]
    fn words_phrases_and_operators() {
        assert_eq!(expr("alpha beta"), "(alpha & beta)");
        assert_eq!(expr("\"alpha beta\" gamma"), "(\"alpha beta\" & gamma)");
        assert_eq!(expr("a OR b c"), "(a | (b & c))");
        assert_eq!(expr("a AND b"), "(a & b)");
        assert_eq!(expr("a -b NOT c"), "(a & !b & !c)");
        assert_eq!(expr("-\"b c\""), "!\"b c\"");
        assert_eq!(expr("(a OR b) c"), "((a | b) & c)");
        assert_eq!(expr("-(a OR b)"), "!(a | b)");
        assert_eq!(expr("a or not b"), "(a & or & not & b)", "operators are upper case");
        assert_eq!(expr("well-known"), "well-known");
        assert_eq!(expr("f(x) (g(y))"), "(f(x) & g(y))");
    }

    #[test]
    fn filters_apply_to_the_whole_query() {
        let q = parse("x ext:.MD tag:#Work folder:\"My Notes/Sub\" prop:Status=Done in:note -tag:old NOT ext:pdf");
        assert_eq!(q.require.exts, ["md"]);
        assert_eq!(q.require.tags, ["work"]);
        assert_eq!(q.require.folders, ["my notes/sub"]);
        assert_eq!(q.require.props, [("status".to_string(), "done".to_string())]);
        assert_eq!((q.exclude.tags.as_slice(), q.exclude.exts.as_slice()), (&["old".to_string()][..], &["pdf".to_string()][..]));
        assert!(q.in_note);
        assert_eq!(q.expr.as_ref().map(show).unwrap(), "x");
        assert_eq!(parse("-(tag:a OR tag:b)").exclude.tags, ["a", "b"]);
        // Not a complete filter: a word.
        assert_eq!(expr("prop:x= tag:"), "(prop:x= & tag:)");
    }

    #[test]
    fn anything_parses() {
        for q in [
            "", "   ", "\"", "\"\"", "\"open", "(", ")", "((((", "))))", "OR", "NOT", "AND", "OR OR", "-", "--", "- -", "NOT NOT",
            "a OR", "OR a", "a NOT", "()", "( OR )", "*", "a*", "^a", "a:b", "col:\"x", "{a}", "a+b", "NEAR(a b)", "\u{0}", "a\u{0}b",
            "日本語", "ß İ", "-(", "-)", "\"a\"\"b", "tag:\"", "folder:\"x",
        ] {
            let _ = parse(q);
        }
        let deep = format!("{}a{}", "(".repeat(5000), ")".repeat(5000));
        assert_eq!(expr(&deep), "a");
        assert!(parse(&"a ".repeat(100_000)).positive_terms().len() <= MAX_TOKENS);
        assert_eq!(expr("\"open phrase"), "(open & phrase)");
        assert!(parse("- ( ) * \"\"").is_empty());
    }

    #[test]
    fn only_negatives_and_plain_words() {
        let q = parse("-a -b");
        assert!(q.positive_terms().is_empty() && !q.is_empty());
        assert_eq!(parse("a b").plain_words(), Some(vec!["a", "b"]));
        for q in ["a OR b", "-a", "\"a\"", "a tag:x", "a -b"] {
            assert_eq!(parse(q).plain_words(), None, "{q}");
        }
    }
}
