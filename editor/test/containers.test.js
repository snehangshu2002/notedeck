// Columns and tabs: the model, and the note and its panes staying the same text.
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorState, Text, Transaction } from '@codemirror/state';
import { history, redo, undo, redoDepth, undoDepth } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import {
  MAX_COLUMNS, addPane, columnsSource, containers, diff, duplicatePane, guardContainerChanges, movePane, paneAt,
  paneTextState, removePane, renamePane, resize, setWidths, tabsSource, unwrapContainer, wrapInColumns,
} from '../src/containers.js';
import {
  activeTabs, forwardSpec, keepInside, noteGuard, paneEdge, paneStep, setTab, shownTab,
} from '../src/panes.js';
import { fragmentFacet } from '../src/fragment.js';
import { moveAcross } from '../src/drop.js';
import * as Y from 'yjs';
import {
  frontMatter, pageBackspace, pageDelete, pageEnter, pageExtension, pageInput, pageTab, titleLineNumber,
} from '../src/page-mode.js';
import { toggles } from '../src/toggles.js';
import { blockOfLine } from '../src/blocks.js';
import { deleteBlocks, duplicateBlocks, moveBlocks, moveStep, turnInto } from '../src/block-commands.js';
import { toggleMark, setColor } from '../src/format-commands.js';
import { slashEntries } from '../src/page-slash.js';

const pageOf = (...blocks) => [
  '---', 'editor: page', '---', '', '# Title', '', 'Before the blocks.', '',
  blocks[0], '', 'Between.', '', blocks[1], '', 'After.',
].join('\n');
const PAGE = pageOf(
  columnsSource(['## Left\n\n- one\n- two', 'Right text.\n\n1. a\n2. b'], [40, null]),
  columnsSource(['', 'x', '```js\n</div>\n```']),
);
const TABBED = pageOf(
  tabsSource([{ name: 'One', text: '## Head\n\n- one\n- two' }, { name: 'Two', text: '<details>\n<summary>T</summary>\n\nin\n\n</details>' }]),
  columnsSource(['left', 'right']),
);

const noteState = (doc) => EditorState.create({
  doc,
  extensions: [markdown({ extensions: [GFM] }), history({ minDepth: 100000 }), activeTabs, noteGuard, pageExtension()],
});
const paneState = (text) => EditorState.create({
  doc: text, extensions: [fragmentFacet.of(true), keepInside, markdown({ extensions: [GFM] }), pageExtension()],
});

const allPanes = (doc) => containers(doc).flatMap((block) => block.panes.map((pane, index) => ({ block, pane, index })));
const textOf = (doc, pane) => doc.sliceString(pane.from, pane.to);

/** The invariants: blocks still read, every pane's text a legal one. */
function check(doc, count, what) {
  const blocks = containers(doc);
  if (count !== undefined) assert.equal(blocks.length, count, `${what}: blocks in\n${doc.toString()}`);
  for (const { pane, block } of allPanes(doc)) {
    const text = textOf(doc, pane);
    assert.ok(paneTextState(text).ok, `${what}: pane text ${JSON.stringify(text)}`);
    assert.equal(doc.sliceString(pane.from - 2, pane.from), '\n\n', what);
    const tag = block.type === 'tabs' ? '</details>' : '</div>';
    assert.equal(doc.sliceString(pane.to, pane.to + tag.length + 2), `\n\n${tag}`, what);
  }
}

const apply = (doc, changes) => noteState(doc).update({ changes, filter: false }).state.doc;

test('the saved form is read, and only that form', () => {
  const doc = noteState(PAGE).doc;
  const blocks = containers(doc);
  assert.equal(blocks.length, 2);
  assert.deepEqual(blocks[0].panes.map((c) => c.width), [40, null]);
  assert.equal(doc.sliceString(blocks[0].panes[0].from, blocks[0].panes[0].to), '## Left\n\n- one\n- two');
  assert.deepEqual(blocks[1].panes.map((c) => doc.sliceString(c.from, c.to)), ['', 'x', '```js\n</div>\n```']);
  const read = (text) => containers(Text.of(text.split('\n'))).length;
  const good = columnsSource(['a', 'b']);
  assert.equal(read(good), 1);
  assert.equal(read(`\`\`\`\n${good}\n\`\`\``), 0, 'in code');
  assert.equal(read(good.replace('nd-column">', 'nd-column" style="x">')), 0);
  assert.equal(read(good.replace('nd-column">', 'nd-column nd-w-33">')), 0, 'widths are steps of five');
  assert.equal(read(good.replace('a\n\n</div>', 'a\n</div>')), 0, 'no blank line');
  assert.equal(read(columnsSource([good, 'b'])), 1, 'only the inner one: no columns in columns');
  assert.equal(read(columnsSource(['<div class="nd-c-red">\n\nr\n\n</div>', 'b'])), 1, 'a coloured block in a column');
});

test('a column is not the page: no title, no front matter', () => {
  const state = paneState('---\nx\n---\n\n# Head');
  assert.equal(frontMatter(state), null);
  assert.equal(titleLineNumber(state), 0);
  const typed = state.update({ changes: { from: state.doc.length, insert: 'ing' }, userEvent: 'input.type' }).state;
  assert.equal(titleLineNumber(typed), 0);
});

test('nothing in a column can end or swallow the tags', () => {
  let s = paneState('a');
  s = s.update({ changes: { from: 1, insert: '\n</div>' }, userEvent: 'input.paste' }).state;
  assert.equal(s.doc.toString(), 'a', 'a stray closing tag is refused');
  s = s.update({ changes: { from: 1, insert: '\n```js\nx' }, userEvent: 'input.paste' }).state;
  assert.equal(s.doc.toString(), 'a\n```js\nx\n```', 'an open fence is closed');
  assert.equal(paneState('a').update({ changes: { from: 0, insert: '<!-- ' }, userEvent: 'input' }).state.doc.toString(), 'a');
});

test('typing in the note cannot cut a tag', () => {
  const state = noteState(PAGE);
  const [block] = containers(state.doc);
  for (const [from, to, insert] of [
    [block.from - 3, block.from + 5, ''], [block.from + 3, block.from + 3, 'x'], [block.panes[0].to, block.panes[1].from, ''],
    [block.to - 2, block.to + 4, 'y'], [block.from, block.from, 'glued'], [block.to, block.to, 'glued'], [block.to, block.to + 1, ''],
    [block.from - 1, block.from, ''],
  ]) {
    const next = state.update({ changes: { from, to, insert }, userEvent: insert ? 'input.type' : 'delete' }).state;
    check(next.doc, 2, `${from}-${to} ${insert}`);
  }
  // All of it can go.
  const gone = state.update({ changes: { from: block.from - 2, to: block.to }, userEvent: 'delete' }).state;
  assert.equal(containers(gone.doc).length, 1);
});

test('the keys beside the block go into the first and last column', () => {
  const state = noteState(PAGE);
  const [block] = containers(state.doc);
  const at = (pos) => state.update({ selection: { anchor: pos } }).state;
  const before = state.doc.line(block.open - 2);
  const after = state.doc.line(block.close + 2);
  assert.equal(paneStep(at(before.from), true).selection.head, block.panes[0].from);
  assert.equal(paneStep(at(after.from), false).selection.head, block.panes[0].to);
  assert.equal(paneEdge(at(before.to), 1, false).selection.head, block.panes[0].from);
  assert.equal(paneEdge(at(after.from), -1, false).selection.head, block.panes[1].to);
  assert.equal(paneEdge(at(after.from), -1, true).selection.head, block.panes[1].to);
});

test('removing a column, and the last but one', () => {
  const doc = noteState(PAGE).doc;
  const [a, b] = containers(doc);
  const apply = (change) => noteState(doc).update({ changes: change }).state.doc;
  const two = apply(removePane(doc, a, 0));
  assert.ok(two.toString().includes('Before the blocks.\n\nRight text.\n\n1. a\n2. b\n\nBetween.'));
  const wrapped = noteState('x\n\nkeep me\n\ny').update({ changes: wrapInColumns(3, 10, 'moved') }).state.doc;
  assert.equal(wrapped.toString(), `x\n\n${columnsSource(['keep me', 'moved'])}\n\ny`);
  for (let i = 0; i < 3; i++) {
    const next = apply(removePane(doc, b, i));
    check(next, 2, `remove ${i}`);
    assert.equal(containers(next)[1].panes.length, 2);
  }
});

test('columns are one block of the page', () => {
  const state = noteState(PAGE);
  const [block] = containers(state.doc);
  for (const n of [block.open, block.open + 1, block.open + 4, block.close]) {
    const found = blockOfLine(state, n);
    assert.deepEqual([found.type, found.first, found.last], ['columns', block.open, block.close]);
  }
  const moved = state.update(moveStep(state, block.open, block.close, -1)).state;
  check(moved.doc, 2, 'moved up');
  assert.ok(moved.doc.toString().indexOf('nd-columns') < moved.doc.toString().indexOf('Before the'));
  const copy = state.update(duplicateBlocks(state, block.open, block.close)).state;
  check(copy.doc, 3, 'duplicated');
  const gone = state.update(deleteBlocks(state, block.open, block.close)).state;
  check(gone.doc, 1, 'deleted');
});

test('columns and tabs are offered only on the page itself', () => {
  const ids = (where) => slashEntries('col', where, false).map((e) => e.entry.id).filter((id) => id.startsWith('columns'));
  assert.deepEqual(ids({ outermost: true }), ['columns-2', 'columns-3', 'columns-4', 'columns-5']);
  assert.deepEqual(ids({}), []);
  assert.ok(slashEntries('tabs', { outermost: true }, false).some((e) => e.entry.id === 'tabs'));
  assert.ok(!slashEntries('tabs', {}, false).some((e) => e.entry.id === 'tabs'));
});

test('tabs are read, their names kept safe, and their tags are no toggles', () => {
  const source = tabsSource([{ name: 'A <b> & c', text: '<details>\n<summary>In</summary>\n\nx\n\n</details>' }, { name: 'Two' }]);
  const doc = noteState(`x\n\n${source}`).doc;
  const [block] = containers(doc);
  assert.equal(block.type, 'tabs');
  assert.deepEqual(block.panes.map((p) => p.name), ['A <b> & c', 'Two']);
  assert.ok(source.includes('<summary>A &lt;b&gt; &amp; c</summary>'));
  assert.deepEqual(toggles(doc).map((t) => doc.line(t.sum).text), ['<summary>In</summary>']);
  const read = (text) => containers(Text.of(text.split('\n'))).map((b) => b.type);
  assert.deepEqual(read(source.replace('<details>', '<details open>')), []);
  assert.deepEqual(read(source.replace('Two</summary>', '<i>Two</i></summary>')), []);
  // No nesting either way: only the inner one is read.
  assert.deepEqual(read(tabsSource([{ name: 'n', text: columnsSource(['a', 'b']) }])), ['columns']);
  assert.deepEqual(read(columnsSource([tabsSource([{ name: 'n' }]), 'b'])), ['tabs']);
});

test('the shown tab follows the cursor and effects, and is not written', () => {
  const state = noteState(`x\n\n${tabsSource([{ name: 'a', text: 'one' }, { name: 'b', text: 'two' }])}\n\ny`);
  const [block] = containers(state.doc);
  assert.equal(shownTab(state, block), 0);
  const shown = state.update({ effects: setTab.of({ pos: block.from, index: 1 }) }).state;
  assert.equal(shownTab(shown, block), 1);
  const found = state.update({ selection: { anchor: block.panes[1].from } }).state;
  assert.equal(shownTab(found, block), 1);
  // Text put in above: still the same tab.
  const moved = found.update({ changes: { from: 0, insert: 'new\n\n' }, selection: { anchor: 0 } }).state;
  assert.equal(shownTab(moved, containers(moved.doc)[0]), 1);
  assert.equal(found.doc.toString(), state.doc.toString());
});

test('adding, moving, duplicating, renaming and removing columns and tabs', () => {
  for (const type of ['columns', 'tabs']) {
    const names = (i) => ({ name: `n${i}` });
    const source = type === 'columns' ? columnsSource(['a', 'b', 'c']) : tabsSource([0, 1, 2].map((i) => ({ ...names(i), text: 'abc'[i] })));
    const doc = noteState(`x\n\n${source}\n\ny`).doc;
    const [block] = containers(doc);
    const texts = (next) => containers(next)[0].panes.map((p) => textOf(next, p));
    for (let i = 0; i <= 3; i++) {
      const next = apply(doc, addPane(doc, block, i, 'new', { name: 'N' }));
      check(next, 1, `add ${type} ${i}`);
      const want = ['a', 'b', 'c'];
      want.splice(i, 0, 'new');
      assert.deepEqual(texts(next), want);
    }
    for (let i = 0; i < 3; i++) {
      for (let j = 0; j < 3; j++) {
        const next = apply(doc, movePane(doc, block, i, j));
        check(next, 1, `move ${type} ${i} ${j}`);
        const want = ['a', 'b', 'c'];
        want.splice(j, 0, ...want.splice(i, 1));
        assert.deepEqual(texts(next), want);
      }
      assert.equal(texts(apply(doc, duplicatePane(doc, block, i))).length, 4);
      const gone = apply(doc, removePane(doc, block, i));
      check(gone, 1, `remove ${type} ${i}`);
      assert.deepEqual(texts(gone), ['a', 'b', 'c'].filter((_, k) => k !== i));
    }
    if (type === 'tabs') {
      const renamed = apply(doc, renamePane(block, 1, 'x <y>\nz'));
      assert.equal(containers(renamed)[0].panes[1].name, 'x <y> z');
      let one = doc;
      for (let i = 0; i < 2; i++) one = apply(one, removePane(one, containers(one)[0], 0));
      assert.deepEqual(texts(one), ['c']);
      assert.equal(apply(one, removePane(one, containers(one)[0], 0)).toString(), 'x\n\n\n\ny');
    }
  }
  assert.equal(MAX_COLUMNS, 5);
});

test('turning columns and tabs into plain blocks keeps everything', () => {
  const cases = [['a', 'b'], ['', 'b'], ['a', ''], ['', ''], ['- x\n- y', '```\n</div>\n```', 'z']];
  for (const texts of cases) {
    const doc = noteState(`before\n\n${columnsSource(texts)}\n\nafter`).doc;
    const out = apply(doc, unwrapContainer(doc, containers(doc)[0])).toString();
    const want = ['before', ...texts.filter((t) => t), 'after'].join('\n\n');
    assert.equal(out.replace(/\n{3,}/g, '\n\n'), want, JSON.stringify(texts));
    const tabs = noteState(`before\n\n${tabsSource(texts.map((text, i) => ({ name: `T${i}`, text })))}\n\nafter`).doc;
    const flat = apply(tabs, unwrapContainer(tabs, containers(tabs)[0])).toString();
    const wanted = ['before', ...texts.flatMap((t, i) => (t ? [`### T${i}`, t] : [`### T${i}`])), 'after'].join('\n\n');
    assert.equal(flat.replace(/\n{3,}/g, '\n\n'), wanted, JSON.stringify(texts));
  }
});

test('widths change the tags only, in steps of five', () => {
  const doc = noteState(columnsSource(['a', 'b', 'c'], [60, null, null])).doc;
  const [block] = containers(doc);
  const next = apply(doc, setWidths(doc, block, [50, 30, 20]));
  assert.deepEqual(containers(next)[0].panes.map((p) => p.width), [50, 30, 20]);
  assert.deepEqual(allPanes(next).map((p) => textOf(next, p.pane)), ['a', 'b', 'c']);
  assert.equal(apply(next, setWidths(next, containers(next)[0], [null, null, null])).toString(), columnsSource(['a', 'b', 'c']));
  assert.deepEqual(resize([null, null], 0, 10), [60, 40]);
  assert.deepEqual(resize([null, null], 0, 90), [90, 10]);
  assert.deepEqual(resize([null, null], 0, -90), [10, 90]);
  for (const widths of [[null, null, null], [95, 10, 10], [null, 40, null, null, null]]) {
    for (let delta = -100; delta <= 100; delta += 7) {
      for (const w of resize(widths, 1, delta)) assert.ok(w % 5 === 0 && w >= 10 && w <= 95, `${widths} ${delta}: ${w}`);
    }
  }
});

test('beside a block: columns on either side of it', () => {
  const doc = noteState('x\n\nkeep\n\ny').doc;
  for (const before of [false, true]) {
    const out = apply(doc, wrapInColumns(3, 7, 'moved', before)).toString();
    assert.equal(out, `x\n\n${columnsSource(before ? ['moved', 'keep'] : ['keep', 'moved'])}\n\ny`);
  }
});

// ---------------------------------------------------------------------------
// Thousands of edits
// ---------------------------------------------------------------------------

function random(seed) {
  let s = seed;
  return (n) => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return Math.floor((s / 4294967296) * n);
  };
}

const WORDS = ['a', 'b ', ' ', '-', '#', '>', '`', '|', '*', '[', ']', '<', '/', 'div', '\n', '\n\n', '```', '- ', '1. ', '<u>', '</div>', '$$', '<!--'];

/** One thing a user does in an editor, as a transaction spec or null. */
function act(state, rnd) {
  const len = state.doc.length;
  const pos = rnd(len + 1);
  const at = state.update({ selection: { anchor: pos } }).state;
  const line = at.doc.lineAt(pos).number;
  const word = WORDS[rnd(WORDS.length)];
  const end = Math.min(len, pos + rnd(20));
  const block = () => blockOfLine(at, line);
  const choices = [
    () => pageInput(at, pos, pos, word) ?? { changes: { from: pos, insert: word }, selection: { anchor: pos + word.length }, userEvent: 'input.type' },
    () => ({ changes: { from: pos, insert: word }, selection: { anchor: pos + word.length }, userEvent: 'input.type' }),
    () => pageEnter(at),
    () => pageBackspace(at),
    () => pageBackspace(at) ?? (pos ? { changes: { from: pos - 1, to: pos }, userEvent: 'delete.backward' } : null),
    () => pageDelete(at),
    () => ({ changes: { from: pos, to: end }, userEvent: 'delete.selection' }),
    () => ({ changes: { from: pos, to: end, insert: word }, userEvent: 'input.paste' }),
    () => pageTab(at, rnd(2) ? 1 : -1),
    () => toggleMark(state.update({ selection: { anchor: pos, head: end } }).state, ['bold', 'italic', 'code'][rnd(3)]),
    () => setColor(state.update({ selection: { anchor: pos, head: end } }).state, 'c', 'red'),
    () => block() && turnInto(at, block().first, block().last, ['h1', 'bullet', 'todo', 'quote', 'text', 'number', 'code'][rnd(7)]),
    () => block() && moveStep(at, block().first, block().last, rnd(2) ? 1 : -1),
    () => block() && duplicateBlocks(at, block().first, block().last),
    () => block() && deleteBlocks(at, block().first, block().last),
  ];
  try {
    const spec = choices[rnd(choices.length)]();
    // A command returns a spec for the state it was given, or "nothing" to swallow the key.
    return spec && (spec.changes || spec.selection) ? spec : null;
  } catch (error) {
    // Failures of the page's own commands on random text are not this test's subject.
    act.failures++;
    return null;
  }
}
act.failures = 0;

function run(page, seed, steps, stats) {
  const rnd = random(seed);
  let note = noteState(page);
  // The editors of the columns, kept alive and synced as the widget does it.
  let subs = [];
  const sync = () => {
    const columns = allPanes(note.doc);
    subs = columns.map((c, i) => {
      const text = note.sliceDoc(c.pane.from, c.pane.to);
      let sub = subs[i];
      if (!sub) return paneState(text);
      const old = sub.doc.toString();
      if (old !== text) sub = sub.update({ changes: diff(old, text), filter: false }).state;
      return sub;
    });
    columns.forEach((c, i) => assert.equal(subs[i].doc.toString(), note.sliceDoc(c.pane.from, c.pane.to), `seed ${seed}: column ${i}`));
  };
  const apply = (tr) => { note = tr.state; sync(); };
  const command = (cmd) => cmd({ state: note, dispatch: apply });
  sync();
  const blocks = containers(note.doc).length;
  for (let step = 0; step < steps; step++) {
    const what = rnd(20);
    if (what < 13 && subs.length) {
      const i = rnd(subs.length);
      const spec = act(subs[i], rnd);
      if (!spec) continue;
      let tr;
      // pageDelete can put the cursor past the end (e.g. "- <u>**]**", Delete at 7): a fault of
      // page mode without columns too, so it only counts here.
      try { tr = subs[i].update(spec); } catch (e) { if (e.name !== 'RangeError') throw e; act.failures++; continue; }
      const { pane: column } = allPanes(note.doc)[i];
      const before = note.doc.toString();
      const outside = before.slice(0, column.from) + '\u0000' + before.slice(column.to);
      subs[i] = tr.state;
      if (tr.docChanged || tr.selection) apply(note.update(forwardSpec(note.doc.length, column.from, tr)));
      // Nothing outside the column changed, and the column is what its editor has.
      const next = note.doc.toString();
      const now = allPanes(note.doc)[i].pane;
      assert.equal(next.slice(0, now.from) + '\u0000' + next.slice(now.to), outside, `seed ${seed} step ${step}: outside changed`);
      assert.equal(note.sliceDoc(now.from, now.to), tr.state.doc.toString(), `seed ${seed} step ${step}: column differs`);
      stats.inside++;
    } else if (what < 16) {
      // In the text around the columns, by hand and by the block commands.
      const free = [];
      for (let n = 1; n <= note.doc.lines; n++) {
        const l = note.doc.line(n);
        if (!containers(note.doc).some((b) => l.to >= b.from && l.from <= b.to) && n > 3) free.push(l);
      }
      if (!free.length) continue;
      const line = free[rnd(free.length)];
      const pos = line.from + rnd(line.length + 1);
      const word = ['a', ' ', '\n', 'zz'][rnd(4)];
      const spec = rnd(4) === 0 && pos > line.from
        ? { changes: { from: pos - 1, to: pos }, selection: { anchor: pos - 1 }, userEvent: 'delete' }
        : { changes: { from: pos, insert: word }, selection: { anchor: pos + word.length }, userEvent: 'input.type' };
      apply(note.update(spec));
      stats.outside++;
    } else if (what < 18) {
      if (undoDepth(note)) { command(undo); stats.undo++; }
    } else if (redoDepth(note)) {
      command(redo);
      stats.redo++;
    }
    check(note.doc, blocks, `seed ${seed} step ${step}`);
  }
  while (redoDepth(note)) command(redo);
  const final = note.doc.toString();
  let undone = 0;
  while (undoDepth(note)) { command(undo); undone++; }
  assert.equal(note.doc.toString(), page, `seed ${seed}: undoing all gives the text back`);
  while (redoDepth(note)) command(redo);
  assert.equal(note.doc.toString(), final, `seed ${seed}: redoing all gives the last text`);
  stats.steps += undone;
}

for (const [kind, page] of [['columns', PAGE], ['tabs and columns', TABBED]]) test(`random edits in ${kind}, around them and undo keep one text`, (t) => {
  const stats = { inside: 0, outside: 0, undo: 0, redo: 0, steps: 0 };
  const seeds = Number(process.env.SEEDS ?? 12);
  // SEEDS and STEPS make it longer; 2000 seeds of 200 steps take a few minutes.
  for (let seed = 1; seed <= seeds; seed++) run(page, seed, Number(process.env.STEPS ?? 130), stats);
  t.diagnostic(`${JSON.stringify(stats)}, page commands that threw: ${act.failures}`);
});

// ---------------------------------------------------------------------------
// Two people: the note of each bound to a shared Yjs text, as `collab.js` binds it
// ---------------------------------------------------------------------------

let peers = 0;

function peer(page) {
  const ydoc = new Y.Doc();
  // Which of two edits at one place comes first goes by this id: a run can be repeated.
  ydoc.clientID = ++peers;
  const ytext = ydoc.getText('text');
  const self = { ydoc, ytext, note: noteState(page), out: [] };
  self.undo = new Y.UndoManager(ytext, { trackedOrigins: new Set(['local']) });
  ydoc.on('update', (update, origin) => {
    if (origin !== 'remote' && origin !== 'start') self.out.push(update);
  });
  /** What is done here. */
  self.apply = (spec) => {
    const tr = self.note.update(spec);
    self.note = tr.state;
    ydoc.transact(() => {
      let shift = 0;
      tr.changes.iterChanges((from, to, _a, _b, insert) => {
        if (to > from) ytext.delete(from + shift, to - from);
        if (insert.length) ytext.insert(from + shift, insert.toString());
        shift += insert.length - (to - from);
      });
    }, 'local');
  };
  // What others did, and undo: from the shared text into the note.
  ytext.observe((event, transaction) => {
    if (transaction.origin === 'local' || transaction.origin === 'start') return;
    const changes = [];
    let at = 0;
    for (const part of event.delta) {
      if (part.retain !== undefined) at += part.retain;
      else if (part.insert !== undefined) changes.push({ from: at, insert: part.insert });
      else {
        changes.push({ from: at, to: at + part.delete });
        at += part.delete;
      }
    }
    self.note = self.note.update({ changes, filter: false }).state;
  });
  return self;
}

function pair(page) {
  const a = peer(page);
  a.ydoc.transact(() => a.ytext.insert(0, page), 'start');
  const b = peer(page);
  Y.applyUpdate(b.ydoc, Y.encodeStateAsUpdate(a.ydoc), 'start');
  a.out = [];
  b.out = [];
  const flush = () => {
    const [fromA, fromB] = [a.out.splice(0), b.out.splice(0)];
    for (const u of fromA) Y.applyUpdate(b.ydoc, u, 'remote');
    for (const u of fromB) Y.applyUpdate(a.ydoc, u, 'remote');
    assert.equal(a.note.doc.toString(), b.note.doc.toString(), 'the same text for both');
    assert.equal(a.note.doc.toString(), a.ytext.toString());
  };
  return { a, b, flush };
}

/** Do `command` in pane `i` of block `b`, as its editor forwards it. */
function inPane(who, b, i, command) {
  const pane = containers(who.note.doc)[b].panes[i];
  const sub = paneState(textOf(who.note.doc, pane));
  const spec = command(sub);
  if (!spec) return false;
  let tr;
  try { tr = sub.update(spec); } catch (e) { if (e.name !== 'RangeError') throw e; return false; }
  if (!tr.docChanged) return false;
  who.apply(forwardSpec(who.note.doc.length, pane.from, tr));
  return true;
}

const typing = (text, at = -1) => (s) => {
  const pos = at < 0 ? s.doc.length : at;
  return { changes: { from: pos, insert: text }, selection: { anchor: pos + text.length }, userEvent: 'input.type' };
};

for (const [kind, page] of [['columns', PAGE], ['tabs', TABBED]]) {
  test(`co-editing ${kind}: both texts are kept, and undo takes back only your own`, () => {
    for (const [i, j] of [[0, 1], [0, 0], [1, 1]]) {
      const { a, b, flush } = pair(page);
      inPane(a, 0, i, typing(' AAA', 0));
      inPane(b, 0, j, typing(' BBB'));
      flush();
      check(a.note.doc, containers(noteState(page).doc).length, kind);
      assert.ok(a.note.doc.toString().includes(' AAA') && a.note.doc.toString().includes(' BBB'));
      a.undo.undo();
      flush();
      assert.ok(!a.note.doc.toString().includes(' AAA') && a.note.doc.toString().includes(' BBB'));
    }
  });

  test(`co-editing ${kind}: random edits in panes, never apart and hardly ever broken`, () => {
    let edits = 0;
    let broken = 0;
    const seeds = Number(process.env.SEEDS ?? 6);
    for (let seed = 1; seed <= seeds; seed++) {
      const rnd = random(seed * 977);
      const { a, b, flush } = pair(page);
      const blocks = containers(a.note.doc).length;
      // Two edits at once can leave half a code fence, which hides the tags after it. Both still
      // have the same text (`flush`), with the tags shown until the fence is whole again.
      const readable = () => containers(a.note.doc).length === blocks && containers(b.note.doc).length === blocks;
      for (let round = 0; round < 40 && readable(); round++) {
        for (let k = 0; k < 4; k++) {
          const who = rnd(2) ? a : b;
          const at = rnd(blocks);
          const i = rnd(containers(who.note.doc)[at].panes.length);
          const word = ['a', 'b ', '\n\n- ', '# ', '**c**', ' '][rnd(6)];
          const done = inPane(who, at, i, (s) => {
            const pos = rnd(s.doc.length + 1);
            if (rnd(4) === 0) return { changes: { from: pos, to: Math.min(s.doc.length, pos + rnd(6)) }, userEvent: 'delete' };
            return typing(word, pos)(s);
          });
          if (done) edits++;
        }
        flush();
      }
      if (readable()) check(a.note.doc, blocks, `${kind} seed ${seed}`);
      else broken++;
    }
    assert.ok(broken <= Math.max(1, seeds / 10), `${broken} of ${seeds} broken`);
    assert.ok(edits > 500);
  });

  test(`co-editing ${kind}: taking a block apart while the other types loses no words`, () => {
    const { a, b, flush } = pair(page);
    const [block] = containers(a.note.doc);
    a.apply({ changes: unwrapContainer(a.note.doc, block), filter: false });
    inPane(b, 0, 0, typing(' TYPED'));
    flush();
    assert.ok(a.note.doc.toString().includes('TYPED'), a.note.doc.toString());
  });
}

test('a block goes from the page into a column, between columns and out, as one change', () => {
  const state = noteState(`move me\n\n${columnsSource(['left', 'right\n\n- item'])}\n\nstay`);
  const [block] = containers(state.doc);
  const column = (i) => paneState(textOf(state.doc, block.panes[i]));
  const run = (set) => state.update({ changes: set, filter: false }).state.doc;
  // Page to column.
  let doc = run(moveAcross(state, state, 0, { first: 1, last: 1 }, column(0), block.panes[0].from, null));
  check(doc, 1, 'into');
  assert.equal(textOf(doc, containers(doc)[0].panes[0]), 'left\n\nmove me');
  assert.ok(!doc.toString().startsWith('move me'));
  // Column to column, a list item keeping its mark.
  const right = column(1);
  doc = run(moveAcross(state, right, block.panes[1].from, { first: 3, last: 3 }, column(0), block.panes[0].from, 1));
  check(doc, 1, 'between');
  assert.deepEqual(containers(doc)[0].panes.map((p) => textOf(doc, p)), ['- item\n\nleft', 'right']);
  // Column to page.
  doc = run(moveAcross(state, column(0), block.panes[0].from, { first: 1, last: 1 }, state, 0, null));
  assert.ok(doc.toString().endsWith('stay\n\nleft'), doc.toString());
});
