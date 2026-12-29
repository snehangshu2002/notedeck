/**
 * Comments in the editor: where each one is, how it is marked, and how a new one is asked for.
 * The note's text is never changed; the app keeps the comments (`anchor.js` says how a place is
 * remembered).
 *
 * The note's editor holds the places and moves them with every change. The editors of columns,
 * tabs and table cells only draw what the note's editor says is in their part of the text.
 */

import { ChangeSet, EditorState, Facet, StateEffect, StateField } from '@codemirror/state';
import { Decoration, EditorView, ViewPlugin, keymap, layer } from '@codemirror/view';
import { invertedEffects } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';
import { makeAnchor, resolve, sourceRange, visibleRange, visibleText } from './anchor.js';
import { noteIds } from './blockids.js';
import { blockOfLine, blockSelection, selectedLines } from './blocks.js';
import { idOf } from './block-commands.js';
import { paneAt } from './containers.js';
import { setTab } from './panes.js';
import { cellTarget } from './table-view.js';
import { rowLine, splitRow } from './tables.js';

/** The id of the comment that is being written. */
export const DRAFT = 'draft';
/** Longest text remembered of a commented block. */
const BLOCK_QUOTE = 200;

/** The text was read again (from disk): places are looked up anew, not carried over. */
export const rereadText = StateEffect.define();

/** What the app hears: `onComment(anchor)`, `onOpen(id)`, `onPlaces([{id, pos}])`. */
export const commentHooks = Facet.define({ combine: (values) => values[0] ?? {} });

const setItems = StateEffect.define(); // Map id -> item
const setActive = StateEffect.define();
const putBack = StateEffect.define({
  map: (value, changes) => new Map([...value].map(([id, r]) => [id, r && mapRange(changes, r)])),
});

function mapRange(changes, { from, to }) {
  // Nothing of it is left, though something may stand in its place.
  let gone = false;
  changes.iterChangedRanges((a, b) => {
    if (b > a && a <= from && b >= to) gone = true;
  });
  if (gone) return null;
  const a = changes.mapPos(from, 1);
  const b = changes.mapPos(to, -1);
  return a < b ? { from: a, to: b } : null;
}

/** The changes of `tr` without what they leave as it was: a table row written again, say. */
function narrowed(tr) {
  const specs = [];
  tr.changes.iterChanges((fromA, toA, _b, _c, inserted) => {
    const old = tr.startState.doc.sliceString(fromA, toA);
    const now = inserted.toString();
    let a = 0;
    while (a < old.length && a < now.length && old[a] === now[a]) a++;
    let b = 0;
    while (b < old.length - a && b < now.length - a && old[old.length - 1 - b] === now[now.length - 1 - b]) b++;
    specs.push({ from: fromA + a, to: toA - b, insert: now.slice(a, now.length - b) });
  });
  return ChangeSet.of(specs, tr.startState.doc.length);
}

// ---------------------------------------------------------------------------
// Places
// ---------------------------------------------------------------------------

/** The block on line `n` as `{from, to, id}`; in a column or tab the block of its text. */
function blockSpan(state, n) {
  const pos = state.doc.line(n).from;
  const inside = paneAt(state.doc, pos);
  if (inside) {
    const { from, to } = inside.pane;
    const part = EditorState.create({ doc: state.sliceDoc(from, to), extensions: [markdown({ extensions: [GFM] })] });
    const found = blockSpan(part, part.doc.lineAt(Math.max(0, pos - from)).number);
    return found && { from: from + found.from, to: from + found.to, id: found.id };
  }
  const block = blockOfLine(state, n);
  if (!block) return null;
  const { doc } = state;
  return { from: doc.line(block.first).from, to: doc.line(Math.min(doc.lines, block.last)).to, id: idOf(state, block) || '' };
}

/** The anchor of a comment on the text `from`..`to`, or on the whole block `from`..`to`. */
export function anchorOf(state, from, to, kind = 'text') {
  if (kind === 'page') return { kind, quote: '', before: '', after: '', pos: 0, block: '' };
  const block = blockSpan(state, state.doc.lineAt(from).number);
  const anchor = makeAnchor(visibleText(state.doc.toString()), from, to, block?.id);
  if (!anchor) return null;
  if (kind === 'block') {
    anchor.kind = 'block';
    anchor.quote = anchor.quote.slice(0, BLOCK_QUOTE).replace(/[\ud800-\udbff]$/, '').trimEnd();
    delete anchor.tail;
    delete anchor.len;
  }
  return anchor;
}

/** Where `anchor` is: `{from, to}` of the source, or null. */
export function findAnchor(state, anchor, live = false) {
  if (anchor.kind === 'page') return null;
  const v = visibleText(state.doc.toString());
  const line = anchor.block ? noteIds(state.doc).get(anchor.block) : undefined;
  const block = line ? blockSpan(state, line) : null;
  if (anchor.kind === 'block' && block) return { from: block.from, to: block.to };
  const found = resolve(v, anchor, { block: block && visibleRange(v, block.from, block.to), live });
  if (!found) return null;
  const range = sourceRange(v, found);
  if (anchor.kind !== 'block') return range;
  const span = blockSpan(state, state.doc.lineAt(range.from).number);
  return span && { from: span.from, to: span.to };
}

export const commentField = StateField.define({
  create: () => ({ items: new Map(), active: null }),
  update(value, tr) {
    let { items, active } = value;
    let changed = false;
    const edit = () => {
      if (!changed) items = new Map(items);
      changed = true;
    };
    const reread = tr.effects.some((e) => e.is(rereadText));
    if (tr.docChanged && items.size) {
      // What is typed or pasted over words takes their place; what a command writes again keeps
      // what it leaves as it was.
      const byHand = ['input.type', 'input.paste', 'input.complete', 'delete'].some((e) => tr.isUserEvent(e));
      const changes = byHand ? tr.changes : narrowed(tr);
      for (const [id, item] of value.items) {
        if (item.anchor.kind === 'page') continue;
        let range = null;
        let { anchor } = item;
        if (!reread && item.range) {
          range = mapRange(changes, item.range);
          // About to go: remember it as it was, to know it again where it turns up.
          if (!range) anchor = anchorOf(tr.startState, item.range.from, item.range.to, anchor.kind) ?? anchor;
        }
        if (!range) range = findAnchor(tr.state, anchor, !reread);
        if (range?.from !== item.range?.from || range?.to !== item.range?.to || anchor !== item.anchor) {
          edit();
          items.set(id, { ...item, anchor, range });
        }
      }
    }
    for (const e of tr.effects) {
      if (e.is(setItems)) {
        items = e.value;
        changed = true;
      } else if (e.is(setActive)) active = e.value;
      else if (e.is(putBack)) {
        for (const [id, range] of e.value) {
          const item = items.get(id);
          if (item && range) {
            edit();
            items.set(id, { ...item, range });
          }
        }
      }
    }
    return changed || active !== value.active ? { items, active } : value;
  },
});

/** Undo puts the places back where they were, not only the text. */
const undoPlaces = invertedEffects.of((tr) => {
  const field = tr.docChanged && tr.startState.field(commentField, false);
  if (!field || !field.items.size) return [];
  const touched = new Map();
  for (const [id, { range }] of field.items) {
    if (range && tr.changes.touchesRange(range.from, range.to)) touched.set(id, range);
  }
  return touched.size ? [putBack.of(touched)] : [];
});

/** The items of the note that are marked, with whether each is the active one. */
function marked(state) {
  const field = state.field(commentField, false);
  const out = [];
  for (const [id, item] of field?.items ?? []) {
    const active = id === field.active || id === DRAFT;
    if (item.range && (!item.resolved || active)) out.push({ id, active, kind: item.anchor.kind, ...item.range });
  }
  return out;
}

const textMark = ({ id, active }) => Decoration.mark({
  class: `nd-comment${active ? ' is-active' : ''}`,
  attributes: { 'data-comment': id },
});

/** The decorations of `marks` in a text of `doc` that begins at `start` of the note. */
function decorations(doc, marks, start = 0) {
  const out = [];
  const lines = new Map();
  for (const mark of marks) {
    const from = Math.max(0, mark.from - start);
    const to = Math.min(doc.length, mark.to - start);
    if (from >= to) continue;
    if (mark.kind === 'text') out.push(textMark(mark).range(from, to));
    else {
      for (let n = doc.lineAt(from).number; n <= doc.lineAt(to).number; n++) {
        lines.set(doc.line(n).from, lines.get(doc.line(n).from) || mark.active);
      }
    }
  }
  for (const [at, active] of lines) out.push(Decoration.line({ class: `nd-comment-block${active ? ' is-active' : ''}` }).range(at));
  return Decoration.set(out, true);
}

const noteDecorations = EditorView.decorations.compute([commentField], (state) => decorations(state.doc, marked(state)));

// ---------------------------------------------------------------------------
// The button beside a commented block, and clicks
// ---------------------------------------------------------------------------

const BUBBLE = '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"><path d="M2.5 3.5h11v7.5H7l-3 2.5V11H2.5z"/></svg>';

class BlockMarker {
  constructor(id, left, top, height, active, open) {
    Object.assign(this, { id, left, top, height, active, open });
  }

  eq(other) {
    return ['id', 'left', 'top', 'height', 'active'].every((k) => this[k] === other[k]);
  }

  draw() {
    const el = document.createElement('div');
    el.className = `nd-comment-bar${this.active ? ' is-active' : ''}`;
    el.dataset.comment = this.id;
    const button = el.appendChild(document.createElement('button'));
    button.type = 'button';
    button.title = 'Show the comment on this block';
    button.setAttribute('aria-label', button.title);
    button.innerHTML = BUBBLE;
    button.addEventListener('mousedown', (e) => {
      e.preventDefault();
      e.stopPropagation();
    });
    button.addEventListener('click', () => this.open(this.id));
    this.place(el);
    return el;
  }

  update(el, old) {
    if (old.id !== this.id) return false;
    el.classList.toggle('is-active', this.active);
    this.place(el);
    return true;
  }

  place(el) {
    Object.assign(el.style, { left: `${this.left}px`, top: `${this.top}px`, height: `${this.height}px` });
  }
}

/** The bars of the commented blocks of the editor `view`; `marks(view)`: what is in its text. */
const blockBars = (marks, open) => layer({
  above: true,
  class: 'nd-comment-layer',
  update: () => true,
  markers(view) {
    const blocks = marks(view).filter((m) => m.kind === 'block');
    if (!blocks.length) return [];
    const scroller = view.scrollDOM.getBoundingClientRect();
    const content = view.contentDOM.getBoundingClientRect();
    const right = content.right - (parseFloat(getComputedStyle(view.contentDOM).paddingRight) || 0);
    const left = right - scroller.left + view.scrollDOM.scrollLeft + 4;
    const base = view.documentTop - scroller.top + view.scrollDOM.scrollTop;
    return blocks.map((m) => {
      const first = view.lineBlockAt(m.from);
      const last = view.lineBlockAt(m.to);
      return new BlockMarker(m.id, Math.round(left), Math.round(base + first.top), Math.round(last.bottom - first.top), m.active, open);
    });
  },
});

/** Show the thread that was clicked; where several overlap, the next one of them each time. */
function clicked(note, target) {
  const ids = [];
  for (let el = target.closest?.('[data-comment]'); el; el = el.parentElement?.closest('[data-comment]')) ids.push(el.dataset.comment);
  if (!ids.length) return;
  const now = ids.indexOf(note.state.field(commentField).active);
  const id = ids[(now + 1) % ids.length];
  if (id !== DRAFT) note.state.facet(commentHooks).onOpen?.(id);
}

const clicks = (note) => EditorView.domEventHandlers({
  click(event, view) {
    if (event.target instanceof Element && view.state.selection.main.empty) clicked(note(view), event.target);
    return false;
  },
});

// ---------------------------------------------------------------------------
// Columns, tabs and table cells
// ---------------------------------------------------------------------------

/** Where the note's text `from`..`to` is within `source`, which holds a copy of it: by its words. */
function within(noteText, range, cell, source) {
  const want = visibleText(noteText.slice(Math.max(range.from, cell.from), Math.min(range.to, cell.to))).text;
  if (!want) return null;
  const about = visibleText(noteText.slice(cell.from, Math.max(cell.from, range.from))).text.length;
  const v = visibleText(source);
  let best = null;
  for (let i = v.text.indexOf(want); i >= 0; i = v.text.indexOf(want, i + 1)) {
    if (best === null || Math.abs(i - about) < Math.abs(best - about)) best = i;
  }
  return best === null ? null : sourceRange(v, { i: best, j: best + want.length });
}

/** The place in the note of cell `c` of row `r` of the table that starts on line `first`. */
function cellSpan(doc, first, r, c) {
  const n = first + rowLine(r);
  if (n > doc.lines) return null;
  const line = doc.line(n);
  const row = splitRow(line.text);
  const from = line.from + (row.starts[c] ?? line.length);
  return { from, to: Math.min(line.to, from + (row.segs[c] ?? '').length) };
}

const overlapping = (marks, span) => marks.filter((m) => m.from < span.to && m.to > span.from);

/** Said to the editors of columns, tabs and cells when the comments change. */
const redraw = StateEffect.define();

/** What an editor of a part of the note draws; `marks(sub)` in places of its own. */
function partPlugin(marks) {
  return ViewPlugin.fromClass(class {
    constructor(view) {
      this.decorations = this.build(view);
    }

    update(update) {
      if (update.docChanged || update.transactions.some((tr) => tr.effects.some((e) => e.is(redraw)))) {
        this.decorations = this.build(update.view);
      }
    }

    build(view) {
      return decorations(view.state.doc, marks(view));
    }
  }, { decorations: (v) => v.decorations });
}

const commentKey = (note) => keymap.of([{
  key: 'Mod-Shift-m',
  preventDefault: true,
  run: (view) => requestComment(note(view)),
}]);

/** For the editor of a column or tab of the note `main`. */
export function commentsPane(main) {
  const marks = (sub) => {
    const start = sub.ndSlot?.from;
    if (start === undefined || start === null) return [];
    return marked(main.state)
      .filter((m) => m.from >= start && m.from <= start + sub.state.doc.length)
      .map((m) => ({ ...m, from: m.from - start, to: Math.min(sub.state.doc.length, m.to - start) }));
  };
  return [partPlugin(marks), blockBars(marks, (id) => main.state.facet(commentHooks).onOpen?.(id)),
    clicks(() => main), commentKey(() => main)];
}

/** For the editor of a table cell of the note `main`. */
export function commentsCell(main) {
  const marks = (sub) => {
    const target = cellTarget(main.state);
    const span = target && cellSpan(main.state.doc, target.table.first, target.r, target.c);
    if (!span) return [];
    const note = main.state.doc.toString();
    const text = sub.state.doc.toString();
    return overlapping(marked(main.state), span).filter((m) => m.kind === 'text').flatMap((m) => {
      const found = within(note, m, span, text);
      return found ? [{ ...m, ...found }] : [];
    });
  };
  return [partPlugin(marks), clicks(() => main), commentKey(() => main)];
}

/** Wrap the text of `el` at the words `range` of its visible text. */
function wrapWords(el, want, about, mark) {
  const nodes = [];
  const walker = el.ownerDocument.createTreeWalker(el, 4 /* text */);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) nodes.push(node);
  let text = '';
  const at = [];
  for (const node of nodes) {
    for (let i = 0; i < node.data.length; i++) {
      const space = /\s/.test(node.data[i]);
      if (space && (!text || text.endsWith(' '))) continue;
      text += space ? ' ' : node.data[i];
      at.push([node, i]);
    }
  }
  let best = null;
  for (let i = text.indexOf(want); i >= 0; i = text.indexOf(want, i + 1)) {
    if (best === null || Math.abs(i - about) < Math.abs(best - about)) best = i;
  }
  if (best === null) return;
  const parts = new Map();
  for (const [node, i] of at.slice(best, best + want.length)) {
    const part = parts.get(node);
    parts.set(node, part ? [part[0], i + 1] : [i, i + 1]);
  }
  for (const [node, [a, b]] of parts) {
    const middle = node.splitText(a);
    middle.splitText(b - a);
    const span = el.ownerDocument.createElement('span');
    span.className = `nd-comment${mark.active ? ' is-active' : ''}`;
    span.dataset.comment = mark.id;
    span.dataset.cellMark = '';
    middle.replaceWith(span);
    span.appendChild(middle);
  }
}

/** The drawn cells of the tables: their words are not the editor's, so they are wrapped here. */
function markTables(view) {
  const marks = marked(view.state).filter((m) => m.kind === 'text');
  const note = view.state.doc.toString();
  for (const wrap of view.contentDOM.querySelectorAll('.nd-table2')) {
    for (const old of wrap.querySelectorAll('[data-cell-mark]')) {
      const parent = old.parentNode;
      old.replaceWith(...old.childNodes);
      parent.normalize();
    }
    if (!marks.length) continue;
    const first = view.state.doc.lineAt(view.posAtDOM(wrap)).number;
    for (const td of wrap.querySelectorAll('[data-r][data-c]')) {
      if (td.classList.contains('is-editing')) continue;
      const span = cellSpan(view.state.doc, first, Number(td.dataset.r), Number(td.dataset.c));
      if (!span) continue;
      for (const m of overlapping(marks, span)) {
        const want = visibleText(note.slice(Math.max(m.from, span.from), Math.min(m.to, span.to))).text;
        const about = visibleText(note.slice(span.from, Math.max(span.from, m.from))).text.length;
        if (want) wrapWords(td, want, about, m);
      }
    }
  }
}

/** The editors of the columns and tabs that are made already. */
const parts = (view) => [...view.contentDOM.querySelectorAll('.nd-panes, .nd-table2')].flatMap((wrap) => [
  ...(wrap.ndPanes?.slots.map((s) => s.editor) ?? []),
  ...[...wrap.querySelectorAll('.is-editing .cm-editor')].map((el) => EditorView.findFromDOM(el)),
]).filter(Boolean);

/** Keeps the drawn parts up to date, and tells the app where the comments are. */
const follow = ViewPlugin.fromClass(class {
  constructor(view) {
    this.view = view;
    this.frame = null;
    this.said = '';
  }

  update(update) {
    const moved = update.startState.field(commentField) !== update.state.field(commentField);
    if (!update.state.field(commentField).items.size && !moved) return;
    if (moved || update.docChanged || update.viewportChanged || update.geometryChanged || update.selectionSet) this.schedule();
  }

  schedule() {
    if (this.frame !== null) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = null;
      this.sync();
    });
  }

  sync() {
    const { view } = this;
    markTables(view);
    for (const sub of parts(view)) sub.dispatch({ effects: redraw.of(null) });
    const places = [...view.state.field(commentField).items]
      .filter(([id]) => id !== DRAFT)
      .map(([id, item]) => ({ id, pos: item.anchor.kind === 'page' ? 0 : item.range?.from ?? -1 }));
    const said = JSON.stringify(places);
    if (said !== this.said) {
      this.said = said;
      view.state.facet(commentHooks).onPlaces?.(places);
    }
  }

  destroy() {
    if (this.frame !== null) cancelAnimationFrame(this.frame);
  }
});

/** A click on a drawn table cell that is marked: the cell would else be edited and lose it. */
const tableClicks = ViewPlugin.fromClass(class {
  constructor(view) {
    this.listen = (event) => {
      if (event.target instanceof Element && event.target.closest('[data-cell-mark]')) clicked(view, event.target);
    };
    view.contentDOM.addEventListener('mousedown', this.listen, true);
    this.view = view;
  }

  destroy() {
    this.view.contentDOM.removeEventListener('mousedown', this.listen, true);
  }
});

/** For the note's editor. */
export function commentsExtension(hooks) {
  return [
    commentHooks.of(hooks),
    commentField,
    undoPlaces,
    noteDecorations,
    blockBars((view) => marked(view.state).filter((m) => !paneAt(view.state.doc, m.from)),
      (id) => hooks.onOpen?.(id)),
    clicks((view) => view),
    tableClicks,
    commentKey((view) => view),
    follow,
  ];
}

// ---------------------------------------------------------------------------
// What the app and the menus ask for
// ---------------------------------------------------------------------------

/**
 * The comments the app has: `[{id, anchor, resolved}]`. A comment already placed keeps its
 * place; the others are looked for.
 */
export function setComments(view, list) {
  const field = view.state.field(commentField, false);
  if (!field) return;
  const items = new Map();
  for (const { id, anchor, resolved } of list) {
    const old = field.items.get(id);
    const range = old?.range ?? findAnchor(view.state, anchor);
    items.set(id, { anchor: old?.range ? old.anchor : anchor, resolved: Boolean(resolved), range });
  }
  const draft = field.items.get(DRAFT);
  if (draft) items.set(DRAFT, draft);
  view.dispatch({ effects: setItems.of(items) });
}

export function activateComment(view, id) {
  const field = view.state.field(commentField, false);
  if (field && field.active !== id) view.dispatch({ effects: setActive.of(id) });
}

/** Make `id` the active comment and bring its place on screen. */
export function revealComment(view, id) {
  const field = view.state.field(commentField, false);
  const item = field?.items.get(id);
  if (!item) return;
  const effects = [setActive.of(id)];
  if (!item.range) {
    view.dispatch({ effects });
    return;
  }
  const { from } = item.range;
  const inside = paneAt(view.state.doc, from);
  if (inside?.block.type === 'tabs') effects.push(setTab.of({ pos: inside.block.from, index: inside.index }));
  effects.push(EditorView.scrollIntoView(from, { y: 'center' }));
  view.dispatch({ effects });
  // Far down in a column or table the block is found first, then the words in it.
  const show = (tries) => requestAnimationFrame(() => {
    if (!view.dom.isConnected) return;
    const el = view.dom.querySelector(`[data-comment="${CSS.escape(id)}"]`);
    if (el) el.scrollIntoView({ block: 'nearest' });
    else if (tries) show(tries - 1);
  });
  show(5);
}

function startDraft(view, anchor, range) {
  const field = view.state.field(commentField);
  const items = new Map(field.items);
  items.set(DRAFT, { anchor, range, resolved: false });
  view.dispatch({ effects: [setItems.of(items), setActive.of(DRAFT)] });
  view.state.facet(commentHooks).onComment?.(anchor);
}

export function endDraft(view) {
  const field = view.state.field(commentField, false);
  if (!field?.items.has(DRAFT)) return;
  const items = new Map(field.items);
  items.delete(DRAFT);
  view.dispatch({ effects: [setItems.of(items), ...(field.active === DRAFT ? [setActive.of(null)] : [])] });
}

/** The anchor of what is being commented, as the text is now. */
export function draftAnchor(view) {
  const item = view.state.field(commentField, false)?.items.get(DRAFT);
  if (!item) return null;
  return item.range ? anchorOf(view.state, item.range.from, item.range.to, item.anchor.kind) ?? item.anchor : item.anchor;
}

/** A comment on the whole block that line `n` of the note is in. */
export function commentBlock(view, n) {
  if (!view.state.field(commentField, false)) return false;
  const span = blockSpan(view.state, n);
  const anchor = span && anchorOf(view.state, span.from, span.to, 'block');
  if (anchor) startDraft(view, anchor, { from: span.from, to: span.to });
  return Boolean(anchor);
}

/** The selected text of a note that is only read: the editor's cursor does not follow it. */
function readOnlySelection(view) {
  const found = view.dom.ownerDocument.getSelection?.();
  if (!found || found.isCollapsed || !view.contentDOM.contains(found.anchorNode) || !view.contentDOM.contains(found.focusNode)) return null;
  const a = view.posAtDOM(found.anchorNode, found.anchorOffset);
  const b = view.posAtDOM(found.focusNode, found.focusOffset);
  return { from: Math.min(a, b), to: Math.max(a, b) };
}

/** Comment on what is selected: text, the picked blocks, or else the block with the cursor. */
export function requestComment(view) {
  if (!view.state.field(commentField, false)) return false;
  const picked = view.state.field(blockSelection, false) && selectedLines(view.state);
  if (picked) return commentBlock(view, picked.first);
  const sel = (view.state.readOnly && readOnlySelection(view)) || view.state.selection.main;
  if (sel.from < sel.to) {
    const anchor = anchorOf(view.state, sel.from, sel.to);
    if (anchor) {
      const v = visibleText(view.state.doc.toString());
      const range = visibleRange(v, sel.from, sel.to);
      startDraft(view, anchor, sourceRange(v, range));
      return true;
    }
  }
  return commentBlock(view, view.state.doc.lineAt(sel.from).number);
}

export function commentPage(view) {
  if (view.state.field(commentField, false)) startDraft(view, anchorOf(view.state, 0, 0, 'page'), null);
}

/**
 * The anchors that no longer describe their places, to be stored after a save. Each is handed
 * out once. Comments whose text is gone keep what they had.
 */
export function commentMoves(view) {
  const field = view.state.field(commentField, false);
  const moves = [];
  if (!field) return moves;
  const items = new Map(field.items);
  for (const [id, item] of field.items) {
    if (id === DRAFT || !item.range) continue;
    const next = anchorOf(view.state, item.range.from, item.range.to, item.anchor.kind);
    const old = item.anchor;
    if (!next) continue;
    const same = ['quote', 'before', 'after', 'block', 'tail'].every((k) => (next[k] ?? '') === (old[k] ?? ''))
      && Math.abs(next.pos - old.pos) < 200;
    if (same) continue;
    moves.push({ id, anchor: next });
    items.set(id, { ...item, anchor: next });
  }
  if (moves.length) view.dispatch({ effects: setItems.of(items) });
  return moves;
}
