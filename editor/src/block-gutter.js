/**
 * The "+" and "⋮⋮" beside the block under the pointer, the block menu and dragging.
 *
 * Hovering only looks up the block under the pointer; it changes nothing in the editor.
 * Dragging uses pointer events: the app blocks HTML drag and drop on Windows.
 */

import { Facet, Transaction } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { EditorView, ViewPlugin } from '@codemirror/view';
import { completionStatus, startCompletion } from '@codemirror/autocomplete';
import { blockInfo } from './page-mode.js';
import {
  blockAfterLine, blockAt, blockOfLine, blockSelection, firstBodyLine, nextText, prevText, selectedLines,
  setBlockSelection, wholeBlocks,
} from './blocks.js';
import { COLORS, wrapperAt } from './formats.js';
import { boxDepth, isOpen, showSource, toggleOpening } from './toggles.js';
import { setBlockColor } from './format-commands.js';
import { LAST_COLOR } from './page-slash.js';
import { stored, store } from './pickers.js';
import { colorName } from './page-toolbar.js';
import {
  TURN_KINDS, blockEdit, deleteBlocks, dispatchBlock, dropPlace, duplicateBlocks, insertAtEnd, insertEmpty,
  moveBlocks, moveStep, turnInto, turnKinds,
} from './block-commands.js';
import { runBlocks, selectBlocks } from './block-select.js';
import { appOf } from './app.js';
import { idOf } from './block-commands.js';
import { copyBlockLink } from './synced.js';
import { editButton } from './buttons.js';
import { lineLink, makeBookmark } from './bookmarks.js';
import { commentBlock, commentField } from './comments.js';

/**
 * Where blocks can be dragged out of their editor (columns and tabs): `{note(), drop(note,
 * drag)}` answers for every editor of the page, so there is one drop line.
 */
export const dragHost = Facet.define({ combine: (values) => values[0] ?? null });

const GRIP = '<svg viewBox="0 0 10 16" width="10" height="16" aria-hidden="true" fill="currentColor"><circle cx="2" cy="3" r="1.4"/><circle cx="8" cy="3" r="1.4"/><circle cx="2" cy="8" r="1.4"/><circle cx="8" cy="8" r="1.4"/><circle cx="2" cy="13" r="1.4"/><circle cx="8" cy="13" r="1.4"/></svg>';
const PLUS = '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><path d="M8 3v10M3 8h10"/></svg>';
const LEVEL_PX = 24; // one level of a list, as live-preview.js indents it

function element(tag, cls, text) {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
}

/** Where the text of the page's column starts and ends, in window coordinates. */
function column(view) {
  const box = view.contentDOM.getBoundingClientRect();
  const style = getComputedStyle(view.contentDOM);
  return {
    left: box.left + (parseFloat(style.paddingLeft) || 0),
    right: box.right - (parseFloat(style.paddingRight) || 0),
  };
}

/** Blocks that are drawn, whose Markdown "Edit source" shows. */
const DRAWN = new Set(['table', 'math', 'details', 'html', 'code', 'button', 'bookmark']);

/** Colour every block of lines `first`..`last`, as one step. Lists get theirs item by item. */
export function colorBlocks(state, first, last, kind, value) {
  if (state.readOnly) return null;
  const starts = [];
  let end = 0;
  for (let n = first; n <= last; n++) {
    const block = blockOfLine(state, n);
    if (!block || block.first !== n || block.title || block.type === 'empty') continue;
    // What is inside a block that is coloured as a whole takes its colour.
    if (n <= end && block.type !== 'item') continue;
    starts.push(n);
    if (block.type !== 'item') end = block.last;
  }
  let now = state;
  let changes = null;
  // From the last block up: what is above has not moved.
  for (const n of starts.reverse()) {
    const spec = setBlockColor(now, n, kind, value);
    if (!spec) continue;
    const set = now.changes(spec.changes);
    changes = changes ? changes.compose(set) : set;
    now = now.update({ changes: set }).state;
  }
  if (!changes) return null;
  return { changes, userEvent: 'input.format', annotations: [isolateHistory.of('full'), blockEdit.of(true)], scrollIntoView: true };
}

// ---------------------------------------------------------------------------
// The menu
// ---------------------------------------------------------------------------

/** The menu of the picked blocks, looking like the app's context menu (`.ctx-menu`). */
function openMenu(view, anchor, onClose) {
  const range = selectedLines(view.state);
  if (!range) return null;
  const { state } = view;
  const head = blockOfLine(state, range.first);
  const single = head && head.last >= range.last;
  const blocks = [];
  for (let n = range.first; n <= range.last; n++) {
    const block = blockOfLine(state, n);
    if (block?.first === n) blocks.push(block);
  }
  const kinds = TURN_KINDS.filter(([kind]) => blocks.some(
    (b) => (b.type !== 'empty' || single) && turnKinds(b).includes(kind),
  ));

  const menu = element('div', 'ctx-menu nd-block-menu');
  menu.setAttribute('role', 'menu');
  menu.setAttribute('aria-label', 'Block');
  menu.tabIndex = -1;

  let closed = false;
  const close = (refocus = true) => {
    if (closed) return;
    closed = true;
    window.removeEventListener('pointerdown', outside, true);
    window.removeEventListener('blur', away);
    window.removeEventListener('resize', away);
    view.scrollDOM.removeEventListener('wheel', away);
    menu.remove();
    if (refocus) view.focus();
    onClose();
  };
  const outside = (e) => {
    if (!menu.contains(e.target)) close(false);
  };
  const away = () => close();

  const item = (parent, label, { key, disabled, danger, run } = {}) => {
    const button = element('button', `ctx-item${danger ? ' danger' : ''}`);
    button.type = 'button';
    button.setAttribute('role', 'menuitem');
    button.disabled = Boolean(disabled);
    button.appendChild(element('span', '', label));
    if (key) button.appendChild(element('kbd', '', key));
    button.addEventListener('pointermove', () => {
      if (document.activeElement !== button) button.focus();
    });
    if (run) {
      button.addEventListener('click', () => {
        const now = selectedLines(view.state);
        close();
        if (now && !view.state.readOnly) runBlocks(view, run(view.state, now.first, now.last));
      });
    }
    parent.appendChild(button);
    return button;
  };

  if (kinds.length) {
    const sub = element('div', 'ctx-sub');
    const opener = item(sub, 'Turn into');
    opener.setAttribute('aria-haspopup', 'menu');
    opener.appendChild(element('kbd', '', '\u203a'));
    const flyout = element('div', 'ctx-menu ctx-flyout');
    flyout.setAttribute('role', 'menu');
    flyout.setAttribute('aria-label', 'Turn into');
    for (const [kind, label] of kinds) {
      item(flyout, label, { run: (s, a, b) => turnInto(s, a, b, kind) });
    }
    sub.appendChild(flyout);
    menu.appendChild(sub);
  }
  const movable = !blocks.every((b) => b.title || b.type === 'empty');
  if (movable) menu.appendChild(colorMenu(view, item, close));
  if (single && DRAWN.has(head.type)) {
    const source = item(menu, 'Edit source');
    source.addEventListener('click', () => {
      const now = selectedLines(view.state);
      close();
      if (!now) return;
      const { doc } = view.state;
      const from = doc.line(now.first).from;
      // Into the source, past a tag line that a colour may have put first.
      const line = doc.line(wrapperAt(doc, now.first)?.first ?? now.first);
      view.dispatch({
        selection: { anchor: line.from },
        effects: [setBlockSelection.of(null), showSource.of({ from, to: doc.line(now.last).to })],
        scrollIntoView: true,
      });
    });
  }
  if (single) cardEntries(view, menu, item, close, head);
  item(menu, 'Duplicate', { key: 'Ctrl+D', disabled: !movable, run: duplicateBlocks });
  item(menu, 'Move up', {
    key: 'Alt+Shift+\u2191',
    disabled: !moveStep(state, range.first, range.last, -1),
    run: (s, a, b) => moveStep(s, a, b, -1),
  });
  item(menu, 'Move down', {
    key: 'Alt+Shift+\u2193',
    disabled: !moveStep(state, range.first, range.last, 1),
    run: (s, a, b) => moveStep(s, a, b, 1),
  });
  menu.appendChild(element('div', 'ctx-sep'));
  item(menu, 'Delete', { key: 'Del', danger: true, run: deleteBlocks });

  const itemsOf = (list) => [...list.children]
    .map((c) => (c.classList.contains('ctx-sub') ? c.firstElementChild : c))
    .filter((c) => c.classList.contains('ctx-item') && !c.disabled);
  menu.addEventListener('keydown', (e) => {
    e.stopPropagation();
    const current = document.activeElement;
    const list = current?.closest('.ctx-menu') ?? menu;
    const items = itemsOf(list);
    const at = items.indexOf(current);
    const inFlyout = list !== menu;
    const go = (i) => items[(i + items.length) % items.length]?.focus();
    const opens = current?.getAttribute('aria-haspopup') === 'menu';
    if (e.key === 'ArrowDown') go(at + 1);
    else if (e.key === 'ArrowUp') go(at < 0 ? -1 : at - 1);
    else if (e.key === 'Home') go(0);
    else if (e.key === 'End') go(-1);
    else if (opens && (e.key === 'ArrowRight' || e.key === 'Enter' || e.key === ' ')) {
      itemsOf(current.parentNode.querySelector('.ctx-flyout'))[0]?.focus();
    } else if (inFlyout && (e.key === 'ArrowLeft' || e.key === 'Escape')) {
      list.parentNode.firstElementChild.focus();
    } else if (e.key === 'Escape' || e.key === 'Tab') close();
    else if ((e.key === 'Enter' || e.key === ' ') && at >= 0) current.click();
    else if (e.key === 'Delete') {
      close();
      const now = selectedLines(view.state);
      if (now) runBlocks(view, deleteBlocks(view.state, now.first, now.last));
    } else if (e.key.toLowerCase() === 'd' && (e.ctrlKey || e.metaKey)) {
      close();
      const now = selectedLines(view.state);
      if (now) runBlocks(view, duplicateBlocks(view.state, now.first, now.last));
    } else return;
    e.preventDefault();
  });
  menu.addEventListener('contextmenu', (e) => e.preventDefault());

  document.body.appendChild(menu);
  const at = anchor.getBoundingClientRect();
  const box = menu.getBoundingClientRect();
  const left = Math.max(6, Math.min(at.left, window.innerWidth - box.width - 6));
  let top = at.bottom + 4;
  if (top + box.height > window.innerHeight - 6) top = Math.max(6, at.top - box.height - 4);
  menu.style.left = `${Math.round(left)}px`;
  menu.style.top = `${Math.round(top)}px`;

  // A submenu opens to the side with room, and never below the window.
  for (const sub of menu.querySelectorAll('.ctx-sub')) {
    const flyout = sub.querySelector('.ctx-flyout');
    sub.addEventListener('focusin', () => {
      flyout.style.top = '';
      sub.classList.remove('sub-left');
      const r = flyout.getBoundingClientRect();
      if (r.right > window.innerWidth - 6) sub.classList.add('sub-left');
      const over = r.bottom - (window.innerHeight - 6);
      if (over > 0) flyout.style.top = `${-5 - over}px`;
    });
  }

  window.addEventListener('pointerdown', outside, true);
  window.addEventListener('blur', away);
  window.addEventListener('resize', away);
  view.scrollDOM.addEventListener('wheel', away, { passive: true });
  itemsOf(menu)[0]?.focus();
  return { close };
}

/** Links to the block, and what a button or a lone link can do. */
function cardEntries(view, menu, item, close, head) {
  const { state } = view;
  if (head.title || head.type === 'empty') return;
  const app = appOf(state);
  const main = state.facet(dragHost)?.note() ?? view;
  const entry = (label, disabled, run) => {
    item(menu, label, { disabled }).addEventListener('click', () => {
      const now = selectedLines(view.state);
      close();
      if (now) run(now.first);
    });
  };
  if (head.type === 'button' && !state.readOnly) entry('Edit button\u2026', false, (n) => editButton(view, n));
  if (head.type === 'paragraph' && !state.readOnly && app.onFetchBookmark && lineLink(state, head.first)) {
    entry('Turn into bookmark', false, (n) => {
      const link = lineLink(view.state, n);
      if (link) makeBookmark(view, link.from, link.to, link.url, link.label);
    });
  }
  if (main.state.field(commentField, false)) {
    entry('Comment', false, (n) => {
      // A column or tab counts its own lines.
      const start = main === view ? null : view.ndSlot?.from;
      commentBlock(main, start === null || start === undefined ? n : main.state.doc.lineAt(start).number + n - 1);
    });
  }
  if (!app.note) return;
  const has = idOf(state, head);
  entry('Copy link to block', state.readOnly && !has, (n) => copyBlockLink(view, main, n, false));
  entry('Copy as synced block', state.readOnly && !has, (n) => copyBlockLink(view, main, n, true));
  if (has && app.onBlockCopies) {
    const info = item(menu, 'Synced copies', { disabled: true });
    info.hidden = true;
    app.onBlockCopies(has).then((count) => {
      if (!count) return;
      info.firstChild.textContent = count === 1 ? '1 synced copy of this block' : `${count} synced copies of this block`;
      info.hidden = false;
    }, () => {});
  }
}

/** The "Colour" submenu: the last used first, then default, text colours and backgrounds. */
function colorMenu(view, item, close) {
  const sub = element('div', 'ctx-sub');
  const opener = item(sub, 'Colour');
  opener.setAttribute('aria-haspopup', 'menu');
  opener.appendChild(element('kbd', '', '\u203a'));
  const flyout = element('div', 'ctx-menu ctx-flyout nd-color-flyout');
  flyout.setAttribute('role', 'menu');
  flyout.setAttribute('aria-label', 'Colour');
  const entry = (kind, value, label) => {
    const button = item(flyout, label);
    const sample = element('span', `nd-sample${value ? ` nd-${kind}-${value}` : ''}`, 'A');
    sample.setAttribute('aria-hidden', 'true');
    button.prepend(sample);
    button.addEventListener('click', () => {
      const now = selectedLines(view.state);
      close();
      if (!now) return;
      if (value) store(LAST_COLOR, [kind, value]);
      const spec = colorBlocks(view.state, now.first, now.last, kind, value);
      if (spec) dispatchBlock(view, spec);
    });
  };
  const title = (text) => flyout.appendChild(element('div', 'nd-panel-title', text));
  const what = { c: 'text', bg: 'background' };
  const last = stored(LAST_COLOR, null);
  if (last) {
    title('Last used');
    entry(last[0], last[1], `${colorName(last[1])} ${what[last[0]]}`);
  }
  title('Colour');
  entry(null, null, 'Default');
  for (const kind of ['c', 'bg']) {
    title(`${colorName(what[kind])} colour`);
    for (const value of COLORS) entry(kind, value, `${colorName(value)} ${what[kind]}`);
  }
  sub.appendChild(flyout);
  return sub;
}

// ---------------------------------------------------------------------------
// The handles and dragging
// ---------------------------------------------------------------------------

class BlockHandles {
  constructor(view) {
    this.view = view;
    this.block = null; // start of the block the handles belong to
    this.menu = null;
    this.press = null;
    this.drag = null;
    this.plus = null; // the "/" typed by the + button
    this.pointer = null;

    this.dom = element('div', 'nd-block-handles');
    this.add = this.button('nd-block-add', PLUS, 'Add a block', 'Click to add below, Alt+click to add above');
    this.grip = this.button('nd-block-grip', GRIP, 'Drag to move the block, or open its menu', 'Drag to move, click for the menu');
    this.grip.setAttribute('aria-haspopup', 'menu');
    this.dom.hidden = true;
    view.scrollDOM.appendChild(this.dom);

    this.add.addEventListener('click', (e) => this.addBlock(e.altKey));
    // From the keyboard; the pointer's click is handled when it is let go.
    this.grip.addEventListener('click', (e) => {
      if (e.detail === 0) this.showMenu();
    });
    this.grip.addEventListener('pointerdown', (e) => this.pressed(e));
    this.grip.addEventListener('pointermove', (e) => this.dragged(e));
    this.grip.addEventListener('pointerup', (e) => this.released(e));
    this.grip.addEventListener('pointercancel', () => this.cancelDrag());
    this.grip.addEventListener('lostpointercapture', () => {
      if (this.press) this.cancelDrag();
    });

    this.onMove = (e) => this.hover(e);
    this.onLeave = () => {
      this.pointer = null;
      if (!this.menu && !this.press) this.hide();
    };
    this.onKey = () => this.hide();
    this.onEscape = (e) => {
      if (e.key !== 'Escape' || !this.drag) return;
      e.preventDefault();
      e.stopPropagation();
      this.cancelDrag();
    };
    view.scrollDOM.addEventListener('pointermove', this.onMove);
    view.scrollDOM.addEventListener('pointerleave', this.onLeave);
    view.contentDOM.addEventListener('keydown', this.onKey);
  }

  button(cls, svg, label, title) {
    const button = element('button', `nd-block-handle ${cls}`);
    button.type = 'button';
    button.innerHTML = svg;
    button.title = title;
    button.setAttribute('aria-label', label);
    // The editor keeps the focus and its selection.
    button.addEventListener('mousedown', (e) => e.preventDefault());
    this.dom.appendChild(button);
    return button;
  }

  hide() {
    if (this.menu || this.press) return;
    this.dom.hidden = true;
    this.block = null;
  }

  hover(e) {
    this.pointer = { x: e.clientX, y: e.clientY };
    if (this.menu || this.press || this.dom.contains(e.target)) return;
    const { view } = this;
    // Not while text is being selected, nor where nothing may change.
    if (e.buttons || view.state.readOnly) return this.hide();
    const y = e.clientY - view.documentTop;
    if (y < 0 || y > view.contentHeight) return this.hide();
    const block = blockAt(view.state, view.lineBlockAtHeight(y).from);
    // Columns and tabs have handles of their own: these would lie on the first column's.
    if (!block || block.type === 'columns' || block.type === 'tabs') return this.hide();
    if (!this.dom.hidden && this.block === block.from) return;
    this.block = block.from;
    this.grip.hidden = block.title;
    this.dom.hidden = false;
    this.place();
  }

  /** Beside the first line of text of the block. */
  place() {
    this.view.requestMeasure({
      key: this,
      read: (view) => {
        if (this.block === null || this.block > view.state.doc.length) return null;
        let line = view.state.doc.lineAt(this.block);
        // A coloured block starts with hidden tags: stand beside its first words.
        const wrapper = wrapperAt(view.state.doc, line.number);
        if (wrapper?.open === line.number) line = view.state.doc.line(wrapper.first);
        // A toggle stands beside its title.
        const toggle = toggleOpening(view.state.doc, line.number);
        if (toggle) line = view.state.doc.line(toggle.sum);
        const depth = boxDepth(view.state.doc, line.number);
        const info = blockInfo(line.text);
        const row = view.lineBlockAt(line.from);
        const at = view.coordsAtPos(Math.min(line.to, line.from + info.contentFrom), 1);
        let middle;
        // A picture's cursor is at its foot, a block widget's is as tall as the widget.
        if (!at || row.from !== line.from || at.bottom - at.top > 60
          || at.top - view.documentTop - row.top > 40) {
          middle = view.documentTop + row.top + Math.min(18, row.height / 2);
        } else {
          middle = (at.top + at.bottom) / 2;
        }
        let left = column(view).left + depth * LEVEL_PX;
        if (info.indent) left = view.coordsAtPos(line.from + info.quote.length + info.indent.length, 1)?.left ?? left;
        const box = view.scrollDOM.getBoundingClientRect();
        return {
          left: left - box.left + view.scrollDOM.scrollLeft - (this.grip.hidden ? 28 : 50),
          top: middle - box.top + view.scrollDOM.scrollTop - 12,
        };
      },
      write: (at) => {
        if (!at) return;
        this.dom.style.left = `${Math.max(0, at.left)}px`;
        this.dom.style.top = `${at.top}px`;
      },
    });
  }

  current() {
    const { state } = this.view;
    return this.block === null ? null : blockAt(state, Math.min(this.block, state.doc.length));
  }

  /** The picked blocks if the hovered one is among them, else the hovered one. */
  target() {
    const block = this.current();
    if (!block) return null;
    const picked = selectedLines(this.view.state);
    if (picked && block.first >= picked.first && block.first <= picked.last) return picked;
    return wholeBlocks(this.view.state, block.first, block.last);
  }

  showMenu() {
    const range = this.target();
    if (!range || this.view.state.readOnly) return;
    selectBlocks(this.view, range.first, blockOfLine(this.view.state, range.first).last >= range.last
      ? range.first : prevText(this.view.state, range.last));
    this.menu = openMenu(this.view, this.grip, () => {
      this.menu = null;
      this.hide();
    });
  }

  addBlock(above) {
    const { view } = this;
    const block = this.current();
    if (!block || view.state.readOnly) return;
    const spec = insertEmpty(view.state, block.first, above);
    if (!spec) return;
    const after = view.state.update(spec).state;
    const head = after.selection.main.head;
    this.hide();
    // The block and the "/" that opens its menu are one step.
    const slash = { changes: { from: head, insert: '/' }, selection: { anchor: head + 1 }, sequential: true };
    // A cursor move alone (the block was there already) keeps only the "/".
    dispatchBlock(view, spec.changes ? [spec, slash] : [spec, { ...slash, userEvent: 'input.type' }]);
    this.plus = { from: head, open: false };
    view.focus();
    startCompletion(view);
  }

  /** Take the "/" of the + button away again when its menu was closed without a choice. */
  checkPlus(update) {
    const { plus } = this;
    if (!plus) return;
    if (update.docChanged) plus.from = update.changes.mapPos(plus.from, -1);
    const status = completionStatus(update.state);
    if (status) {
      plus.open = true;
      return;
    }
    if (!plus.open) return;
    this.plus = null;
    setTimeout(() => {
      const { state } = this.view;
      if (this.gone || plus.from >= state.doc.length) return;
      const line = state.doc.lineAt(plus.from);
      if (state.sliceDoc(plus.from, line.to) !== '/') return;
      if (blockInfo(line.text.slice(0, plus.from - line.from) + 'x').contentFrom !== plus.from - line.from) return;
      this.view.dispatch({
        changes: { from: plus.from, to: line.to },
        annotations: Transaction.addToHistory.of(false),
        userEvent: 'delete',
      });
    }, 0);
  }

  // Dragging

  pressed(e) {
    if (e.button !== 0 || this.view.state.readOnly) return;
    e.preventDefault();
    this.press = { x: e.clientX, y: e.clientY, id: e.pointerId };
    try { this.grip.setPointerCapture(e.pointerId); } catch (_err) { /* a synthetic pointer */ }
  }

  dragged(e) {
    const { press } = this;
    if (!press) return;
    this.pointer = { x: e.clientX, y: e.clientY };
    if (!this.drag) {
      if (Math.hypot(e.clientX - press.x, e.clientY - press.y) < 4) return;
      this.startDrag();
    }
    if (this.drag) this.showDrop();
  }

  startDrag() {
    const range = this.target();
    const { state } = this.view;
    if (!range) return;
    const head = blockOfLine(state, range.first);
    if (!head || head.title || (head.type === 'empty' && range.first === range.last)) return;
    const toggle = toggleOpening(state.doc, range.first);
    const text = state.doc.line(range.first).text;
    const words = toggle ? state.sliceDoc(toggle.titleFrom, toggle.titleTo)
      : ['table', 'details', 'columns', 'tabs'].includes(head.type) ? '' : text.slice(blockInfo(text).contentFrom);
    const label = words.replace(/<[^>]*>/g, '').replace(/[*_`~=<>[\]!]/g, '').trim()
      || { columns: 'Columns', tabs: 'Tabs', table: 'Table', code: 'Code', math: 'Equation', divider: 'Divider', details: 'Toggle', picture: 'Picture' }[head.type]
      || 'Block';
    const lines = range.last - range.first + 1;
    const ghost = element('div', 'nd-block-ghost', label.length > 60 ? `${label.slice(0, 60)}\u2026` : label);
    if (lines > 1) ghost.appendChild(element('span', 'nd-block-count', `${lines} lines`));
    const line = element('div', 'nd-block-dropline');
    const host = this.view.state.facet(dragHost);
    const note = host?.note() ?? this.view;
    this.view.dom.closest('.nd-editor-host').appendChild(ghost);
    note.scrollDOM.appendChild(line);
    this.drag = {
      from: state.doc.line(range.first).from,
      to: state.doc.line(range.last).from,
      level: head.depth,
      ghost,
      line,
      host,
      note,
    };
    this.dom.classList.add('is-dragging');
    window.addEventListener('keydown', this.onEscape, true);
    const scroll = () => {
      if (!this.drag) return;
      const box = this.drag.note.scrollDOM.getBoundingClientRect();
      const { y } = this.pointer;
      const speed = y < box.top + 40 ? y - (box.top + 40) : y > box.bottom - 40 ? y - (box.bottom - 40) : 0;
      if (speed) {
        this.drag.note.scrollDOM.scrollTop += Math.max(-20, Math.min(20, speed / 2));
        this.showDrop();
      }
      this.drag.frame = requestAnimationFrame(scroll);
    };
    this.drag.frame = requestAnimationFrame(scroll);
  }

  /** With columns: where the pointer of this drag puts the blocks, in whichever editor. */
  across() {
    const { view, drag, pointer } = this;
    const { state } = view;
    const range = {
      first: state.doc.lineAt(drag.from).number,
      last: blockOfLine(state, state.doc.lineAt(drag.to).number)?.last ?? state.doc.lineAt(drag.to).number,
    };
    return drag.host.drop(drag.note, { view, range, pointer, press: this.press, dropAt: () => this.dropAt() });
  }

  /** The place under the pointer, from the note as it is now. */
  dropAt() {
    const { view, drag, pointer } = this;
    const { state } = view;
    const range = {
      first: state.doc.lineAt(drag.from).number,
      last: blockOfLine(state, state.doc.lineAt(drag.to).number)?.last ?? state.doc.lineAt(drag.to).number,
    };
    const y = pointer.y - view.documentTop;
    const row = view.lineBlockAtHeight(Math.max(0, Math.min(view.contentHeight - 1, y)));
    // Over the hidden front matter is over the first line under it.
    let n = Math.min(state.doc.lines, Math.max(firstBodyLine(state), state.doc.lineAt(row.from).number));
    let block = blockOfLine(state, n);
    if (!block) {
      n = nextText(state.doc, n);
      block = n && blockOfLine(state, n);
    }
    const head = blockOfLine(state, range.first);
    const col = column(view);
    /** The place after `b`: before what follows it in the same toggle, else at the toggle's end. */
    const after = (b) => {
      const next = blockAfterLine(state, b.last);
      if (b.box === null) return next?.first ?? null;
      return next && next.box === b.box ? next.first : toggleOpening(state.doc, b.box).close;
    };
    let before = null;
    let box = null;
    const toggle = block?.type === 'details' && toggleOpening(state.doc, block.first);
    const moving = toggle && toggle.open >= range.first && toggle.open <= range.last;
    if (toggle && !moving) {
      const title = view.lineBlockAt(state.doc.line(toggle.sum).from);
      const inside = pointer.x > col.left + (boxDepth(state.doc, toggle.sum) + 1) * LEVEL_PX;
      box = block.box;
      if (y < title.top + title.height / 2) before = block.first;
      else if (isOpen(state, toggle) || inside) {
        // Into the toggle: before its first block, or at the end when it is closed or empty.
        before = isOpen(state, toggle) && toggle.first <= toggle.last ? toggle.first : toggle.close;
        box = toggle.open;
      } else before = after(block);
    } else if (block) {
      const top = view.lineBlockAt(block.from).top;
      const bottom = view.lineBlockAt(block.to).bottom;
      const above = block.type === 'item' ? n === block.first && y < row.top + row.height / 2 : y < (top + bottom) / 2;
      box = block.box;
      if (above) before = block.first;
      else {
        // Below the last block of a toggle: the pointer's distance from the left says whether
        // the place is inside it or after it.
        let last = block;
        while (last.box !== null && pointer.x < col.left + boxDepth(state.doc, last.first) * LEVEL_PX
          && blockAfterLine(state, last.last)?.box !== last.box) {
          last = blockOfLine(state, last.box);
        }
        box = last.box;
        before = block.type === 'item' && last === block
          ? blockAfterLine(state, n)?.first ?? null : after(last);
        if (block.type === 'item' && last === block && box !== null && blockOfLine(state, before ?? 1)?.box !== box) {
          before = toggleOpening(state.doc, box).close;
        }
      }
    }
    const depth = box === null ? 0 : boxDepth(state.doc, toggleOpening(state.doc, box).sum) + 1;
    const level = (head?.depth ?? 0) + Math.round((pointer.x - this.press.x) / LEVEL_PX);
    const place = dropPlace(state, range, before, level);
    return place && { ...place, range, box: depth };
  }

  showDrop() {
    const { view, drag, pointer } = this;
    const host = view.dom.closest('.nd-editor-host').getBoundingClientRect();
    drag.ghost.style.left = `${pointer.x - host.left + 12}px`;
    drag.ghost.style.top = `${pointer.y - host.top + 8}px`;
    if (drag.host) {
      const found = this.across();
      drag.line.hidden = !found;
      if (!found) return;
      const box = drag.note.scrollDOM.getBoundingClientRect();
      const { rect } = found;
      drag.line.classList.toggle('is-vertical', found.vertical);
      Object.assign(drag.line.style, {
        left: `${rect.left - box.left + drag.note.scrollDOM.scrollLeft}px`,
        top: `${rect.top - box.top + drag.note.scrollDOM.scrollTop}px`,
        width: `${rect.width}px`,
        height: `${rect.height}px`,
      });
      return;
    }
    const place = this.dropAt();
    if (!place) return;
    const { state } = view;
    let y;
    if (place.before !== null) {
      // Before a toggle's closing tag is under its last line.
      y = view.lineBlockAt(state.doc.line(place.before).from).top;
    } else {
      y = view.lineBlockAt(state.doc.line(prevText(state, state.doc.lines) ?? 1).to).bottom;
    }
    const box = view.scrollDOM.getBoundingClientRect();
    const col = column(view);
    const left = col.left + (place.level + place.box) * LEVEL_PX;
    Object.assign(drag.line.style, {
      left: `${left - box.left + view.scrollDOM.scrollLeft}px`,
      top: `${view.documentTop + y - box.top + view.scrollDOM.scrollTop - 1}px`,
      width: `${Math.max(40, col.right - left)}px`,
    });
    drag.line.dataset.level = String(place.level);
  }

  released(e) {
    const { press, drag, view } = this;
    if (!press) return;
    this.pointer = { x: e.clientX, y: e.clientY };
    if (!drag) {
      this.press = null;
      if (Math.hypot(e.clientX - press.x, e.clientY - press.y) < 4) this.showMenu();
      return;
    }
    const box = (drag.note ?? view).scrollDOM.getBoundingClientRect();
    // Let go outside the note: nothing moves.
    const outside = e.clientX < box.left || e.clientX > box.right || e.clientY < box.top || e.clientY > box.bottom;
    if (drag.host) {
      const found = outside || view.state.readOnly ? null : this.across();
      this.cancelDrag();
      found?.run();
      return;
    }
    const place = outside || view.state.readOnly ? null : this.dropAt();
    const picked = Boolean(view.state.field(blockSelection, false));
    this.cancelDrag();
    if (!place) return;
    const spec = moveBlocks(view.state, place.range.first, place.range.last, { before: place.before, indent: place.indent });
    if (runBlocks(view, spec, picked)) view.focus();
  }

  cancelDrag() {
    const { drag } = this;
    this.press = null;
    this.drag = null;
    this.dom.classList.remove('is-dragging');
    window.removeEventListener('keydown', this.onEscape, true);
    if (!drag) return;
    cancelAnimationFrame(drag.frame);
    drag.ghost.remove();
    drag.line.remove();
    this.hide();
  }

  update(update) {
    this.checkPlus(update);
    if (update.docChanged) {
      if (this.drag) {
        this.drag.from = update.changes.mapPos(this.drag.from, 1);
        this.drag.to = update.changes.mapPos(this.drag.to, 1);
      }
      if (this.block !== null) this.block = update.changes.mapPos(this.block, 1);
      this.hide();
    } else if (update.state.readOnly) {
      this.hide();
    } else if (update.geometryChanged && !this.dom.hidden) {
      this.place();
    }
  }

  destroy() {
    this.gone = true;
    this.menu?.close(false);
    this.cancelDrag();
    this.view.scrollDOM.removeEventListener('pointermove', this.onMove);
    this.view.scrollDOM.removeEventListener('pointerleave', this.onLeave);
    this.view.contentDOM.removeEventListener('keydown', this.onKey);
    this.dom.remove();
  }
}

/** A click under a last block that is no text starts a paragraph there. */
const clickBelow = EditorView.domEventHandlers({
  mousedown(e, view) {
    if (e.button !== 0 || e.shiftKey || e.ctrlKey || e.metaKey || e.altKey) return false;
    const last = view.lineBlockAt(view.state.doc.length);
    if (e.clientY <= view.documentTop + last.bottom) return false;
    const spec = insertAtEnd(view.state);
    if (!spec) return false;
    e.preventDefault();
    dispatchBlock(view, spec);
    view.focus();
    return true;
  },
});

export const blockGutterExtension = [ViewPlugin.fromClass(BlockHandles), clickBelow, EditorView.editorAttributes.of({ class: 'nd-has-handles' })];
