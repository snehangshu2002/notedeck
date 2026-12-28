/**
 * The editors of the columns and tabs of a page.
 *
 * A column, and the shown tab, is an editor of its own over the text of its pane, so it looks
 * and behaves like the page. The note stays the only text: what is done in a pane is written into
 * the note at once (with the note's cursor beside it), and whatever changes the note is put into
 * the pane's editor before the note is drawn. So there is one undo history and one cursor, as for
 * the cells of a table. `container-view.js` draws the blocks around these editors.
 */

import { Annotation, EditorSelection, EditorState, Facet, Prec, StateEffect, StateField, Transaction } from '@codemirror/state';
import { Decoration, EditorView, ViewPlugin, WidgetType, keymap, runScopeHandlers } from '@codemirror/view';
import { yRemoteSelectionsTheme } from 'y-codemirror.next';
import { isolateHistory } from '@codemirror/commands';
import { completionStatus } from '@codemirror/autocomplete';
import { getSearchQuery, searchPanelOpen } from '@codemirror/search';
import {
  containerAtLine, containers, diff, guardContainerChanges, intoNote, intoPane, paneAt, paneTextState,
  removePane,
} from './containers.js';
import { fragmentFacet, paneIdle, setPaneFocus } from './fragment.js';
import { blockInfo } from './page-mode.js';
import { blockSelection, nextText, prevText } from './blocks.js';
import { blockEdit, undoBoundary } from './block-commands.js';
import { selectBlocks } from './block-select.js';
import { isFolded, isHandEdit, isOpen, isTagLine, restoreOpen, setToggle, toggles } from './toggles.js';

/**
 * What the note gives the editors of its panes: `{extensions(note), presence(), paneHeight}`.
 * `presence()` is null, or `{cursors(), setCursor(anchor, head)}`, in places of the note;
 * `cursors()` gives others' `{anchor, head, color, name}`.
 */
export const paneContext = Facet.define({ combine: (values) => values[0] ?? null });

export const fromPane = Annotation.define();
export const fromNote = Annotation.define();
/** Others' cursors or what is searched for changed: the panes look again. */
export const paneRefresh = StateEffect.define();

/** Counted so that a test can tell that the two texts never came apart. */
export const paneStats = { forwarded: 0, synced: 0, stale: 0 };

// ---------------------------------------------------------------------------
// Which tab is shown: of the view only, never written
// ---------------------------------------------------------------------------

/** `{pos, index}`: show tab `index` of the tabs block starting at `pos`. */
export const setTab = StateEffect.define({
  map: (value, changes) => ({ pos: changes.mapPos(value.pos, 1), index: value.index }),
});

export const activeTabs = StateField.define({
  create: () => new Map(),
  update(value, tr) {
    let next = value;
    if (tr.docChanged && value.size) {
      next = new Map([...value].map(([pos, index]) => [tr.changes.mapPos(pos, 1), index]));
    }
    const put = (pos, index) => {
      if ((next.get(pos) ?? 0) === index) return;
      if (next === value) next = new Map(value);
      next.set(pos, index);
    };
    for (const e of tr.effects) if (e.is(setTab)) put(e.value.pos, e.value.index);
    // Sent into a tab that is not shown (find, outline, undo, go to line): it is shown.
    if (tr.selection || tr.docChanged) {
      const found = paneAt(tr.state.doc, tr.state.selection.main.head);
      if (found?.block.type === 'tabs') put(found.block.from, found.index);
    }
    return next;
  },
});

export const shownTab = (state, block) => Math.min(block.panes.length - 1, state.field(activeTabs, false)?.get(block.from) ?? 0);

/** The pane that stands for the block when it is walked into. */
const entryPane = (state, block, forward) => {
  if (block.type === 'tabs') return block.panes[shownTab(state, block)];
  return block.panes[forward ? 0 : block.panes.length - 1];
};

// ---------------------------------------------------------------------------
// Where the cursor of the note is
// ---------------------------------------------------------------------------

/** The pane the note's selection is in, or null. */
export function paneTarget(state) {
  if (state.field(blockSelection, false)) return null;
  const { anchor, head } = state.selection.main;
  const found = paneAt(state.doc, head);
  if (!found || anchor < found.pane.from || anchor > found.pane.to) return null;
  return found;
}

const goTo = (pos) => ({ selection: EditorSelection.cursor(pos), userEvent: 'select', scrollIntoView: true });

/** To the text before (`dir` < 0) or after the block. */
function leave(view, block, dir) {
  const { doc } = view.state;
  if (dir < 0) {
    const m = prevText(view.state, block.open - 1);
    if (!m) return;
    view.dispatch(goTo(doc.line(m).to));
  } else {
    const m = nextText(doc, block.close + 1);
    if (m) view.dispatch(goTo(doc.line(m).from + blockInfo(doc.line(m).text).contentFrom));
    else if (!view.state.readOnly) {
      view.dispatch({ changes: { from: block.to, to: doc.length, insert: '\n\n' }, selection: { anchor: block.to + 2 }, userEvent: 'input' });
    }
  }
  view.focus();
}

// ---------------------------------------------------------------------------
// Getting into and past a block with the keys of the text around it
// ---------------------------------------------------------------------------

/** Up or Down from the text into the columns or tabs next to it. */
export function paneStep(state, forward) {
  const { doc } = state;
  const n = doc.lineAt(state.selection.main.head).number;
  if (containerAtLine(doc, n)) return null;
  let m = forward ? nextText(doc, n + 1) : prevText(state, n - 1);
  while (m && (isTagLine(doc, m) || isFolded(state, m))) m = forward ? nextText(doc, m + 1) : prevText(state, m - 1);
  const block = m && containerAtLine(doc, m);
  if (!block) return null;
  // Columns are entered by the first one, from above and from below.
  const pane = entryPane(state, block, block.type === 'columns' || forward);
  return goTo(forward ? pane.from : pane.to);
}

/** Left, Right, Backspace and Delete at the edge of the text next to a block. */
export function paneEdge(state, dir, deleting) {
  const { doc } = state;
  const { head, empty } = state.selection.main;
  if (!empty) return null;
  const line = doc.lineAt(head);
  const start = line.from + blockInfo(line.text).contentFrom;
  if (dir < 0 ? head !== start || (deleting && start !== line.from) : head !== line.to) return null;
  const m = dir < 0 ? prevText(state, line.number - 1) : nextText(doc, line.number + 1);
  const block = m && containerAtLine(doc, m);
  if (!block || containerAtLine(doc, line.number)) return null;
  const pane = entryPane(state, block, dir > 0);
  const pos = dir < 0 ? pane.to : pane.from;
  if (!deleting || line.text) return goTo(pos);
  // An empty line beside the block goes with the key.
  const changes = dir < 0 ? { from: line.from - 1, to: line.to } : { from: line.from, to: line.to + 1 };
  return {
    changes,
    selection: EditorSelection.cursor(dir < 0 ? pos : pos - line.length - 1),
    userEvent: 'delete',
    annotations: isolateHistory.of('full'),
    scrollIntoView: true,
  };
}

const step = (command) => (view) => {
  if (view.composing || completionStatus(view.state) === 'active') return false;
  const spec = command(view.state);
  if (!spec) return false;
  view.dispatch(spec);
  return true;
};

const vertical = (forward) => (view) => {
  if (view.composing || completionStatus(view.state) === 'active') return false;
  const range = view.state.selection.main;
  if (!range.empty) return false;
  const next = view.moveVertically(range, forward).head;
  if (view.state.doc.lineAt(next).number === view.state.doc.lineAt(range.head).number && next !== range.head) return false;
  const spec = paneStep(view.state, forward);
  if (!spec) return false;
  view.dispatch(spec);
  return true;
};

const noteKeys = Prec.highest(keymap.of([
  { key: 'ArrowUp', run: vertical(false) },
  { key: 'ArrowDown', run: vertical(true) },
  { key: 'ArrowLeft', run: step((s) => paneEdge(s, -1, false)) },
  { key: 'ArrowRight', run: step((s) => paneEdge(s, 1, false)) },
  { key: 'Backspace', run: step((s) => (s.readOnly ? null : paneEdge(s, -1, true))) },
  { key: 'Delete', run: step((s) => (s.readOnly ? null : paneEdge(s, 1, true))) },
]));

/** Typing and deleting in the note never halve the tags. */
export const noteGuard = EditorState.transactionFilter.of((tr) => {
  if (!tr.docChanged || !isHandEdit(tr) || tr.annotation(blockEdit) || tr.annotation(fromPane)) return tr;
  const changes = [];
  tr.changes.iterChanges((from, to, _a, _b, inserted) => changes.push({ from, to, insert: inserted.toString() }));
  const safe = guardContainerChanges(tr.startState.doc, changes);
  if (!safe) return tr;
  const set = tr.startState.changes(safe);
  const head = tr.startState.selection.main.head;
  return {
    changes: set,
    selection: { anchor: safe.length ? Math.min(set.newLength, set.mapPos(head, 1)) : head },
    annotations: [Transaction.userEvent.of(tr.annotation(Transaction.userEvent))],
    scrollIntoView: true,
  };
});

// ---------------------------------------------------------------------------
// The editor of a pane
// ---------------------------------------------------------------------------

/** What would break the tags around the text is not done, or is made whole. */
export const keepInside = EditorState.transactionFilter.of((tr) => {
  if (!tr.docChanged || tr.annotation(fromNote)) return tr;
  const state = paneTextState(tr.newDoc.toString());
  if (state.ok || !paneTextState(tr.startState.doc.toString()).ok) return tr;
  if (state.close && paneTextState(`${tr.newDoc.toString()}\n${state.close}`).ok) {
    return [tr, { changes: { from: tr.newDoc.length, insert: `\n${state.close}` }, sequential: true }];
  }
  return [];
});

/** The block `wrap` draws, as the note has it now. */
export function blockOfWrap(view, wrap) {
  const { doc } = view.state;
  return containerAtLine(doc, doc.lineAt(view.posAtDOM(wrap)).number);
}

/** Where the pane of a slot is in the note now: `{block, index, pane}`. */
export function place(view, slot) {
  const block = slot.wrap.isConnected ? blockOfWrap(view, slot.wrap) : null;
  const pane = block?.panes[slot.index];
  return pane ? { block, index: slot.index, pane } : null;
}

/** Replace what differs, leaving the rest (and a word being composed there) alone. */
export function syncPane(sub, text) {
  const old = sub.state.doc.toString();
  if (old === text) return;
  paneStats.synced++;
  sub.dispatch({ changes: diff(old, text), annotations: fromNote.of(true), filter: false });
}

/** What a transaction of a pane's editor is in the note, the pane's text being at `from`. */
export function forwardSpec(noteLength, from, tr) {
  const sel = tr.state.selection.main;
  const annotations = [fromPane.of(true)];
  for (const type of [Transaction.userEvent, isolateHistory, Transaction.addToHistory, blockEdit]) {
    let value = tr.annotation(type);
    // For the note this is no click: CodeMirror would take the focus from the pane for one.
    if (type === Transaction.userEvent && value === 'select.pointer') value = 'select';
    if (value !== undefined) annotations.push(type.of(value));
  }
  return {
    changes: intoNote(noteLength, from, tr.changes),
    selection: EditorSelection.range(from + sel.anchor, from + sel.head),
    effects: tr.effects.filter((e) => e.is(setToggle)).map((e) => setToggle.of({ pos: from + e.value.pos, open: e.value.open })),
    annotations,
    // The pane's editor has already seen to the tags and the cursor.
    filter: false,
  };
}

/** What was done in a pane, written into the note. */
function forward(view, slot, sub, trs) {
  for (const tr of trs) {
    if (tr.annotation(fromNote)) continue;
    if (!tr.docChanged && !tr.selection && !tr.effects.some((e) => e.is(setToggle))) continue;
    const at = place(view, slot);
    if (!at) return;
    const { from, to } = at.pane;
    if (view.state.sliceDoc(from, to) !== tr.startState.doc.toString() || (tr.docChanged && view.state.readOnly)) {
      // Never write at places that are no longer the same.
      paneStats.stale++;
      console.warn('a column or tab is out of step with its note');
      syncPane(sub, view.state.sliceDoc(from, to));
      return;
    }
    paneStats.forwarded++;
    view.dispatch(forwardSpec(view.state.doc.length, from, tr));
    if (sub.hasFocus) publishCursor(view);
  }
}

/** Others see where this cursor is, though the note itself does not have the focus. */
function publishCursor(view) {
  const presence = view.state.facet(paneContext)?.presence?.();
  const { anchor, head } = view.state.selection.main;
  presence?.setCursor(anchor, head);
}

/** The keys of a pane that are the note's: undo, save, find, and leaving the pane. */
function paneKeys(view, slot) {
  const at = () => place(view, slot);
  const vertically = (dir) => (sub) => {
    const { head, empty } = sub.state.selection.main;
    if (!empty || completionStatus(sub.state) === 'active') return false;
    const next = sub.moveVertically(sub.state.selection.main, dir > 0);
    const edge = sub.coordsAtPos(dir > 0 ? sub.state.doc.length : 0);
    const now = sub.coordsAtPos(head);
    // Not on the first or last row of the pane.
    if (edge && now && Math.abs(edge.top - now.top) > 4 && next.head !== head) return false;
    const here = at();
    if (here) leave(view, here.block, dir);
    return true;
  };
  const sideways = (dir) => (sub) => {
    const { head, empty } = sub.state.selection.main;
    if (!empty || head !== (dir < 0 ? 0 : sub.state.doc.length)) return false;
    const here = at();
    if (!here) return true;
    const other = here.block.type === 'columns' && here.block.panes[slot.index + dir];
    if (other) view.dispatch(goTo(dir < 0 ? other.to : other.from));
    else leave(view, here.block, dir);
    return true;
  };
  return Prec.highest(keymap.of([
    {
      any: (_sub, event) => {
        if (!(event.ctrlKey || event.metaKey) || !['z', 'y', 'e', 's', 'f', 'g'].includes(event.key.toLowerCase())) return false;
        if (!runScopeHandlers(view, event, 'editor')) return false;
        event.preventDefault();
        return true;
      },
    },
    { key: 'ArrowUp', run: vertically(-1) },
    { key: 'ArrowDown', run: vertically(1) },
    { key: 'ArrowLeft', run: sideways(-1) },
    { key: 'ArrowRight', run: sideways(1) },
    {
      key: 'Backspace',
      run: (sub) => {
        // An empty column goes.
        if (sub.state.doc.length || sub.state.readOnly) return false;
        const here = at();
        if (!here) return true;
        if (here.block.type !== 'columns') return false;
        const other = here.block.panes[slot.index ? slot.index - 1 : 1];
        const set = view.state.changes(removePane(view.state.doc, here.block, slot.index));
        view.dispatch({
          changes: set,
          selection: { anchor: set.mapPos(slot.index ? other.to : other.from, slot.index ? -1 : 1) },
          annotations: [isolateHistory.of('full'), blockEdit.of(true)],
          userEvent: 'delete.column',
        });
        return true;
      },
    },
    {
      // Once picks the block in the pane, twice all of the columns or tabs.
      key: 'Escape',
      run: (sub) => {
        if (completionStatus(sub.state) !== null || !sub.state.field(blockSelection, false)) return false;
        const here = at();
        if (here) selectBlocks(view, here.block.open);
        view.focus();
        return true;
      },
    },
  ]));
}

// ---------------------------------------------------------------- what the note shows in a pane

/** Another person's cursor, drawn as y-codemirror draws it in the note. */
class RemoteCaret extends WidgetType {
  constructor(color, name) {
    super();
    this.color = color;
    this.name = name;
  }

  eq(other) {
    return other.color === this.color && other.name === this.name;
  }

  toDOM() {
    const caret = document.createElement('span');
    caret.className = 'cm-ySelectionCaret';
    caret.style.cssText = `background-color:${this.color};border-color:${this.color}`;
    const dot = document.createElement('div');
    dot.className = 'cm-ySelectionCaretDot';
    const info = document.createElement('div');
    info.className = 'cm-ySelectionInfo';
    info.textContent = this.name;
    caret.append('\u2060', dot, '\u2060', info, '\u2060');
    return caret;
  }
}

/** What is drawn in a pane from the note: what its search finds, and where others are. */
const paneDecorations = (view, slot) => ViewPlugin.fromClass(class {
  constructor(sub) {
    this.sub = sub;
    this.decorations = this.build(sub);
  }

  update(update) {
    if (update.docChanged || update.viewportChanged
      || update.transactions.some((tr) => tr.effects.some((e) => e.is(paneRefresh)))) {
      this.decorations = this.build(update.view);
    }
  }

  build(sub) {
    const marks = [];
    const { length } = sub.state.doc;
    // What the note's search finds.
    if (searchPanelOpen(view.state)) {
      const query = getSearchQuery(view.state);
      if (query.valid) {
        for (const { from, to } of sub.visibleRanges) {
          const cursor = query.getCursor(sub.state, from, to);
          for (let next = cursor.next(); !next.done; next = cursor.next()) {
            const main = sub.state.selection.main;
            const picked = main.from === next.value.from && main.to === next.value.to;
            marks.push(Decoration.mark({ class: picked ? 'cm-searchMatch cm-searchMatch-selected' : 'cm-searchMatch' })
              .range(next.value.from, next.value.to));
          }
        }
      }
    }
    // Where the others are.
    const presence = view.state.facet(paneContext)?.presence?.();
    const start = slot.from;
    for (const c of presence?.cursors() ?? []) {
      const a = Math.min(c.anchor, c.head) - start;
      const b = Math.max(c.anchor, c.head) - start;
      const head = c.head - start;
      if (a > b || head < 0 || head > length || start === null) continue;
      if (b > a && a < length && b > 0) {
        marks.push(Decoration.mark({ class: 'cm-ySelection', attributes: { style: `background-color:${c.color}33` } })
          .range(Math.max(0, a), Math.min(length, b)));
      }
      marks.push(Decoration.widget({ widget: new RemoteCaret(c.color, c.name), side: c.head > c.anchor ? -1 : 1 }).range(head));
    }
    return Decoration.set(marks, true);
  }
}, { decorations: (v) => v.decorations });

function paneState(view, slot, text) {
  const context = view.state.facet(paneContext);
  return EditorState.create({
    doc: text,
    extensions: [
      fragmentFacet.of(true),
      paneIdle,
      EditorView.focusChangeEffect.of((_state, focusing) => setPaneFocus.of(focusing)),
      paneKeys(view, slot),
      keepInside,
      // Co-editing closes its undo step around commands on blocks.
      undoBoundary.of(() => view.state.facet(undoBoundary).forEach((f) => f())),
      EditorState.readOnly.of(view.state.readOnly),
      EditorView.editable.of(!view.state.readOnly),
      context?.extensions(view) ?? [],
      paneDecorations(view, slot),
      yRemoteSelectionsTheme,
      EditorView.updateListener.of((u) => {
        if (u.geometryChanged) view.requestMeasure();
        // A click where the pane's cursor already is moves the note's cursor there too.
        if (u.focusChanged && u.view.hasFocus) {
          queueMicrotask(() => {
            if (!u.view.hasFocus) return;
            const at = place(view, slot);
            if (!at) return;
            const sel = u.view.state.selection.main;
            const { head, anchor } = view.state.selection.main;
            const want = { anchor: at.pane.from + sel.anchor, head: at.pane.from + sel.head };
            if (want.head !== head || want.anchor !== anchor) {
              view.dispatch({ selection: want, userEvent: 'select', annotations: fromPane.of(true), filter: false });
            }
            publishCursor(view);
            view.plugin(paneController)?.mark();
          });
        }
      }),
    ],
  });
}

// ---------------------------------------------------------------------------
// Slots: a place in a block where the editor of one pane stands
// ---------------------------------------------------------------------------

/** Heights of panes by their text, so a block that is not drawn yet takes the right room. */
export const knownHeights = new Map();
const remember = (text, height) => {
  if (!height) return;
  knownHeights.delete(text);
  knownHeights.set(text, height);
  if (knownHeights.size > 400) knownHeights.delete(knownHeights.keys().next().value);
};

/** Editors of panes that left the page, to be used again: a new one costs far more. */
const spare = new WeakMap(); // note view -> EditorView[]
const SPARE = 12;

export class Slot {
  /** `host`: the element the editor goes in. */
  constructor(view, wrap, host, index, text, from) {
    this.view = view;
    this.wrap = wrap;
    this.host = host;
    this.index = index;
    this.text = text;
    this.from = from;
    this.editor = null;
  }

  mount() {
    if (this.editor || this.gone) return this.editor;
    const state = paneState(this.view, this, this.text);
    const old = spare.get(this.view)?.pop();
    this.host.textContent = '';
    this.host.classList.remove('nd-pane-wait');
    if (old) {
      this.editor = old;
      old.ndSlot = this;
      old.setState(state);
      this.host.appendChild(old.dom);
      // It asks for nothing before it is on the page.
      old.requestMeasure();
    } else {
      const sub = new EditorView({
        parent: this.host,
        state,
        dispatchTransactions: (trs, editor) => {
          editor.update(trs);
          if (editor.ndSlot) forward(editor.ndSlot.view, editor.ndSlot, editor, trs);
        },
      });
      sub.ndSlot = this;
      this.editor = sub;
    }
    this.host.style.minHeight = '';
    this.restoreToggles();
    return this.editor;
  }

  /** Stand-in until there is time: the text as it is, taking the room the editor will. */
  wait() {
    this.host.classList.add('nd-pane-wait');
    this.host.textContent = this.text.split('\n').slice(0, 30).join('\n').replace(/^(#{1,6}|[-*+>]) +|<[^<>]*>|[*`]/gm, '');
    const height = knownHeights.get(this.text) ?? estimate(this.text);
    this.host.style.minHeight = `${height}px`;
  }

  /** Open toggles are remembered by the note. */
  restoreToggles() {
    const sub = this.editor;
    queueMicrotask(() => {
      if (this.editor !== sub || !this.wrap.isConnected) return;
      const all = toggles(sub.state.doc);
      const at = all.length && place(this.view, this);
      if (!at) return;
      const inNote = toggles(this.view.state.doc);
      const open = all.filter((t) => {
        const outer = inNote.find((o) => o.from === at.pane.from + t.from);
        return outer ? isOpen(this.view.state, outer) : t.attrOpen;
      }).map((t) => t.sum);
      sub.dispatch({ ...restoreOpen(sub.state, open), annotations: fromNote.of(true) });
    });
  }

  /** The text is another one (a change of the note, or another tab). */
  setText(text, index = this.index) {
    const other = index !== this.index;
    this.index = index;
    this.text = text;
    if (!this.editor) {
      if (this.host.classList.contains('nd-pane-wait')) this.wait();
    } else if (other) {
      this.editor.setState(paneState(this.view, this, text));
      this.restoreToggles();
    } else syncPane(this.editor, text);
  }

  release() {
    const sub = this.editor;
    this.editor = null;
    this.gone = true;
    if (!sub) return;
    remember(this.text, this.host.offsetHeight);
    sub.ndSlot = null;
    const list = spare.get(this.view) ?? [];
    spare.set(this.view, list);
    sub.dom.remove();
    if (list.length < SPARE && !this.view.plugin(paneController)?.gone) {
      // Emptied now, so that what its widgets hold (staged previews, frames) is given back.
      sub.setState(EditorState.create());
      list.push(sub);
    } else sub.destroy();
  }
}

export const estimate = (text) => Math.max(1, text.split('\n').length) * 25 + 4;

// ---------------------------------------------------------------------------
// The controller: the note's cursor, shown by the editor of its pane
// ---------------------------------------------------------------------------

export const paneController = ViewPlugin.fromClass(class {
  constructor(view) {
    this.view = view;
    this.queued = false;
    this.scroll = false;
    this.had = false; // a pane had the focus when the change came
    this.scrolled = 0; // when the note was last scrolled
    this.waiting = []; // slots whose editor is made when there is time
    this.frame = null;
    this.onScroll = () => { this.scrolled = performance.now(); };
    view.scrollDOM.addEventListener('scroll', this.onScroll, { passive: true });
  }

  /** While the note is being scrolled no editor is made: a stand-in takes its place. */
  busy() {
    return performance.now() - this.scrolled < 120;
  }

  add(slot) {
    if (!this.busy()) {
      slot.mount();
      return;
    }
    slot.wait();
    this.waiting.push(slot);
    this.pump();
  }

  pump() {
    if (this.frame !== null) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = null;
      this.waiting = this.waiting.filter((s) => !s.gone && !s.editor);
      if (!this.waiting.length) return;
      // Scrolling goes on: look again in the next frame.
      if (this.busy()) {
        this.pump();
        return;
      }
      // What is on the screen first, one a frame.
      const box = this.view.scrollDOM.getBoundingClientRect();
      const seen = this.waiting.findIndex((s) => {
        const r = s.host.getBoundingClientRect();
        return r.bottom > box.top && r.top < box.bottom;
      });
      const [slot] = this.waiting.splice(Math.max(0, seen), 1);
      slot.mount();
      this.view.requestMeasure();
      if (this.waiting.length) this.pump();
    });
  }

  update(update) {
    if (update.transactions.some((tr) => tr.annotation(fromPane))) return;
    if (update.docChanged) this.follow(update);
    const query = searchPanelOpen(update.startState) !== searchPanelOpen(update.state)
      || !getSearchQuery(update.startState).eq(getSearchQuery(update.state));
    const refresh = query || update.transactions.some((tr) => tr.effects.some((e) => e.is(paneRefresh)));
    if (!(refresh || update.docChanged || update.selectionSet || update.focusChanged || update.viewportChanged
      || update.transactions.some((tr) => tr.effects.length || tr.reconfigured))) return;
    this.refresh ||= refresh || update.docChanged;
    // Asked before the note is drawn again, which may take a pane's editor off the page.
    this.had ||= Boolean(document.activeElement?.closest?.('.nd-panes') && this.view.dom.contains(document.activeElement));
    this.scroll ||= update.transactions.some((tr) => tr.scrollIntoView
      || tr.effects.some((e) => e.value?.range !== undefined));
    this.schedule();
  }

  /**
   * What changes the note, into the panes' editors, change by change. It runs before the note
   * is drawn again, so the widgets are still at their old places. (A widget drawn later has its
   * texts set by `updateDOM`, which then finds nothing to do.)
   */
  follow({ startState, state, changes }) {
    for (const wrap of this.wraps()) {
      const old = containerAtLine(startState.doc, startState.doc.lineAt(this.view.posAtDOM(wrap)).number);
      const next = old && containerAtLine(state.doc, state.doc.lineAt(changes.mapPos(old.from, 1)).number);
      if (!next || next.type !== old.type || next.panes.length !== old.panes.length) continue;
      for (const slot of wrap.ndPanes.slots) {
        const was = old.panes[slot.index];
        const now = next.panes[slot.index];
        const sub = slot.editor;
        slot.from = now.from;
        if (!sub || sub.state.doc.toString() !== startState.sliceDoc(was.from, was.to)) continue;
        const text = state.sliceDoc(now.from, now.to);
        const set = intoPane(sub.state.doc.toString(), text, changes, was.from);
        if (!set) continue;
        slot.text = text;
        paneStats.synced++;
        sub.dispatch({ changes: set, annotations: fromNote.of(true), filter: false });
      }
    }
  }

  schedule() {
    if (this.queued) return;
    this.queued = true;
    queueMicrotask(() => {
      this.queued = false;
      if (!this.gone) this.sync();
    });
  }

  wraps() {
    return [...this.view.contentDOM.querySelectorAll('.nd-panes')]
      .filter((el) => el.ndPanes && el.ndPanes.view === this.view);
  }

  /** Mark the blocks that are selected, and hide the note's own cursor under a pane. */
  mark() {
    const { view } = this;
    const { from, to, empty } = view.state.selection.main;
    view.dom.classList.toggle('nd-in-pane', Boolean(paneTarget(view.state)));
    const picked = view.state.field(blockSelection, false);
    for (const wrap of this.wraps()) {
      const block = blockOfWrap(view, wrap);
      wrap.classList.toggle('is-selected', Boolean(block && !picked && !empty && from <= block.from && to >= block.to));
    }
  }

  sync(retry = 3) {
    const { view } = this;
    this.mark();
    const target = paneTarget(view.state);
    const focused = document.activeElement;
    const inPanes = Boolean(focused?.closest?.('.nd-pane') && view.dom.contains(focused));
    const wraps = this.wraps();
    const refresh = this.refresh;
    this.refresh = false;
    let slot = null;
    for (const wrap of wraps) {
      const block = blockOfWrap(view, wrap);
      for (const s of wrap.ndPanes.slots) {
        const pane = block?.panes[s.index];
        if (pane) s.from = pane.from;
        if (target && block?.from === target.block.from && s.index === target.index) {
          slot = s;
          continue;
        }
        if (!s.editor) continue;
        // No other pane keeps a selection of its own.
        const { main } = s.editor.state.selection;
        if (!main.empty) s.editor.dispatch({ selection: { anchor: main.head }, annotations: fromNote.of(true), filter: false });
      }
      if (refresh) wrap.ndPanes.slots.forEach((s) => s.editor?.dispatch({ effects: paneRefresh.of(null), annotations: fromNote.of(true) }));
    }
    // Never from something else that has it, like the find panel, a tab or a menu.
    const free = !focused || focused === document.body || focused === view.contentDOM;
    const mayFocus = inPanes || focused === view.contentDOM || (this.had && free);
    if (!target) {
      // The cursor left the panes: the note takes the focus back.
      if (mayFocus && focused !== view.contentDOM) view.focus();
      this.had = false;
      this.scroll = false;
      return;
    }
    const sub = slot?.mount();
    if (!sub) {
      if (retry) requestAnimationFrame(() => !this.gone && this.sync(retry - 1));
      return;
    }
    const { anchor, head } = view.state.selection.main;
    const want = { anchor: anchor - target.pane.from, head: head - target.pane.from };
    const now = sub.state.selection.main;
    if (want.anchor !== now.anchor || want.head !== now.head) {
      sub.dispatch({ selection: want, annotations: fromNote.of(true), filter: false });
    }
    if (mayFocus && !sub.dom.contains(focused)) sub.focus();
    if (mayFocus) publishCursor(view);
    if (this.scroll) {
      const show = () => {
        if (this.gone || !sub.dom.isConnected) return;
        const { head: at } = sub.state.selection.main;
        const box = view.scrollDOM.getBoundingClientRect();
        const here = sub.coordsAtPos(at);
        // Far away (a find or the outline): to the middle, else only as far as needed.
        const y = here && here.top >= box.top + 20 && here.bottom <= box.bottom - 20 ? 'nearest' : 'center';
        sub.dispatch({ effects: EditorView.scrollIntoView(at, { y }), annotations: fromNote.of(true) });
      };
      show();
      // Again when the note has done its own scrolling, which only aims at the whole block.
      requestAnimationFrame(() => requestAnimationFrame(show));
    }
    this.had = false;
    this.scroll = false;
  }

  destroy() {
    this.gone = true;
    if (this.frame !== null) cancelAnimationFrame(this.frame);
    this.view.scrollDOM.removeEventListener('scroll', this.onScroll);
    for (const sub of spare.get(this.view) ?? []) sub.destroy();
    spare.delete(this.view);
  }
});

// ---------------------------------------------------------------------------
// For the app and for tests
// ---------------------------------------------------------------------------

/** The editors of every block on the page, made now if they were still waiting. */
export const paneEditors = (view) => view.plugin(paneController)?.wraps()
  .map((w) => w.ndPanes.slots.map((s) => s.mount())) ?? [];

/** The slot whose editor is under the point, if any. */
export function slotAt(view, x, y) {
  for (const wrap of view.plugin(paneController)?.wraps() ?? []) {
    for (const slot of wrap.ndPanes.slots) {
      const r = slot.host.getBoundingClientRect();
      if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) return slot;
    }
  }
  return null;
}

/** The line of the note at height `top` (of the window) inside the block at `pos`, or null. */
export function paneLineAt(view, pos, top) {
  const wrap = view.plugin(paneController)?.wraps().find((w) => view.posAtDOM(w) === pos);
  const block = wrap && blockOfWrap(view, wrap);
  if (!block) return null;
  const inside = paneTarget(view.state);
  const slots = wrap.ndPanes.slots.filter((s) => s.editor);
  // The column with the cursor, else the first.
  const slot = slots.find((s) => inside && inside.block.from === block.from && s.index === inside.index) ?? slots[0];
  if (!slot) return null;
  const sub = slot.editor;
  const y = top - sub.documentTop;
  const row = sub.lineBlockAtHeight(Math.max(0, y));
  const part = Math.min(0.99, Math.max(0, (y - row.top) / (row.height || 1)));
  return view.state.doc.lineAt(block.panes[slot.index].from).number + sub.state.doc.lineAt(row.from).number - 1 + part;
}

/** Where line `n` of the note is drawn inside a pane (a window height), or null. */
export function paneLineTop(view, n) {
  const pos = view.state.doc.line(n).from;
  for (const wrap of view.plugin(paneController)?.wraps() ?? []) {
    for (const slot of wrap.ndPanes.slots) {
      const pane = place(view, slot)?.pane;
      if (!pane || pos < pane.from || pos > pane.to) continue;
      const sub = slot.mount();
      return sub.documentTop + sub.lineBlockAt(pos - pane.from).top;
    }
  }
  return null;
}

export function paneExtension(context) {
  return [paneContext.of(context), activeTabs, noteKeys, noteGuard, paneController];
}
