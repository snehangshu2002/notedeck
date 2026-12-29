/**
 * Where a dragged block goes on a page with columns and tabs. One function answers for the
 * pointer of a drag from any editor of the page (the note's or a pane's), so there is one drop
 * line and every drop is one step of the note:
 *
 * - between blocks, in the note or in a pane;
 * - just inside the left or right edge of a block's text: beside it, which makes columns;
 * - just inside the left or right edge of a column: a new column there.
 *
 * The handles are left of the text, so a drag straight up or down never meets a side.
 */

import { isolateHistory } from '@codemirror/commands';
import { MAX_COLUMNS, addPane, containerAtLine, intoNote, removePane, wrapInColumns } from './containers.js';
import { blockInfo } from './page-mode.js';
import { blockOfLine, firstBodyLine, nextText, prevText } from './blocks.js';
import { blockEdit, deleteBlocks, dispatchBlock, insertBlocks, moveBlocks } from './block-commands.js';
import { place, slotAt } from './panes.js';

/** How far inside an edge of the text the pointer means "beside". */
const SIDE = 32;
/** The room left of a pane where its handles are. */
const HANDLES = 40;

/** The text of the blocks on lines `first`..`last`, a list item moved to the outermost level. */
function textOf(state, first, last) {
  while (last > first && !state.doc.line(last).text.trim()) last--;
  const indent = blockInfo(state.doc.line(first).text).indent ?? '';
  const lines = [];
  for (let n = first; n <= last; n++) {
    const { text } = state.doc.line(n);
    lines.push(indent && text.startsWith(indent) ? text.slice(indent.length) : text);
  }
  return lines.join('\n');
}

/**
 * One step of the note: `steps(state, map)` each return changes of the note so far (or null);
 * `map` brings a place of the note as it was to the note so far. A column that was left empty
 * (the one at `emptied`) goes too.
 */
function commit(note, steps, emptied) {
  let state = note.state;
  let total = null;
  const map = (pos, assoc = -1) => (total ? total.mapPos(pos, assoc) : pos);
  const apply = (changes) => {
    if (!changes) return false;
    const set = state.changes(changes);
    total = total ? total.compose(set) : set;
    state = state.update({ changes: set, filter: false }).state;
    return true;
  };
  for (const step of steps) if (!apply(step(state, map))) return;
  if (emptied !== null) {
    const at = map(emptied);
    const block = containerAtLine(state.doc, state.doc.lineAt(at).number);
    const index = block?.type === 'columns' ? block.panes.findIndex((p) => at >= p.from && at <= p.to) : -1;
    if (index >= 0 && !state.sliceDoc(block.panes[index].from, block.panes[index].to).trim()) {
      apply(removePane(state.doc, block, index));
    }
  }
  if (!total || total.empty) return;
  dispatchBlock(note, {
    changes: total,
    userEvent: 'move.block',
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
  });
  note.focus();
}

/**
 * The changes of the note that take lines `range` out of one editor's text (which starts at
 * `from` in the note) and put them before line `before` (null: at the end) of another's.
 */
export function moveAcross(note, source, from, range, target, targetFrom, before) {
  const removal = deleteBlocks(source, range.first, range.last);
  if (!removal) return null;
  const moved = textOf(source, range.first, range.last);
  const spec = target.doc.toString().trim()
    ? insertBlocks(target, before === null ? target.doc.lines : before - 1, moved, { moving: true })
    : { changes: { from: 0, to: target.doc.length, insert: moved } };
  if (!spec) return null;
  const out = intoNote(note.doc.length, from, source.changes(removal.changes));
  const put = intoNote(note.doc.length, targetFrom, target.changes(spec.changes));
  return out.compose(put.map(out));
}

/**
 * `drag`: `{view, range, pointer, press, dropAt()}` of the handles being dragged; `note`: the
 * page's editor. Returns `{rect, vertical, run()}` in window coordinates, or null where the
 * blocks can't go.
 */
export function dropPlan(note, drag) {
  const { view: source, range, pointer } = drag;
  const slot = source === note ? null : source.ndSlot;
  const sourceAt = slot ? place(note, slot) : null;
  if (slot && !sourceAt) return null;
  const from = sourceAt ? sourceAt.pane.from : 0;
  /** Columns and tabs don't go into columns or tabs. */
  const whole = source === note && Array.from({ length: range.last - range.first + 1 }, (_, i) => range.first + i)
    .some((n) => containerAtLine(note.state.doc, n));

  const under = slotAt(note, pointer.x, pointer.y) ?? slotAt(note, pointer.x + HANDLES, pointer.y);
  const target = under ? under.mount() : note;
  const targetAt = under ? place(note, under) : null;
  if (under && (!targetAt || whole)) return null;
  const targetFrom = targetAt ? targetAt.pane.from : 0;

  const text = () => textOf(source.state, range.first, range.last);
  /** Take the blocks out of where they are. */
  const takeOut = (state) => {
    const spec = deleteBlocks(source.state, range.first, range.last);
    return spec && intoNote(state.doc.length, from, source.state.changes(spec.changes));
  };
  const emptied = slot ? from : null;

  // The block of the target under the pointer.
  const y = pointer.y - target.documentTop;
  const row = target.lineBlockAtHeight(Math.max(0, Math.min(target.contentHeight - 1, y)));
  let n = Math.min(target.state.doc.lines, Math.max(firstBodyLine(target.state), target.state.doc.lineAt(row.from).number));
  let block = blockOfLine(target.state, n);
  if (!block) {
    n = nextText(target.state.doc, n);
    block = n ? blockOfLine(target.state, n) : null;
  }
  const overItself = target === source && block && block.first <= range.last && block.last >= range.first;

  const style = getComputedStyle(note.contentDOM);
  const content = note.contentDOM.getBoundingClientRect();
  const textLeft = content.left + (parseFloat(style.paddingLeft) || 0);
  const textRight = content.right - (parseFloat(style.paddingRight) || 0);
  const upright = (left, box) => ({ left, top: box.top, width: 3, height: box.height });

  // Beside: a new column.
  if (!whole && under && targetAt.block.type === 'columns' && targetAt.block.panes.length < MAX_COLUMNS) {
    const box = under.host.getBoundingClientRect();
    const side = pointer.x >= box.right - SIDE ? 1 : pointer.x >= box.left && pointer.x < box.left + SIDE ? -1 : 0;
    if (side) {
      const at = targetAt.block.from;
      const index = targetAt.index + (side > 0 ? 1 : 0);
      const all = under.wrap.getBoundingClientRect();
      return {
        rect: upright(side > 0 ? box.right + 2 : box.left - 5, all),
        vertical: true,
        run: () => commit(note, [takeOut, (state, map) => {
          const now = containerAtLine(state.doc, state.doc.lineAt(map(at, 1)).number);
          return now && addPane(state.doc, now, index, text());
        }], emptied),
      };
    }
  } else if (!whole && !under && block && !overItself && !['columns', 'tabs', 'empty'].includes(block.type)
    && !block.title && !block.depth) {
    const head = blockOfLine(source.state, range.first);
    // A list item dragged among list items is being nested, not put beside.
    const nesting = head?.type === 'item' && block.type === 'item';
    const side = pointer.x >= textRight - SIDE ? 1
      : !nesting && pointer.x >= textLeft && pointer.x < textLeft + SIDE ? -1 : 0;
    if (side) {
      const top = note.lineBlockAt(block.from).top + note.documentTop;
      const bottom = note.lineBlockAt(block.to).bottom + note.documentTop;
      const { from: start, to: end } = block;
      return {
        rect: upright(side > 0 ? textRight - 2 : textLeft - 4, { top, height: bottom - top }),
        vertical: true,
        run: () => commit(note, [takeOut, (state, map) => wrapInColumns(map(start, 1), map(end), text(), side < 0)], emptied),
      };
    }
  }

  // Between blocks, in the editor under the pointer.
  let before;
  let level = 0;
  let indent = null;
  if (target === source) {
    const at = drag.dropAt();
    if (!at) return null;
    ({ before, indent } = at);
    level = at.level + at.box;
  } else if (!block) before = null;
  else {
    const top = target.lineBlockAt(block.from).top;
    const bottom = target.lineBlockAt(block.to).bottom;
    before = y < (top + bottom) / 2 && !block.title ? block.first : nextText(target.state.doc, block.last + 1);
  }
  const { doc } = target.state;
  const lineY = before !== null ? target.lineBlockAt(doc.line(before).from).top
    : target.lineBlockAt(doc.line(prevText(target.state, doc.lines) ?? 1).to).bottom;
  const box = under ? under.host.getBoundingClientRect() : null;
  const left = (box ? box.left : textLeft) + level * 24;
  return {
    rect: { left, top: target.documentTop + lineY - 1, width: Math.max(40, (box ? box.right : textRight) - left), height: 2 },
    vertical: false,
    run: () => {
      if (target === source) {
        const spec = moveBlocks(source.state, range.first, range.last, { before, indent });
        if (spec) commit(note, [(state) => intoNote(state.doc.length, from, source.state.changes(spec.changes))], null);
        return;
      }
      commit(note, [(state) => moveAcross(state, source.state, from, range, target.state, targetFrom, before)], emptied);
    },
  };
}
