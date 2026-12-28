/**
 * Columns and tabs of a page, drawn: the block widget around the editors of `panes.js`, with the
 * handles, menus, the borders that set widths and the tab strip.
 */

import { isolateHistory } from '@codemirror/commands';
import { EditorView, WidgetType, runScopeHandlers } from '@codemirror/view';
import {
  MAX_COLUMNS, addPane, containers, duplicatePane, movePane, removePane, renamePane, resize,
  setWidths, shares, unwrapContainer,
} from './containers.js';
import {
  Slot, blockOfWrap, estimate, knownHeights, paneController, setTab, shownTab,
} from './panes.js';
import { blockEdit, deleteBlocks, dispatchBlock, duplicateBlocks, moveStep } from './block-commands.js';
import { selectBlocks } from './block-select.js';
import { popup } from './table-view.js';

const element = (tag, cls, text) => {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
};

function button(parent, cls, text, title) {
  const el = parent.appendChild(element('button', cls, text));
  el.type = 'button';
  el.title = title;
  el.setAttribute('aria-label', title);
  // The editor keeps the focus and its selection.
  el.addEventListener('mousedown', (e) => e.preventDefault());
  return el;
}

// ---------------------------------------------------------------------------
// Changing a block
// ---------------------------------------------------------------------------

/**
 * One step of the note: `changes(doc, block)` of the block `wrap` draws. `pane` is where the
 * cursor goes afterwards (an index among the panes there are then).
 */
export function changeBlock(view, wrap, changes, pane = null) {
  const block = !view.state.readOnly && blockOfWrap(view, wrap);
  if (!block) return false;
  const set = view.state.changes(changes(view.state.doc, block));
  if (set.empty) return false;
  const spec = {
    changes: set,
    userEvent: 'input.pane',
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
  };
  const from = set.mapPos(block.from, -1);
  const next = containers(set.apply(view.state.doc)).find((b) => b.from === from);
  if (next && pane !== null) {
    const index = Math.max(0, Math.min(next.panes.length - 1, pane));
    spec.selection = { anchor: next.panes[index].to };
    spec.scrollIntoView = true;
    if (next.type === 'tabs') spec.effects = setTab.of({ pos: from, index });
  } else if (!next) spec.selection = { anchor: from };
  view.focus();
  dispatchBlock(view, spec);
  return true;
}

/** Show tab `index`; the cursor, if it is in the block, goes along. */
export function showTab(view, wrap, index) {
  const block = blockOfWrap(view, wrap);
  const pane = block?.panes[index];
  if (!pane) return;
  view.dispatch({ selection: { anchor: pane.from }, effects: setTab.of({ pos: block.from, index }), userEvent: 'select' });
}

const onBlock = (view, wrap, command) => () => {
  const block = blockOfWrap(view, wrap);
  const spec = block && command(view.state, block.open, block.close);
  view.focus();
  if (spec) dispatchBlock(view, spec);
};

const equalWidths = (view, wrap) => changeBlock(view, wrap, (doc, b) => setWidths(doc, b, b.panes.map(() => null)));

/** The menu of the whole block. */
function blockMenu(view, wrap, anchor) {
  const block = blockOfWrap(view, wrap);
  if (!block) return;
  const columns = block.type === 'columns';
  const locked = view.state.readOnly;
  const up = !locked && moveStep(view.state, block.open, block.close, -1);
  const down = !locked && moveStep(view.state, block.open, block.close, 1);
  popup(view, anchor, [
    ['Select', () => {
      const now = blockOfWrap(view, wrap);
      view.focus();
      if (now) selectBlocks(view, now.open);
    }],
    null,
    ['Move up', up && onBlock(view, wrap, (s, a, b) => moveStep(s, a, b, -1))],
    ['Move down', down && onBlock(view, wrap, (s, a, b) => moveStep(s, a, b, 1))],
    ['Duplicate', !locked && onBlock(view, wrap, duplicateBlocks)],
    columns && ['Equal widths', !locked && block.panes.some((p) => p.width) && (() => equalWidths(view, wrap))],
    [`Turn ${block.type} into plain blocks`, !locked && (() => changeBlock(view, wrap, unwrapContainer))],
    null,
    ['Delete', !locked && onBlock(view, wrap, deleteBlocks), { danger: true }],
  ].filter((x) => x !== false), columns ? 'Columns' : 'Tabs');
}

/** The menu of one column or tab. */
function paneMenu(view, wrap, anchor, index, rename) {
  const block = blockOfWrap(view, wrap);
  if (!block || view.state.readOnly) return;
  const columns = block.type === 'columns';
  const count = block.panes.length;
  const full = columns && count >= MAX_COLUMNS;
  const what = columns ? 'column' : 'tab';
  const add = (at) => () => changeBlock(view, wrap, (doc, b) => addPane(doc, b, at, '', columns ? {} : { name: `Tab ${count + 1}` }), at);
  const move = (to) => () => changeBlock(view, wrap, (doc, b) => movePane(doc, b, index, to), to);
  popup(view, anchor, [
    rename && ['Rename', rename],
    columns ? ['Add column left', !full && add(index)] : ['Add tab', add(count)],
    columns && ['Add column right', !full && add(index + 1)],
    ['Move left', index > 0 && move(index - 1)],
    ['Move right', index < count - 1 && move(index + 1)],
    ['Duplicate', !full && (() => changeBlock(view, wrap, (doc, b) => duplicatePane(doc, b, index), index + 1))],
    columns && ['Equal widths', block.panes.some((p) => p.width) && (() => equalWidths(view, wrap))],
    null,
    [`Turn ${block.type} into plain blocks`, () => changeBlock(view, wrap, unwrapContainer)],
    [`Delete ${what}`, () => changeBlock(view, wrap, (doc, b) => removePane(doc, b, index), Math.max(0, index - 1)), { danger: true }],
  ].filter((x) => x !== false && x !== undefined), columns ? 'Column' : 'Tab');
}

// ---------------------------------------------------------------------------
// Widths
// ---------------------------------------------------------------------------

/** The border between columns `i` and `i + 1`: dragged it sets widths, pressed twice they are equal. */
function border(view, wrap, row, i) {
  const el = element('div', 'nd-col-resize');
  el.setAttribute('role', 'separator');
  el.setAttribute('aria-orientation', 'vertical');
  el.setAttribute('aria-label', 'Column width');
  el.tabIndex = 0;
  el.title = 'Drag to set the width, double-click for equal columns';
  let press = null;
  const grow = (widths) => shares(widths).forEach((w, c) => {
    row.querySelectorAll(':scope > .nd-column2')[c].style.flexGrow = String(w);
  });
  const stop = (save) => {
    if (!press) return;
    const { now, widths } = press;
    press = null;
    el.classList.remove('is-dragging');
    if (save && now) changeBlock(view, wrap, (doc, b) => setWidths(doc, b, now));
    else grow(widths);
  };
  el.addEventListener('pointerdown', (e) => {
    const block = blockOfWrap(view, wrap);
    if (e.button !== 0 || view.state.readOnly || !block) return;
    e.preventDefault();
    const columns = row.querySelectorAll(':scope > .nd-column2');
    const total = [...columns].reduce((a, c) => a + c.getBoundingClientRect().width, 0);
    press = { x: e.clientX, total, widths: block.panes.map((p) => p.width), now: null };
    el.classList.add('is-dragging');
    try { el.setPointerCapture(e.pointerId); } catch (_err) { /* a synthetic pointer */ }
  });
  el.addEventListener('pointermove', (e) => {
    if (!press || Math.abs(e.clientX - press.x) < 3) return;
    press.now = resize(press.widths, i, ((e.clientX - press.x) / press.total) * 100);
    grow(press.now);
  });
  el.addEventListener('pointerup', () => stop(true));
  el.addEventListener('pointercancel', () => stop(false));
  el.addEventListener('dblclick', (e) => {
    e.preventDefault();
    equalWidths(view, wrap);
  });
  el.addEventListener('keydown', (e) => {
    const step = e.key === 'ArrowLeft' ? -5 : e.key === 'ArrowRight' ? 5 : 0;
    const block = blockOfWrap(view, wrap);
    if (!step || !block || view.state.readOnly) return;
    e.preventDefault();
    const next = resize(block.panes.map((p) => p.width), i, step);
    const set = view.state.changes(setWidths(view.state.doc, block, next));
    if (!set.empty) dispatchBlock(view, { changes: set, userEvent: 'input.pane', annotations: blockEdit.of(true) });
    row.querySelectorAll(':scope > .nd-col-resize')[i]?.focus();
  });
  return el;
}

// ---------------------------------------------------------------------------
// The tab strip
// ---------------------------------------------------------------------------

/** Type the new name of tab `index` in its place. */
function renaming(view, wrap, index) {
  const list = wrap.querySelector('[role="tablist"]');
  const tab = list?.children[index];
  const block = blockOfWrap(view, wrap);
  if (!tab || !block || view.state.readOnly || list.querySelector('input')) return;
  const input = element('input', 'nd-tab-name');
  input.value = block.panes[index].name;
  input.setAttribute('aria-label', 'Tab name');
  input.size = Math.max(6, input.value.length);
  let done = false;
  const finish = (save) => {
    if (done) return;
    done = true;
    const name = input.value.trim();
    input.replaceWith(tab);
    if (save && name && name !== block.panes[index].name) {
      changeBlock(view, wrap, (doc, b) => renamePane(b, index, name));
    }
    wrap.querySelector('[role="tablist"]')?.children[index]?.focus();
  };
  input.addEventListener('keydown', (e) => {
    e.stopPropagation();
    if (e.key === 'Enter' && !e.isComposing) finish(true);
    else if (e.key === 'Escape') finish(false);
  });
  input.addEventListener('blur', () => finish(true));
  tab.replaceWith(input);
  input.focus();
  input.select();
}

function tabButton(view, wrap) {
  const tab = element('button', 'nd-tab');
  tab.type = 'button';
  tab.setAttribute('role', 'tab');
  const index = () => [...tab.parentNode.children].indexOf(tab);
  const select = (i) => {
    showTab(view, wrap, i);
    wrap.querySelector('[role="tablist"]')?.children[i]?.focus();
  };
  const menu = () => paneMenu(view, wrap, tab, index(), () => renaming(view, wrap, index()));
  let press = null;
  let line = null;
  const stop = () => {
    press = null;
    line?.remove();
    line = null;
  };
  /** The place among the tabs under the pointer. */
  const over = (x) => [...tab.parentNode.children].filter((t) => {
    const r = t.getBoundingClientRect();
    return x > r.left + r.width / 2;
  }).length;
  tab.addEventListener('mousedown', (e) => e.preventDefault());
  tab.addEventListener('pointerdown', (e) => {
    if (e.button !== 0) return;
    press = { x: e.clientX, dragged: false };
    try { tab.setPointerCapture(e.pointerId); } catch (_err) { /* a synthetic pointer */ }
  });
  tab.addEventListener('pointermove', (e) => {
    if (!press || view.state.readOnly) return;
    if (!press.dragged && Math.abs(e.clientX - press.x) < 5) return;
    press.dragged = true;
    const list = tab.parentNode;
    line ??= list.parentNode.appendChild(element('div', 'nd-tab-dropline'));
    const at = over(e.clientX);
    const other = list.children[Math.min(at, list.children.length - 1)].getBoundingClientRect();
    const bar = list.parentNode.getBoundingClientRect();
    line.style.left = `${(at < list.children.length ? other.left : other.right) - bar.left - 1}px`;
    press.to = at;
  });
  tab.addEventListener('pointerup', (e) => {
    if (!press) return;
    const { dragged, to } = press;
    stop();
    const from = index();
    if (!dragged) {
      select(from);
      return;
    }
    e.preventDefault();
    const target = to > from ? to - 1 : to;
    if (target !== from) changeBlock(view, wrap, (doc, b) => movePane(doc, b, from, target), target);
  });
  tab.addEventListener('pointercancel', stop);
  // From the keyboard; the pointer's click is handled when it is let go.
  tab.addEventListener('click', (e) => {
    if (e.detail === 0) select(index());
  });
  tab.addEventListener('dblclick', () => renaming(view, wrap, index()));
  tab.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    menu();
  });
  tab.addEventListener('keydown', (e) => {
    // Undo, save and find of the note work from the strip too.
    if ((e.ctrlKey || e.metaKey) && ['z', 'y', 'e', 's', 'f'].includes(e.key.toLowerCase())) {
      if (runScopeHandlers(view, e, 'editor')) e.preventDefault();
      return;
    }
    const count = tab.parentNode.children.length;
    const i = index();
    const to = { ArrowLeft: (i + count - 1) % count, ArrowRight: (i + 1) % count, Home: 0, End: count - 1 }[e.key];
    if (to !== undefined) select(to);
    else if (e.key === 'F2') renaming(view, wrap, i);
    else if (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey)) menu();
    else if (e.key === 'ArrowDown' || e.key === 'Enter') {
      view.focus();
      showTab(view, wrap, i);
    } else return;
    e.preventDefault();
  });
  return tab;
}

function drawTabs(view, wrap, names, active) {
  const list = wrap.querySelector('[role="tablist"]');
  if (list.querySelector('input')) return;
  while (list.children.length > names.length) list.lastElementChild.remove();
  names.forEach((name, i) => {
    const tab = list.children[i] ?? list.appendChild(tabButton(view, wrap));
    tab.textContent = name || 'Untitled';
    tab.setAttribute('aria-selected', String(i === active));
    tab.tabIndex = i === active ? 0 : -1;
  });
}

// ---------------------------------------------------------------------------
// The widget
// ---------------------------------------------------------------------------

export class ContainerWidget extends WidgetType {
  /** `side`: the widths of columns or the names of tabs; `active`: the shown tab. */
  constructor({ type, texts, side, active, readOnly, dark, from }) {
    super();
    Object.assign(this, { type, texts, side, active, readOnly, dark, from });
  }

  eq(other) {
    return other.type === this.type && other.readOnly === this.readOnly && other.dark === this.dark
      && other.active === this.active && other.texts.length === this.texts.length
      && other.texts.every((t, i) => t === this.texts[i] && other.side[i] === this.side[i]);
  }

  get estimatedHeight() {
    const height = (text) => knownHeights.get(text) ?? estimate(text);
    return this.type === 'tabs'
      ? height(this.texts[this.active]) + 40
      : Math.max(...this.texts.map(height)) + 16;
  }

  toDOM(view) {
    const columns = this.type === 'columns';
    const wrap = element('div', `nd-block-space nd-panes ${columns ? 'nd-cols' : 'nd-tabs2'}`);
    wrap.contentEditable = 'false';
    // The panes' editors are made before the block is on the page, and diagrams ask for the theme.
    wrap.dataset.theme = this.dark ? 'dark' : 'light';
    const holder = { view, type: this.type, slots: [], readOnly: this.readOnly, dark: this.dark };
    wrap.ndPanes = holder;
    const controller = view.plugin(paneController);
    const slot = (host, index, from) => {
      const made = new Slot(view, wrap, host, index, this.texts[index], from);
      holder.slots.push(made);
      // Below the last line of a short column: its end.
      host.parentNode.addEventListener('mousedown', (e) => {
        if ((e.target !== host && e.target !== host.parentNode) || e.button !== 0) return;
        e.preventDefault();
        const sub = made.mount();
        sub.focus();
        sub.dispatch({ selection: { anchor: sub.state.doc.length }, userEvent: 'select.pointer' });
      });
      if (controller) controller.add(made);
      else made.mount();
    };
    let block = null;
    const from = (i) => {
      block ??= containers(view.state.doc).find((b) => b.from === this.from);
      return block?.panes[i]?.from ?? null;
    };
    if (columns) {
      const row = wrap.appendChild(element('div', 'nd-row'));
      const widths = shares(this.side);
      this.texts.forEach((_text, i) => {
        if (i) row.appendChild(border(view, wrap, row, i - 1));
        const column = row.appendChild(element('div', 'nd-column2'));
        column.style.flexGrow = String(widths[i]);
        if (!this.readOnly) {
          const handle = button(column, 'nd-pane-handle nd-col-handle', '\u22ef', 'Column menu');
          handle.addEventListener('click', () => paneMenu(view, wrap, handle, i));
        }
        slot(column.appendChild(element('div', 'nd-pane')), i, from(i));
      });
    } else {
      const bar = wrap.appendChild(element('div', 'nd-tabbar'));
      bar.appendChild(element('div', 'nd-tablist')).setAttribute('role', 'tablist');
      if (!this.readOnly) {
        const add = button(bar, 'nd-pane-handle nd-tab-add', '+', 'Add a tab');
        add.addEventListener('click', () => {
          const count = blockOfWrap(view, wrap)?.panes.length ?? 0;
          changeBlock(view, wrap, (doc, b) => addPane(doc, b, count, '', { name: `Tab ${count + 1}` }), count);
        });
      }
      drawTabs(view, wrap, this.side, this.active);
      const panel = wrap.appendChild(element('div', 'nd-tabpanel'));
      panel.setAttribute('role', 'tabpanel');
      slot(panel.appendChild(element('div', 'nd-pane')), this.active, from(this.active));
    }
    const menu = button(wrap, 'nd-pane-handle nd-container-handle', '\u22ee\u22ee', columns ? 'Columns menu' : 'Tabs menu');
    menu.addEventListener('click', () => blockMenu(view, wrap, menu));
    queueMicrotask(() => wrap.isConnected && view.plugin(paneController)?.schedule());
    return wrap;
  }

  updateDOM(wrap, view) {
    const holder = wrap.ndPanes;
    if (!holder || holder.view !== view || holder.type !== this.type || holder.readOnly !== this.readOnly
      || holder.dark !== this.dark) return false;
    if (this.type === 'columns') {
      if (holder.slots.length !== this.texts.length) return false;
      const widths = shares(this.side);
      wrap.querySelectorAll(':scope > .nd-row > .nd-column2').forEach((column, i) => {
        column.style.flexGrow = String(widths[i]);
        holder.slots[i].setText(this.texts[i]);
      });
    } else {
      drawTabs(view, wrap, this.side, this.active);
      holder.slots[0].setText(this.texts[this.active], this.active);
    }
    return true;
  }

  destroy(wrap) {
    const holder = wrap.ndPanes;
    if (!holder) return;
    const had = wrap.contains(document.activeElement);
    const { view } = holder;
    holder.slots.forEach((slot) => slot.release());
    holder.slots = [];
    wrap.ndPanes = null;
    // Typing goes on in the note, which brings the pane back.
    if (had) queueMicrotask(() => view.dom.isConnected && view.focus());
  }

  ignoreEvent() {
    return true;
  }
}

/** The widget of `block` as the note has it. */
export function containerWidget(state, block) {
  const columns = block.type === 'columns';
  return new ContainerWidget({
    type: block.type,
    texts: block.panes.map((p) => state.doc.sliceString(p.from, p.to)),
    side: block.panes.map((p) => (columns ? p.width : p.name)),
    active: columns ? 0 : shownTab(state, block),
    readOnly: state.readOnly,
    dark: state.facet(EditorView.darkTheme),
    from: block.from,
  });
}
