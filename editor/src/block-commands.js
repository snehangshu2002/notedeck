/**
 * What can be done to whole blocks. Each command is a plain function of an `EditorState` that
 * returns one transaction spec (one undo step), or null when it has nothing to do or the note is
 * read-only. Text outside the blocks concerned is not touched; only blank lines next to them and
 * the numbers of their lists may change.
 *
 * The specs also carry `blocks: {from, to}`: where the blocks are afterwards.
 */

import { Annotation, EditorSelection, Facet } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { EditorState } from '@codemirror/state';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';
import { blockInfo, itemInfo, titleLineNumber } from './page-mode.js';
import { colorWrappers } from './formats.js';
import { toggleAt, toggleOpening } from './toggles.js';
import { noteIds, splitId, withoutIds } from './blockids.js';
import { blockOfLine, firstBodyLine, isVerbatim, nextText, prevText, sibling, wholeBlocks } from './blocks.js';

/** Marks a command on blocks, which co-editing must keep as an undo step of its own too. */
export const blockEdit = Annotation.define();

/** Where co-editing closes its undo step, before and after a command on blocks. */
export const undoBoundary = Facet.define();

/** Run a command's spec as an undo step of its own. */
export function dispatchBlock(view, spec) {
  const bounds = view.state.facet(undoBoundary);
  bounds.forEach((f) => f());
  view.dispatch(...(Array.isArray(spec) ? spec : [spec]));
  bounds.forEach((f) => f());
}

/** The `-` or `1.` of a list item. */
const markerOf = (info) => info.marker ?? `${info.number}${info.delimiter}`;

const ORDERED_RE = /^([ \t]*)(\d{1,9})([.)])([ \t]+)/;

// ---------------------------------------------------------------------------
// The text as lines
// ---------------------------------------------------------------------------

/** `src`: the line is still the one of the old text and stays; `origin`: where it came from. */
function linesOf(state) {
  const lines = [];
  let n = 1;
  for (const text of state.doc.iterLines()) {
    lines.push({ text, src: n, origin: n });
    n++;
  }
  return lines;
}

const blank = (line) => !line.text.trim();
const emptyLine = () => ({ text: '', src: null, origin: null });
const copyOf = (line, text = line.text) => ({ text, src: null, origin: line.origin });

/** The changes that turn the old lines into `lines`. */
function changesFor(state, lines) {
  const { doc } = state;
  const changes = [];
  let next = 1; // the first old line not accounted for
  let added = [];
  const add = (from, to, insert) => {
    const old = doc.sliceString(from, to);
    let a = 0;
    while (a < old.length && a < insert.length && old[a] === insert[a]) a++;
    let b = 0;
    while (b < old.length - a && b < insert.length - a && old[old.length - 1 - b] === insert[insert.length - 1 - b]) b++;
    if (a + b < old.length || a + b < insert.length) {
      changes.push({ from: from + a, to: to - b, insert: insert.slice(a, insert.length - b) });
    }
  };
  for (const line of lines) {
    if (line.src === null || line.src < next) {
      added.push(line.text);
      continue;
    }
    add(doc.line(next).from, doc.line(line.src).from, added.map((t) => `${t}\n`).join(''));
    next = line.src + 1;
    added = [];
  }
  if (next <= doc.lines) {
    if (next > 1) add(doc.line(next - 1).to, doc.length, added.map((t) => `\n${t}`).join(''));
    else add(0, doc.length, added.join('\n'));
  } else if (added.length) {
    add(doc.length, doc.length, added.map((t) => `\n${t}`).join(''));
  }
  return changes;
}

const startOf = (lines, index) => {
  let pos = 0;
  for (let i = 0; i < index; i++) pos += lines[i].text.length + 1;
  return pos;
};

// ---------------------------------------------------------------------------
// Numbers of ordered lists
// ---------------------------------------------------------------------------

const indentOf = (text) => /^[ \t]*/.exec(text)[0].length;

/** The runs of numbered items at one level: the indexes of their items. */
function orderedRuns(lines, raw) {
  const runs = [];
  const open = new Map(); // indent -> run
  lines.forEach((line, i) => {
    if (blank(line)) return;
    const depth = indentOf(line.text);
    for (const level of [...open.keys()]) {
      if (level > depth) open.delete(level);
    }
    if (!ORDERED_RE.test(line.text) || raw(line)) {
      open.delete(depth);
      return;
    }
    let run = open.get(depth);
    if (!run) {
      run = [];
      open.set(depth, run);
      runs.push(run);
    }
    run.push(i);
  });
  return runs;
}

/** Number the lists that were changed: each goes on from where it started before. */
function renumber(state, lines, touched) {
  const raw = (line) => line.origin !== null && isVerbatim(state, line.origin);
  const before = new Map(); // old line -> {start, lazy}
  const old = linesOf(state);
  let olds = null;
  const oldRuns = () => {
    if (olds) return olds;
    olds = orderedRuns(old, raw);
    for (const run of olds) {
      const numbers = run.map((i) => Number(ORDERED_RE.exec(old[i].text)[2]));
      // `1. 1. 1.` is a way of writing a list that stays as it is.
      const lazy = numbers.length > 1 && numbers.every((x) => x === numbers[0]);
      for (const i of run) before.set(old[i].origin, { start: numbers[0], lazy });
    }
    return olds;
  };
  for (const run of orderedRuns(lines, raw)) {
    const near = run.some((i) => touched.has(lines[i]) || touched.has(lines[i - 1]) || touched.has(lines[i + 1]));
    if (!near) continue;
    oldRuns();
    const known = run.map((i) => before.get(lines[i].origin)).filter(Boolean);
    if (known.some((k) => k.lazy)) continue;
    let number = known.length
      ? Math.min(...known.map((k) => k.start))
      : Number(ORDERED_RE.exec(lines[run[0]].text)[2]);
    // Moved right under the text of another item, only `1.` starts a list.
    const first = run[0];
    if (first > 0 && touched.has(lines[first]) && indentOf(lines[first].text) > 0 && !blank(lines[first - 1])) number = 1;
    for (const i of run) {
      const m = ORDERED_RE.exec(lines[i].text);
      if (Number(m[2]) !== number) {
        const delta = String(number).length - m[2].length;
        const depth = m[1].length;
        lines[i] = copyOf(lines[i], `${m[1]}${number}${m[3]}${m[4]}${lines[i].text.slice(m[0].length)}`);
        // What is nested in the item moves with its text.
        for (let j = i + 1; delta && j < lines.length; j++) {
          if (blank(lines[j])) continue;
          if (indentOf(lines[j].text) <= depth) break;
          const text = delta > 0 ? ' '.repeat(delta) + lines[j].text : lines[j].text.slice(-delta);
          lines[j] = copyOf(lines[j], text);
        }
      }
      number++;
    }
  }
}

// ---------------------------------------------------------------------------
// Taking out and putting in
// ---------------------------------------------------------------------------

/** What kind of block a line of the new text belongs to. */
function kindOf(state, line) {
  if (line.kind) return line.kind;
  if (line.origin === null) return { type: 'paragraph', depth: 0 };
  return blockOfLine(state, line.origin) ?? { type: 'empty', depth: 0 };
}

/** Two items that stay two without a blank line: `2.` after a bullet would read as its text. */
const itemsTouch = (a, b) => a.type === 'item' && b.type === 'item'
  && (b.list !== 'number' || a.list === 'number' || a.depth > b.depth);

/** Whether two blocks can follow each other with no blank line between them. */
function mayTouch(a, b) {
  return a.type === 'heading' || b.type === 'heading' || itemsTouch(a, b);
}

const lastText = (lines, i, first) => {
  while (i >= first && blank(lines[i])) i--;
  return i >= first ? i : -1;
};
const nextTextIndex = (lines, i) => {
  while (i < lines.length && blank(lines[i])) i++;
  return i < lines.length ? i : -1;
};

/** Takes lines `a`..`b` (indexes) out, with one of the blank runs beside them. */
function take(state, lines, a, b, touched) {
  const first = firstBodyLine(state) - 1;
  const p = lastText(lines, a - 1, first);
  const n = nextTextIndex(lines, b + 1);
  const before = a - 1 - Math.max(p, first - 1);
  const after = (n < 0 ? lines.length : n) - b - 1;
  let from = a;
  let to = b + 1;
  if (p < 0) {
    if (n >= 0) to = n;
  } else if (n < 0) {
    from = p + 1;
  } else if (before <= after) {
    from = a - before;
  } else {
    to = n;
  }
  const out = lines.splice(from, to - from);
  // What is now next to the hole may need new numbers.
  if (p >= 0) touched.add(lines[p]);
  const following = nextTextIndex(lines, p + 1);
  if (following >= 0) touched.add(lines[following]);
  if (p >= 0 && n >= 0) {
    const gap = Math.max(before, after);
    const left = lines[p];
    const right = lines[following];
    if (!gap && !mayTouch(kindOf(state, left), kindOf(state, right))) lines.splice(p + 1, 0, emptyLine());
  }
  return out.slice(a - from, a - from + (b - a + 1));
}

/** Whether two items next to each other are of one list: numbers after bullets start another. */
const oneList = (a, b) => a?.type === 'item' && b?.type === 'item'
  && (a.depth !== b.depth || (a.list === 'number') === (b.list === 'number'));

/** Whether the list item on old line `n` had a blank line between it and another item. */
function looseAt(state, n) {
  if (!n) return false;
  const { doc } = state;
  const block = blockOfLine(state, n);
  if (block?.type !== 'item') return false;
  const prev = prevText(state, block.first - 1);
  if (prev && prev < block.first - 1 && oneList(blockOfLine(state, prev), block)) return true;
  const next = nextText(doc, block.last + 1);
  return Boolean(next && next > block.last + 1 && oneList(block, blockOfLine(state, next)));
}

/**
 * Whether the numbered item `text` can come right after `lines` (up to index `last`): only when it
 * goes on with a list of numbers. Under a bullet, also a nested one, `2.` would be read as its text.
 */
function goesOnNumbers(lines, last, text) {
  const indent = blockInfo(text).indent?.length ?? 0;
  for (let i = last; i >= 0; i--) {
    if (blank(lines[i])) continue;
    const info = blockInfo(lines[i].text);
    if (info.indent === undefined) {
      if (/^\s*/.exec(lines[i].text)[0].length <= indent) return false;
    } else if (info.indent.length <= indent) {
      // The first item inside another is numbered 1, which may follow anything.
      return info.indent.length < indent || /^\d/.test(info.marker ?? '1');
    }
  }
  return false;
}

/** Puts `block` (lines, with `kind` on the first and last) in before index `at`, or at the end. */
function put(state, lines, at, block) {
  const first = firstBodyLine(state) - 1;
  const end = at >= lines.length;
  const p = lastText(lines, Math.min(at, lines.length) - 1, first);
  const n = end ? -1 : nextTextIndex(lines, at);
  const head = kindOf(state, block[0]);
  const tail = kindOf(state, block[block.length - 1]);
  const stop = n < 0 ? lines.length : n;
  const start = p < 0 ? first : p + 1;
  const gap = lines.slice(start, stop);
  // A list with blank lines between its items keeps them.
  const loose = (i) => (p >= 0 && n >= 0 && oneList(kindOf(state, lines[p]), kindOf(state, lines[n]))
    ? gap.length > 0
    : looseAt(state, lines[i]?.origin) || block.some((l) => looseAt(state, l.origin)));
  const want = (a, b, i) => (itemsTouch(a, b) && !loose(i) ? 0 : 1);
  let above = p < 0 ? 0 : want(kindOf(state, lines[p]), head, p);
  if (p >= 0 && head.list === 'number') {
    if (!goesOnNumbers(lines, p, block[0].text)) above = 1;
    else if (kindOf(state, lines[p]).type === 'item' && !loose(p)) above = 0;
  }
  let below = n < 0 ? 0 : want(tail, kindOf(state, lines[n]), n);
  if (n >= 0 && tail.type === 'item' && kindOf(state, lines[n]).list === 'number') {
    const before = [...lines.slice(0, p + 1), ...block];
    if (!goesOnNumbers(before, before.length - 1, lines[n].text)) below = 1;
  }
  const blanks = (list, count) => {
    while (list.length < count) list.push(emptyLine());
    return list;
  };
  let out;
  if (p < 0) {
    // At the top: blank lines under the front matter stay where they are.
    out = n < 0 ? [...gap, ...block] : [...gap, ...block, ...blanks([], below)];
  } else if (n < 0) {
    // A final line break stays final.
    out = [...blanks([], above), ...block, ...gap];
  } else if (!above) {
    out = [...block, ...blanks(gap, below)];
  } else if (!below) {
    out = [...blanks(gap, above), ...block];
  } else {
    out = [...blanks(gap, above), ...block, ...blanks([], below)];
  }
  lines.splice(start, stop - start, ...out);
}

const unclosedFence = (state, n) => {
  const block = blockOfLine(state, n);
  if (block?.type !== 'code') return false;
  const open = /^\s*(`{3,}|~{3,})/.exec(state.doc.line(block.first).text);
  if (!open) return false;
  const close = new RegExp(`^\\s*${open[1][0]}{${open[1].length},}\\s*$`);
  const last = lastLine(state, block);
  return block.first === last || !close.test(state.doc.line(last).text);
};

/** The last line of a block that is not the line of its id. */
const lastLine = (state, block) => (block.mark ? prevText(state, block.mark - 1) : block.last);

function spec(state, lines, touched, userEvent, at, count) {
  renumber(state, lines, touched);
  const changes = changesFor(state, lines);
  if (!changes.length) return null;
  const from = startOf(lines, at);
  const to = startOf(lines, at + Math.max(1, count) - 1);
  const head = lines[at]?.text ?? '';
  const info = blockInfo(head);
  // The first line of a toggle is hidden: the cursor goes to its title.
  const toggle = /^<details/i.test(head)
    && toggleOpening(state.changes(changes).apply(state.doc), at + 1);
  return {
    changes,
    selection: EditorSelection.cursor(toggle ? toggle.titleTo
      : Math.min(from + (info.type === 'hr' ? head.length : info.contentFrom), startOf(lines, lines.length) - 1)),
    blocks: { from, to },
    scrollIntoView: true,
    userEvent,
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
  };
}

/** The lines the commands may act on: never the title or the front matter. */
function movable(state, first, last) {
  const title = titleLineNumber(state);
  const low = Math.max(firstBodyLine(state), title ? title + 1 : 1);
  if (last < low) return null;
  if (first < low) first = nextText(state.doc, low) ?? low;
  if (first > last) return null;
  const range = wholeBlocks(state, first, last);
  // Lines that only separate two blocks are not the start of a range.
  while (range.first <= range.last && !blockOfLine(state, range.first)) range.first++;
  return range.first <= range.last ? range : null;
}

// ---------------------------------------------------------------------------
// The commands
// ---------------------------------------------------------------------------

export function deleteBlocks(state, first, last) {
  const range = !state.readOnly && movable(state, first, last);
  if (!range) return null;
  const lines = linesOf(state);
  const touched = new Set();
  take(state, lines, range.first - 1, range.last - 1, touched);
  if (!lines.length) lines.push(emptyLine());
  // The cursor goes to the end of the block above.
  const out = spec(state, lines, touched, 'delete.block', 0, 1);
  if (!out) return null;
  const doc = state.changes(out.changes).apply(state.doc);
  let n = 0;
  for (let i = 0; i < lines.length && i < range.first - 1; i++) {
    if (!blank(lines[i]) && i + 1 >= firstBodyLine({ doc, facet: (f) => state.facet(f) })) n = i + 1;
  }
  n ||= Math.min(doc.lines, range.first);
  const line = doc.line(n);
  out.selection = EditorSelection.cursor(line.to);
  out.blocks = { from: line.from, to: line.from };
  return out;
}

/** `lines` moved from the level `from` of a list to the level `to`. */
function reindent(lines, from, to) {
  if (from === to) return lines;
  return lines.map((line) => {
    if (blank(line)) return line;
    if (!line.text.startsWith(from)) return line;
    return { ...line, text: to + line.text.slice(from.length) };
  });
}

/**
 * Move the blocks on lines `first`..`last` before the block that starts on line `before`
 * (null: to the end). `indent` is the space in front of a list item at its new level.
 */
export function moveBlocks(state, first, last, { before = null, indent = null } = {}) {
  const range = !state.readOnly && movable(state, first, last);
  if (!range) return null;
  const { doc } = state;
  if (blockOfLine(state, range.first)?.type === 'empty' && range.first === range.last) return null;
  const title = titleLineNumber(state);
  if (before !== null) before = nextText(doc, Math.max(before, title ? title + 1 : firstBodyLine(state)));
  // Nothing goes between the tags of a toggle: before its title is before all of it.
  const into = before !== null && toggleAt(doc, before);
  if (into && before <= into.sum) before = into.open;
  if (before !== null && before > range.first && before <= range.last) return null;
  const head = blockOfLine(state, range.first);
  const level = indent ?? head.indent;
  const same = before === range.first || before === nextText(doc, range.last + 1);
  if (same && level === head.indent) return null;
  if (before === range.first) before = nextText(doc, range.last + 1);
  const above = before === null ? nextText(doc, doc.lines) ?? lastTextLine(doc) : lastTextLine(doc, before - 1);
  if (above && (above < range.first || above > range.last) && unclosedFence(state, above)) return null;
  if (before !== null && unclosedFence(state, range.last)) return null;

  // The last block of the range; a range of empty lines is all one kind.
  const tail = blockOfLine(state, Math.max(range.first, lastTextLine(doc, range.last) ?? range.first));
  const kinds = [blockOfLine(state, range.first), tail ?? blockOfLine(state, range.first)];
  const lines = linesOf(state);
  const touched = new Set();
  let block = take(state, lines, range.first - 1, range.last - 1, touched).map((l) => ({ ...l, src: null }));
  if (head.type === 'item') block = reindent(block, head.indent, level);
  const depth = (k) => (k.type === 'item' ? { ...k, depth: level.length ? 1 : 0, first: null } : { ...k, first: null });
  block[0] = { ...block[0], kind: depth(kinds[0]) };
  block[block.length - 1] = { ...block[block.length - 1], kind: depth(kinds[1]) };
  const at = before === null ? lines.length : lines.findIndex((l) => l.origin === before);
  put(state, lines, at < 0 ? lines.length : at, block);
  block.forEach((l) => touched.add(l));
  const where = lines.indexOf(block[0]);
  return spec(state, lines, touched, 'move.block', where, block.length);
}

function lastTextLine(doc, n = doc.lines) {
  while (n >= 1 && !doc.line(n).text.trim()) n--;
  return n || null;
}

/** One block up or down among its neighbours. */
export function moveStep(state, first, last, dir) {
  const range = !state.readOnly && movable(state, first, last);
  if (!range || range.first !== first) return null;
  const head = blockOfLine(state, range.first);
  if (dir < 0) {
    const prev = sibling(state, head, -1);
    if (!prev || prev.title) return null;
    return moveBlocks(state, range.first, range.last, { before: prev.first });
  }
  let tail = head;
  while (tail.last < range.last) {
    const next = sibling(state, tail, 1);
    if (!next) return null;
    tail = next;
  }
  const next = sibling(state, tail, 1);
  if (!next) return null;
  return moveBlocks(state, range.first, range.last, { before: nextText(state.doc, next.last + 1) });
}

export function duplicateBlocks(state, first, last) {
  const range = !state.readOnly && movable(state, first, last);
  if (!range || lastTextLine(state.doc, range.last) < range.first
    || unclosedFence(state, lastTextLine(state.doc, range.last))) return null;
  const lines = linesOf(state);
  const tail = lastTextLine(state.doc, range.last);
  // The copy gets no ids: one names one block.
  const block = [];
  for (const line of lines.slice(range.first - 1, tail)) {
    const found = !isVerbatim(state, line.origin) && splitId(line.text);
    if (!found) block.push({ ...line, src: null });
    else if (found.text.trim()) block.push({ ...line, text: found.text.trimEnd(), src: null });
    else if (block.length && blank(block[block.length - 1])) block.pop();
  }
  if (!block.length) return null;
  block[0].kind = blockOfLine(state, range.first);
  block[block.length - 1].kind = blockOfLine(state, tail);
  const next = nextText(state.doc, tail + 1);
  put(state, lines, next ? next - 1 : lines.length, block);
  return spec(state, lines, new Set(block), 'input.block.duplicate', lines.indexOf(block[0]), block.length);
}

/**
 * Put Markdown in as blocks of its own after line `last`. Ids the note has already are dropped,
 * unless the text is only `moving` from one place of the note to another.
 */
export function insertBlocks(state, last, text, { moving = false } = {}) {
  if (state.readOnly) return null;
  const have = moving ? new Map() : noteIds(state.doc);
  let added = withoutIds(text.replace(/\r\n?/g, '\n').split('\n'), (id) => have.has(id))
    .join('\n').replace(/^(?:[ \t]*\n)+|\s+$/g, '');
  // A list mark with nothing after it keeps its space.
  if (/(?:^|\n)[ \t]*(?:[-*+]|\d+[.)])(?: \[ \])?$/.test(added)) added += ' ';
  if (!added) return null;
  const block = added.split('\n').map((t) => ({ text: t, src: null, origin: null }));
  const item = (t) => {
    const { type } = blockInfo(t);
    return ['bullet', 'ordered', 'task'].includes(type)
      ? { type: 'item', list: type === 'ordered' ? 'number' : type, depth: 0 }
      : { type: 'paragraph', depth: 0 };
  };
  block[0].kind = item(block[0].text);
  block[block.length - 1].kind = item(block[block.length - 1].text);
  const lines = linesOf(state);
  const next = nextText(state.doc, last + 1);
  put(state, lines, next ? next - 1 : lines.length, block);
  return spec(state, lines, new Set(block), 'input.block.paste', lines.indexOf(block[0]), block.length);
}

/**
 * An empty block under (or above) the block that starts on line `n`; the cursor goes there.
 * A list gets an empty item, so that it stays one list.
 */
export function insertEmpty(state, n, above = false) {
  if (state.readOnly) return null;
  const block = blockOfLine(state, n);
  if (!block) return null;
  if (block.type === 'empty' || (block.type === 'item' && itemInfo(state.doc.line(block.first).text).contentFrom === state.doc.line(block.first).length)) {
    const line = state.doc.line(block.first);
    return { selection: EditorSelection.cursor(line.to), scrollIntoView: true, userEvent: 'select' };
  }
  if (above && block.title) above = false;
  if (!above && unclosedFence(state, block.last)) return null;
  const lines = linesOf(state);
  let text = '';
  if (block.type === 'item') {
    const info = itemInfo(state.doc.line(block.first).text);
    const marker = info.type === 'ordered' ? `${above ? info.number : info.number + 1}${info.delimiter}` : markerOf(info);
    text = `${info.indent}${marker} ${info.type === 'task' ? '[ ] ' : ''}`;
  }
  const added = { text, src: null, origin: null, kind: { type: block.type === 'item' ? 'item' : 'empty', list: block.list, depth: block.depth } };
  const at = above ? block.first - 1 : (nextText(state.doc, block.last + 1) ?? lines.length + 1) - 1;
  if (block.type === 'item') {
    put(state, lines, at, [added]);
  } else {
    // An empty paragraph: a blank line of its own, between the ones that separate.
    const first = firstBodyLine(state) - 1;
    const p = lastText(lines, at - 1, first);
    const next = nextTextIndex(lines, at);
    const start = p < 0 ? first : p + 1;
    const stop = next < 0 ? lines.length : next;
    const gap = lines.slice(start, stop);
    const want = (p >= 0 ? 1 : 0) + 1 + (next >= 0 ? 1 : 0);
    const where = p >= 0 ? 1 : 0;
    if (gap.length >= want) {
      const line = state.doc.line(start + where + 1);
      return { selection: EditorSelection.cursor(line.from), scrollIntoView: true, userEvent: 'select' };
    }
    while (gap.length < want) gap.splice(Math.min(where, gap.length), 0, emptyLine());
    gap[where] = added;
    lines.splice(start, stop - start, ...gap);
  }
  const out = spec(state, lines, new Set([added]), 'input.block.insert', lines.indexOf(added), 1);
  if (out) out.selection = EditorSelection.cursor(startOf(lines, lines.indexOf(added)) + added.text.length);
  return out;
}

// ---------------------------------------------------------------------------
// Turn into
// ---------------------------------------------------------------------------

/** Blocks whose text a click below them goes on with. */
const TEXT_BLOCKS = new Set(['paragraph', 'heading', 'item', 'quote', 'empty']);

/** An empty paragraph at the end of a page that ends with a table, columns or the like. */
export function insertAtEnd(state) {
  const n = state.readOnly ? null : prevText(state, state.doc.lines);
  const block = n && n >= firstBodyLine(state) ? blockOfLine(state, n) : null;
  return !block || TEXT_BLOCKS.has(block.type) ? null : insertEmpty(state, block.first);
}

export const TURN_KINDS = [
  ['text', 'Text'], ['h1', 'Heading 1'], ['h2', 'Heading 2'], ['h3', 'Heading 3'], ['h4', 'Heading 4'],
  ['bullet', 'Bulleted list'], ['number', 'Numbered list'], ['todo', 'To-do list'], ['toggle', 'Toggle'],
  ['quote', 'Quote'], ['callout', 'Callout'], ['code', 'Code'],
];

const currentKind = (block) => (
  block.type === 'paragraph' ? 'text' : block.type === 'heading' ? `h${block.level}`
    : block.type === 'item' ? block.list : block.type === 'details' ? 'toggle' : block.type
);

/** The kinds `block` can be turned into. */
export function turnKinds(block) {
  if (!block || block.title) return [];
  const all = TURN_KINDS.map(([kind]) => kind);
  if (block.type === 'code' || block.type === 'details') return ['text'];
  // What is inside a coloured block is turned; the colour stays.
  if (block.type === 'color') return all;
  if (!['paragraph', 'heading', 'item', 'quote', 'callout', 'empty'].includes(block.type)) return [];
  return all.filter((kind) => kind !== currentKind(block) && !(block.type === 'empty' && kind === 'text'));
}

const trimBlank = (list) => {
  const out = [...list];
  while (out.length && !out[0].trim()) out.shift();
  while (out.length && !out[out.length - 1].trim()) out.pop();
  return out;
};
const dedent = (text, width) => text.slice(Math.min(width, indentOf(text)));

/** The words of a block, without what made it that kind of block, and what is nested in it. */
function contentOf(state, block) {
  const lines = [];
  for (let n = block.first; n <= block.last; n++) lines.push(state.doc.line(n).text);
  const ids = idsOf(state, block)?.ids ?? [];
  lines.splice(0, lines.length, ...withoutIds(lines, (id) => ids.includes(id)));
  const head = lines[0];
  let nested = [];
  let body = lines;
  if (block.type === 'heading') {
    if (/^ {0,3}#/.test(head)) body = [head.replace(/^ {0,3}#{1,6}[ \t]*/, '').replace(/[ \t]+#+[ \t]*$/, '')];
    else body = lines.slice(0, -1).map((t) => t.trim());
  } else if (block.type === 'item') {
    const info = itemInfo(head);
    const column = info.indent.length + markerOf(info).length + 1;
    let split = 1;
    while (split < lines.length && (blockOfLine(state, block.first + split)?.depth ?? 0) <= block.depth) split++;
    body = [head.slice(info.contentFrom), ...lines.slice(1, split).map((t) => dedent(t, column))];
    nested = lines.slice(split).map((t) => dedent(t, column));
  } else if (block.type === 'quote' || block.type === 'callout') {
    body = lines.map((t) => t.replace(/^ {0,3}>[ \t]?/, ''));
    if (block.type === 'callout') {
      const title = body[0].replace(/^\s*\[![A-Za-z0-9-]+\][-+]?[ \t]*/, '');
      body = title ? [title, ...body.slice(1)] : body.slice(1);
    }
  } else if (block.type === 'code') {
    const fence = /^(\s*)(`{3,}|~{3,})/.exec(head);
    if (fence) {
      const closed = lines.length > 1 && /^\s*(`{3,}|~{3,})\s*$/.test(lines[lines.length - 1]);
      body = lines.slice(1, closed ? -1 : undefined).map((t) => dedent(t, fence[1].length));
    } else body = lines.map((t) => dedent(t, 4));
  } else if (block.type === 'details') {
    const all = lines.join('\n');
    const summary = /<summary[^>]*>([\s\S]*?)<\/summary>/i.exec(all);
    const rest = summary ? all.slice(summary.index + summary[0].length) : all.replace(/^[\s\S]*?<details[^>]*>/i, '');
    const inner = trimBlank(rest.replace(/<\/details>\s*$/i, '').split('\n'));
    const words = summary ? summary[1].trim().replace(/^<h([1-6])>(.*)<\/h\1>$/, '$2') : '';
    body = [words, ...(inner.length ? ['', ...inner] : [])];
  } else if (block.type === 'paragraph') {
    body = lines.map((t) => t.replace(/^[ \t]+/, ''));
  } else if (block.type === 'empty') body = [''];
  return { body: body.length ? body : [''], nested: trimBlank(nested) };
}

const isList = (kind) => kind === 'bullet' || kind === 'number' || kind === 'todo';
const LIST_MARK = { bullet: '- ', number: '1. ', todo: '- [ ] ' };

function written(body, kind) {
  const [head, ...rest] = body;
  const quoted = (list) => list.map((t) => (t.trim() || list.length === 1 ? `> ${t}` : '>'));
  if (/^h\d$/.test(kind)) {
    let end = body.findIndex((t) => !t.trim());
    if (end < 0) end = body.length;
    const title = body.slice(0, end).map((t) => t.trim()).join(' ');
    return [`${'#'.repeat(Number(kind[1]))} ${title}`, ...body.slice(end)];
  }
  if (isList(kind)) {
    const column = ' '.repeat(kind === 'number' ? 3 : 2);
    return [LIST_MARK[kind] + head, ...rest.map((t) => (t.trim() ? column + t : ''))];
  }
  if (kind === 'quote') return quoted(body);
  if (kind === 'callout') return ['> [!NOTE]', ...quoted(body)];
  if (kind === 'code') {
    const longest = Math.max(2, ...body.map((t) => /^\s*(`*)/.exec(t)[1].length));
    const fence = '`'.repeat(longest + 1);
    return [fence, ...body, fence];
  }
  if (kind === 'toggle') {
    const inner = trimBlank(rest);
    return ['<details>', `<summary>${head}</summary>`, '', ...inner, ...(inner.length ? [''] : []), '</details>'];
  }
  return body;
}

/** The id of a block: on its own line under it, else at the end of its own text. */
export const idOf = (state, block) => idsOf(state, block)?.id ?? null;

/** `splitId` of the line that names the block, or null. */
export function idsOf(state, block) {
  const { doc } = state;
  if (block.mark) return splitId(doc.line(block.mark).text);
  let at = block.type === 'heading' ? block.first : block.last;
  if (block.type === 'item') {
    at = block.first;
    while (at < block.last && (blockOfLine(state, at + 1)?.depth ?? 0) <= block.depth && doc.line(at + 1).text.trim()) at++;
  }
  return isVerbatim(state, at) ? null : splitId(doc.line(at).text);
}

/** The new lines of one block, its id in the form of the new kind. */
function turned(state, block, kind) {
  const id = idOf(state, block);
  const out = turnedText(state, block, kind);
  if (!id || block.type === 'color' || (block.type === 'item' && isList(kind))) return out;
  if (['quote', 'callout', 'code', 'toggle'].includes(kind)) return [...out, '', `^${id}`];
  // Under the heading's line, or at the end of the text, before what is nested in an item.
  let at = /^h\d$/.test(kind) ? 0 : out.length - 1;
  if (isList(kind)) {
    const gap = out.findIndex((t) => !t.trim());
    if (gap > 0) at = gap - 1;
  }
  while (at > 0 && !out[at].trim()) at--;
  out[at] = `${out[at].replace(/[ \t]+$/, '')} ${idsOf(state, block).whole}`;
  return out;
}

function turnedText(state, block, kind) {
  const lines = [];
  for (let n = block.first; n <= block.last; n++) lines.push(state.doc.line(n).text);
  if (block.type === 'color') return turnedInside(state, block, kind, lines);
  if (block.type === 'item' && isList(kind)) {
    // Another list marker: only the marker changes, and what is inside follows it.
    const info = itemInfo(lines[0]);
    const marker = kind === 'number' ? '1.' : /^[-*+]$/.test(markerOf(info)) ? markerOf(info) : '-';
    const delta = marker.length - markerOf(info).length;
    const head = `${info.indent}${marker} ${kind === 'todo' ? '[ ] ' : ''}${lines[0].slice(info.contentFrom)}`;
    const rest = lines.slice(1).map((t) => (!t.trim() || !delta ? t : delta > 0 ? ' '.repeat(delta) + t : dedent(t, -delta)));
    return [head, ...rest];
  }
  const { body, nested } = contentOf(state, block);
  const indent = block.type === 'item' ? block.indent : '';
  const out = written(body, kind);
  if (nested.length) out.push('', ...nested);
  return out.map((t) => (t.trim() ? indent + t : ''));
}

/** A coloured block with what is in it turned into `kind`; unchanged when that can't be. */
function turnedInside(state, block, kind, lines) {
  const w = colorWrappers(state.doc).find((x) => x.open === block.first);
  if (!w) return lines;
  const inner = lines.slice(w.first - w.open, w.last - w.open + 1);
  // A line above keeps the first heading from counting as a title.
  const alone = EditorState.create({ doc: `x\n\n${inner.join('\n')}`, extensions: [markdown({ extensions: [GFM] })] });
  const spec = turnInto(alone, 3, alone.doc.lines, kind);
  if (!spec) return lines;
  const next = alone.update({ changes: spec.changes }).state.doc.toString().split('\n').slice(2);
  return [...lines.slice(0, w.first - w.open), ...next, ...lines.slice(w.last - w.open + 1)];
}

export function turnInto(state, first, last, kind) {
  const range = !state.readOnly && movable(state, first, last);
  if (!range) return null;
  const blocks = [];
  for (let n = range.first; n <= range.last; n++) {
    const block = blockOfLine(state, n);
    if (!block || block.first !== n || !turnKinds(block).includes(kind)) continue;
    if (block.type === 'empty' && range.first !== range.last) continue;
    // A block nested in one that is itself rewritten is left to it.
    const outer = blocks[blocks.length - 1];
    if (outer && block.first <= outer.last) continue;
    blocks.push(block);
  }
  if (!blocks.length) return null;
  const lines = linesOf(state);
  const touched = new Set();
  let grown = 0;
  let previous = null;
  let where = null;
  let end = 0;
  for (const block of blocks) {
    const text = turned(state, block, kind);
    let at = block.first - 1 + grown;
    const newKind = { type: isList(kind) ? 'item' : /^h\d$/.test(kind) ? 'heading' : 'paragraph', list: kind, depth: block.depth };
    const added = text.map((t) => ({ text: t, src: null, origin: null, kind: newKind }));
    const count = block.last - block.first + 1;
    lines.splice(at, count, ...added);
    grown += added.length - count;
    added.forEach((l) => touched.add(l));
    const first0 = firstBodyLine(state) - 1;
    // Several blocks made into list items make one list.
    if (isList(kind) && previous) {
      const p = lastText(lines, at - 1, first0);
      if (lines[p] === previous && at - p > 1) {
        lines.splice(p + 1, at - p - 1);
        grown -= at - p - 1;
        at = p + 1;
      }
    }
    // Blank lines where Markdown would otherwise join the neighbours.
    const p = at - 1;
    if (p >= first0 && !blank(lines[p]) && !mayTouch(kindOf(state, lines[p]), newKind)) {
      lines.splice(at, 0, emptyLine());
      grown++;
      at++;
    }
    const after = at + added.length;
    if (after < lines.length && !blank(lines[after]) && !mayTouch(newKind, kindOf(state, lines[after]))) {
      lines.splice(after, 0, emptyLine());
      grown++;
    }
    previous = added[added.length - 1];
    where ??= added[0];
    end = added[added.length - 1];
  }
  const at = lines.indexOf(where);
  const out = spec(state, lines, touched, 'input.block.turn', at, lines.indexOf(end) - at + 1);
  if (out && kind === 'code') out.selection = EditorSelection.cursor(startOf(lines, at + 1));
  return out;
}

/**
 * Where blocks dragged to the gap before line `before` (null: the end) may go: `level` is how
 * deep in a list, as near to the one asked for as that place allows. Only list items nest.
 */
export function dropPlace(state, range, before, level = 0) {
  const { doc } = state;
  const head = blockOfLine(state, range.first);
  if (!head) return null;
  if (before !== null && before >= range.first && before <= range.last) before = nextText(doc, range.last + 1);
  if (head.type !== 'item') {
    // Anything else goes between the outermost blocks, not into a list's items.
    for (;;) {
      const block = before !== null && blockOfLine(state, before);
      if (!block || !block.depth) break;
      before = nextText(doc, block.last + 1);
    }
    return { before, indent: head.indent, level: 0 };
  }
  let n = prevText(state, (before ?? doc.lines + 1) - 1);
  if (n !== null && n >= range.first && n <= range.last) n = prevText(state, range.first - 1);
  const above = n !== null ? blockOfLine(state, n) : null;
  const below = before !== null ? blockOfLine(state, before) : null;
  const min = below?.type === 'item' ? below.depth : 0;
  const max = above?.type === 'item' ? above.depth + 1 : 0;
  level = Math.max(min, Math.min(max, level));
  let indent = '';
  if (above?.type === 'item') {
    let item = above;
    while (item.depth > level) item = blockOfLine(state, item.parent);
    indent = item.indent;
    if (level > above.depth) indent += ' '.repeat(markerOf(itemInfo(doc.line(above.first).text)).length + 1);
  }
  return { before, indent, level };
}
