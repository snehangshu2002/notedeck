/**
 * Tables of a page, edited where they stand.
 *
 * The table is drawn as one block widget. The cell that holds the cursor of the note gets a small
 * editor of its own (CodeMirror, so composing text, selecting and the formatting commands work as
 * everywhere else). What is typed there is written straight into the cell's part of the note, with
 * the note's cursor beside it, so there is one text, one undo history and one cursor: undo, find
 * and others' changes move the note's cursor or text, and the cell follows.
 */

import { Annotation, EditorSelection, EditorState, Facet, Prec, StateField, Transaction } from '@codemirror/state';
import { Decoration, EditorView, ViewPlugin, WidgetType, keymap, runScopeHandlers, tooltips } from '@codemirror/view';
import { defaultKeymap, isolateHistory } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { syntaxHighlighting, defaultHighlightStyle } from '@codemirror/language';
import { autocompletion, completionStatus } from '@codemirror/autocomplete';
import { insertLink } from './format.js';
import { pageModeFacet } from './page-mode.js';
import { blockSelection, nextText, prevText } from './blocks.js';
import { blockEdit, deleteBlocks, dispatchBlock } from './block-commands.js';
import { selectBlocks } from './block-select.js';
import { analyze, inlineMarkdown, renderInline } from './inline.js';
import { cellPos, tableAround } from './table-nav.js';
import { sourceState } from './toggles.js';
import {
  alignments, cellAt, cellPadding, clearColumn, clearRow, columnCount, decodeCell, deleteColumn,
  deleteRow, duplicateColumn, duplicateRow, encodeCell, insertColumn, insertRow, moveColumn, moveRow,
  pageTableEnd, parseTsv, pasteGrid, rowCount, rowLine, setAlign, setCell, splitRow, tableChanges,
} from './tables.js';

/** What the editor of a cell needs of the app: `{queryLinks, openLink, baseUrl, sources}`. */
export const tableContext = Facet.define({ combine: (values) => values[0] ?? (() => ({})) });
/** Set in the editor of a cell. */
export const cellFacet = Facet.define({ combine: (values) => values.some(Boolean) });

const fromCell = Annotation.define();
const fromNote = Annotation.define();

// ---------------------------------------------------------------------------
// Changing the table
// ---------------------------------------------------------------------------

const linesOf = (doc, table) => {
  const out = [];
  for (let n = table.first; n <= table.last; n++) out.push(doc.line(n).text);
  return out;
};

/**
 * One spec (one undo step) that turns the table at `table` into `lines`, the cursor going to the
 * end of cell `[r, c]`. No lines: the table goes.
 */
export function tableSpec(state, table, lines, cell = null) {
  if (state.readOnly) return null;
  const { doc } = state;
  if (!lines) return deleteBlocks(state, table.first, table.last);
  const changes = tableChanges(doc.line(table.first).from, linesOf(doc, table), lines);
  if (!changes.length) return null;
  const set = state.changes(changes);
  const next = set.apply(doc);
  const first = next.lineAt(set.mapPos(doc.line(table.first).from, -1)).number;
  const after = { first, last: first + lines.length - 1 };
  const spec = {
    changes: set,
    userEvent: 'input.table',
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
  };
  if (cell) {
    const r = Math.max(0, Math.min(cell[0], rowCount(lines) - 1));
    const c = Math.max(0, Math.min(cell[1], columnCount(lines) - 1));
    spec.selection = EditorSelection.cursor(cellPos(next, after, r, c, true));
  }
  return spec;
}

/** Apply `command(lines)` to the table and leave the cursor in `cell`. */
function change(view, table, command, cell) {
  const spec = tableSpec(view.state, table, command(linesOf(view.state.doc, table)), cell);
  if (!spec) return false;
  dispatchBlock(view, spec);
  return true;
}

/** To the text before (`dir` < 0) or after the table. */
function leave(view, table, dir) {
  const { doc } = view.state;
  if (dir < 0) {
    const m = prevText(view.state, table.first - 1);
    if (!m) return;
    const other = tableAround(doc, m);
    const pos = other ? cellPos(doc, other, other.last - other.first - 1, 0, true) : doc.line(m).to;
    view.dispatch({ selection: { anchor: pos }, userEvent: 'select', scrollIntoView: true });
  } else {
    const m = nextText(doc, table.last + 1);
    if (m) {
      view.dispatch({ selection: { anchor: doc.line(m).from }, userEvent: 'select.search', scrollIntoView: true });
    } else if (!view.state.readOnly) {
      const end = doc.line(table.last).to;
      view.dispatch({ changes: { from: end, to: doc.length, insert: '\n\n' }, selection: { anchor: end + 2 }, userEvent: 'input', scrollIntoView: true });
    }
  }
  view.focus();
}

// ---------------------------------------------------------------------------
// The editor of a cell
// ---------------------------------------------------------------------------

class Words extends WidgetType {
  constructor(html, cls) {
    super();
    this.html = html;
    this.cls = cls;
  }

  eq(other) {
    return other.html === this.html;
  }

  toDOM(view) {
    const el = document.createElement('span');
    el.className = this.cls;
    el.innerHTML = this.html;
    drawMath(el, view.state.facet(tableContext)());
    return el;
  }

  ignoreEvent() {
    return false;
  }
}

/** Formulas and pictures of a drawn cell. */
function drawMath(el, context) {
  for (const math of el.querySelectorAll('.nd-cell-math')) {
    const katex = window.katex;
    if (!katex) continue;
    math.innerHTML = katex.renderToString(math.dataset.math, { throwOnError: false, strict: false });
  }
  for (const picture of el.querySelectorAll('.nd-cell-image')) {
    const src = picture.dataset.src;
    const base = context.baseUrl?.();
    // Only pictures of the library; nothing from the web.
    if (!base || /^[a-z][a-z0-9+.-]*:|^\/|^\\/i.test(src)) continue;
    const img = document.createElement('img');
    img.className = 'nd-image';
    img.alt = picture.textContent;
    img.src = new URL(src, base).href;
    picture.replaceChildren(img);
  }
}

function cellDecorations(state) {
  const text = state.doc.toString();
  const { wraps, atoms } = analyze(text);
  const decos = [];
  const hidden = [];
  const hide = (from, to, spec = {}) => {
    if (from >= to) return;
    const deco = Decoration.replace(spec).range(from, to);
    decos.push(deco);
    hidden.push(deco);
  };
  for (const w of wraps) {
    if (w.a < w.b) {
      const attributes = w.href ? { 'data-wikilink': w.href } : undefined;
      decos.push(Decoration.mark({ class: w.cls, attributes }).range(w.a, w.b));
    }
    hide(w.from, w.a);
    hide(w.b, w.to);
  }
  const { from, to } = state.selection.main;
  for (const atom of atoms) {
    const touched = from <= atom.to && to >= atom.from;
    if (atom.type === 'escape') {
      if (!touched) hide(atom.from, atom.to);
    } else if (!touched) {
      hide(atom.from, atom.to, { widget: new Words(renderInline(text.slice(atom.from, atom.to)), 'nd-cell-atom') });
    }
  }
  return { decos: Decoration.set(decos, true), atomic: Decoration.set(hidden, true) };
}

const cellLook = StateField.define({
  create: cellDecorations,
  update: (value, tr) => (tr.docChanged || tr.selection ? cellDecorations(tr.state) : value),
  provide: (f) => [
    EditorView.decorations.from(f, (v) => v.decos),
    EditorView.atomicRanges.of((view) => view.state.field(f).atomic),
  ],
});

/** The cells of a spreadsheet that were copied, from HTML or tab-separated text, else null. */
export function clipboardGrid(html, text) {
  let grid = null;
  if (html && /<table[\s>]/i.test(html)) {
    const table = new DOMParser().parseFromString(html, 'text/html').querySelector('table');
    grid = [...(table?.rows ?? [])].map((row) => [...row.cells].map((cell) => {
      for (const br of cell.querySelectorAll('br')) br.replaceWith('\u2028');
      // The spaces and breaks of the HTML itself are not the cell's.
      return cell.textContent.replace(/[ \t\r\n]+/g, ' ').trim().replace(/ ?\u2028 ?/g, '\n');
    }));
  } else if (text?.includes('\t')) grid = parseTsv(text);
  if (!grid?.length || (grid.length === 1 && grid[0].length < 2)) return null;
  return grid;
}

// ---------------------------------------------------------------------------
// Which cell is being edited
// ---------------------------------------------------------------------------

/** The cell the note's selection is in: `{table, r, c}`, or null. */
export function cellTarget(state) {
  if (state.readOnly || state.field(blockSelection, false)) return null;
  const { doc } = state;
  const { anchor, head } = state.selection.main;
  const line = doc.lineAt(head);
  const table = tableAround(doc, line.number);
  if (!table) return null;
  const source = state.field(sourceState, false);
  if (source && source.from <= line.to && source.to >= line.from) return null;
  const r = Math.max(0, line.number - table.first - 1);
  const c = Math.min(cellAt(line.text, head - line.from), columnCount(linesOf(doc, table)) - 1);
  if (anchor < line.from || anchor > line.to || cellAt(line.text, anchor - line.from) !== cellAt(line.text, head - line.from)) return null;
  return { table, r, c };
}

/** The tables of a note, in order. */
function tablesOf(doc) {
  const found = [];
  for (let n = 1; n < doc.lines; n++) {
    const last = pageTableEnd(doc, n);
    if (last !== null) {
      found.push({ first: n, last });
      n = last;
    }
  }
  return found;
}

/**
 * The file was read again while a cell was being edited: the same cell of the same table, to go
 * back to (the reload keeps the cursor's place in the file, which is another cell after a change
 * above it). Null for what is done here, and for others typing along, which moves the cursor itself.
 */
export function cellToKeep(update) {
  const reload = update.docChanged
    && update.transactions.every((tr) => !tr.annotation(Transaction.userEvent))
    && update.transactions.some((tr) => tr.selection);
  const at = reload && cellTarget(update.startState);
  if (!at) return null;
  return { index: tablesOf(update.startState.doc).findIndex((t) => t.first === at.table.first), r: at.r, c: at.c };
}

class TableController {
  constructor(view) {
    this.view = view;
    this.active = null; // {wrap, td, sub, r, c, pad}
    this.want = false; // a cell is to have the focus
    this.click = null;
    this.queued = false;
    this.onFocus = (e) => {
      // The focus went to something that is not of the note: it stays there.
      if (!view.dom.contains(e.target)) this.want = false;
    };
    document.addEventListener('focusin', this.onFocus);
  }

  update(update) {
    const keep = this.active && cellToKeep(update);
    if (keep) {
      queueMicrotask(() => {
        const { state } = this.view;
        const table = !this.gone && tablesOf(state.doc)[keep.index];
        if (!table) return;
        const r = Math.min(keep.r, table.last - table.first - 1);
        this.view.dispatch({ selection: { anchor: cellPos(state.doc, table, r, keep.c, true) }, userEvent: 'select' });
      });
    }
    // Asked before the note is drawn again, which may take the cell's editor off the page.
    if (this.active?.sub.hasFocus && !update.transactions.some((tr) => tr.annotation(fromCell))) this.want = true;
    if (update.transactions.some((tr) => tr.annotation(fromCell))) {
      if (update.docChanged) this.schedule();
      return;
    }
    if (update.docChanged || update.selectionSet || update.focusChanged || update.viewportChanged
      || update.transactions.some((tr) => tr.effects.length || tr.reconfigured)) this.schedule();
  }

  schedule() {
    if (this.queued) return;
    this.queued = true;
    queueMicrotask(() => {
      this.queued = false;
      if (!this.gone) this.sync();
    });
  }

  wrapAt(pos) {
    return [...this.view.contentDOM.querySelectorAll('.nd-table2')].find((el) => this.view.posAtDOM(el) === pos) ?? null;
  }

  sync(retry = 3) {
    const { view } = this;
    const target = cellTarget(view.state);
    if (!target) return this.unmount(true);
    const wrap = this.wrapAt(view.state.doc.line(target.table.first).from);
    if (!wrap) {
      this.unmount(false);
      // Not drawn yet.
      if (retry) requestAnimationFrame(() => !this.gone && this.sync(retry - 1));
      return undefined;
    }
    const td = wrap.querySelector(`[data-r="${target.r}"][data-c="${target.c}"]`);
    if (!td) return undefined;
    const focused = document.activeElement;
    const mayFocus = this.want || focused === view.contentDOM || Boolean(focused?.closest?.('.nd-table2') && view.dom.contains(focused));
    if (this.active && this.active.td !== td) this.unmount(false);
    const mounted = !this.active;
    if (mounted) this.mount(wrap, td, target);
    this.follow(target);
    const { sub } = this.active;
    if (mayFocus && !sub.hasFocus) sub.focus();
    if (mounted && this.click) {
      const at = sub.posAtCoords(this.click, false);
      this.click = null;
      sub.dispatch({ selection: { anchor: at } });
    }
    if (mounted && mayFocus) td.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    view.dom.classList.add('nd-in-cell');
    this.want = false;
    return undefined;
  }

  /** The note's cell, its text and its cursor, as the editor of the cell has them. */
  follow({ table, r, c }) {
    const { sub, pad } = this.active;
    this.active.r = r;
    this.active.c = c;
    if (sub.composing) return;
    const { doc, selection } = this.view.state;
    const line = doc.line(table.first + rowLine(r));
    const row = splitRow(line.text);
    const seg = row.segs[c] ?? '';
    const raw = seg.trim();
    const text = sub.state.doc.toString();
    const next = encodeCell(text).replace(/^[ \t]+|[ \t]+$/g, '') === raw ? text : decodeCell(raw);
    const from = line.from + (row.starts[c] ?? line.length) + Math.min(seg.length, seg.trim() ? Math.min(pad[0].length, /^[ \t]*/.exec(seg)[0].length) : 1);
    const offset = (pos) => Math.min(next.length, decodeCell(doc.sliceString(from, Math.max(from, pos))).length);
    const anchor = offset(selection.main.anchor);
    const head = offset(selection.main.head);
    const now = sub.state.selection.main;
    if (next === text && anchor === now.anchor && head === now.head) return;
    let a = 0;
    while (a < text.length && a < next.length && text[a] === next[a]) a++;
    let b = 0;
    while (b < text.length - a && b < next.length - a && text[text.length - 1 - b] === next[next.length - 1 - b]) b++;
    sub.dispatch({
      changes: { from: a, to: text.length - b, insert: next.slice(a, next.length - b) },
      selection: { anchor, head },
      annotations: fromNote.of(true),
    });
  }

  /** What was done in the cell, written into the note. */
  forward(trs) {
    if (!this.active || trs.some((tr) => tr.annotation(fromNote))) return;
    const typed = trs.some((tr) => tr.docChanged);
    if (!typed && !trs.some((tr) => tr.selection)) return;
    const { view } = this;
    const { wrap, sub, r, c, pad } = this.active;
    const at = view.state.doc.lineAt(view.posAtDOM(wrap)).number;
    const table = tableAround(view.state.doc, at);
    if (!table || view.state.readOnly) return;
    const lines = linesOf(view.state.doc, table);
    const text = sub.state.doc.toString();
    const next = typed ? setCell(lines, r, c, text, pad) : lines;
    const changes = view.state.changes(tableChanges(view.state.doc.line(table.first).from, lines, next));
    const doc = changes.apply(view.state.doc);
    const line = doc.line(table.first + rowLine(r));
    const row = splitRow(line.text);
    const seg = row.segs[c] ?? '';
    const from = line.from + (row.starts[c] ?? line.length) + Math.min(seg.length, seg.trim() ? Math.min(pad[0].length, /^[ \t]*/.exec(seg)[0].length) : 1);
    const pos = (offset) => Math.min(line.to, from + encodeCell(text.slice(0, offset)).length);
    const sel = sub.state.selection.main;
    const last = trs[trs.length - 1];
    const annotations = [fromCell.of(true)];
    if (last.annotation(isolateHistory)) annotations.push(isolateHistory.of(last.annotation(isolateHistory)));
    view.dispatch({
      changes,
      selection: EditorSelection.range(pos(sel.anchor), pos(sel.head)),
      userEvent: typed ? last.annotation(Transaction.userEvent) ?? 'input' : 'select',
      annotations,
    });
  }

  mount(wrap, td, { table, r, c }) {
    const { view } = this;
    const line = view.state.doc.line(table.first + rowLine(r));
    const seg = splitRow(line.text).segs[c] ?? '';
    const pad = cellPadding(seg);
    const context = view.state.facet(tableContext);
    td.replaceChildren();
    td.classList.add('is-editing');
    const sub = new EditorView({
      parent: td,
      state: EditorState.create({
        doc: decodeCell(seg.trim()),
        extensions: [
          cellFacet.of(true),
          pageModeFacet.of(true),
          tableContext.of(context),
          EditorView.darkTheme.of(view.state.facet(EditorView.darkTheme)),
          markdown({ extensions: inlineMarkdown }),
          syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
          EditorView.lineWrapping,
          cellLook,
          this.keys(),
          autocompletion({ override: context().sources ?? [], closeOnBlur: true, icons: false }),
          tooltips({ position: 'fixed', parent: view.dom }),
          context().extensions?.(view) ?? [],
          keymap.of(defaultKeymap),
        ],
      }),
      dispatchTransactions: (trs, editor) => {
        editor.update(trs);
        this.forward(trs);
      },
    });
    this.active = { wrap, td, sub, r, c, pad };
  }

  /** Back to the drawn cell. `back`: the note takes the focus the cell had. */
  unmount(back) {
    const { active } = this;
    if (!active) {
      if (back) this.view.dom.classList.remove('nd-in-cell');
      return;
    }
    this.active = null;
    const had = active.sub.hasFocus;
    active.sub.destroy();
    active.td.classList.remove('is-editing');
    if (active.td.isConnected) drawCell(active.td, this.view);
    if (had) this.want = true;
    if (back) {
      this.view.dom.classList.remove('nd-in-cell');
      if (this.want) {
        this.want = false;
        this.view.focus();
      }
    }
  }

  keys() {
    const { view } = this;
    const here = () => {
      const target = cellTarget(view.state);
      return target && { ...target, rows: target.table.last - target.table.first, cols: columnCount(linesOf(view.state.doc, target.table)) };
    };
    const go = (table, r, c, end = true) => {
      this.want = true;
      view.dispatch({ selection: { anchor: cellPos(view.state.doc, table, r, c, end) }, userEvent: 'select' });
      return true;
    };
    const out = (table, dir) => {
      this.want = false;
      leave(view, table, dir);
      return true;
    };
    const tab = (dir) => () => {
      const at = here();
      if (!at) return true;
      const index = at.r * at.cols + at.c + dir;
      if (index < 0) return true;
      if (index >= at.rows * at.cols) {
        this.want = true;
        change(view, at.table, (lines) => insertRow(lines, rowCount(lines)), [at.rows, 0]);
        return true;
      }
      return go(at.table, Math.floor(index / at.cols), index % at.cols);
    };
    /** Up and Down leave the cell from its first and last line only. */
    const vertical = (dir) => (sub) => {
      const { head, empty } = sub.state.selection.main;
      if (!empty || completionStatus(sub.state) === 'active') return false;
      const next = sub.moveVertically(sub.state.selection.main, dir > 0);
      const edge = sub.coordsAtPos(dir > 0 ? sub.state.doc.length : 0);
      const now = sub.coordsAtPos(head);
      if (edge && now && Math.abs(edge.top - now.top) > 4 && next.head !== head) return false;
      const at = here();
      if (!at) return true;
      const r = at.r + dir;
      return r < 0 || r >= at.rows ? out(at.table, dir) : go(at.table, r, at.c, dir < 0);
    };
    const horizontal = (dir) => (sub) => {
      const { head, empty } = sub.state.selection.main;
      if (!empty || head !== (dir < 0 ? 0 : sub.state.doc.length)) return false;
      const at = here();
      if (!at) return true;
      const index = at.r * at.cols + at.c + dir;
      if (index < 0 || index >= at.rows * at.cols) return out(at.table, dir);
      return go(at.table, Math.floor(index / at.cols), index % at.cols, dir < 0);
    };
    return [
      Prec.highest(EditorView.domEventHandlers({
        keydown: (event) => {
          // Undo and the other keys of the note work from inside a cell.
          if (!(event.ctrlKey || event.metaKey) || !['z', 'y', 'e'].includes(event.key.toLowerCase())) return false;
          this.want = true;
          if (!runScopeHandlers(view, event, 'editor')) return false;
          event.preventDefault();
          return true;
        },
      })),
      Prec.high(keymap.of([
        { key: 'Tab', run: tab(1), shift: tab(-1) },
        {
          key: 'Enter',
          run: (sub) => {
            if (completionStatus(sub.state) === 'active') return false;
            const at = here();
            if (!at) return true;
            return at.r + 1 >= at.rows ? out(at.table, 1) : go(at.table, at.r + 1, at.c);
          },
          shift: (sub) => {
            sub.dispatch(sub.state.replaceSelection('\n'), { userEvent: 'input' });
            return true;
          },
        },
        {
          key: 'Escape',
          run: (sub) => {
            if (completionStatus(sub.state) !== null) return false;
            const at = here();
            if (!at) return true;
            this.want = false;
            selectBlocks(view, at.table.first);
            view.focus();
            return true;
          },
        },
        { key: 'ArrowUp', run: vertical(-1) },
        { key: 'ArrowDown', run: vertical(1) },
        { key: 'ArrowLeft', run: horizontal(-1) },
        { key: 'ArrowRight', run: horizontal(1) },
        { key: 'Mod-k', run: (sub) => insertLink(sub) },
        { key: 'Mod-Enter', run: () => true },
      ])),
      EditorView.domEventHandlers({
        paste: (event, sub) => {
          const data = event.clipboardData;
          const grid = data && clipboardGrid(data.getData('text/html'), data.getData('text/plain'));
          if (!grid) return false;
          event.preventDefault();
          const at = here();
          if (at) {
            this.want = sub.hasFocus;
            change(view, at.table, (lines) => pasteGrid(lines, at.r, at.c, grid), [at.r, at.c]);
          }
          return true;
        },
        mousedown: (event) => {
          const link = event.target instanceof Element && event.target.closest('[data-wikilink]');
          if (!link || event.button !== 0 || event.shiftKey || event.altKey) return false;
          event.preventDefault();
          view.state.facet(tableContext)().openLink?.(link.getAttribute('data-wikilink'));
          return true;
        },
      }),
    ];
  }

  destroy() {
    this.gone = true;
    document.removeEventListener('focusin', this.onFocus);
    this.active?.sub.destroy();
    this.active = null;
  }
}

export const tableController = ViewPlugin.fromClass(TableController);

// ---------------------------------------------------------------------------
// The widget
// ---------------------------------------------------------------------------

const element = (tag, cls, text) => {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
};

function drawCell(td, view) {
  td.innerHTML = renderInline(decodeCell(td.ndRaw ?? ''));
  drawMath(td, view.state.facet(tableContext)());
}

/** A small menu looking like the app's context menu. */
export function popup(view, anchor, items, label = 'Table') {
  const menu = element('div', 'ctx-menu nd-table-menu');
  menu.setAttribute('role', 'menu');
  menu.setAttribute('aria-label', label);
  const close = () => {
    window.removeEventListener('pointerdown', outside, true);
    window.removeEventListener('blur', close);
    view.scrollDOM.removeEventListener('wheel', close);
    menu.remove();
  };
  const outside = (e) => {
    if (!menu.contains(e.target)) close();
  };
  for (const entry of items) {
    if (!entry) {
      menu.appendChild(element('div', 'ctx-sep'));
      continue;
    }
    const [label, run, extra = {}] = entry;
    const button = menu.appendChild(element('button', `ctx-item${extra.danger ? ' danger' : ''}${extra.active ? ' is-active' : ''}`));
    button.type = 'button';
    button.setAttribute('role', 'menuitem');
    button.disabled = !run;
    button.appendChild(element('span', '', label));
    button.addEventListener('pointermove', () => button.focus());
    button.addEventListener('click', () => {
      close();
      run();
    });
  }
  menu.addEventListener('keydown', (e) => {
    e.stopPropagation();
    const list = [...menu.querySelectorAll('.ctx-item:not(:disabled)')];
    const at = list.indexOf(document.activeElement);
    if (e.key === 'ArrowDown') list[(at + 1) % list.length]?.focus();
    else if (e.key === 'ArrowUp') list[(at <= 0 ? list.length : at) - 1]?.focus();
    else if (e.key === 'Escape' || e.key === 'Tab') {
      close();
      view.focus();
    } else return;
    e.preventDefault();
  });
  document.body.appendChild(menu);
  const at = anchor.getBoundingClientRect();
  const box = menu.getBoundingClientRect();
  menu.style.left = `${Math.round(Math.max(6, Math.min(at.left, window.innerWidth - box.width - 6)))}px`;
  const top = at.bottom + 4 + box.height > window.innerHeight - 6 ? Math.max(6, at.top - box.height - 4) : at.bottom + 4;
  menu.style.top = `${Math.round(top)}px`;
  window.addEventListener('pointerdown', outside, true);
  window.addEventListener('blur', close);
  view.scrollDOM.addEventListener('wheel', close, { passive: true });
  menu.querySelector('.ctx-item:not(:disabled)')?.focus();
}

/** The table a widget draws, in the note as it is now. */
const tableOf = (view, wrap) => tableAround(view.state.doc, view.state.doc.lineAt(view.posAtDOM(wrap)).number);

function menuFor(view, wrap, anchor, kind, at) {
  const table = tableOf(view, wrap);
  if (!table) return;
  const lines = linesOf(view.state.doc, table);
  const rows = rowCount(lines);
  const cols = columnCount(lines);
  const run = (command, cell) => () => {
    // The menu had the focus: the cell gets it back.
    view.focus();
    const now = tableOf(view, wrap);
    if (now) change(view, now, command, cell);
  };
  if (kind === 'row') {
    popup(view, anchor, [
      at === 0 && ['Header row (Markdown always has one)', null],
      ['Insert row above', run((l) => insertRow(l, at), [at, 0])],
      ['Insert row below', run((l) => insertRow(l, at + 1), [at + 1, 0])],
      ['Duplicate row', run((l) => duplicateRow(l, at), [at + 1, 0])],
      ['Clear contents', run((l) => clearRow(l, at), [at, 0])],
      null,
      ['Move up', at > 0 && run((l) => moveRow(l, at, at - 1), [at - 1, 0])],
      ['Move down', at < rows - 1 && run((l) => moveRow(l, at, at + 1), [at + 1, 0])],
      null,
      [rows > 1 ? 'Delete row' : 'Delete table', run((l) => deleteRow(l, at), [at, 0]), { danger: true }],
    ].filter((x) => x !== false));
    return;
  }
  const align = alignments(lines)[at];
  const aligned = (value, label) => [label, run((l) => setAlign(l, at, value), [0, at]), { active: align === value }];
  popup(view, anchor, [
    ['Insert column left', run((l) => insertColumn(l, at), [0, at])],
    ['Insert column right', run((l) => insertColumn(l, at + 1), [0, at + 1])],
    ['Duplicate column', run((l) => duplicateColumn(l, at), [0, at + 1])],
    ['Clear contents', run((l) => clearColumn(l, at), [0, at])],
    null,
    ['Move left', at > 0 && run((l) => moveColumn(l, at, at - 1), [0, at - 1])],
    ['Move right', at < cols - 1 && run((l) => moveColumn(l, at, at + 1), [0, at + 1])],
    null,
    aligned('left', 'Align left'),
    aligned('center', 'Align centre'),
    aligned('right', 'Align right'),
    aligned('', 'No alignment'),
    null,
    [cols > 1 ? 'Delete column' : 'Delete table', run((l) => deleteColumn(l, at), [0, at]), { danger: true }],
  ]);
}

/** The "+" bars, the handles of the row and column under the pointer, and dragging them. */
function controls(view, wrap, frame) {
  const button = (cls, label, title) => {
    const el = frame.appendChild(element('button', cls, label));
    el.type = 'button';
    el.title = title;
    el.setAttribute('aria-label', title);
    el.addEventListener('mousedown', (e) => e.preventDefault());
    return el;
  };
  const addCol = button('nd-table-addcol', '+', 'Add a column');
  const addRow = button('nd-table-addrow', '+', 'Add a row');
  const add = (row) => () => {
    const table = tableOf(view, wrap);
    if (!table) return;
    view.focus();
    const lines = linesOf(view.state.doc, table);
    if (row) change(view, table, (l) => insertRow(l, rowCount(l)), [rowCount(lines), 0]);
    else change(view, table, (l) => insertColumn(l, columnCount(l)), [0, columnCount(lines)]);
  };
  addCol.addEventListener('click', add(false));
  addRow.addEventListener('click', add(true));

  const handles = {
    row: button('nd-table-rowh', '\u22ee', 'Drag to move the row, or open its menu'),
    col: button('nd-table-colh', '\u22ef', 'Drag to move the column, or open its menu'),
  };
  const at = { row: 0, col: 0 };
  let press = null;
  const place = (td) => {
    const box = frame.getBoundingClientRect();
    const cell = td.getBoundingClientRect();
    const tableBox = frame.firstElementChild.getBoundingClientRect();
    at.row = Number(td.dataset.r);
    at.col = Number(td.dataset.c);
    handles.row.style.top = `${cell.top - box.top + cell.height / 2 - 10}px`;
    handles.row.style.left = `${tableBox.left - box.left - 7}px`;
    handles.col.style.left = `${cell.left - box.left + cell.width / 2 - 10}px`;
    handles.col.style.top = `${tableBox.top - box.top - 7}px`;
    frame.classList.add('has-handles');
  };
  frame.addEventListener('pointermove', (e) => {
    if (press || view.state.readOnly) return;
    const td = e.target.closest?.('[data-r]');
    if (td && frame.contains(td)) place(td);
  });
  frame.addEventListener('pointerleave', () => {
    if (!press) frame.classList.remove('has-handles');
  });

  for (const [kind, handle] of Object.entries(handles)) {
    const row = kind === 'row';
    let line = null;
    /** The row or column the pointer is over, as where the dragged one would go. */
    const over = (e) => {
      const cells = [...frame.querySelectorAll(row ? '[data-c="0"]' : '[data-r="0"]')];
      const i = cells.findIndex((c) => {
        const b = c.getBoundingClientRect();
        return row ? e.clientY < b.bottom : e.clientX < b.right;
      });
      return { index: i < 0 ? cells.length - 1 : i, cell: cells[i < 0 ? cells.length - 1 : i] };
    };
    const stop = () => {
      press = null;
      line?.remove();
      line = null;
      frame.classList.remove('is-dragging');
    };
    handle.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();
      press = { x: e.clientX, y: e.clientY, from: at[kind], dragged: false };
      try { handle.setPointerCapture(e.pointerId); } catch (_err) { /* a synthetic pointer */ }
    });
    handle.addEventListener('pointermove', (e) => {
      if (!press) return;
      if (!press.dragged && Math.hypot(e.clientX - press.x, e.clientY - press.y) < 4) return;
      press.dragged = true;
      frame.classList.add('is-dragging');
      line ??= frame.appendChild(element('div', `nd-table-dropline is-${kind}`));
      const { index, cell } = over(e);
      const box = frame.getBoundingClientRect();
      const b = cell.getBoundingClientRect();
      const after = index > press.from;
      if (row) line.style.top = `${(after ? b.bottom : b.top) - box.top - 1}px`;
      else line.style.left = `${(after ? b.right : b.left) - box.left - 1}px`;
      press.to = index;
    });
    handle.addEventListener('pointerup', (e) => {
      if (!press) return;
      const { from, to, dragged } = press;
      stop();
      if (!dragged) {
        menuFor(view, wrap, handle, kind, from);
        return;
      }
      const table = tableOf(view, wrap);
      if (!table || to === undefined) return;
      view.focus();
      change(view, table, (l) => (row ? moveRow(l, from, to) : moveColumn(l, from, to)), row ? [to, 0] : [0, to]);
      e.preventDefault();
    });
    handle.addEventListener('pointercancel', stop);
    // From the keyboard.
    handle.addEventListener('click', (e) => {
      if (e.detail === 0) menuFor(view, wrap, handle, kind, at[kind]);
    });
  }
}

/** Draw `source` into the table of `wrap`, touching only the cells that changed. */
function draw(view, wrap, source) {
  const lines = source.split('\n');
  const align = alignments(lines);
  const rows = rowCount(lines);
  const [head, body] = wrap.querySelector('table').children;
  while (body.rows.length > Math.max(0, rows - 1)) body.lastElementChild.remove();
  for (let r = 0; r < rows; r++) {
    let tr = r === 0 ? head.firstElementChild : body.rows[r - 1];
    if (!tr) tr = (r === 0 ? head : body).appendChild(element('tr'));
    // A row whose line is the same needs no look at its cells.
    const line = lines[rowLine(r)];
    if (tr.ndLine === line && tr.ndAlign === lines[1]) continue;
    tr.ndLine = line;
    tr.ndAlign = lines[1];
    const cells = splitRow(line).segs;
    while (tr.cells.length > align.length) tr.lastElementChild.remove();
    for (let c = 0; c < align.length; c++) {
      let td = tr.cells[c];
      if (!td) {
        td = tr.appendChild(element(r === 0 ? 'th' : 'td'));
        td.dataset.r = String(r);
        td.dataset.c = String(c);
      }
      td.style.textAlign = align[c];
      const raw = (cells[c] ?? '').trim();
      if (td.ndRaw === raw) continue;
      td.ndRaw = raw;
      // The cell being edited is its editor's to draw.
      if (!td.classList.contains('is-editing')) drawCell(td, view);
    }
  }
}

/** A table of a page. */
export class PageTableWidget extends WidgetType {
  constructor(source, readOnly) {
    super();
    this.source = source;
    this.readOnly = readOnly;
  }

  eq(other) {
    return other.source === this.source && other.readOnly === this.readOnly;
  }

  get estimatedHeight() {
    return (this.source.split('\n').length - 1) * 34 + 24;
  }

  toDOM(view) {
    const wrap = element('div', 'nd-block-space nd-table2');
    wrap.contentEditable = 'false';
    wrap.ndReadOnly = this.readOnly;
    const scroll = wrap.appendChild(element('div', 'nd-table-scroll'));
    const frame = scroll.appendChild(element('div', 'nd-table-frame'));
    const table = frame.appendChild(element('table'));
    table.appendChild(element('thead'));
    table.appendChild(element('tbody'));
    if (!this.readOnly) controls(view, wrap, frame);
    draw(view, wrap, this.source);
    table.addEventListener('mousedown', (e) => {
      const target = e.target instanceof Element ? e.target : e.target.parentElement;
      const td = target?.closest('[data-r]');
      // Presses in the editor of a cell are its own.
      if (!td || e.button !== 0 || td.classList.contains('is-editing')) return;
      const link = target.closest('[data-wikilink]');
      if (link) {
        e.preventDefault();
        view.state.facet(tableContext)().openLink?.(link.getAttribute('data-wikilink'));
        return;
      }
      const found = tableOf(view, wrap);
      if (!found || view.state.readOnly) return;
      e.preventDefault();
      const controller = view.plugin(tableController);
      controller.want = true;
      controller.click = { x: e.clientX, y: e.clientY };
      view.dispatch({
        selection: { anchor: cellPos(view.state.doc, found, Number(td.dataset.r), Number(td.dataset.c), true) },
        userEvent: 'select.pointer',
      });
      controller.sync();
    });
    return wrap;
  }

  updateDOM(wrap, view) {
    if (wrap.ndReadOnly !== this.readOnly || !wrap.classList.contains('nd-table2')) return false;
    draw(view, wrap, this.source);
    return true;
  }

  ignoreEvent() {
    return true;
  }
}

export const pageTableExtension = [sourceState, tableController];

