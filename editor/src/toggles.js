/**
 * Toggles of a page: `<details><summary>Title</summary>` … `</details>` edited where they stand.
 *
 * The text stays as it is. `toggles(doc)` finds the forms that can be shown line by line (each tag
 * on a line of its own, from the first column); any other form keeps the widget. Which toggles are
 * open is kept in `toggleState` only and never written.
 */

import { Annotation, EditorSelection, StateEffect, StateField, Transaction } from '@codemirror/state';
import { tabTagLines } from './containers.js';

const OPEN = /^<details(?:\s[^<>]*)?>[ \t]*$/i;
const OPEN_ONE = /^<details(?:\s[^<>]*)?>[ \t]*<summary(?:\s[^<>]*)?>.*<\/summary>[ \t]*$/i;
const SUMMARY = /^<summary(?:\s[^<>]*)?>.*<\/summary>[ \t]*$/i;
const CLOSE = /^<\/details>[ \t]*$/i;
const FENCE = /^\s*(`{3,}|~{3,})/;

const cache = new WeakMap();

/** The title of a summary line: `[from, to]` as columns, and the heading level (0: none). */
function titleOf(text) {
  const at = text.search(/<summary/i);
  let from = text.indexOf('>', at) + 1;
  let to = text.toLowerCase().lastIndexOf('</summary>');
  const words = text.slice(from, to);
  if (/<\/?summary|<\/?details/i.test(words)) return null;
  const heading = /^<h([1-6])>.*<\/h\1>$/i.exec(words);
  if (heading) {
    from += 4;
    to -= 5;
  }
  return { from, to, level: heading ? Number(heading[1]) : 0 };
}

/**
 * `{open, sum, close, first, last, level, from, titleFrom, titleTo, attrOpen, parent}` for each
 * toggle that can be edited in place, in order. `first`..`last` are the lines of the content,
 * inside the blank lines next to the tags (`first > last`: nothing in it).
 */
export function toggles(doc) {
  let found = cache.get(doc);
  if (found) return found;
  found = [];
  const lines = [''];
  for (const text of doc.iterLines()) lines.push(text);
  const stack = [];
  let fence = null;
  let math = false;
  // The `<details>` of a tab is no toggle.
  const tags = tabTagLines(doc);
  for (let n = 1; n < lines.length; n++) {
    if (tags.has(n)) continue;
    const text = lines[n];
    const mark = FENCE.exec(text);
    if (fence) {
      if (mark && mark[1][0] === fence[0] && mark[1].length >= fence.length && /^\s*(`{3,}|~{3,})\s*$/.test(text)) fence = null;
      continue;
    }
    if (mark) {
      fence = mark[1];
      continue;
    }
    if (text.trim() === '$$') math = !math;
    if (math || !text.includes('<')) continue;
    if (OPEN.test(text) && n + 1 < lines.length && SUMMARY.test(lines[n + 1])) {
      stack.push({ open: n, sum: n + 1 });
      n++;
      continue;
    }
    if (OPEN_ONE.test(text) && text.toLowerCase().indexOf('<details', 1) < 0) {
      stack.push({ open: n, sum: n });
      continue;
    }
    if (CLOSE.test(text)) {
      const top = stack.pop();
      if (top?.sum) found.push({ ...top, close: n });
      continue;
    }
    // A form of its own: it keeps the widget, and only its tags are counted.
    const opens = text.match(/<details[\s>]/gi)?.length ?? 0;
    const closes = text.match(/<\/details>/gi)?.length ?? 0;
    for (let i = closes; i < opens; i++) stack.push({});
    for (let i = opens; i < closes; i++) stack.pop();
  }
  found.sort((a, b) => a.open - b.open);
  const around = [];
  const out = [];
  for (const t of found) {
    const title = titleOf(lines[t.sum]);
    if (!title) continue;
    while (around.length && around[around.length - 1].close < t.open) around.pop();
    let first = t.sum + 1;
    let last = t.close - 1;
    if (first <= last && !lines[first].trim()) first++;
    if (last >= first && !lines[last].trim()) last--;
    const sum = doc.line(t.sum);
    const toggle = {
      ...t,
      first,
      last,
      level: title.level,
      from: doc.line(t.open).from,
      titleFrom: sum.from + title.from,
      titleTo: sum.from + title.to,
      attrOpen: /^<details[^<>]*\sopen(?=[\s=>])/i.test(lines[t.open]),
      parent: around[around.length - 1] ?? null,
    };
    around.push(toggle);
    out.push(toggle);
  }
  cache.set(doc, out);
  return out;
}

/** The innermost toggle holding line `n`, tags included, or null. */
export function toggleAt(doc, n) {
  let best = null;
  for (const t of toggles(doc)) {
    if (t.open > n) break;
    if (t.close >= n) best = t;
  }
  return best;
}

export const toggleOpening = (doc, n) => toggles(doc).find((t) => t.open === n) ?? null;
export const toggleOfSummary = (doc, n) => toggles(doc).find((t) => t.sum === n) ?? null;
/** How many toggles hold line `n` as content. */
export function boxDepth(doc, n) {
  let depth = 0;
  for (let t = toggleAt(doc, n); t; t = t.parent) {
    if (n >= t.first && n <= t.last) depth++;
  }
  return depth;
}

/** The innermost toggle whose content holds line `n`, or null. */
export function boxOf(doc, n) {
  let t = toggleAt(doc, n);
  while (t && !(n >= t.first && n <= t.last)) t = t.parent;
  return t;
}

/** A line of a toggle that a page never shows: its tags and the blank lines beside them. */
export function isTagLine(doc, n) {
  const t = toggleAt(doc, n);
  return Boolean(t && n !== t.sum && (n < t.first || n > t.last));
}

// ---------------------------------------------------------------------------
// Open and closed
// ---------------------------------------------------------------------------

/** `{pos, open}`: open or close the toggle whose first line starts at `pos`. */
export const setToggle = StateEffect.define();
/** A toggle put in by this transaction stays closed. */
export const closedToggle = Annotation.define();

const sourceOf = (doc, t) => doc.sliceString(t.from, doc.line(t.close).to);

/** The starts of the open toggles. */
export const toggleState = StateField.define({
  create: (state) => new Set(toggles(state.doc).filter((t) => t.attrOpen).map((t) => t.from)),
  update(value, tr) {
    let next = value;
    if (tr.docChanged) {
      const before = toggles(tr.startState.doc);
      const after = toggles(tr.state.doc);
      // Each toggle of before is found again by its place and title, else by its text (it was
      // moved), else by its place alone (its title was typed in).
      const state = new Map();
      const used = new Set();
      const match = (t, old) => {
        state.set(t, value.has(old.from));
        used.add(old);
      };
      const at = new Map(before.map((t) => [tr.changes.mapPos(t.from, 1), t]));
      const title = (doc, t) => doc.line(t.sum).text;
      for (const t of after) {
        const old = at.get(t.from);
        if (old && title(tr.startState.doc, old) === title(tr.state.doc, t)) match(t, old);
      }
      for (const t of after) {
        if (state.has(t)) continue;
        const text = sourceOf(tr.state.doc, t);
        const old = before.find((b) => !used.has(b) && sourceOf(tr.startState.doc, b) === text);
        if (old) match(t, old);
      }
      for (const t of after) {
        const old = at.get(t.from);
        if (!state.has(t) && old && !used.has(old)) match(t, old);
      }
      const typed = tr.isUserEvent('input') && !tr.annotation(closedToggle);
      next = new Set(after.filter((t) => state.get(t) ?? (t.attrOpen || typed)).map((t) => t.from));
    }
    for (const e of tr.effects) {
      if (!e.is(setToggle)) continue;
      next = new Set(next);
      if (e.value.open) next.add(e.value.pos);
      else next.delete(e.value.pos);
    }
    // Sent into the content of a closed toggle (find, outline, go to line): it opens.
    if (tr.selection || tr.docChanged) {
      const n = tr.state.doc.lineAt(tr.state.selection.main.head).number;
      for (let t = toggleAt(tr.state.doc, n); t; t = t.parent) {
        if (n > t.sum && !next.has(t.from)) {
          if (next === value) next = new Set(next);
          next.add(t.from);
        }
      }
    }
    return next;
  },
});

export const isOpen = (state, t) => state.field(toggleState, false)?.has(t.from) ?? t.attrOpen;

/** Whether line `n` is out of sight in a closed toggle. */
export function isFolded(state, n) {
  for (let t = toggleAt(state.doc, n); t; t = t.parent) {
    if (n > t.sum && !isOpen(state, t)) return true;
  }
  return false;
}

/** Open a closed toggle, or close an open one; the cursor does not stay inside it. */
export function flip(state, t) {
  const open = !isOpen(state, t);
  const spec = { effects: setToggle.of({ pos: t.from, open }) };
  const n = state.doc.lineAt(state.selection.main.head).number;
  if (!open && n > t.sum && n <= t.close) spec.selection = EditorSelection.cursor(t.titleTo);
  return spec;
}

/** The toggles that are open, as the line numbers of their titles, to be restored later. */
export const openLines = (state) => toggles(state.doc).filter((t) => isOpen(state, t)).map((t) => t.sum);
export const restoreOpen = (state, lines) => ({
  effects: toggles(state.doc).map((t) => setToggle.of({ pos: t.from, open: lines.includes(t.sum) })),
});

// ---------------------------------------------------------------------------
// "Edit source"
// ---------------------------------------------------------------------------

/** `{from, to}`: a block that shows its source; null when none does. */
export const showSource = StateEffect.define();
export const sourceState = StateField.define({
  create: () => null,
  update(value, tr) {
    for (const e of tr.effects) {
      if (e.is(showSource)) return e.value;
    }
    if (!value) return value;
    const from = tr.changes.mapPos(value.from, -1);
    const to = tr.changes.mapPos(value.to, 1);
    const { head } = tr.state.selection.main;
    // It stays for as long as the cursor is in it.
    if (head < from || head > to) return null;
    return from === value.from && to === value.to ? value : { from, to };
  },
});

/** Whether lines from `from` to `to` show their source, so their tags are ordinary text. */
export function isSourced(state, from, to) {
  const source = state.field(sourceState, false);
  return Boolean(source && source.from <= to && source.to >= from);
}

// ---------------------------------------------------------------------------
// Keeping the tags whole
// ---------------------------------------------------------------------------

/** The stretches of a toggle that are deleted only with all of it. */
function protectedParts(doc, t) {
  const blank = (n) => n < 1 || n > doc.lines || !doc.line(n).text.trim();
  const open = doc.line(t.open);
  const close = doc.line(t.close);
  const start = open.from - (blank(t.open - 1) ? 0 : 1);
  const end = close.to + (blank(t.close + 1) ? 0 : 1);
  if (t.first > t.last) return [[start, t.titleFrom], [t.titleTo, end]];
  return [[start, t.titleFrom], [t.titleTo, doc.line(t.first).from], [doc.line(t.last).to, end]];
}

/**
 * The changes of a deletion or typing so that no toggle tag is half deleted: all of a toggle goes
 * with its title and content, else its tags stay. Null when they were safe as they are.
 */
export function guardChanges(state, changes) {
  const { doc } = state;
  const list = toggles(doc).filter((t) => !isSourced(state, t.from, doc.line(t.close).to));
  if (!list.length) return null;
  let altered = false;
  const out = [];
  for (let { from, to, insert } of changes) {
    for (const t of list) {
      const end = t.first > t.last ? t.titleTo : doc.line(t.last).to;
      if (from <= t.titleFrom && to >= end && to > t.titleTo) {
        const a = Math.min(from, t.from);
        const b = Math.max(to, doc.line(t.close).to);
        altered ||= a !== from || b !== to;
        [from, to] = [a, b];
      }
    }
    const keep = [];
    for (const t of list) {
      // A toggle that goes as a whole protects nothing.
      if (from <= t.from && to >= doc.line(t.close).to) continue;
      for (const [a, b] of protectedParts(doc, t)) {
        if (from === to ? from > a && from < b : from < b && to > a) keep.push([a, b]);
      }
    }
    if (!keep.length) {
      out.push({ from, to, insert });
      continue;
    }
    altered = true;
    keep.sort((x, y) => x[0] - y[0]);
    const pieces = [];
    let at = from;
    for (const [a, b] of keep) {
      if (a > at) pieces.push([at, Math.min(a, to)]);
      at = Math.max(at, b);
    }
    if (at < to) pieces.push([at, to]);
    // What is typed goes where something is left to type.
    if (!pieces.length && insert.length) pieces.push([at, at]);
    pieces.forEach(([a, b], i) => out.push({ from: a, to: b, insert: i ? '' : insert }));
  }
  // Nothing ends up on the line of a tag that has a toggle's first or last line to itself.
  const size = doc.length;
  for (const piece of out) {
    for (const t of list) {
      const end = doc.line(t.close).to;
      if (piece.from <= t.from && piece.to >= end) continue;
      if (piece.to === t.from) {
        const before = piece.insert ? piece.insert.slice(-1) : piece.from ? doc.sliceString(piece.from - 1, piece.from) : '\n';
        if (before !== '\n') {
          piece.insert += '\n\n';
          altered = true;
        }
      }
      if (piece.from === end) {
        const after = piece.insert ? piece.insert[0] : piece.to < size ? doc.sliceString(piece.to, piece.to + 1) : '\n';
        if (after !== '\n') {
          piece.insert = `\n\n${piece.insert}`;
          altered = true;
        }
      }
    }
  }
  return altered ? out : null;
}

/** Blank lines that Markdown needs to read the content of a toggle, where typing goes into one. */
export function loosen(state, doc, ranges) {
  const changes = [];
  for (const t of toggles(doc)) {
    if (isSourced(state, t.from, doc.line(t.close).to)) continue;
    if (t.first !== t.sum + 1 || t.first > t.last) continue;
    const from = doc.line(t.first).from;
    const to = doc.line(t.last).to;
    if (ranges.some(([a, b]) => a >= from && b <= to)) changes.push({ from: from - 1, insert: '\n' });
  }
  return changes;
}

/** Whether a transaction is one the user's hands made, which the tags must survive. */
export const isHandEdit = (tr) => ['delete', 'input.type', 'input.paste', 'input.drop', 'move.drop']
  .some((kind) => tr.isUserEvent(kind)) && tr.annotation(Transaction.addToHistory) !== false;
