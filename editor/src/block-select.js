/**
 * Whole blocks picked (Escape in the text): their highlight, keys and clipboard.
 *
 * Typing while blocks are picked does nothing; Enter goes back to the text.
 */

import { Prec } from '@codemirror/state';
import { EditorView, RectangleMarker, keymap, layer } from '@codemirror/view';
import { completionStatus } from '@codemirror/autocomplete';
import { searchPanelOpen } from '@codemirror/search';
import { blockInfo } from './page-mode.js';
import {
  blockAfterLine, blockBeforeLine, blockOfLine, blockSelection, nextText, prevText, selectedLines,
  setBlockSelection, wholeBlocks,
} from './blocks.js';
import { containerAtLine } from './containers.js';
import {
  deleteBlocks, dispatchBlock, duplicateBlocks, insertBlocks, moveStep,
} from './block-commands.js';

/** Something of the app's that Escape closes first. */
const APP_OVERLAYS = '#ctx-menu, #find-bar:not([hidden]), #toc-popover:not([hidden]), .nd-block-menu';

/** Pick the blocks from the one on line `anchor` to the one on line `head`. */
export function selectBlocks(view, anchor, head = anchor) {
  const { doc } = view.state;
  const line = doc.line(anchor);
  view.dispatch({
    selection: { anchor: Math.min(line.to, line.from + blockInfo(line.text).contentFrom) },
    effects: [
      setBlockSelection.of({ anchor: line.from, head: doc.line(head).from }),
      EditorView.scrollIntoView(doc.line(head).from),
    ],
    userEvent: 'select.block',
  });
}

/** Run a command of `block-commands.js`; `pick` keeps the blocks it leaves picked. */
export function runBlocks(view, spec, pick = true) {
  if (!spec) return false;
  if (pick && spec.blocks) {
    spec.effects = setBlockSelection.of({ anchor: spec.blocks.from, head: spec.blocks.to });
  }
  dispatchBlock(view, spec);
  return true;
}

const WIDGETS = new Set(['table', 'math', 'details', 'html', 'divider', 'picture', 'code']);

/** Back to the text: `edit` goes to the end of the blocks; otherwise nothing gets opened up. */
export function leaveBlocks(view, edit = false) {
  const range = selectedLines(view.state);
  if (!range) return false;
  const { state } = view;
  const { doc } = state;
  const last = prevText(state, range.last) ?? range.last;
  const block = blockOfLine(state, last);
  let pos = doc.line(last).to;
  // Columns and tabs: Enter goes into a pane, never onto a tag.
  if (block?.type === 'columns' || block?.type === 'tabs') pos = containerAtLine(doc, last).panes[0].from;
  if (!edit && block && WIDGETS.has(block.type)) {
    const next = nextText(doc, block.last + 1);
    const prev = prevText(state, block.first - 1);
    if (next) pos = doc.line(next).from + blockInfo(doc.line(next).text).contentFrom;
    else if (prev) pos = doc.line(prev).to;
  }
  view.dispatch({ selection: { anchor: pos }, effects: setBlockSelection.of(null), scrollIntoView: true });
  view.focus();
  return true;
}

function step(view, dir, extend) {
  const sel = view.state.field(blockSelection, false);
  if (!sel) return false;
  const { state } = view;
  const { doc } = state;
  const anchor = doc.lineAt(sel.anchor).number;
  const head = doc.lineAt(sel.head).number;
  if (!extend) {
    const next = dir > 0 ? blockAfterLine(state, head) : blockBeforeLine(state, head);
    selectBlocks(view, next ? next.first : head);
    return true;
  }
  const range = selectedLines(state);
  // Growing steps past everything already picked; shrinking takes one block back.
  const grows = dir > 0 ? head >= anchor : head <= anchor;
  const from = !grows ? head : dir > 0 ? range.last : range.first;
  const next = dir > 0 ? blockAfterLine(state, from) : blockBeforeLine(state, from);
  if (next) selectBlocks(view, anchor, next.first);
  return true;
}

function escape(view) {
  const { state } = view;
  if (view.composing || completionStatus(state) !== null || searchPanelOpen(state)) return false;
  if (state.field(blockSelection, false)) return leaveBlocks(view);
  if (state.readOnly || view.dom.ownerDocument.querySelector(APP_OVERLAYS)) return false;
  let n = state.doc.lineAt(state.selection.main.head).number;
  let block = blockOfLine(state, n);
  if (!block) {
    n = prevText(state, n) ?? nextText(state.doc, n);
    block = n && blockOfLine(state, n);
  }
  if (!block) return false;
  selectBlocks(view, block.first);
  return true;
}

/** Move the picked blocks, or the one with the cursor, up or down. */
function move(view, dir) {
  const { state } = view;
  const picked = selectedLines(state);
  const head = state.selection.main.head;
  const block = blockOfLine(state, state.doc.lineAt(head).number);
  const range = picked ?? (block && wholeBlocks(state, block.first, block.last));
  if (!range) return true;
  const spec = moveStep(state, range.first, range.last, dir);
  if (spec && !picked) {
    // The cursor stays where it was in the block.
    const offset = head - state.doc.line(range.first).from;
    const length = state.doc.line(range.last).to - state.doc.line(range.first).from;
    if (offset >= 0 && offset <= length) {
      const next = state.changes(spec.changes).apply(state.doc);
      spec.selection = { anchor: Math.min(next.length, spec.blocks.from + offset) };
    }
  }
  runBlocks(view, spec, Boolean(picked));
  return true;
}

/** The Markdown of the picked blocks, without the space a nested item has in front. */
export function pickedText(state) {
  const range = selectedLines(state);
  if (!range) return null;
  const indent = blockOfLine(state, range.first)?.indent ?? '';
  const lines = [];
  for (let n = range.first; n <= range.last; n++) {
    const { text } = state.doc.line(n);
    lines.push(text.startsWith(indent) ? text.slice(indent.length) : text);
  }
  return lines.join('\n');
}

const whilePicking = (run) => (view) => (view.state.field(blockSelection, false) ? run(view) : false);
const onRange = (view, command) => {
  const range = selectedLines(view.state);
  runBlocks(view, command(view.state, range.first, range.last));
  return true;
};

const keys = Prec.highest(keymap.of([
  { key: 'Escape', run: escape },
  { key: 'ArrowUp', run: (v) => step(v, -1, false), shift: (v) => step(v, -1, true) },
  { key: 'ArrowDown', run: (v) => step(v, 1, false), shift: (v) => step(v, 1, true) },
  { key: 'Alt-Shift-ArrowUp', run: (v) => move(v, -1) },
  { key: 'Alt-Shift-ArrowDown', run: (v) => move(v, 1) },
  { key: 'Ctrl-Shift-ArrowUp', run: (v) => move(v, -1) },
  { key: 'Ctrl-Shift-ArrowDown', run: (v) => move(v, 1) },
  { key: 'Enter', run: whilePicking((v) => leaveBlocks(v, true)) },
  { key: 'Backspace', run: whilePicking((v) => onRange(v, deleteBlocks)) },
  { key: 'Delete', run: whilePicking((v) => onRange(v, deleteBlocks)) },
  { key: 'Mod-d', run: whilePicking((v) => onRange(v, duplicateBlocks)) },
  { key: 'Tab', run: whilePicking(() => true), shift: whilePicking(() => true) },
  ...['Mod-b', 'Mod-i', 'Mod-k', 'Mod-`', 'Mod-Enter'].map((key) => ({ key, run: whilePicking(() => true) })),
]));

const clipboard = (cut) => (event, view) => {
  const text = pickedText(view.state);
  if (text === null || !event.clipboardData) return false;
  event.preventDefault();
  event.clipboardData.setData('text/plain', text);
  if (cut && !view.state.readOnly) onRange(view, deleteBlocks);
  return true;
};

const events = Prec.highest(EditorView.domEventHandlers({
  copy: clipboard(false),
  cut: clipboard(true),
  paste(event, view) {
    const range = selectedLines(view.state);
    if (!range) return false;
    event.preventDefault();
    const text = event.clipboardData?.getData('text/plain');
    // Pasted blocks go under the picked ones.
    if (text) runBlocks(view, insertBlocks(view.state, prevText(view.state, range.last) ?? range.last, text));
    return true;
  },
  mousedown(_event, view) {
    if (view.state.field(blockSelection, false)) view.dispatch({ effects: setBlockSelection.of(null) });
    return false;
  },
}));

const ignoreTyping = Prec.highest(EditorView.inputHandler.of((view) => Boolean(view.state.field(blockSelection, false))));

const highlight = layer({
  above: true,
  class: 'nd-block-layer',
  update: (u) => u.docChanged || u.viewportChanged || u.geometryChanged
    || u.startState.field(blockSelection, false) !== u.state.field(blockSelection, false),
  markers(view) {
    const range = selectedLines(view.state);
    if (!range) return [];
    const { doc } = view.state;
    const top = view.lineBlockAt(doc.line(range.first).from).top;
    const bottom = view.lineBlockAt(doc.line(range.last).to).bottom;
    const scroller = view.scrollDOM.getBoundingClientRect();
    const content = view.contentDOM.getBoundingClientRect();
    const style = getComputedStyle(view.contentDOM);
    const left = parseFloat(style.paddingLeft) || 0;
    const right = parseFloat(style.paddingRight) || 0;
    return [new RectangleMarker(
      'nd-block-selected',
      content.left - scroller.left + view.scrollDOM.scrollLeft + left - 6,
      view.documentTop + top - scroller.top + view.scrollDOM.scrollTop,
      content.width - left - right + 12,
      bottom - top,
    )];
  },
});

export const blockSelectExtension = [
  blockSelection,
  keys,
  events,
  ignoreTyping,
  highlight,
  EditorView.editorAttributes.of((view) => (
    view.state.field(blockSelection, false) ? { class: 'nd-picking-blocks' } : null
  )),
];
