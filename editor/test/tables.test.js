// The table model and the keys around a table, without a browser.
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorState } from '@codemirror/state';
import { history, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import {
  alignments, cellAt, clearColumn, columnCount, decodeCell, deleteColumn, deleteRow, duplicateColumn,
  duplicateRow, encodeCell, insertColumn, insertRow, isTableStart, moveColumn, moveRow, pageTableEnd,
  parseTsv, pasteGrid, rowCells, rowCount, setAlign, setCell, splitRow, tableChanges,
} from '../src/tables.js';
import { pageBackspace, pageDelete, pageExtension } from '../src/page-mode.js';
import { blockOfLine } from '../src/blocks.js';
import { tableStep } from '../src/table-nav.js';
import { renderInline } from '../src/inline.js';

const T = ['| Name | Qty |', '| :--- | --: |', '| apple   | 1 |', '| `a\\|b` | [[Note\\|alias]] |'];
const PLAIN = ['a | b | c', '--|:-:|--', '1 | 2 | 3', '4', '5 | 6 | 7 | 8'];

const grid = (lines) => Array.from({ length: rowCount(lines) }, (_, r) => rowCells(lines, r));
/** Every line of `before` that the change did not have to touch is still there, as it was. */
const kept = (before, after, ...touched) => before.forEach((line, i) => {
  if (!touched.includes(i)) assert.ok(after.includes(line), `line ${i} changed: ${JSON.stringify(after)}`);
});

test('a table is found as Markdown reads it', () => {
  assert.ok(isTableStart('| a |', '| - |'));
  assert.ok(isTableStart('a | b', '-|-'));
  assert.ok(!isTableStart('a | b', '---'));
  assert.ok(!isTableStart('- a | b', '-|-'));
  assert.ok(!isTableStart('| a | b |', '| --- |'));
  const doc = EditorState.create({ doc: 'x\n\n| a | b |\n|-|-|\n| 1 | 2 |\n\ny' }).doc;
  assert.equal(pageTableEnd(doc, 3), 5);
});

test('cells: escaped pipes, <br>, code and wikilinks', () => {
  assert.deepEqual(grid(T), [['Name', 'Qty'], ['apple', '1'], ['`a|b`', '[[Note|alias]]']]);
  assert.deepEqual(alignments(T), ['left', 'right']);
  assert.equal(encodeCell('a|b\nc [[x|y]]'), 'a\\|b<br>c [[x\\|y]]');
  assert.equal(decodeCell('a<br>b<br/>c `<br>`'), 'a\nb\nc `<br>`');
  for (const text of ['a|b', '\\', 'a\\|b', 'x\\\\|', '`|`', '|', 'two\nlines']) assert.equal(decodeCell(encodeCell(text)), text, text);
  // A cell's pipes and a backslash at its end never make another cell.
  for (const value of ['|', 'a|', '|b', 'a\\', 'a\\|']) {
    const next = setCell(T, 1, 0, value);
    assert.equal(splitRow(next[2]).segs.length, 2, next[2]);
    assert.equal(rowCells(next, 1)[1], '1');
  }
  assert.equal(cellAt('| a | b |', 2), 0);
  assert.equal(cellAt('| a | b |', 7), 1);
});

test('typing in a cell changes that row only, and only in the cell', () => {
  const next = setCell(T, 1, 0, 'pear');
  assert.equal(next[2], '| pear   | 1 |');
  kept(T, next, 2);
  assert.equal(setCell(T, 1, 0, 'apple'), T);
  assert.equal(setCell(T, 1, 1, '')[2], '| apple   |  |');
  // A short row gets the cells it lacks; a table without outer pipes stays without them.
  assert.equal(setCell(PLAIN, 2, 2, 'x')[3], '4 |  | x |');
  assert.equal(setCell(PLAIN, 1, 1, 'z')[2], '1 | z | 3');
  assert.equal(setCell(PLAIN, 1, 0, '')[2], '|  | 2 | 3');
  assert.deepEqual(tableChanges(0, T, next), [{ from: T[0].length + T[1].length + 4, to: T[0].length + T[1].length + 9, insert: 'pear' }]);
});

test('rows: insert, delete, move, duplicate keep the other lines', () => {
  for (const [name, next] of [['insert', insertRow(T, 1)], ['duplicate', duplicateRow(T, 1)], ['move', moveRow(T, 1, 2)]]) {
    assert.equal(next[1], T[1], name);
    kept(T, next);
    assert.ok(isTableStart(next[0], next[1]), name);
  }
  assert.deepEqual(grid(insertRow(T, 1))[1], ['', '']);
  assert.deepEqual(deleteRow(T, 1), [T[0], T[1], T[3]]);
  assert.deepEqual(moveRow(T, 1, 2), [T[0], T[1], T[3], T[2]]);
  // Markdown always has a header: the row above it, or the one that moves up, is it.
  assert.deepEqual(insertRow(T, 0), ['|  |  |', T[1], T[0], T[2], T[3]]);
  assert.deepEqual(deleteRow(T, 0), [T[2], T[1], T[3]]);
  assert.equal(deleteRow(['| a |', '| - |'], 0), null);
  // A short or long row that becomes the header keeps the table a table.
  for (const r of [2, 3]) {
    const next = moveRow(PLAIN, r, 0);
    assert.ok(isTableStart(next[0], next[1]), next.join('\n'));
  }
  assert.equal(columnCount(moveRow(PLAIN, 3, 0)), 4);
});

test('columns: every row is edited as little as it can be', () => {
  const inserted = insertColumn(T, 1);
  assert.equal(inserted[0], '| Name |  | Qty |');
  assert.equal(inserted[1], '| :--- | --- | --: |');
  assert.equal(inserted[2], '| apple   |  | 1 |');
  assert.deepEqual(grid(deleteColumn(inserted, 1)), grid(T));
  assert.deepEqual(deleteColumn(inserted, 1), T);
  assert.deepEqual(grid(moveColumn(T, 0, 1))[2], ['[[Note|alias]]', '`a|b`']);
  assert.deepEqual(moveColumn(moveColumn(T, 0, 1), 1, 0), T);
  assert.equal(duplicateColumn(T, 1)[2], '| apple   | 1 | 1 |');
  assert.equal(deleteColumn(['| a |', '| - |'], 0), null);
  assert.deepEqual(deleteColumn(T, 1), ['| Name |', '| :--- |', '| apple   |', '| `a\\|b` |']);
  // Without outer pipes and with ragged rows.
  assert.deepEqual(insertColumn(PLAIN, 3), ['a | b | c|  |', '--|:-:|--| --- ', '1 | 2 | 3|  |', '4', '5 | 6 | 7 |  | 8']);
  const one = deleteColumn(deleteColumn(PLAIN, 2), 1);
  assert.ok(isTableStart(one[0], one[1]), one.join('\n'));
  assert.equal(columnCount(one), 1);
  assert.deepEqual(clearColumn(T, 0).slice(2), ['|  | 1 |', '|  | [[Note\\|alias]] |']);
});

test('alignment rewrites the alignment row only', () => {
  assert.equal(setAlign(T, 0, 'center')[1], '| :---: | --: |');
  assert.equal(setAlign(T, 1, '')[1], '| :--- | -- |');
  assert.equal(setAlign(PLAIN, 0, 'right')[1], '--:|:-:|--');
  kept(T, setAlign(T, 0, 'right'), 1);
});

test('paste from a spreadsheet fills cells and grows the table', () => {
  assert.deepEqual(parseTsv('a\tb\n"two\nlines"\t"say ""x"""\n'), [['a', 'b'], ['two\nlines', 'say "x"']]);
  assert.deepEqual(parseTsv('"not quoted\tb'), [['"not quoted', 'b']]);
  const next = pasteGrid(T, 2, 1, [['x|y', 'p'], ['q\nr', 's']]);
  assert.deepEqual(grid(next), [['Name', 'Qty', ''], ['apple', '1', ''], ['`a|b`', 'x|y', 'p'], ['', 'q\nr', 's']]);
  assert.equal(next[4], '|  | q<br>r | s |');
});

const make = (doc) => EditorState.create({ doc, extensions: [history(), markdown({ extensions: [GFM] }), pageExtension()] });
const at = (doc) => {
  const i = doc.indexOf('‸');
  const state = make(doc.replace('‸', ''));
  return state.update({ selection: { anchor: i } }).state;
};
const run = (doc, command) => {
  const state = at(doc);
  const spec = command(state);
  if (!spec) return null;
  const next = spec.changes || spec.selection ? state.update(spec).state : state;
  const head = next.selection.main.head;
  return `${next.doc.sliceString(0, head)}‸${next.doc.sliceString(head)}`;
};
const TABLE = '| a | b |\n|---|---|\n| c | d |';

test('keys beside a table go into it and never join text onto it', () => {
  assert.equal(run(`${TABLE}\n\n‸after`, pageBackspace), '| a | b |\n|---|---|\n| c | d‸ |\n\nafter');
  assert.equal(run(`${TABLE}\n\n‸`, pageBackspace), '| a | b |\n|---|---|\n| c | d‸ |\n');
  assert.equal(run(`before‸\n\n${TABLE}`, pageDelete), 'before\n\n| ‸a | b |\n|---|---|\n| c | d |');
  assert.equal(run(`x‸\n\n${TABLE}`, (s) => tableStep(s, true)), 'x\n\n| ‸a | b |\n|---|---|\n| c | d |');
  assert.equal(run(`${TABLE}\n\n‸x`, (s) => tableStep(s, false)), '| a | b |\n|---|---|\n| ‸c | d |\n\nx');
  assert.equal(blockOfLine(at('| a |\n|-|\n| 1 |‸'), 1).type, 'table');
});

test('one change of the table is one undo step, with the text back exactly', () => {
  const doc = `intro\n\n${PLAIN.join('\n')}\n\nend`;
  for (const command of [(l) => insertRow(l, 0), (l) => deleteRow(l, 1), (l) => moveColumn(l, 0, 2), (l) => insertColumn(l, 0), (l) => setCell(l, 3, 1, 'new')]) {
    let state = make(doc);
    state = state.update({ changes: tableChanges(state.doc.line(3).from, PLAIN, command(PLAIN)) }).state;
    let back = null;
    undo({ state, dispatch: (tr) => { back = tr.state; } });
    assert.equal(back.doc.toString(), doc);
  }
});

test('cells are drawn with their formatting and nothing else becomes a tag', () => {
  assert.equal(renderInline('**b** *i* ~~s~~ `c<`'), '<strong class="nd-strong">b</strong> <em class="nd-em">i</em> <del class="nd-strike">s</del> <code class="nd-inline-code">c&lt;</code>');
  assert.equal(renderInline('<u>u</u> <span class="nd-c-red">r</span>'), '<u class="nd-u">u</u> <span class="nd-c-red">r</span>');
  assert.equal(renderInline('a\nb <img src=x onerror=y>'), 'a<br>b &lt;img src=x onerror=y&gt;');
  assert.equal(renderInline('[[dir/Note.md|x]] [t](u"v)').includes('"v'), false);
  assert.ok(renderInline('[[dir/Note.md]]').includes('data-wikilink="dir/Note.md">Note<'));
  assert.equal(renderInline('# not a heading'), '# not a heading');
  assert.ok(renderInline('**a <u>b** c</u>').length);
});

// Many random table edits: cells are only lost when a row or column is deleted or cleared.
function random(seed) {
  let x = seed;
  return (n) => {
    x = (Math.imul(x, 1103515245) + 12345) >>> 0;
    return (x >>> 8) % n;
  };
}

test('random table edits: the shape stays, nothing is lost, undo gives the text back', () => {
  const words = ['', 'a', 'b|c', '`x|y`', '[[n|l]]', 'two\nlines', 'é', 'z\\'];
  for (let seed = 1; seed <= 300; seed++) {
    const pick = random(seed);
    const lines0 = pick(2) ? T : PLAIN.slice(0, 3);
    const doc = `top\n\n${lines0.join('\n')}\n\nbottom`;
    let state = make(doc);
    let lines = lines0;
    let model = grid(lines);
    let steps = 0;
    for (let i = 0; i < 8; i++) {
      const rows = rowCount(lines);
      const cols = columnCount(lines);
      const r = pick(rows);
      const r2 = pick(rows);
      const c = pick(cols);
      const c2 = pick(cols);
      const word = words[pick(words.length)];
      const op = pick(8);
      let next;
      const m = model.map((row) => [...row]);
      if (op === 0) { next = setCell(lines, r, c, word); m[r][c] = word; }
      else if (op === 1) { next = insertRow(lines, r); m.splice(r, 0, Array(cols).fill('')); }
      else if (op === 2 && rows > 1) { next = deleteRow(lines, r); m.splice(r, 1); }
      else if (op === 3) { next = moveRow(lines, r, r2); m.splice(r2, 0, ...m.splice(r, 1)); }
      else if (op === 4) { next = insertColumn(lines, c); m.forEach((row) => row.splice(c, 0, '')); }
      else if (op === 5 && cols > 1) { next = deleteColumn(lines, c); m.forEach((row) => row.splice(c, 1)); }
      else if (op === 6) { next = moveColumn(lines, c, c2); m.forEach((row) => row.splice(c2, 0, ...row.splice(c, 1))); }
      else { next = duplicateRow(lines, r); m.splice(r + 1, 0, [...m[r]]); }
      const where = `seed ${seed} step ${i} op ${op} ${r},${c},${r2},${c2}\n${lines.join('\n')}\n->\n${next.join('\n')}`;
      const changes = tableChanges(state.doc.line(3).from, lines, next);
      if (changes.length) {
        state = state.update({ changes, userEvent: 'input.table', annotations: [] }).state;
        steps++;
      }
      lines = next;
      model = m;
      assert.equal(state.doc.toString(), `top\n\n${lines.join('\n')}\n\nbottom`, where);
      assert.equal(pageTableEnd(state.doc, 3), 2 + lines.length, where);
      assert.deepEqual(grid(lines), model, where);
    }
    for (let i = 0; i < steps && state.doc.toString() !== doc; i++) {
      undo({ state, dispatch: (tr) => { state = tr.state; } });
    }
    assert.equal(state.doc.toString(), doc, `seed ${seed}`);
  }
});
