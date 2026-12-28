/**
 * The keys of toggles edited in place, and what keeps their text readable. Like the other page
 * commands these are plain functions of an `EditorState` returning a transaction spec or null.
 */

import { EditorSelection } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { blockInfo } from './page-mode.js';
import { blockOfLine, nextText, prevText, sibling } from './blocks.js';
import { blockEdit, moveBlocks, turnInto } from './block-commands.js';
import {
  boxOf, closedToggle, flip, isFolded, isOpen, isSourced, setToggle, toggleAt, toggleOfSummary, toggleOpening, toggles,
} from './toggles.js';

const edit = (changes, anchor, extra = []) => ({
  changes,
  selection: EditorSelection.cursor(anchor),
  scrollIntoView: true,
  userEvent: 'input',
  annotations: [isolateHistory.of('full'), blockEdit.of(true), ...extra],
});
const goTo = (pos) => ({ selection: EditorSelection.cursor(pos), scrollIntoView: true, userEvent: 'select' });
const STAY = {};

/** The last place in a toggle that can be seen: the end of its content, else of its title. */
export function visibleEnd(state, t) {
  if (!isOpen(state, t) || t.first > t.last) return t.titleTo;
  const inner = toggleAt(state.doc, t.last);
  if (inner && inner !== t && inner.close === t.last) return visibleEnd(state, inner);
  return state.doc.line(t.last).to;
}

/**
 * A first block in the content of `t` holding `text`, with `also` done in the same step; the
 * cursor goes to its start.
 */
export function insertChild(state, t, text = '', also = []) {
  const { doc } = state;
  const sum = doc.line(t.sum);
  let at;
  let change;
  let offset;
  if (t.first > t.last) {
    change = { from: sum.to, to: doc.line(t.close).from, insert: `\n\n${text}\n\n` };
    at = sum.to;
    offset = 2;
  } else {
    const first = doc.line(t.first);
    const tight = t.first === t.sum + 1 ? '\n' : '';
    change = { from: first.from, insert: `${tight}${text}\n\n` };
    at = first.from;
    offset = tight.length;
  }
  const set = state.changes([...also, change]);
  return {
    ...edit(set, set.mapPos(at, -1) + offset),
    effects: setToggle.of({ pos: set.mapPos(t.from, -1), open: true }),
  };
}

/** Enter in a title. Open: the text after the cursor starts the content. Closed: a toggle after. */
export function toggleEnter(state) {
  const sel = state.selection.main;
  if (state.readOnly || !sel.empty || isSourced(state, sel.head, sel.head)) return null;
  const { doc } = state;
  const t = toggleOfSummary(doc, doc.lineAt(sel.head).number);
  if (!t) return null;
  const pos = Math.max(t.titleFrom, Math.min(t.titleTo, sel.head));
  // At the start of a title with words: an empty block above the toggle.
  if (pos === t.titleFrom && t.titleTo > t.titleFrom) {
    return edit({ from: t.from, insert: '\n\n' }, pos + 2);
  }
  const rest = doc.sliceString(pos, t.titleTo);
  const cut = rest ? [{ from: pos, to: t.titleTo }] : [];
  if (isOpen(state, t)) return insertChild(state, t, rest, cut);
  const close = doc.line(t.close);
  const [head, tail] = t.level ? [`<details><summary><h${t.level}>`, `</h${t.level}></summary>`] : ['<details>\n<summary>', '</summary>'];
  const after = t.close < doc.lines && doc.line(t.close + 1).text.trim() ? '\n' : '';
  const set = state.changes([...cut, { from: close.to, insert: `\n\n${head}${rest}${tail}\n\n</details>${after}` }]);
  return edit(set, set.mapPos(close.to, -1) + 2 + head.length, [closedToggle.of(true)]);
}

/** Backspace at the start of a title, of the content, or of what follows a toggle. */
export function toggleBackspace(state) {
  const sel = state.selection.main;
  if (state.readOnly || !sel.empty || isSourced(state, sel.head, sel.head)) return null;
  const { doc } = state;
  const line = doc.lineAt(sel.head);
  const n = line.number;
  const t = toggleOfSummary(doc, n);
  if (t) {
    if (sel.head > t.titleFrom) return null;
    return turnInto(state, t.open, t.close, 'text') ?? STAY;
  }
  if (sel.head !== line.from || blockInfo(line.text).contentFrom) return null;
  const box = boxOf(doc, n);
  if (box && n === box.first) {
    if (line.text.trim()) return goTo(box.titleTo);
    // An empty first block goes; the toggle stays.
    if (box.first === box.last) {
      return edit({ from: doc.line(box.sum).to, to: doc.line(box.close).from, insert: '\n\n' }, box.titleTo);
    }
    const next = nextText(doc, n + 1);
    return edit({ from: line.from, to: doc.line(next).from }, box.titleTo);
  }
  const above = prevText(state, n - 1);
  const before = above && toggleAt(doc, above);
  if (!before || before.close !== above || before.open >= n) return null;
  let outer = before;
  while (outer.parent && outer.parent.close === above) outer = outer.parent;
  const end = visibleEnd(state, outer);
  // Text is never joined onto the toggle's closing tag.
  return line.text.trim() || n === doc.lines ? goTo(end) : edit({ from: line.from - 1, to: line.to }, end);
}

/** Delete at the end of a title or of the content leaves the tags alone. */
export function toggleDelete(state) {
  const sel = state.selection.main;
  if (state.readOnly || !sel.empty || isSourced(state, sel.head, sel.head)) return null;
  const { doc } = state;
  const line = doc.lineAt(sel.head);
  const n = line.number;
  const t = toggleOfSummary(doc, n);
  if (t) return sel.head >= t.titleTo ? STAY : null;
  if (sel.head !== line.to) return null;
  const box = boxOf(doc, n);
  if (box && n === box.last) return STAY;
  const below = nextText(doc, n + 1);
  const next = below && toggleOpening(doc, below);
  return next && line.text.trim() ? goTo(next.titleFrom) : null;
}

/** Tab: into the toggle before the block. Shift+Tab: out of the toggle it is in. */
export function toggleTab(state, dir) {
  if (state.readOnly || !state.selection.main.empty) return null;
  const { doc } = state;
  const head = state.selection.main.head;
  const block = blockOfLine(state, doc.lineAt(head).number);
  if (!block || block.title) return null;
  let t;
  let before;
  if (dir > 0) {
    const prev = sibling(state, block, -1);
    t = prev?.type === 'details' && toggleOpening(doc, prev.first);
    if (!t) return null;
    before = t.close;
  } else {
    if (block.box === null) return null;
    t = toggleOpening(doc, block.box);
    before = nextText(doc, t.close + 1);
  }
  const spec = moveBlocks(state, block.first, block.last, { before });
  if (!spec) return STAY;
  const set = state.changes(spec.changes);
  const offset = head - doc.line(block.first).from;
  spec.changes = set;
  spec.selection = EditorSelection.cursor(Math.min(set.newLength, spec.blocks.from + offset));
  if (dir > 0) spec.effects = setToggle.of({ pos: set.mapPos(t.from, -1), open: true });
  return spec;
}

/** Ctrl+Enter: open or close the toggle whose title, or content, the cursor is in. */
export function toggleFlip(state) {
  const { doc } = state;
  const line = doc.lineAt(state.selection.main.head);
  const t = toggleOfSummary(doc, line.number) ?? boxOf(doc, line.number);
  if (!t || blockInfo(line.text).type === 'task') return null;
  return flip(state, t);
}

/** Left at the start of a title, Right at its end: to the text before, or after. */
export function titleStep(state, dir) {
  const { doc } = state;
  const head = state.selection.main.head;
  const t = toggleOfSummary(doc, doc.lineAt(head).number);
  if (!t || isSourced(state, head, head) || head !== (dir < 0 ? t.titleFrom : t.titleTo)) return null;
  if (dir < 0) return t.from > 0 ? goTo(t.from - 1) : STAY;
  if (isOpen(state, t) && t.first <= t.last) return goTo(doc.line(t.first).from);
  return t.close < doc.lines ? goTo(doc.line(t.close).to + 1) : STAY;
}

/** Where the cursor may be instead of `pos`, coming from `before`; `pos` when it is fine. */
export function outsideTags(state, pos, before, walking) {
  const { doc } = state;
  const n = doc.lineAt(pos).number;
  const t = toggleAt(doc, n);
  if (!t) return pos;
  const up = pos < before;
  const after = () => (t.close < doc.lines ? doc.line(t.close).to + 1 : t.titleTo);
  // Home, End and clicks stop at the ends of the title; Left and Right go on (`titleStep`).
  if (n === t.sum) return Math.max(t.titleFrom, Math.min(t.titleTo, pos));
  // An arrow key passes a closed toggle by; find and jumps go in, and it opens.
  if (walking && isFolded(state, n)) return up ? t.titleTo : after();
  if (n >= t.first && n <= t.last) return pos;
  if (n < t.sum) return up && walking && t.from > 0 ? t.from - 1 : t.titleFrom;
  if (n < t.first) return up || t.first > t.last ? (up ? t.titleTo : after()) : doc.line(t.first).from;
  return up ? visibleEnd(state, t) : after();
}

/**
 * After an edit by hand: the cursor is never left on a line that a toggle hides. Returns the
 * changes (and where the cursor goes) that give its line a blank one of its own beside the tag.
 */
export function keepLineShown(doc, pos) {
  const n = doc.lineAt(pos).number;
  const t = toggleAt(doc, n);
  if (!t || n <= t.sum || n >= t.close || (n >= t.first && n <= t.last) || doc.line(n).text) return null;
  const line = doc.line(n);
  const changes = [];
  let at = pos;
  if (n === t.sum + 1 || doc.line(n - 1).text.trim()) {
    changes.push({ from: line.from, insert: '\n' });
    at++;
  }
  if (n === t.close - 1) changes.push({ from: line.to, insert: '\n' });
  return changes.length ? { changes, anchor: at } : null;
}

/** Whether a note has toggles that are edited in place. */
export const hasToggles = (doc) => toggles(doc).length > 0;
