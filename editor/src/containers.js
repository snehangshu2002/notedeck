/**
 * Columns and tabs of a page. The model: no DOM here.
 *
 *     <div class="nd-columns">                <div class="nd-tabs">
 *
 *     <div class="nd-column nd-w-40">         <details>
 *                                             <summary>Name</summary>
 *     Markdown blocks
 *                                             Markdown blocks
 *     </div>
 *                                             </details>
 *     …more columns…
 *                                             …more tabs…
 *     </div>
 *                                             </div>
 *
 * A column or a tab is a "pane". Its text is exactly what is between the blank line under its
 * opening tag (or title) and the blank line above its closing tag. Nothing is trimmed, so the
 * mapping between the note and the editor of a pane is one offset. Any other form, and one
 * inside another, is not columns or tabs: it stays ordinary source.
 */

import { ChangeSet, Text } from '@codemirror/state';
import { codeRanges } from './formats.js';
import { withoutIds } from './blockids.js';

export const OPEN_COLUMNS = '<div class="nd-columns">';
export const OPEN_TABS = '<div class="nd-tabs">';
export const MAX_COLUMNS = 5;
export const MIN_WIDTH = 10;
export const MAX_WIDTH = 95;
const COLUMN_RE = /^<div class="nd-column(?: nd-w-([1-9][05]))?">$/;
const SUMMARY_RE = /^<summary>([^<>]*)<\/summary>$/;
export const columnTag = (width) => `<div class="nd-column${width ? ` nd-w-${width}` : ''}">`;

export const encodeName = (name) => name.replace(/[\r\n]+/g, ' ').trim()
  .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
export const decodeName = (text) => text.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');

const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
/** HTML that Markdown reads on to its own end, whatever it holds. */
const RAW_OPEN = /^ {0,3}<(?:(!--)|(script|pre|style|textarea)(?=[\s>]|$))/i;

/**
 * Follows the lines of a text. `read` answers null for a line of code or raw HTML, else what it
 * opens and closes: `{div, details}`, each +1 per tag opened and -1 per tag closed.
 */
function scanner() {
  let fence = null;
  let raw = null;
  const none = { div: 0, details: 0 };
  return {
    read(text) {
      if (fence) {
        const m = FENCE.exec(text);
        if (m && m[1][0] === fence[0] && m[1].length >= fence.length && !m[2].trim()) fence = null;
        return null;
      }
      if (raw) {
        if (raw.test(text)) raw = null;
        return null;
      }
      const m = FENCE.exec(text);
      if (m && !(m[1][0] === '`' && m[2].includes('`'))) {
        fence = m[1];
        return null;
      }
      const r = RAW_OPEN.exec(text);
      if (r) {
        const end = r[1] ? /-->/ : new RegExp(`</${r[2]}>`, 'i');
        if (!end.test(text)) raw = end;
        return null;
      }
      if (!text.includes('<')) return none;
      if (/^<div(?=[\s>])[^<>]*>[ \t]*$/i.test(text)) return { div: 1, details: 0 };
      if (/^<\/div>[ \t]*$/i.test(text)) return { div: -1, details: 0 };
      const code = codeRanges(text);
      let details = 0;
      for (const tag of text.matchAll(/<details(?=[\s>])|<\/details>/gi)) {
        if (!code.some(([a, b]) => tag.index >= a && tag.index < b)) details += tag[0][1] === '/' ? -1 : 1;
      }
      return details ? { div: 0, details } : none;
    },
    get fence() { return fence; },
    get raw() { return raw; },
  };
}

const cache = new WeakMap();

/**
 * The columns and tabs blocks of `doc`, in order: `{type, open, close, from, to, panes}` with
 * line numbers `open`/`close`; each pane `{open, close, from, to}` (`from`..`to` being its
 * text), a column with `width`, a tab with `name` and `nameFrom`..`nameTo`.
 */
export function containers(doc) {
  let found = cache.get(doc);
  if (found) return found;
  found = [];
  const lines = [''];
  for (const text of doc.iterLines()) lines.push(text);
  const blank = (n) => n <= doc.lines && !lines[n].trim();

  /** The last line of the pane whose text starts on line `first`, closed by `tag`; 0 if none. */
  const paneEnd = (first, tag) => {
    const inner = scanner();
    const depth = { div: 0, details: 0 };
    const key = tag === '</div>' ? 'div' : 'details';
    for (let m = first; m <= doc.lines; m++) {
      const kind = inner.read(lines[m]);
      if (!kind) continue;
      // No columns or tabs inside columns or tabs.
      if (lines[m] === OPEN_COLUMNS || lines[m] === OPEN_TABS) return 0;
      if (lines[m] === tag && !depth[key]) return m;
      depth.div += kind.div;
      depth.details += kind.details;
    }
    return 0;
  };

  const parse = (open, type) => {
    if (!blank(open + 1)) return null;
    const panes = [];
    let n = open + 2;
    for (;;) {
      while (blank(n)) n++;
      if (n > doc.lines) return null;
      if (lines[n] === '</div>') {
        if (!panes.length || !blank(n - 1)) return null;
        return { type, open, close: n, from: doc.line(open).from, to: doc.line(n).to, panes };
      }
      const pane = { open: n };
      let first;
      let tag;
      if (type === 'columns') {
        const m = COLUMN_RE.exec(lines[n]);
        if (!m || !blank(n + 1)) return null;
        pane.width = m[1] ? Number(m[1]) : null;
        first = n + 2;
        tag = '</div>';
      } else {
        const m = lines[n] === '<details>' && SUMMARY_RE.exec(lines[n + 1] ?? '');
        if (!m || !blank(n + 2)) return null;
        const at = doc.line(n + 1).from + '<summary>'.length;
        Object.assign(pane, { name: decodeName(m[1]), nameFrom: at, nameTo: at + m[1].length });
        first = n + 3;
        tag = '</details>';
      }
      const close = paneEnd(first, tag);
      // A line of text (maybe empty) and a blank line before the closing tag.
      if (!close || close - first < 2 || !blank(close - 1)) return null;
      Object.assign(pane, { close, from: doc.line(first).from, to: doc.line(close - 2).to });
      panes.push(pane);
      n = close + 1;
    }
  };

  const scan = scanner();
  for (let n = 1; n <= doc.lines; n++) {
    const kind = scan.read(lines[n]);
    if (!kind || (lines[n] !== OPEN_COLUMNS && lines[n] !== OPEN_TABS)) continue;
    const block = parse(n, lines[n] === OPEN_TABS ? 'tabs' : 'columns');
    if (block) {
      found.push(block);
      n = block.close;
    }
  }
  cache.set(doc, found);
  return found;
}

/** The block holding line `n`, or null. */
export const containerAtLine = (doc, n) => containers(doc).find((b) => b.open <= n && b.close >= n) ?? null;

/** `{block, index, pane}` of the pane whose text holds all of `from`..`to`, or null. */
export function paneAt(doc, from, to = from) {
  for (const block of containers(doc)) {
    if (from < block.from) break;
    if (from > block.to) continue;
    const index = block.panes.findIndex((p) => from >= p.from && to <= p.to);
    return index < 0 ? null : { block, index, pane: block.panes[index] };
  }
  return null;
}

/** The numbers of the lines that are tags of a tab, which are no toggles. */
export function tabTagLines(doc) {
  const out = new Set();
  for (const block of containers(doc)) {
    if (block.type !== 'tabs') continue;
    for (const pane of block.panes) out.add(pane.open).add(pane.open + 1).add(pane.close);
  }
  return out;
}

// ---------------------------------------------------------------------------
// Between the note and the text of a pane
// ---------------------------------------------------------------------------

/** The changes of a pane's editor, as changes of the note. */
export function intoNote(docLength, from, changes) {
  const out = [];
  changes.iterChanges((a, b, _c, _d, insert) => out.push({ from: from + a, to: from + b, insert }));
  return ChangeSet.of(out, docLength);
}

/** The smallest single change that turns `a` into `b`. */
export function diff(a, b) {
  let start = 0;
  const max = Math.min(a.length, b.length);
  while (start < max && a.charCodeAt(start) === b.charCodeAt(start)) start++;
  let end = 0;
  while (end < max - start && a.charCodeAt(a.length - 1 - end) === b.charCodeAt(b.length - 1 - end)) end++;
  return { from: start, to: a.length - end, insert: b.slice(start, b.length - end) };
}

/**
 * What changes of the note do to the text of a pane, which was `before` at `from`, `after`
 * being its text now; null when it is the same. The changes are kept apart as they were where
 * they all lie inside the pane, so that a word being composed between two of them is left
 * alone; else it is the smallest single replacement.
 */
export function intoPane(before, after, noteChanges, from) {
  if (before === after) return null;
  const out = [];
  let inside = true;
  noteChanges.iterChanges((a, b, _c, _d, insert) => {
    if (b < from || a > from + before.length) return;
    if (a < from || b > from + before.length) inside = false;
    else out.push({ from: a - from, to: b - from, insert });
  });
  if (inside && out.length) {
    const set = ChangeSet.of(out, before.length);
    if (set.apply(Text.of(before.split('\n'))).toString() === after) return set;
  }
  return ChangeSet.of(diff(before, after), before.length);
}

/**
 * Whether `text` can be the text of a pane: its tags, code and raw HTML all end inside it.
 * `{ok, close}`: `close` is what would end an open code fence.
 */
export function paneTextState(text) {
  const scan = scanner();
  const depth = { div: 0, details: 0 };
  for (const line of text.split('\n')) {
    const kind = scan.read(line);
    if (!kind) continue;
    if (line === OPEN_COLUMNS || line === OPEN_TABS) return { ok: false, close: null };
    depth.div += kind.div;
    depth.details += kind.details;
    if (depth.div < 0 || depth.details < 0) return { ok: false, close: null };
  }
  if (scan.fence) return { ok: false, close: scan.fence };
  if (scan.raw) return { ok: false, close: null };
  return { ok: !depth.div && !depth.details, close: null };
}

// ---------------------------------------------------------------------------
// Keeping the tags whole
// ---------------------------------------------------------------------------

/**
 * The changes of typing or deleting in the note itself, so that the tags of a block survive:
 * what would cut into them is left out, and nothing is glued onto them. Null when the changes
 * were safe as they are.
 */
export function guardContainerChanges(doc, changes) {
  const blocks = containers(doc);
  if (!blocks.length) return null;
  let altered = false;
  const out = [];
  for (let { from, to, insert } of changes) {
    let drop = false;
    for (const block of blocks) {
      if (to < block.from || from > block.to) continue;
      if (block.panes.some((p) => from >= p.from && to <= p.to)) continue;
      // All of it goes (or is replaced).
      if (from <= block.from && to >= block.to) continue;
      if (from === to && from === block.from) {
        if (insert && !insert.endsWith('\n\n')) {
          insert = `${insert.replace(/\n+$/, '')}\n\n`;
          altered = true;
        }
      } else if (from === to && from === block.to) {
        if (insert && !insert.startsWith('\n\n')) {
          insert = `\n\n${insert.replace(/^\n+/, '')}`;
          altered = true;
        }
      } else if (to <= block.from) {
        continue;
      } else if (from >= block.to && to > from) {
        // From the end of the block on: the line break after it keeps what follows apart.
        const next = doc.sliceString(to, to + 1);
        if (!insert && next && next !== '\n') drop = true;
      } else drop = true;
    }
    if (drop) altered = true;
    else out.push({ from, to, insert });
  }
  return altered ? out : null;
}

// ---------------------------------------------------------------------------
// Making and changing blocks. Each function returns changes of the note. Text that stays is
// not deleted and put back where that can be helped, so that what others type in it at the
// same time stays with it.
// ---------------------------------------------------------------------------

/** `{type, name?, width?}` around `text`. */
export function paneSource(type, text, { name = '', width = null } = {}) {
  return type === 'tabs'
    ? `<details>\n<summary>${encodeName(name)}</summary>\n\n${text}\n\n</details>`
    : `${columnTag(width)}\n\n${text}\n\n</div>`;
}

export function columnsSource(texts, widths = []) {
  const panes = texts.map((t, i) => paneSource('columns', t, { width: widths[i] }));
  return `${OPEN_COLUMNS}\n\n${panes.join('\n\n')}\n\n</div>`;
}

export function tabsSource(tabs) {
  const panes = tabs.map(({ name, text = '' }) => paneSource('tabs', text, { name }));
  return `${OPEN_TABS}\n\n${panes.join('\n\n')}\n\n</div>`;
}

/** A new pane before the one at `index` (the number of panes: at the end). */
export function addPane(doc, block, index, text = '', options = {}) {
  const source = paneSource(block.type, text, options);
  return index < block.panes.length
    ? { from: doc.line(block.panes[index].open).from, insert: `${source}\n\n` }
    : { from: doc.line(block.panes[block.panes.length - 1].close).to, insert: `\n\n${source}` };
}

/** The pane taken out. A column left alone gives its text back to the page; the last tab takes
 *  the block with it. */
export function removePane(doc, block, index) {
  const { panes } = block;
  if (block.type === 'columns' && panes.length === 2) {
    const keep = panes[1 - index];
    return [{ from: block.from, to: keep.from }, { from: keep.to, to: block.to }];
  }
  if (panes.length === 1) return { from: block.from, to: block.to };
  const pane = panes[index];
  const next = panes[index + 1];
  return next
    ? { from: doc.line(pane.open).from, to: doc.line(next.open).from }
    : { from: doc.line(panes[index - 1].close).to, to: doc.line(pane.close).to };
}

/** The pane at `index` moved to be the one at `to`. */
export function movePane(doc, block, index, to) {
  if (to === index || to < 0 || to >= block.panes.length) return [];
  const source = (p) => doc.sliceString(doc.line(p.open).from, doc.line(p.close).to);
  const order = block.panes.map(source);
  const [moved] = order.splice(index, 1);
  order.splice(to, 0, moved);
  // Only the panes between the two places are written again.
  const out = [];
  for (let i = Math.min(index, to); i <= Math.max(index, to); i++) {
    const p = block.panes[i];
    out.push({ from: doc.line(p.open).from, to: doc.line(p.close).to, insert: order[i] });
  }
  return out;
}

export function duplicatePane(doc, block, index) {
  const pane = block.panes[index];
  // The copy gets no ids: one names one block.
  const text = withoutIds(doc.sliceString(pane.from, pane.to).split('\n')).join('\n');
  return addPane(doc, block, index + 1, text, { name: pane.name, width: pane.width });
}

/** The tags of the columns rewritten with `widths` (null: share what is left). */
export function setWidths(doc, block, widths) {
  return block.panes.map((pane, i) => {
    const line = doc.line(pane.open);
    return { from: line.from, to: line.to, insert: columnTag(widths[i]) };
  }).filter((c) => doc.sliceString(c.from, c.to) !== c.insert);
}

export const renamePane = (block, index, name) => ({
  from: block.panes[index].nameFrom, to: block.panes[index].nameTo, insert: encodeName(name),
});

/** The blocks of all panes as plain blocks of the page; a tab's name becomes a heading. */
export function unwrapContainer(doc, block) {
  const out = [];
  let at = block.from;
  let pending = [];
  let written = false;
  for (const pane of block.panes) {
    const text = doc.sliceString(pane.from, pane.to);
    if (block.type === 'tabs' && pane.name.trim()) pending.push(`### ${pane.name.trim()}`);
    if (!text.trim()) continue;
    // Between what is before and this text: blank lines and the names collected.
    const head = `${written ? '\n\n' : ''}${pending.map((h) => `${h}\n\n`).join('')}`;
    out.push({ from: at, to: pane.from, insert: head });
    at = pane.to;
    pending = [];
    written = true;
  }
  out.push({ from: at, to: block.to, insert: pending.length ? `${written ? '\n\n' : ''}${pending.join('\n\n')}` : '' });
  return out;
}

/** Puts the text from `from` to `to` in a column, with `other` in one before or after it. */
export function wrapInColumns(from, to, other, before = false) {
  const moved = paneSource('columns', other);
  const open = `${OPEN_COLUMNS}\n\n${before ? `${moved}\n\n` : ''}${columnTag(null)}\n\n`;
  return [
    { from, insert: open },
    { from: to, insert: `\n\n</div>\n\n${before ? '' : `${moved}\n\n`}</div>` },
  ];
}

/** The share of the width each column gets, out of 100. */
export function shares(widths) {
  const set = widths.reduce((a, w) => a + (w ?? 0), 0);
  const rest = widths.filter((w) => !w).length;
  return widths.map((w) => w ?? Math.max(MIN_WIDTH, (100 - set) / (rest || 1)));
}

/** The widths after the border between `i` and `i + 1` moved by `delta` (of 100), in steps of 5. */
export function resize(widths, i, delta) {
  const now = shares(widths);
  const total = now.reduce((a, b) => a + b, 0);
  const out = now.map((w) => Math.round((w * 100) / total / 5) * 5);
  const pair = ((now[i] + now[i + 1]) * 100) / total;
  const both = Math.round(pair / 5) * 5;
  const left = Math.max(MIN_WIDTH, Math.min(both - MIN_WIDTH, Math.round(((now[i] * 100) / total + delta) / 5) * 5));
  out[i] = left;
  out[i + 1] = both - left;
  return out.map((w) => Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, w)));
}
