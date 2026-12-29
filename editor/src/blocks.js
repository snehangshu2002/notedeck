/**
 * The blocks of a page: which lines make one, and which lines only separate two.
 *
 * A block is a range of whole lines: a heading, a paragraph, one list item with what is nested
 * in it, a quote, a callout, code, `$$` maths, a table, `<details>`, HTML, a divider, a picture,
 * or an empty paragraph. The syntax tree finds most of them; maths, `<details>` and tables are
 * found by the same rules `live-preview.js` draws them with. Front matter is never a block.
 */

import { StateEffect, StateField } from '@codemirror/state';
import { ensureSyntaxTree, syntaxTree } from '@codemirror/language';
import { frontMatter, isGapLine, itemInfo, pageModeFacet, isPictureLine, titleLineNumber } from './page-mode.js';
import { colorWrappers } from './formats.js';
import { containerAtLine } from './containers.js';
import { isLoneId } from './blockids.js';
import { bookmarkAt, buttonAt } from './cards.js';
import { fragmentFacet } from './fragment.js';
import { pageTableEnd } from './tables.js';
import { boxOf, isFolded, toggleAt, toggleOpening, toggles } from './toggles.js';

const FENCE_RE = /^\s*(`{3,}|~{3,})/;
const TABLE_SEP_RE = /^\s*\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)+\|?\s*$/;
const CALLOUT_RE = /^ {0,3}>\s*\[![A-Za-z0-9-]+\]/;

// ---------------------------------------------------------------------------
// Rules shared with the live preview
// ---------------------------------------------------------------------------

/** The last line of the `$$` maths that starts on line `n`, or null. */
export function mathEnd(doc, n) {
  const text = doc.line(n).text.trim();
  if (!text.startsWith('$$')) return null;
  if (text.length > 4 && text.endsWith('$$')) return n;
  if (text !== '$$') return null;
  for (let m = n + 1; m <= doc.lines; m++) {
    if (doc.line(m).text.trim() === '$$') return m;
  }
  return null;
}

/** The last line of the `<details>` that starts on line `n`, or null. `nested` counts inner ones. */
export function detailsEnd(doc, n, nested = false) {
  if (!/^\s*<details[\s>]/i.test(doc.line(n).text)) return null;
  let depth = 0;
  for (let m = n; m <= doc.lines && m - n <= 200; m++) {
    const text = doc.line(m).text;
    const closes = text.match(/<\/details>/gi)?.length ?? 0;
    if (!nested && closes) return m;
    depth += (text.match(/<details[\s>]/gi)?.length ?? 0) - closes;
    if (nested && depth <= 0) return m;
  }
  return null;
}

/** The last line of the table whose header is line `n`, or null. */
export function tableEnd(doc, n) {
  if (n >= doc.lines || !doc.line(n).text.includes('|') || !TABLE_SEP_RE.test(doc.line(n + 1).text)) return null;
  let end = n + 1;
  while (end < doc.lines) {
    const text = doc.line(end + 1).text;
    if (!text.trim() || !text.includes('|')) break;
    end++;
  }
  return end;
}

const regionCache = new WeakMap();

/** The maths, toggles and tables outside code, in order. */
function regions(state) {
  const { doc } = state;
  let found = regionCache.get(doc);
  if (found) return found;
  found = [];
  const fm = frontMatter(state);
  let fence = null;
  const colored = new Map(colorWrappers(doc).map((w) => [w.open, w.close]));
  for (let n = fm ? fm.last + 1 : 1; n <= doc.lines; n++) {
    const text = doc.line(n).text;
    const mark = FENCE_RE.exec(text);
    const button = !fence && mark && buttonAt(doc, n);
    if (button) {
      found.push({ type: 'button', first: n, last: button.last });
      n = button.last;
      continue;
    }
    if (fence) {
      if (mark && mark[1][0] === fence[0] && mark[1].length >= fence.length
        && /^\s*(`{3,}|~{3,})\s*$/.test(text)) fence = null;
      continue;
    }
    if (mark) {
      fence = mark[1];
      continue;
    }
    // A coloured block is one block, whatever it holds.
    let type = 'color';
    let end = colored.get(n) ?? null;
    if (end === null && (bookmarkAt(doc, n) || buttonAt(doc, n))) {
      const card = bookmarkAt(doc, n) ?? buttonAt(doc, n);
      found.push({ type: card.button ? 'button' : 'bookmark', first: n, last: card.last });
      n = card.last;
      continue;
    }
    if (end === null) {
      type = 'math';
      end = mathEnd(doc, n);
    }
    if (end === null) {
      // A toggle edited in place holds blocks of its own.
      if (toggleOpening(doc, n)) continue;
      type = 'details';
      end = detailsEnd(doc, n, true);
    }
    if (end === null) {
      type = 'table';
      end = pageTableEnd(doc, n);
    }
    if (end !== null) {
      found.push({ type, first: n, last: end });
      n = end;
    }
  }
  regionCache.set(doc, found);
  return found;
}

function regionAt(state, n) {
  const list = regions(state);
  let lo = 0;
  let hi = list.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (list[mid].last < n) lo = mid + 1;
    else if (list[mid].first > n) hi = mid - 1;
    else return list[mid];
  }
  return null;
}

/** A line of code or maths, whose text only looks like Markdown. */
export function isVerbatim(state, n) {
  if (regionAt(state, n)?.type === 'math') return true;
  const line = state.doc.line(n);
  for (let node = treeFor(state, line.to).resolveInner(line.to, -1); node; node = node.parent) {
    if (node.name === 'FencedCode' || node.name === 'CodeBlock') return true;
  }
  return false;
}

// ---------------------------------------------------------------------------
// Finding a block
// ---------------------------------------------------------------------------

function treeFor(state, pos) {
  const upTo = Math.min(state.doc.length, pos + 20000);
  return ensureSyntaxTree(state, upTo, 200) ?? syntaxTree(state);
}

export const firstBodyLine = (state) => {
  const fm = frontMatter(state);
  return fm ? fm.last + 1 : 1;
};

const isBlankLine = (doc, n) => !doc.line(n).text.trim();

export function nextText(doc, n) {
  while (n <= doc.lines && isBlankLine(doc, n)) n++;
  return n <= doc.lines ? n : null;
}

export function prevText(state, n) {
  const { doc } = state;
  const first = firstBodyLine(state);
  while (n >= first && isBlankLine(doc, n)) n--;
  return n >= first ? n : null;
}

/** The block a line with text on it belongs to. */
function textBlock(state, n) {
  const { doc } = state;
  const line = doc.line(n);
  const at = line.from + /^\s*/.exec(line.text)[0].length;
  let tree = treeFor(state, line.to);
  const find = () => {
    let quote = null;
    let top = null;
    const items = [];
    for (let node = tree.resolveInner(at, 1); node.parent; node = node.parent) {
      if (node.name === 'Blockquote') quote = node;
      if (node.name === 'ListItem') items.push(node);
      top = node;
    }
    return { quote, top, items };
  };
  let { quote, top, items } = find();
  if (top && tree.length < doc.length && top.to >= tree.length - 1) {
    tree = ensureSyntaxTree(state, doc.length, 1000) ?? tree;
    ({ quote, top, items } = find());
  }
  const box = boxOf(doc, n);
  let node = quote ?? items[0] ?? top;
  // HTML that runs on from the toggle's tags is not one block with them: the content is.
  const tight = box && node && (node.from < doc.line(box.first).from || node.to > doc.line(box.last).to)
    && /HTMLBlock|CommentBlock/.test(node.name);
  if (tight) node = null;
  let first = node ? doc.lineAt(node.from).number : n;
  let last = node ? doc.lineAt(Math.max(node.from, node.to)).number : n;
  if (tight) {
    const inner = (m) => m >= box.first && m <= box.last && !isBlankLine(doc, m) && toggleAt(doc, m) === box;
    while (inner(first - 1)) first--;
    while (inner(last + 1)) last++;
  }
  while (last > first && isBlankLine(doc, last)) last--;
  let type = !node ? 'paragraph'
    : node.name === 'ListItem' ? 'item'
      : node.name === 'Blockquote' ? 'quote'
        : /Heading/.test(node.name) ? 'heading'
          : node.name === 'FencedCode' || node.name === 'CodeBlock' ? 'code'
            : node.name === 'Table' ? 'table'
              : node.name === 'HTMLBlock' || node.name === 'CommentBlock' ? 'html'
                : node.name === 'HorizontalRule' ? 'divider' : 'paragraph';
  const level = type === 'heading' ? Number(/\d/.exec(node.name)?.[0] ?? 1) : 0;

  if (box) {
    first = Math.max(first, box.first);
    last = Math.min(last, box.last);
  }
  // The toggles inside the same place end the text before and after them.
  for (const t of toggles(doc)) {
    if ((t.parent ?? null) !== box) continue;
    if (t.close < n && t.close >= first) first = t.close + 1;
    if (t.open > n && t.open <= last) last = t.open - 1;
  }

  const region = regionAt(state, n);
  if (region && !quote) {
    if (type === 'item' && first < region.first) {
      last = Math.max(last, region.last);
    } else {
      ({ type, first, last } = region);
    }
  } else if (!quote) {
    // Text the tree joins to maths or a toggle next to it is still a block of its own.
    for (const r of regions(state)) {
      if (r.last < n && r.last >= first && type !== 'item') first = r.last + 1;
      if (r.first > n && r.first <= last && type !== 'item') last = r.first - 1;
      if (r.first > n) break;
    }
    while (first < n && isBlankLine(doc, first)) first++;
    while (last > n && isBlankLine(doc, last)) last--;
  }

  const head = doc.line(first).text;
  if (type === 'quote' && CALLOUT_RE.test(head)) type = 'callout';
  if (type === 'paragraph' && first === last && isPictureLine(state, first)) type = 'picture';
  const block = {
    type, first, last, level, depth: 0, parent: null, indent: '', list: null,
    from: doc.line(first).from, to: doc.line(last).to, box: box?.open ?? null,
  };
  if (type === 'item') {
    const info = itemInfo(head);
    block.list = info.type === 'ordered' ? 'number' : info.type === 'task' ? 'todo' : 'bullet';
    block.indent = info.indent;
    block.depth = items.length - 1;
    block.parent = items[1] ? doc.lineAt(items[1].from).number : null;
  }
  return block;
}

/** A toggle that is edited in place, as one block. */
function toggleBlock(doc, t) {
  return {
    type: 'details', first: t.open, last: t.close, level: 0, depth: 0, parent: null, indent: '', list: null,
    from: t.from, to: doc.line(t.close).to, box: boxOf(doc, t.open)?.open ?? null,
  };
}

/**
 * The block at `pos`, or null on a line that only separates blocks and in the front matter. A
 * line of its own with the block's id (`^id`) is part of it: `mark` is its number.
 */
export function blockAt(state, pos) {
  const { doc } = state;
  const n = doc.lineAt(pos).number;
  if (n < firstBodyLine(state)) return null;
  const own = nextText(doc, n);
  if (own && isLoneId(doc, own)) {
    const above = prevText(state, own - 1);
    if (above) return blockAt(state, doc.line(above).from);
  }
  const block = blockWithout(state, n);
  const next = block && block.type !== 'empty' && nextText(doc, block.last + 1);
  if (next && isLoneId(doc, next) && (boxOf(doc, next)?.open ?? null) === block.box) {
    let mark = next;
    // More than one: they all name this block.
    for (let more = nextText(doc, mark + 1); more && isLoneId(doc, more); more = nextText(doc, mark + 1)) mark = more;
    return { ...block, mark: next, last: mark, to: doc.line(mark).to };
  }
  return block;
}

function blockWithout(state, n) {
  const { doc } = state;
  // Columns and tabs are one block; what is in them belongs to the editors of their panes.
  const whole = state.facet(pageModeFacet) && !state.facet(fragmentFacet) && containerAtLine(doc, n);
  if (whole) {
    return {
      type: whole.type, first: whole.open, last: whole.close, level: 0, depth: 0, parent: null, indent: '', list: null,
      from: whole.from, to: whole.to, box: boxOf(doc, whole.open)?.open ?? null, title: false,
    };
  }
  const toggle = toggleAt(doc, n);
  const box = boxOf(doc, n);
  // A toggle's title and tags stand for all of it, unless a colour around it does.
  const colored = () => colorWrappers(doc).some((w) => w.open <= n && w.close >= n && (!toggle || w.open < toggle.open));
  let block;
  if (toggle && toggle !== box && !colored()) {
    // The blank lines beside the tags are no block.
    if (n !== toggle.sum && isBlankLine(doc, n)) return null;
    block = toggleBlock(doc, toggle);
  } else if (isBlankLine(doc, n)) {
    const prev = prevText(state, n);
    const around = prev && (!box || prev >= box.first) && textBlock(state, prev);
    if (around && around.last >= n) block = around;
    else if (isGapLine(state, n)) return null;
    else {
      const line = doc.line(n);
      block = { type: 'empty', first: n, last: n, level: 0, depth: 0, parent: null, indent: '', list: null, from: line.from, to: line.to, box: box?.open ?? null };
    }
  } else {
    block = textBlock(state, n);
  }
  block.title = block.first === titleLineNumber(state);
  return block;
}

export const blockOfLine = (state, n) => blockAt(state, state.doc.line(n).from);

/** The first block that starts after line `n`, or null. What a closed toggle holds is passed by. */
export function blockAfterLine(state, n) {
  for (let m = n + 1; m <= state.doc.lines; m++) {
    const block = blockOfLine(state, m);
    if (block && block.first === m && !isFolded(state, m)) return block;
  }
  return null;
}

/** The last block that starts before line `n`, or null. */
export function blockBeforeLine(state, n) {
  for (let m = n - 1; m >= firstBodyLine(state); m--) {
    const block = blockOfLine(state, m);
    if (block && block.first === m && !isFolded(state, m)) return block;
  }
  return null;
}

/** The block before or after `block` in the same list and toggle, or among the outermost blocks. */
export function sibling(state, block, dir) {
  const { doc } = state;
  const same = (other) => other.depth === block.depth && other.parent === block.parent && other.box === block.box;
  if (dir > 0) {
    const n = nextText(doc, block.last + 1);
    const next = n && blockOfLine(state, n);
    return next && next.first > block.last && same(next) ? next : null;
  }
  const n = prevText(state, block.first - 1);
  let prev = n && blockOfLine(state, n);
  while (prev && prev.depth > block.depth) prev = blockOfLine(state, prev.parent);
  while (prev && prev.box !== block.box && prev.box !== null) prev = blockOfLine(state, prev.box);
  return prev && prev.last < block.first && same(prev) ? prev : null;
}

/** How many toggles hold the block. */
const boxLevel = (state, block) => {
  let level = 0;
  for (let at = block.box; at !== null; at = blockOfLine(state, at)?.box ?? null) level++;
  return level;
};

/** Lines `first`..`last` widened until no block is cut in two, nor a toggle entered half way. */
export function wholeBlocks(state, first, last) {
  let head = blockOfLine(state, first);
  let tail = blockOfLine(state, last);
  while (head && tail && head.box !== tail.box) {
    if (boxLevel(state, head) >= boxLevel(state, tail)) head = blockOfLine(state, head.box);
    else tail = blockOfLine(state, tail.box);
  }
  if (head) {
    first = head.first;
    last = Math.max(last, head.last);
  }
  if (tail) last = Math.max(last, tail.last);
  for (let n = first; n <= last; n++) {
    const block = blockOfLine(state, n);
    if (block && block.first >= first) last = Math.max(last, block.last);
  }
  return { first, last };
}

// ---------------------------------------------------------------------------
// Block selection
// ---------------------------------------------------------------------------

/** `{anchor, head}`: the starts of the first and last block picked, or null. */
export const setBlockSelection = StateEffect.define();

export const blockSelection = StateField.define({
  create: () => null,
  update(value, tr) {
    for (const e of tr.effects) {
      if (e.is(setBlockSelection)) return e.value;
    }
    if (!value) return value;
    // The cursor was put somewhere: that is the end of picking blocks.
    if (tr.selection) return null;
    if (!tr.docChanged) return value;
    return { anchor: tr.changes.mapPos(value.anchor, 1), head: tr.changes.mapPos(value.head, 1) };
  },
});

/** The lines of the picked blocks, or null. */
export function selectedLines(state) {
  const sel = state.field(blockSelection, false);
  if (!sel) return null;
  const a = state.doc.lineAt(Math.min(sel.anchor, state.doc.length)).number;
  const b = state.doc.lineAt(Math.min(sel.head, state.doc.length)).number;
  const range = wholeBlocks(state, Math.min(a, b), Math.max(a, b));
  const other = blockOfLine(state, Math.max(a, b));
  if (other) range.last = Math.max(range.last, other.last);
  return range;
}
