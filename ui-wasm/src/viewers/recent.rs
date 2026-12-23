//! The rendered pages of the last few small files, so that going back to one is immediate.
//!
//! Only what is expensive is kept: rendered Markdown and highlighted code. The file itself is
//! read again at every opening, and an entry is found by the exact text that was read (plus what
//! else went into the rendering). So it can't show old content: a changed file, however it
//! changed, simply is another entry, and saving, renaming or deleting needs no bookkeeping.

use std::cell::RefCell;
use std::collections::VecDeque;

use notedeck_types::Rendered;

const MAX_ENTRIES: usize = 8;
/// Files above this are rendered anew each time.
const MAX_TEXT: usize = 512 * 1024;
/// Text and pages of all entries together.
const MAX_BYTES: usize = 2 * 1024 * 1024;

struct Entry<V> {
    extra: String,
    text: String,
    value: V,
    bytes: usize,
}

/// Least recently used first.
struct Recent<V>(VecDeque<Entry<V>>);

impl<V: Clone> Recent<V> {
    const fn new() -> Self {
        Recent(VecDeque::new())
    }

    fn get(&mut self, extra: &str, text: &str) -> Option<V> {
        let at = self.0.iter().position(|e| e.text == text && e.extra == extra)?;
        let entry = self.0.remove(at)?;
        let value = entry.value.clone();
        self.0.push_back(entry);
        Some(value)
    }

    fn put(&mut self, extra: &str, text: &str, value: V, size: usize) {
        let bytes = extra.len() + text.len() + size;
        if text.len() > MAX_TEXT || bytes > MAX_BYTES {
            return;
        }
        self.0.retain(|e| !(e.text == text && e.extra == extra));
        self.0.push_back(Entry { extra: extra.into(), text: text.into(), value, bytes });
        while self.0.len() > MAX_ENTRIES || self.0.iter().map(|e| e.bytes).sum::<usize>() > MAX_BYTES {
            self.0.pop_front();
        }
    }
}

thread_local! {
    static MARKDOWN: RefCell<Recent<Rendered>> = const { RefCell::new(Recent::new()) };
    static CODE: RefCell<Recent<String>> = const { RefCell::new(Recent::new()) };
}

pub fn markdown(text: &str) -> Option<Rendered> {
    MARKDOWN.with_borrow_mut(|c| c.get("", text))
}

pub fn keep_markdown(text: &str, page: &Rendered) {
    let size = page.html.len() + page.outline.iter().map(|h| h.text.len() + h.slug.len() + 32).sum::<usize>();
    MARKDOWN.with_borrow_mut(|c| c.put("", text, page.clone(), size));
}

/// `how`: what besides the text decides the colouring (the file name and the theme).
pub fn code(how: &str, text: &str) -> Option<String> {
    CODE.with_borrow_mut(|c| c.get(how, text))
}

pub fn keep_code(how: &str, text: &str, html: &str) {
    CODE.with_borrow_mut(|c| c.put(how, text, html.to_string(), html.len()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_very_same_text_is_found() {
        let mut c = Recent::new();
        c.put("a.rs\ndark", "fn a() {}", 1, 10);
        assert_eq!(c.get("a.rs\ndark", "fn a() {}"), Some(1));
        assert_eq!(c.get("a.rs\ndark", "fn a() { }"), None, "the file changed");
        assert_eq!(c.get("a.rs\nlight", "fn a() {}"), None, "the theme changed");
        assert_eq!(c.get("a.py\ndark", "fn a() {}"), None, "renamed to another language");
        c.put("a.rs\ndark", "fn a() {}", 2, 10);
        assert_eq!((c.get("a.rs\ndark", "fn a() {}"), c.0.len()), (Some(2), 1));
    }

    #[test]
    fn it_stays_small() {
        let mut c = Recent::new();
        for i in 0..MAX_ENTRIES + 1 {
            c.put("", &i.to_string(), i, 1);
            c.get("", "0");
        }
        assert_eq!(c.0.len(), MAX_ENTRIES);
        assert_eq!(c.get("", "0"), Some(0), "the one in use stays");
        assert_eq!(c.get("", "1"), None, "the one unused longest goes");

        let big = "x".repeat(MAX_TEXT + 1);
        c.put("", &big, 9, 1);
        assert_eq!(c.get("", &big), None, "a large file is not kept");
        c.put("", "huge page", 9, MAX_BYTES);
        assert_eq!(c.get("", "huge page"), None);
        for name in ["p", "q", "r"] {
            c.put("", name, 9, MAX_BYTES / 2 - 8);
        }
        assert!(c.0.iter().map(|e| e.bytes).sum::<usize>() <= MAX_BYTES);
        assert_eq!((c.get("", "p"), c.get("", "r")), (None, Some(9)));
    }
}
