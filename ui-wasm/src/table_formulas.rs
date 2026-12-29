//! Table column aggregations, safe pure-Rust formula evaluator, and per-folder
//! table configuration persistence for Folder Table view.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

const MAX_EVAL_DEPTH: usize = 64;
const FLOAT_EQ_EPS: f64 = 1e-12;

// ---------------------------------------------------------------- aggregations

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggKind {
    #[default]
    None,
    CountAll,
    CountValues,
    CountEmpty,
    CountUnique,
    PercentFilled,
    Sum,
    Avg,
    Min,
    Max,
    Checked,
    Unchecked,
}

impl AggKind {
    pub const ALL: &'static [AggKind] = &[
        AggKind::None,
        AggKind::CountAll,
        AggKind::CountValues,
        AggKind::CountEmpty,
        AggKind::CountUnique,
        AggKind::PercentFilled,
        AggKind::Sum,
        AggKind::Avg,
        AggKind::Min,
        AggKind::Max,
        AggKind::Checked,
        AggKind::Unchecked,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CountAll => "count_all",
            Self::CountValues => "count_values",
            Self::CountEmpty => "count_empty",
            Self::CountUnique => "count_unique",
            Self::PercentFilled => "percent_filled",
            Self::Sum => "sum",
            Self::Avg => "avg",
            Self::Min => "min",
            Self::Max => "max",
            Self::Checked => "checked",
            Self::Unchecked => "unchecked",
        }
    }

    pub fn from_str_opt(s: &str) -> Self {
        match s {
            "count_all" => Self::CountAll,
            "count_values" => Self::CountValues,
            "count_empty" => Self::CountEmpty,
            "count_unique" => Self::CountUnique,
            "percent_filled" => Self::PercentFilled,
            "sum" => Self::Sum,
            "avg" => Self::Avg,
            "min" => Self::Min,
            "max" => Self::Max,
            "checked" => Self::Checked,
            "unchecked" => Self::Unchecked,
            _ => Self::None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::CountAll => "Count all",
            Self::CountValues => "Count values",
            Self::CountEmpty => "Count empty",
            Self::CountUnique => "Count unique",
            Self::PercentFilled => "Percent filled",
            Self::Sum => "Sum",
            Self::Avg => "Average",
            Self::Min => "Min",
            Self::Max => "Max",
            Self::Checked => "Checked",
            Self::Unchecked => "Unchecked",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::CountAll => "COUNT",
            Self::CountValues => "VALUES",
            Self::CountEmpty => "EMPTY",
            Self::CountUnique => "UNIQUE",
            Self::PercentFilled => "FILLED",
            Self::Sum => "SUM",
            Self::Avg => "AVG",
            Self::Min => "MIN",
            Self::Max => "MAX",
            Self::Checked => "CHECKED",
            Self::Unchecked => "UNCHECKED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggResult {
    pub label: &'static str,
    pub value: String,
}

/// Parse a user-facing numeric string, tolerating whitespace, leading sign,
/// common currency symbols (`$`, `€`, `£`, `¥`, `₹`), and `,` grouping separators.
/// Rejects non-finite values (`inf`, `NaN`) and arbitrary text.
pub fn parse_number(raw: &str) -> Option<f64> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut negative = false;
    let mut seen_sign = false;
    let mut seen_currency = false;

    loop {
        if let Some(rest) = s.strip_prefix('-').filter(|_| !seen_sign) {
            negative = true;
            seen_sign = true;
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix('+').filter(|_| !seen_sign) {
            seen_sign = true;
            s = rest.trim_start();
        } else if let Some(ch) = s.chars().next().filter(|c| !seen_currency && matches!(c, '$' | '€' | '£' | '¥' | '₹')) {
            seen_currency = true;
            s = s[ch.len_utf8()..].trim_start();
        } else {
            break;
        }
    }

    if s.is_empty() {
        return None;
    }
    // Guard against Rust float keywords like "inf", "infinity", "NaN".
    let first = s.as_bytes()[0];
    if !(first.is_ascii_digit() || first == b'.') {
        return None;
    }

    let mut cleaned = String::with_capacity(s.len());
    let mut has_digit = false;
    for b in s.bytes() {
        match b {
            b',' => continue,
            b'0'..=b'9' => {
                has_digit = true;
                cleaned.push(b as char);
            }
            b'.' | b'e' | b'E' | b'+' | b'-' => cleaned.push(b as char),
            _ => return None,
        }
    }
    if !has_digit {
        return None;
    }

    let val: f64 = cleaned.parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    let signed = if negative { -val } else { val };
    Some(if signed == 0.0 { 0.0 } else { signed })
}

/// Returns `true` for truthy checkbox-like cell values (`true`, `yes`, `1`, `x`, `✓`, `☑`, `[x]`).
pub fn is_checked(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "true" | "yes" | "1" | "x" | "✓" | "☑" | "[x]"
    )
}

/// Format a finite floating-point number cleanly without noisy artifacts like
/// `3.0000000000004` or `-0`.
pub fn format_number(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    let n = if n == 0.0 { 0.0 } else { n };
    let abs = n.abs();
    if abs >= 1e15 || (abs > 0.0 && abs < 1e-6) {
        return format!("{n}");
    }
    let s = format!("{n:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Format a number rounded to at most `decimals` fractional digits (trimmed).
fn format_rounded(n: f64, decimals: usize) -> String {
    if !n.is_finite() {
        return String::new();
    }
    let n = if n == 0.0 { 0.0 } else { n };
    let d = decimals.min(10);
    let s = format!("{n:.d$}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Compute a column summary over the currently displayed (filtered) cell values.
pub fn compute_agg(kind: AggKind, values: &[String]) -> Option<AggResult> {
    if kind == AggKind::None {
        return None;
    }
    let total = values.len();
    let value = match kind {
        AggKind::None => unreachable!(),
        AggKind::CountAll => total.to_string(),
        AggKind::CountValues => values.iter().filter(|v| !v.trim().is_empty()).count().to_string(),
        AggKind::CountEmpty => values.iter().filter(|v| v.trim().is_empty()).count().to_string(),
        AggKind::CountUnique => {
            let uniq: HashSet<&str> = values
                .iter()
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .collect();
            uniq.len().to_string()
        }
        AggKind::PercentFilled => {
            if total == 0 {
                "0%".to_string()
            } else {
                let filled = values.iter().filter(|v| !v.trim().is_empty()).count();
                let pct = (filled as f64 / total as f64) * 100.0;
                format!("{}%", format_rounded(pct, 1))
            }
        }
        AggKind::Sum => {
            let nums: Vec<f64> = values.iter().filter_map(|v| parse_number(v)).collect();
            if nums.is_empty() {
                "—".to_string()
            } else {
                format_number(nums.into_iter().sum())
            }
        }
        AggKind::Avg => {
            let nums: Vec<f64> = values.iter().filter_map(|v| parse_number(v)).collect();
            if nums.is_empty() {
                "—".to_string()
            } else {
                let count = nums.len() as f64;
                let sum: f64 = nums.into_iter().sum();
                format_rounded(sum / count, 4)
            }
        }
        AggKind::Min => {
            values
                .iter()
                .filter_map(|v| parse_number(v))
                .reduce(f64::min)
                .map(format_number)
                .unwrap_or_else(|| "—".to_string())
        }
        AggKind::Max => {
            values
                .iter()
                .filter_map(|v| parse_number(v))
                .reduce(f64::max)
                .map(format_number)
                .unwrap_or_else(|| "—".to_string())
        }
        AggKind::Checked => values.iter().filter(|v| is_checked(v)).count().to_string(),
        AggKind::Unchecked => values.iter().filter(|v| !is_checked(v)).count().to_string(),
    };
    Some(AggResult {
        label: kind.short_label(),
        value,
    })
}

// ---------------------------------------------------------------- formula model

/// Row data supplied to the formula evaluator.
#[derive(Clone, Copy, Debug)]
pub struct FormulaRow<'a> {
    pub name: &'a str,
    pub path: &'a str,
    pub ext: &'a str,
    pub size: i64,
    pub props: &'a BTreeMap<String, String>,
}

/// Runtime value produced by formula evaluation.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Num(f64),
    Str(String),
    Bool(bool),
    Null,
}

impl Val {
    pub fn to_display(&self) -> String {
        match self {
            Val::Num(n) => format_number(*n),
            Val::Str(s) => s.clone(),
            Val::Bool(b) => if *b { "true" } else { "false" }.to_string(),
            Val::Null => String::new(),
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Val::Bool(b) => *b,
            Val::Num(n) => *n != 0.0,
            Val::Str(s) => !s.trim().is_empty(),
            Val::Null => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Val::Null => true,
            Val::Str(s) => s.is_empty(),
            _ => false,
        }
    }

    pub fn to_num(&self) -> Result<f64, String> {
        match self {
            Val::Num(n) => Ok(*n),
            Val::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Val::Null => Ok(0.0),
            Val::Str(s) => {
                if s.trim().is_empty() {
                    Ok(0.0)
                } else {
                    parse_number(s).ok_or_else(|| format!("Expected number, got \"{s}\""))
                }
            }
        }
    }

    /// Convert a stringified property value into a typed `Val`.
    pub fn from_prop(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Val::Null;
        }
        if let Some(n) = parse_number(trimmed) {
            return Val::Num(n);
        }
        if trimmed.eq_ignore_ascii_case("true") {
            return Val::Bool(true);
        }
        if trimmed.eq_ignore_ascii_case("false") {
            return Val::Bool(false);
        }
        Val::Str(raw.to_string())
    }
}

/// Compare two formula values for table sorting (numbers numerically, booleans,
/// strings lexicographically/case-insensitively, empty values last).
pub fn cmp_val(a: &Val, b: &Val) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Val::Null, Val::Null) => Ordering::Equal,
        (Val::Null, _) => Ordering::Greater,
        (_, Val::Null) => Ordering::Less,
        (Val::Num(x), Val::Num(y)) => x.total_cmp(y),
        (Val::Bool(x), Val::Bool(y)) => x.cmp(y),
        _ => a.to_display().to_ascii_lowercase().cmp(&b.to_display().to_ascii_lowercase()),
    }
}

/// Returns `true` if `s` can be written as a bare identifier in a formula
/// (and is not a reserved literal keyword).
pub fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !matches!(s.to_ascii_lowercase().as_str(), "true" | "false")
}

/// Format a property reference snippet for quick-insert UI chips.
pub fn prop_ref_snippet(key: &str) -> String {
    if is_valid_ident(key) && !matches!(key, "name" | "size" | "ext" | "path") {
        key.to_string()
    } else {
        let escaped = key.replace('\\', "\\\\").replace('"', "\\\"");
        format!("prop(\"{escaped}\")")
    }
}

// ---------------------------------------------------------------- lexer

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Bool(bool),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    Not,
    LParen,
    RParen,
    Comma,
    Eof,
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                out.push(Tok::Plus);
                i += 1;
            }
            b'-' => {
                out.push(Tok::Minus);
                i += 1;
            }
            b'*' => {
                out.push(Tok::Star);
                i += 1;
            }
            b'/' => {
                out.push(Tok::Slash);
                i += 1;
            }
            b'%' => {
                out.push(Tok::Percent);
                i += 1;
            }
            b'(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            b')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            b',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            b'=' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Tok::EqEq);
                    i += 2;
                } else {
                    return Err(format!("Unexpected '=' at position {i}; use '==' for comparison"));
                }
            }
            b'!' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Tok::NotEq);
                    i += 2;
                } else {
                    out.push(Tok::Not);
                    i += 1;
                }
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Tok::LtEq);
                    i += 2;
                } else {
                    out.push(Tok::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(Tok::GtEq);
                    i += 2;
                } else {
                    out.push(Tok::Gt);
                    i += 1;
                }
            }
            b'&' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                    out.push(Tok::And);
                    i += 2;
                } else {
                    return Err(format!("Unexpected '&' at position {i}; use '&&' for logical AND"));
                }
            }
            b'|' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                    out.push(Tok::Or);
                    i += 2;
                } else {
                    return Err(format!("Unexpected '|' at position {i}; use '||' for logical OR"));
                }
            }
            b'"' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = src[i..].chars().next().unwrap();
                    if ch == '"' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if ch == '\\' {
                        i += 1;
                        if i >= bytes.len() {
                            return Err("Unterminated escape sequence in string".to_string());
                        }
                        let esc = src[i..].chars().next().unwrap();
                        i += esc.len_utf8();
                        match esc {
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            'r' => s.push('\r'),
                            other => s.push(other),
                        }
                    } else {
                        s.push(ch);
                        i += ch.len_utf8();
                    }
                }
                if !closed {
                    return Err("Unterminated string literal".to_string());
                }
                out.push(Tok::Str(s));
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut seen_dot = false;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_digit() {
                        i += 1;
                    } else if c == b'.' && !seen_dot {
                        seen_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                // Optional scientific exponent (e.g. 1e5, 2.5e-3)
                if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    let exp_start = i;
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    let digits_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == digits_start {
                        // Roll back so trailing 'e' is reported cleanly.
                        i = exp_start;
                    }
                }
                let raw = &src[start..i];
                if raw == "." {
                    return Err(format!("Unexpected '.' at position {start}"));
                }
                let n: f64 = raw.parse().map_err(|_| format!("Invalid number \"{raw}\""))?;
                if !n.is_finite() {
                    return Err(format!("Number out of range: \"{raw}\""));
                }
                out.push(Tok::Num(n));
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = &src[start..i];
                match ident {
                    "true" => out.push(Tok::Bool(true)),
                    "false" => out.push(Tok::Bool(false)),
                    _ => out.push(Tok::Ident(ident.to_string())),
                }
            }
            _ => {
                let ch = src[i..].chars().next().unwrap();
                return Err(format!("Unexpected character '{ch}' at position {i}"));
            }
        }
    }

    out.push(Tok::Eof);
    Ok(out)
}

// ---------------------------------------------------------------- AST & parser

#[derive(Clone, Debug, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    And,
    Or,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Num(f64),
    Str(String),
    Bool(bool),
    Ident(String),
    Unary { op: UnOp, expr: Box<Expr> },
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr> },
    Call { name: String, args: Vec<Expr> },
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn bump(&mut self) -> Tok {
        let tok = self.toks.get(self.pos).cloned().unwrap_or(Tok::Eof);
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        tok
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_EVAL_DEPTH {
            return Err("Formula nesting is too deep".to_string());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let res = self.parse_or();
        self.leave();
        res
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Tok::Or) {
            self.bump();
            let right = self.parse_and()?;
            left = Expr::Binary { op: BinOp::Or, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_eq()?;
        while matches!(self.peek(), Tok::And) {
            self.bump();
            let right = self.parse_eq()?;
            left = Expr::Binary { op: BinOp::And, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_eq(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_cmp()?;
        loop {
            let op = match self.peek() {
                Tok::EqEq => BinOp::Eq,
                Tok::NotEq => BinOp::Neq,
                _ => break,
            };
            self.bump();
            let right = self.parse_cmp()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_add()?;
        loop {
            let op = match self.peek() {
                Tok::Lt => BinOp::Lt,
                Tok::LtEq => BinOp::Lte,
                Tok::Gt => BinOp::Gt,
                Tok::GtEq => BinOp::Gte,
                _ => break,
            };
            self.bump();
            let right = self.parse_add()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.bump();
            let right = self.parse_mul()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Rem,
                _ => break,
            };
            self.bump();
            let right = self.parse_unary()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Tok::Minus => {
                self.bump();
                self.enter()?;
                let expr = self.parse_unary();
                self.leave();
                Ok(Expr::Unary { op: UnOp::Neg, expr: Box::new(expr?) })
            }
            Tok::Not => {
                self.bump();
                self.enter()?;
                let expr = self.parse_unary();
                self.leave();
                Ok(Expr::Unary { op: UnOp::Not, expr: Box::new(expr?) })
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::Str(s) => Ok(Expr::Str(s)),
            Tok::Bool(b) => Ok(Expr::Bool(b)),
            Tok::Ident(name) => {
                if matches!(self.peek(), Tok::LParen) {
                    self.bump();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Tok::RParen) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek(), Tok::Comma) {
                                self.bump();
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.bump(), Tok::RParen) {
                        return Err(format!("Expected ')' after arguments to {name}()"));
                    }
                    validate_call(&name, args.len())?;
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::Ident(name))
                }
            }
            Tok::LParen => {
                let inner = self.parse_expr()?;
                if !matches!(self.bump(), Tok::RParen) {
                    return Err("Missing closing ')'".to_string());
                }
                Ok(inner)
            }
            Tok::Eof => Err("Unexpected end of formula".to_string()),
            other => Err(format!("Unexpected token {other:?}")),
        }
    }
}

fn validate_call(name: &str, argc: usize) -> Result<(), String> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "prop" => check_argc(&lower, argc, 1, Some(1)),
        "if" => check_argc(&lower, argc, 3, Some(3)),
        "round" => check_argc(&lower, argc, 1, Some(2)),
        "abs" => check_argc(&lower, argc, 1, Some(1)),
        "min" => check_argc(&lower, argc, 1, None),
        "max" => check_argc(&lower, argc, 1, None),
        "concat" => Ok(()),
        "len" => check_argc(&lower, argc, 1, Some(1)),
        "lower" => check_argc(&lower, argc, 1, Some(1)),
        "upper" => check_argc(&lower, argc, 1, Some(1)),
        "coalesce" => check_argc(&lower, argc, 1, None),
        _ => Err(format!("Unknown function \"{name}()\"")),
    }
}

fn check_argc(name: &str, got: usize, min: usize, max: Option<usize>) -> Result<(), String> {
    if got < min {
        return Err(format!("{name}() expects at least {min} argument(s), got {got}"));
    }
    if let Some(m) = max {
        if got > m {
            return Err(format!("{name}() expects at most {m} argument(s), got {got}"));
        }
    }
    Ok(())
}

/// Parse and statically validate a formula expression.
pub fn parse_formula(src: &str) -> Result<Expr, String> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return Err("Formula cannot be empty".to_string());
    }
    let toks = tokenize(trimmed)?;
    let mut parser = Parser { toks, pos: 0, depth: 0 };
    let expr = parser.parse_expr()?;
    if !matches!(parser.peek(), Tok::Eof) {
        return Err("Unexpected trailing tokens in formula".to_string());
    }
    Ok(expr)
}

// ---------------------------------------------------------------- evaluator

fn lookup_ident(name: &str, row: &FormulaRow<'_>) -> Val {
    match name {
        "name" => Val::Str(row.name.to_string()),
        "path" => Val::Str(row.path.to_string()),
        "ext" => Val::Str(row.ext.to_string()),
        "size" => Val::Num(row.size as f64),
        _ => row
            .props
            .get(name)
            .map(|v| Val::from_prop(v))
            .unwrap_or(Val::Null),
    }
}

fn lookup_prop(key: &str, row: &FormulaRow<'_>) -> Val {
    if let Some(v) = row.props.get(key) {
        return Val::from_prop(v);
    }
    match key {
        "name" => Val::Str(row.name.to_string()),
        "path" => Val::Str(row.path.to_string()),
        "ext" => Val::Str(row.ext.to_string()),
        "size" => Val::Num(row.size as f64),
        _ => Val::Null,
    }
}

fn vals_equal(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Null, Val::Null) => true,
        (Val::Bool(x), Val::Bool(y)) => x == y,
        (Val::Num(x), Val::Num(y)) => (x - y).abs() <= FLOAT_EQ_EPS,
        (Val::Num(x), Val::Str(s)) | (Val::Str(s), Val::Num(x)) => {
            parse_number(s).is_some_and(|y| (x - y).abs() <= FLOAT_EQ_EPS)
        }
        (Val::Null, Val::Str(s)) | (Val::Str(s), Val::Null) => s.is_empty(),
        _ => a.to_display() == b.to_display(),
    }
}

fn vals_cmp(a: &Val, b: &Val) -> std::cmp::Ordering {
    match (a, b) {
        (Val::Num(x), Val::Num(y)) => x.total_cmp(y),
        (Val::Num(x), Val::Str(s)) => parse_number(s)
            .map(|y| x.total_cmp(&y))
            .unwrap_or_else(|| a.to_display().cmp(&b.to_display())),
        (Val::Str(s), Val::Num(y)) => parse_number(s)
            .map(|x| x.total_cmp(y))
            .unwrap_or_else(|| a.to_display().cmp(&b.to_display())),
        (Val::Bool(x), Val::Bool(y)) => x.cmp(y),
        _ => a.to_display().cmp(&b.to_display()),
    }
}

fn eval_inner(expr: &Expr, row: &FormulaRow<'_>, depth: usize) -> Result<Val, String> {
    if depth > MAX_EVAL_DEPTH {
        return Err("Formula evaluation depth exceeded".to_string());
    }
    match expr {
        Expr::Num(n) => Ok(Val::Num(*n)),
        Expr::Str(s) => Ok(Val::Str(s.clone())),
        Expr::Bool(b) => Ok(Val::Bool(*b)),
        Expr::Ident(name) => Ok(lookup_ident(name, row)),
        Expr::Unary { op, expr } => {
            let v = eval_inner(expr, row, depth + 1)?;
            match op {
                UnOp::Neg => Ok(Val::Num(-v.to_num()?)),
                UnOp::Not => Ok(Val::Bool(!v.is_truthy())),
            }
        }
        Expr::Binary { op, left, right } => match op {
            BinOp::And => {
                let l = eval_inner(left, row, depth + 1)?;
                if !l.is_truthy() {
                    Ok(Val::Bool(false))
                } else {
                    Ok(Val::Bool(eval_inner(right, row, depth + 1)?.is_truthy()))
                }
            }
            BinOp::Or => {
                let l = eval_inner(left, row, depth + 1)?;
                if l.is_truthy() {
                    Ok(Val::Bool(true))
                } else {
                    Ok(Val::Bool(eval_inner(right, row, depth + 1)?.is_truthy()))
                }
            }
            _ => {
                let l = eval_inner(left, row, depth + 1)?;
                let r = eval_inner(right, row, depth + 1)?;
                match op {
                    BinOp::Add => {
                        if matches!(l, Val::Str(_)) || matches!(r, Val::Str(_)) {
                            Ok(Val::Str(format!("{}{}", l.to_display(), r.to_display())))
                        } else {
                            let res = l.to_num()? + r.to_num()?;
                            if !res.is_finite() {
                                return Err("Numeric overflow".to_string());
                            }
                            Ok(Val::Num(res))
                        }
                    }
                    BinOp::Sub => {
                        let res = l.to_num()? - r.to_num()?;
                        if !res.is_finite() {
                            return Err("Numeric overflow".to_string());
                        }
                        Ok(Val::Num(res))
                    }
                    BinOp::Mul => {
                        let res = l.to_num()? * r.to_num()?;
                        if !res.is_finite() {
                            return Err("Numeric overflow".to_string());
                        }
                        Ok(Val::Num(res))
                    }
                    BinOp::Div => {
                        let a = l.to_num()?;
                        let b = r.to_num()?;
                        if b == 0.0 {
                            return Err("Division by zero".to_string());
                        }
                        let res = a / b;
                        if !res.is_finite() {
                            return Err("Numeric overflow".to_string());
                        }
                        Ok(Val::Num(res))
                    }
                    BinOp::Rem => {
                        let a = l.to_num()?;
                        let b = r.to_num()?;
                        if b == 0.0 {
                            return Err("Modulo by zero".to_string());
                        }
                        let res = a % b;
                        if !res.is_finite() {
                            return Err("Numeric overflow".to_string());
                        }
                        Ok(Val::Num(res))
                    }
                    BinOp::Eq => Ok(Val::Bool(vals_equal(&l, &r))),
                    BinOp::Neq => Ok(Val::Bool(!vals_equal(&l, &r))),
                    BinOp::Lt => Ok(Val::Bool(vals_cmp(&l, &r).is_lt())),
                    BinOp::Lte => Ok(Val::Bool(vals_cmp(&l, &r).is_le())),
                    BinOp::Gt => Ok(Val::Bool(vals_cmp(&l, &r).is_gt())),
                    BinOp::Gte => Ok(Val::Bool(vals_cmp(&l, &r).is_ge())),
                    BinOp::And | BinOp::Or => unreachable!(),
                }
            }
        },
        Expr::Call { name, args } => {
            let lower = name.to_ascii_lowercase();
            match lower.as_str() {
                "prop" => {
                    let key = eval_inner(&args[0], row, depth + 1)?.to_display();
                    Ok(lookup_prop(&key, row))
                }
                "if" => {
                    // Lazy branch evaluation so guarded division by zero works safely.
                    let cond = eval_inner(&args[0], row, depth + 1)?.is_truthy();
                    eval_inner(if cond { &args[1] } else { &args[2] }, row, depth + 1)
                }
                "round" => {
                    let n = eval_inner(&args[0], row, depth + 1)?.to_num()?;
                    let d = if args.len() == 2 {
                        eval_inner(&args[1], row, depth + 1)?.to_num()?.round().clamp(0.0, 10.0) as i32
                    } else {
                        0
                    };
                    let factor = 10_f64.powi(d);
                    Ok(Val::Num((n * factor).round() / factor))
                }
                "abs" => {
                    let n = eval_inner(&args[0], row, depth + 1)?.to_num()?;
                    Ok(Val::Num(n.abs()))
                }
                "min" => {
                    let mut best: Option<f64> = None;
                    for arg in args {
                        let n = eval_inner(arg, row, depth + 1)?.to_num()?;
                        best = Some(best.map_or(n, |b| b.min(n)));
                    }
                    Ok(Val::Num(best.unwrap_or(0.0)))
                }
                "max" => {
                    let mut best: Option<f64> = None;
                    for arg in args {
                        let n = eval_inner(arg, row, depth + 1)?.to_num()?;
                        best = Some(best.map_or(n, |b| b.max(n)));
                    }
                    Ok(Val::Num(best.unwrap_or(0.0)))
                }
                "concat" => {
                    let mut buf = String::new();
                    for arg in args {
                        buf.push_str(&eval_inner(arg, row, depth + 1)?.to_display());
                    }
                    Ok(Val::Str(buf))
                }
                "len" => {
                    let s = eval_inner(&args[0], row, depth + 1)?.to_display();
                    Ok(Val::Num(s.chars().count() as f64))
                }
                "lower" => {
                    let s = eval_inner(&args[0], row, depth + 1)?.to_display();
                    Ok(Val::Str(s.to_lowercase()))
                }
                "upper" => {
                    let s = eval_inner(&args[0], row, depth + 1)?.to_display();
                    Ok(Val::Str(s.to_uppercase()))
                }
                "coalesce" => {
                    for arg in args {
                        let v = eval_inner(arg, row, depth + 1)?;
                        if !v.is_empty() {
                            return Ok(v);
                        }
                    }
                    Ok(Val::Null)
                }
                _ => Err(format!("Unknown function \"{name}()\"")),
            }
        }
    }
}

/// Evaluate a parsed formula expression against a single row.
pub fn eval_formula(expr: &Expr, row: &FormulaRow<'_>) -> Result<Val, String> {
    eval_inner(expr, row, 0)
}

/// Parse and evaluate a formula string against a single row.
#[allow(dead_code)]
pub fn eval_formula_str(src: &str, row: &FormulaRow<'_>) -> Result<Val, String> {
    let expr = parse_formula(src)?;
    eval_formula(&expr, row)
}

// ---------------------------------------------------------------- persistence

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormulaCol {
    pub id: String,
    pub name: String,
    pub expr: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableConfig {
    /// Column key (`"name"`, `"ext"`, `"tags"`, `"modified"`, property key,
    /// or `"formula:<id>"`) -> selected aggregation.
    #[serde(default)]
    pub aggs: BTreeMap<String, AggKind>,
    /// User-defined calculated formula columns.
    #[serde(default)]
    pub formulas: Vec<FormulaCol>,
    /// Columns that show a value of the notes a relation links to.
    #[serde(default)]
    pub rollups: Vec<RollupCol>,
    /// The property the board, list and chart group by; empty means the default.
    #[serde(default)]
    pub group_by: String,
    /// Property -> board columns added by hand.
    #[serde(default)]
    pub columns: BTreeMap<String, Vec<String>>,
    /// The board's "no value" column goes last.
    #[serde(default)]
    pub empty_last: bool,
    /// Folded list groups, as `property` and value joined by a unit separator.
    #[serde(default)]
    pub collapsed: BTreeSet<String>,
    /// Timeline properties and zoom; empty means the default.
    #[serde(default)]
    pub date_start: String,
    #[serde(default)]
    pub date_end: String,
    #[serde(default)]
    pub zoom: String,
    /// Chart type, measure and the property or `"formula:<id>"` measured.
    #[serde(default)]
    pub chart: String,
    #[serde(default)]
    pub chart_measure: String,
    #[serde(default)]
    pub chart_value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollupCol {
    pub id: String,
    pub name: String,
    /// The property holding the `[[links]]`.
    pub relation: String,
    /// The property read from the linked notes.
    pub property: String,
    #[serde(default)]
    pub agg: AggKind,
}

impl TableConfig {
    pub fn agg_for(&self, col_key: &str) -> AggKind {
        self.aggs.get(col_key).copied().unwrap_or(AggKind::None)
    }

    pub fn set_agg(&mut self, col_key: String, kind: AggKind) {
        if kind == AggKind::None {
            self.aggs.remove(&col_key);
        } else {
            self.aggs.insert(col_key, kind);
        }
    }

    pub fn next_rollup_id(&self) -> String {
        (1u64..).map(|n| format!("r{n}")).find(|id| self.rollups.iter().all(|r| &r.id != id)).unwrap_or_default()
    }

    pub fn next_formula_id(&self) -> String {
        let used: HashSet<&str> = self.formulas.iter().map(|f| f.id.as_str()).collect();
        let mut n = 1u64;
        loop {
            let cand = format!("f{n}");
            if !used.contains(cand.as_str()) {
                return cand;
            }
            n += 1;
        }
    }
}

pub fn storage_key(root: u32, folder_path: &str) -> String {
    format!("nd.tbl.{root}.{folder_path}")
}

pub fn load_table_config(root: u32, folder_path: &str) -> TableConfig {
    let key = storage_key(root, folder_path);
    crate::util::storage_get(&key)
        .and_then(|raw| serde_json::from_str::<TableConfig>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_table_config(root: u32, folder_path: &str, cfg: &TableConfig) {
    let key = storage_key(root, folder_path);
    if let Ok(json) = serde_json::to_string(cfg) {
        crate::util::storage_set(&key, &json);
    }
}

// ---------------------------------------------------------------- unit tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs_saved_before_the_new_views_still_load() {
        let old = r#"{"aggs":{"name":"count_all"},"formulas":[{"id":"f1","name":"T","expr":"1"}]}"#;
        let cfg: TableConfig = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.agg_for("name"), AggKind::CountAll);
        assert_eq!(cfg.formulas.len(), 1);
        assert!(cfg.rollups.is_empty() && cfg.group_by.is_empty() && cfg.columns.is_empty() && !cfg.empty_last);
        assert_eq!(cfg.next_rollup_id(), "r1");
        let empty: TableConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, TableConfig::default());
    }

    fn sample_row<'a>(props: &'a BTreeMap<String, String>) -> FormulaRow<'a> {
        FormulaRow {
            name: "Report.md",
            path: "notes/Report.md",
            ext: "md",
            size: 2048,
            props,
        }
    }

    fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    #[test]
    fn parse_and_format_numbers_cleanly() {
        assert_eq!(parse_number("42"), Some(42.0));
        assert_eq!(parse_number("  -1,234.50 "), Some(-1234.5));
        assert_eq!(parse_number("$1,000.25"), Some(1000.25));
        assert_eq!(parse_number("-$9.99"), Some(-9.99));
        assert_eq!(parse_number("€42"), Some(42.0));
        assert_eq!(parse_number(""), None);
        assert_eq!(parse_number("$"), None);
        assert_eq!(parse_number(","), None);
        assert_eq!(parse_number("abc"), None);
        assert_eq!(parse_number("NaN"), None);
        assert_eq!(parse_number("inf"), None);
        assert_eq!(parse_number("12px"), None);

        assert_eq!(format_number(3.0000000000004), "3");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(12.345), "12.345");
    }

    #[test]
    fn aggregations_cover_all_kinds() {
        let vals: Vec<String> = vec![
            "$10".into(),
            "20".into(),
            "30.5".into(),
            "".into(),
            "   ".into(),
            "true".into(),
            "yes".into(),
            "1".into(),
            "x".into(),
            "20".into(),
        ];
        assert_eq!(compute_agg(AggKind::None, &vals), None);
        assert_eq!(compute_agg(AggKind::CountAll, &vals).unwrap().value, "10");
        assert_eq!(compute_agg(AggKind::CountValues, &vals).unwrap().value, "8");
        assert_eq!(compute_agg(AggKind::CountEmpty, &vals).unwrap().value, "2");
        assert_eq!(compute_agg(AggKind::CountUnique, &vals).unwrap().value, "7");
        assert_eq!(compute_agg(AggKind::PercentFilled, &vals).unwrap().value, "80%");
        // Numeric: 10, 20, 30.5, 1, 20 -> sum=81.5, avg=16.3, min=1, max=30.5
        assert_eq!(compute_agg(AggKind::Sum, &vals).unwrap().value, "81.5");
        assert_eq!(compute_agg(AggKind::Avg, &vals).unwrap().value, "16.3");
        assert_eq!(compute_agg(AggKind::Min, &vals).unwrap().value, "1");
        assert_eq!(compute_agg(AggKind::Max, &vals).unwrap().value, "30.5");
        // Checked: true, yes, 1, x -> 4 checked, 6 unchecked
        assert_eq!(compute_agg(AggKind::Checked, &vals).unwrap().value, "4");
        assert_eq!(compute_agg(AggKind::Unchecked, &vals).unwrap().value, "6");

        let text_only: Vec<String> = vec!["foo".into(), "bar".into()];
        assert_eq!(compute_agg(AggKind::Sum, &text_only).unwrap().value, "—");
        assert_eq!(compute_agg(AggKind::Avg, &text_only).unwrap().value, "—");
        assert_eq!(compute_agg(AggKind::Min, &text_only).unwrap().value, "—");
        assert_eq!(compute_agg(AggKind::Max, &text_only).unwrap().value, "—");
        assert_eq!(compute_agg(AggKind::PercentFilled, &[]).unwrap().value, "0%");
    }

    #[test]
    fn formula_arithmetic_and_precedence() {
        let p = props(&[("price", "$12.50"), ("qty", "4"), ("due-date", "2026-05-01")]);
        let r = sample_row(&p);
        assert_eq!(eval_formula_str("price * qty + 5", &r), Ok(Val::Num(55.0)));
        assert_eq!(eval_formula_str("price * (qty + 2)", &r), Ok(Val::Num(75.0)));
        assert_eq!(eval_formula_str("-qty + 10", &r), Ok(Val::Num(6.0)));
        assert_eq!(eval_formula_str("10 % 3", &r), Ok(Val::Num(1.0)));
        assert_eq!(eval_formula_str("prop(\"price\") / 2", &r), Ok(Val::Num(6.25)));
        assert_eq!(
            eval_formula_str("prop(\"due-date\")", &r),
            Ok(Val::Str("2026-05-01".into()))
        );
        assert_eq!(eval_formula_str("size / 1024", &r), Ok(Val::Num(2.0)));
    }

    #[test]
    fn formula_comparisons_logic_and_short_circuit() {
        let p = props(&[("qty", "0"), ("total", "100"), ("done", "true")]);
        let r = sample_row(&p);
        assert_eq!(eval_formula_str("0.1 + 0.2 == 0.3", &r), Ok(Val::Bool(true)));
        assert_eq!(eval_formula_str("qty != 0", &r), Ok(Val::Bool(false)));
        assert_eq!(eval_formula_str("total >= 100 && done", &r), Ok(Val::Bool(true)));
        assert_eq!(eval_formula_str("total > 200 || !done", &r), Ok(Val::Bool(false)));
        assert_eq!(eval_formula_str("qty != 0 && (total / qty > 1)", &r), Ok(Val::Bool(false)));
        assert_eq!(eval_formula_str("qty == 0 || (total / qty > 1)", &r), Ok(Val::Bool(true)));
        assert_eq!(eval_formula_str("if(qty == 0, 0, total / qty)", &r), Ok(Val::Num(0.0)));
    }

    #[test]
    fn formula_functions() {
        let p = props(&[("first", "Ada"), ("last", "Lovelace"), ("blank", "")]);
        let r = sample_row(&p);
        assert_eq!(eval_formula_str("round(3.14159, 2)", &r), Ok(Val::Num(3.14)));
        assert_eq!(eval_formula_str("abs(-7.5)", &r), Ok(Val::Num(7.5)));
        assert_eq!(eval_formula_str("min(5, -2, 8)", &r), Ok(Val::Num(-2.0)));
        assert_eq!(eval_formula_str("max(5, -2, 8)", &r), Ok(Val::Num(8.0)));
        assert_eq!(
            eval_formula_str("concat(first, \" \", last)", &r),
            Ok(Val::Str("Ada Lovelace".into()))
        );
        assert_eq!(eval_formula_str("len(name)", &r), Ok(Val::Num(9.0)));
        assert_eq!(eval_formula_str("lower(ext)", &r), Ok(Val::Str("md".into())));
        assert_eq!(eval_formula_str("upper(first)", &r), Ok(Val::Str("ADA".into())));
        assert_eq!(
            eval_formula_str("coalesce(missing, blank, \"fallback\")", &r),
            Ok(Val::Str("fallback".into()))
        );
        assert_eq!(
            eval_formula_str("if(len(first) > 2, \"ok\", \"short\")", &r),
            Ok(Val::Str("ok".into()))
        );
        assert_eq!(
            eval_formula_str("\"File: \" + name", &r),
            Ok(Val::Str("File: Report.md".into()))
        );
    }

    #[test]
    fn formula_errors_never_panic() {
        let p = props(&[("text", "abc")]);
        let r = sample_row(&p);
        assert!(eval_formula_str("1 / 0", &r).unwrap_err().contains("Division by zero"));
        assert!(eval_formula_str("5 % 0", &r).unwrap_err().contains("Modulo by zero"));
        assert!(eval_formula_str("", &r).is_err());
        assert!(eval_formula_str("1 +", &r).is_err());
        assert!(eval_formula_str("(1 + 2", &r).is_err());
        assert!(eval_formula_str("unknown(1)", &r).is_err());
        assert!(eval_formula_str("round(1, 2, 3)", &r).is_err());
        assert!(eval_formula_str("\"unterminated", &r).is_err());
        assert!(eval_formula_str("text * 2", &r).is_err());
        assert!(eval_formula_str("a = b", &r).is_err());
        // Deep nesting cap
        let deep = format!("{}1{}", "(".repeat(80), ")".repeat(80));
        assert!(parse_formula(&deep).is_err());
    }

    #[test]
    fn config_round_trip_and_helpers() {
        let mut cfg = TableConfig::default();
        cfg.set_agg("price".into(), AggKind::Sum);
        let id1 = cfg.next_formula_id();
        assert_eq!(id1, "f1");
        cfg.formulas.push(FormulaCol {
            id: id1,
            name: "Total".into(),
            expr: "price * qty".into(),
        });
        assert_eq!(cfg.next_formula_id(), "f2");
        let json = serde_json::to_string(&cfg).unwrap();
        let back: TableConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(storage_key(1, "docs/sub"), "nd.tbl.1.docs/sub");
        assert_eq!(prop_ref_snippet("price"), "price");
        assert_eq!(prop_ref_snippet("due-date"), "prop(\"due-date\")");
        assert_eq!(prop_ref_snippet("name"), "prop(\"name\")");
    }
}
