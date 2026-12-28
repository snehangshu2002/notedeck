/**
 * The HTML a note is allowed to carry for what Markdown has no mark for: underline, colours,
 * coloured blocks, the table of contents and the breadcrumb. Only these exact forms are read;
 * anything else stays the text it is. The backend has the same list
 * (`crates/notedeck-types/src/page.rs`).
 */

export const COLORS = ['gray', 'brown', 'orange', 'yellow', 'green', 'blue', 'purple', 'pink', 'red'];

const NAME = COLORS.join('|');
export const CLASSES = `(?:nd-c-(?:${NAME})(?: nd-bg-(?:${NAME}))?|nd-bg-(?:${NAME}))`;
const SPAN_OPEN = new RegExp(`^<span class="(${CLASSES})">$`);
const WRAP_OPEN = new RegExp(`^<div class="(${CLASSES})">[ \\t]*$`);
export const NAV_LINE = /^<nav class="nd-(toc|breadcrumb)"><\/nav>[ \t]*$/;
export const TOC = '<nav class="nd-toc"></nav>';
export const BREADCRUMB = '<nav class="nd-breadcrumb"></nav>';
/** The first line of a toggle heading; group 1 is the level, group 2 the title. */
export const TOGGLE_HEADING = /^<details><summary><h([1-3])>(.*)<\/h\1><\/summary>[ \t]*$/;

export const parseClasses = (value) => ({
  c: /nd-c-([a-z]+)/.exec(value)?.[1] ?? null,
  bg: /nd-bg-([a-z]+)/.exec(value)?.[1] ?? null,
});
export const classOf = ({ c, bg }) => [c && `nd-c-${c}`, bg && `nd-bg-${bg}`].filter(Boolean).join(' ');

/** The inline code of a line, as `[from, to]` with its backticks. */
export function codeRanges(text) {
  const out = [];
  const runs = [...text.matchAll(/`+/g)];
  for (let i = 0; i < runs.length; i++) {
    const open = runs[i];
    const close = runs.findIndex((r, j) => j > i && r[0].length === open[0].length);
    if (close < 0) continue;
    out.push([open.index, runs[close].index + runs[close][0].length]);
    i = close;
  }
  return out;
}

/**
 * The underline and colour tags of one line, as pairs: `{type, cls, open: [a, b], close: [c, d]}`.
 * Tags in code and tags without a partner are text.
 */
export function tagPairs(text) {
  if (!text.includes('<')) return [];
  const code = codeRanges(text);
  const stack = [];
  const pairs = [];
  for (const m of text.matchAll(/<u>|<\/u>|<span\b[^<>]*>|<\/span>/g)) {
    const from = m.index;
    const to = from + m[0].length;
    if (code.some(([a, b]) => from >= a && from < b)) continue;
    if (m[0] === '<u>') stack.push({ tag: 'u', open: [from, to], type: 'Underline', cls: 'nd-u' });
    else if (m[0].startsWith('<span')) {
      const cls = SPAN_OPEN.exec(m[0])?.[1];
      // Another span only takes its own closing tag.
      stack.push({ tag: 'span', open: [from, to], type: cls ? 'Color' : null, cls });
    } else {
      const tag = m[0] === '</u>' ? 'u' : 'span';
      for (let i = stack.length - 1; i >= 0; i--) {
        if (stack[i].tag !== tag) continue;
        const [pair] = stack.splice(i, 1);
        if (pair.type) pairs.push({ type: pair.type, cls: pair.cls, open: pair.open, close: [from, to] });
        break;
      }
    }
  }
  return pairs.sort((a, b) => a.open[0] - b.open[0]);
}

const FENCE = /^\s*(`{3,}|~{3,})/;
const cache = new WeakMap();

/**
 * The coloured blocks: `{open, close, first, last, cls}` as line numbers. `first`..`last` are the
 * lines of the content, inside the blank lines Markdown needs.
 */
export function colorWrappers(doc) {
  let found = cache.get(doc);
  if (found) return found;
  found = [];
  const stack = [];
  let fence = null;
  let n = 0;
  for (const text of doc.iterLines()) {
    n++;
    const mark = FENCE.exec(text);
    if (fence) {
      if (mark && mark[1][0] === fence[0] && mark[1].length >= fence.length && /^\s*(`{3,}|~{3,})\s*$/.test(text)) fence = null;
      continue;
    }
    if (mark) {
      fence = mark[1];
      continue;
    }
    if (/^<div\b[^<>]*>[ \t]*$/.test(text)) stack.push({ open: n, cls: WRAP_OPEN.exec(text)?.[1] });
    else if (/^<\/div>[ \t]*$/.test(text)) {
      const top = stack.pop();
      if (!top?.cls || n - top.open < 2) continue;
      let first = top.open + 1;
      let last = n - 1;
      if (first < last && !doc.line(first).text.trim()) first++;
      if (first < last && !doc.line(last).text.trim()) last--;
      found.push({ open: top.open, close: n, first, last, cls: top.cls });
    }
  }
  found.sort((a, b) => a.open - b.open);
  cache.set(doc, found);
  return found;
}

/** The innermost coloured block holding line `n`, or null. */
export function wrapperAt(doc, n) {
  let best = null;
  for (const w of colorWrappers(doc)) {
    if (w.open > n) break;
    if (w.close >= n) best = w;
  }
  return best;
}

/** A line of a coloured block that a page hides: its tags and the blank lines inside them. */
export function isWrapperLine(doc, n) {
  const w = wrapperAt(doc, n);
  return Boolean(w && (n < w.first || n > w.last));
}
