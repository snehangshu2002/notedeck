/** Getting into and past a table of a page with the keys of the text around it. */

import { EditorSelection } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { blockInfo } from './page-mode.js';
import { nextText, prevText } from './blocks.js';
import { cellRange, pageTableEnd, rowLine, splitRow } from './tables.js';
import { isFolded, isTagLine } from './toggles.js';

/** The table holding line `n`: `{first, last}`, or null. */
export function tableAround(doc, n) {
  if (!doc.line(n).text.includes('|')) return null;
  let first = n;
  while (first > 1 && doc.line(first - 1).text.includes('|')) first--;
  for (; first <= n; first++) {
    const last = pageTableEnd(doc, first);
    if (last !== null && last >= n) return { first, last };
  }
  return null;
}

/** Where the cursor goes for the end (or start) of the text of cell `c` in row `r`. */
export function cellPos(doc, table, r, c, end = false) {
  const line = doc.line(table.first + rowLine(r));
  const range = cellRange(line.text, Math.min(c, splitRow(line.text).segs.length - 1));
  if (!range) return line.to;
  return line.from + (end ? range.to : range.from);
}

// The cell brings itself into view: the note's own scrolling would aim at the whole table.
const go = (pos) => ({ selection: EditorSelection.cursor(pos), userEvent: 'select' });
const lastRow = (table) => table.last - table.first - 1;
const lastCell = (doc, table) => cellPos(doc, table, lastRow(table), splitRow(doc.line(table.first).text).segs.length - 1, true);

/** Up or Down from the text into the table next to it. */
export function tableStep(state, forward) {
  const { doc } = state;
  const n = doc.lineAt(state.selection.main.head).number;
  // Past the tags of toggles and what closed ones hold.
  let m = forward ? nextText(doc, n + 1) : prevText(state, n - 1);
  while (m && (isTagLine(doc, m) || isFolded(state, m))) m = forward ? nextText(doc, m + 1) : prevText(state, m - 1);
  if (!m) return null;
  const table = tableAround(doc, m);
  if (!table || tableAround(doc, n)) return null;
  return go(cellPos(doc, table, forward ? 0 : lastRow(table), 0));
}

const removeLine = (state, line, anchor) => ({
  changes: { from: line.from - 1, to: line.to },
  selection: EditorSelection.cursor(anchor),
  userEvent: 'delete',
  annotations: isolateHistory.of('full'),
  scrollIntoView: true,
});

/** Backspace at the start of what follows a table goes into its last cell. */
export function tableBackspace(state) {
  const { doc } = state;
  const head = state.selection.main.head;
  const line = doc.lineAt(head);
  if (head !== line.from + blockInfo(line.text).contentFrom || blockInfo(line.text).contentFrom || line.number < 2) return null;
  const m = prevText(state, line.number - 1);
  const table = m && tableAround(doc, m);
  if (!table || table.last !== m || tableAround(doc, line.number)) return null;
  const end = lastCell(doc, table);
  return line.text ? go(end) : removeLine(state, line, end);
}

/** Delete at the end of what stands before a table goes into its first cell. */
export function tableDelete(state) {
  const { doc } = state;
  const head = state.selection.main.head;
  const line = doc.lineAt(head);
  if (head !== line.to) return null;
  const m = nextText(doc, line.number + 1);
  const table = m && tableAround(doc, m);
  if (!table || table.first !== m || tableAround(doc, line.number)) return null;
  return line.text || line.number < 2 ? go(cellPos(doc, table, 0, 0)) : removeLine(state, line, cellPos(doc, table, 0, 0) - line.length - 1);
}
