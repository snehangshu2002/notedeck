// Toggles edited in place: how they are found, their keys and that their tags stay whole.
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorSelection, EditorState } from '@codemirror/state';
import { history, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import { pageBackspace, pageDelete, pageEnter, pageExtension, pageMove, pageTab } from '../src/page-mode.js';
import { blockOfLine, blockSelection, wholeBlocks } from '../src/blocks.js';
import { deleteBlocks, duplicateBlocks, insertEmpty, moveBlocks, moveStep, turnInto } from '../src/block-commands.js';
import { flip, isOpen, openLines, toggles } from '../src/toggles.js';
import { toggleFlip } from '../src/toggle-commands.js';

const make = (doc, extra = []) => EditorState.create({
  doc,
  extensions: [history(), markdown({ extensions: [GFM] }), pageExtension(), blockSelection, extra],
});
/** A state with the cursor where `‸` is; `open` opens every toggle first. */
function at(doc, open = false) {
  const i = doc.indexOf('‸');
  let state = make(i < 0 ? doc : doc.replace('‸', ''));
  if (open) for (const t of toggles(state.doc)) if (!isOpen(state, t)) state = state.update(flip(state, t)).state;
  return i < 0 ? state : state.update({ selection: { anchor: i } }).state;
}
const show = (state) => {
  const head = state.selection.main.head;
  return `${state.doc.sliceString(0, head)}‸${state.doc.sliceString(head)}`;
};
const run = (state, command) => {
  const spec = command(state);
  return spec ? state.update(spec).state : null;
};
function undone(state) {
  let out = null;
  undo({ state, dispatch: (tr) => { out = tr.state; } });
  return out;
}
/** The text and cursor after `command`; one undo gives the old text back. */
function check(before, command, open = false) {
  const state = at(before, open);
  const next = run(state, command);
  if (!next) return null;
  if (next.doc !== state.doc) assert.equal(undone(next).doc.toString(), state.doc.toString(), 'one undo step');
  return show(next);
}

const found = (doc) => toggles(EditorState.create({ doc }).doc).map((t) => `${t.open}-${t.close} ${t.first}..${t.last}${t.level ? ` h${t.level}` : ''}`);
const T = '<details>\n<summary>Title</summary>\n\nbody\n\n</details>';

test('every form that can be edited in place', () => {
  assert.deepEqual(found(T), ['1-6 4..4']);
  assert.deepEqual(found('<details open class="x">\n<summary>T</summary>\nbody\n</details>'), ['1-4 3..3']);
  assert.deepEqual(found('<details><summary><h2>T</h2></summary>\n\n\n\n</details>'), ['1-5 3..3 h2']);
  assert.deepEqual(found('<details><summary>T</summary>\n\n</details>'), ['1-3 3..2']);
  assert.deepEqual(found('<details>\n<summary>a</summary>\n\n<details>\n<summary>b</summary>\n\nx\n\n</details>\n\n</details>'), ['1-11 4..9', '4-9 7..7']);
});

test('forms that cannot keep the widget', () => {
  for (const doc of [
    '<details><summary>a</summary>b</details>',
    '<details>\n<summary>a</summary>\nb</details>',
    '<details>\ntext\n</details>',
    '<details><summary>a\nb</summary>\n\n</details>',
    '  <details>\n  <summary>a</summary>\n  </details>',
    '```\n<details>\n<summary>a</summary>\n</details>\n```',
    '<details>\n<summary>a</summary>\n\nunclosed',
  ]) assert.deepEqual(found(doc), [], doc);
});

test('open or closed is not written: `open` starts open, others closed', () => {
  const state = at(`${T}\n\n<details open>\n<summary>B</summary>\n\nx\n\n</details>`);
  assert.deepEqual(openLines(state), [9]);
  const next = run(state, (s) => flip(s, toggles(s.doc)[0]));
  assert.equal(next.doc, state.doc);
  assert.deepEqual(openLines(next), [2, 9]);
  // Typing before it, or in its title, keeps it open.
  assert.deepEqual(openLines(next.update({ changes: { from: 0, insert: 'x\n\n' }, userEvent: 'input' }).state), [4, 11]);
  const title = toggles(next.doc)[0].titleTo;
  assert.deepEqual(openLines(next.update({ changes: { from: title, insert: '!' }, userEvent: 'input' }).state), [2, 9]);
  // Sent inside (find, a heading of the outline) it opens.
  const inside = state.update({ selection: { anchor: state.doc.line(4).from } }).state;
  assert.deepEqual(openLines(inside), [2, 9]);
  // Ctrl+Enter.
  assert.deepEqual(openLines(run(at(T.replace('Title', 'Ti‸tle')), toggleFlip)), [2]);
});

test('blocks inside a toggle are blocks; the toggle is one', () => {
  const state = at('<details>\n<summary>S</summary>\n\n# H\n\n- a\n  - b\n\n| x | y |\n|-|-|\n\n</details>\n\nafter');
  const kinds = [];
  for (let n = 1; n <= state.doc.lines; n++) {
    const b = blockOfLine(state, n);
    if (b && b.first === n) kinds.push(`${b.type} ${b.first}-${b.last} ${b.box}`);
  }
  assert.deepEqual(kinds, ['details 1-12 null', 'heading 4-4 1', 'item 6-7 1', 'item 7-7 1', 'table 9-10 1', 'paragraph 14-14 null']);
  // Picking from inside to outside takes the whole toggle.
  assert.deepEqual(wholeBlocks(state, 6, 14), { first: 1, last: 14 });
  assert.deepEqual(wholeBlocks(state, 4, 7), { first: 4, last: 7 });
});

test('Enter in the title of an open toggle starts its content, of a closed one adds a toggle', () => {
  const open = check(T.replace('Title', 'Title‸'), pageEnter, true);
  assert.equal(open, '<details>\n<summary>Title</summary>\n\n‸\n\nbody\n\n</details>');
  assert.equal(check('<details>\n<summary>S‸</summary>\n\n</details>', pageEnter, true), '<details>\n<summary>S</summary>\n\n‸\n\n</details>');
  assert.equal(check('<details>\n<summary>ab‸cd</summary>\n\n</details>', pageEnter, true), '<details>\n<summary>ab</summary>\n\n‸cd\n\n</details>');
  assert.equal(check(T.replace('Title', 'Title‸'), pageEnter), `${T}\n\n<details>\n<summary>‸</summary>\n\n</details>`);
  assert.equal(check('<details><summary><h2>T‸</h2></summary>\n\n</details>\n\nx', pageEnter), '<details><summary><h2>T</h2></summary>\n\n</details>\n\n<details><summary><h2>‸</h2></summary>\n\n</details>\n\nx');
  assert.equal(check(T.replace('Title', '‸Title'), pageEnter), `\n\n${T.replace('Title', '‸Title')}`);
  // The sibling made on a closed toggle stays closed.
  assert.deepEqual(openLines(run(at(T.replace('Title', 'Title‸')), pageEnter)), []);
});

test('Enter on the last block keeps the cursor in the toggle, in sight', () => {
  assert.equal(check('<details>\n<summary>S</summary>\n\nbody‸\n\n</details>', (s) => pageEnter(s), true), '<details>\n<summary>S</summary>\n\nbody\n\n‸\n\n</details>');
  // Without blank lines: they are written so that Markdown reads the content.
  const state = at('<details>\n<summary>S</summary>\nbody‸\n</details>', true);
  const typed = state.update({ changes: { from: state.selection.main.head, insert: '!' }, selection: { anchor: state.selection.main.head + 1 }, userEvent: 'input.type' }).state;
  assert.equal(show(typed), '<details>\n<summary>S</summary>\n\nbody!‸\n</details>');
  assert.equal(undone(typed).doc.toString(), state.doc.toString());
});

test('Backspace at the start of a title turns the toggle into text and keeps its content', () => {
  assert.equal(check(T.replace('Title', '‸Title'), pageBackspace), '‸Title\n\nbody');
  assert.equal(check('<details><summary><h2>‸H</h2></summary>\n\n- a\n\n</details>', pageBackspace), '‸H\n\n- a');
  assert.equal(check('<details>\n<summary>S</summary>\n\n‸body\n\n</details>', pageBackspace, true), '<details>\n<summary>S‸</summary>\n\nbody\n\n</details>');
  assert.equal(check('<details>\n<summary>S</summary>\n\n‸\n\n</details>', pageBackspace, true), '<details>\n<summary>S‸</summary>\n\n</details>');
  assert.equal(check(`${T}\n\n‸after`, pageBackspace), `${T.replace('Title', 'Title‸')}\n\nafter`);
  assert.equal(check(`${T}\n\n‸after`, pageBackspace, true), `${T.replace('body', 'body‸')}\n\nafter`);
});

test('Left and Right pass the tags; Home, End and clicks stop at the ends of the title', () => {
  assert.equal(check(T.replace('Title', 'Title‸'), (s) => pageMove(s, 1), true), T.replace('body', '‸body'));
  assert.equal(check(`x\n\n${T.replace('Title', '‸Title')}`, (s) => pageMove(s, -1)), `x\n‸\n${T}`);
  const state = at(T.replace('Title', 'Title‸'), true);
  const end = state.update({ selection: { anchor: state.doc.line(2).to }, userEvent: 'select' }).state;
  assert.equal(end.selection.main.head, toggles(state.doc)[0].titleTo);
});

test('Delete leaves the tags', () => {
  assert.equal(check(T.replace('Title', 'Title‸'), pageDelete), T.replace('Title', 'Title‸'));
  assert.equal(check(T.replace('body', 'body‸'), pageDelete, true), T.replace('body', 'body‸'));
});

test('Tab moves a block into the toggle before it, Shift+Tab out of it', () => {
  const into = check(`${T}\n\nnex‸t`, (s) => pageTab(s, 1));
  assert.equal(into, '<details>\n<summary>Title</summary>\n\nbody\n\nnex‸t\n\n</details>');
  assert.equal(check(into.replace('‸', 't‸').replace('next', 'nex'), (s) => pageTab(s, -1), true), `${T}\n\nnex‸t`);
  const item = check(`${T}\n\n- a‸`, (s) => pageTab(s, 1));
  assert.equal(item, '<details>\n<summary>Title</summary>\n\nbody\n\n- a‸\n\n</details>');
  // A list item nests in its list first.
  assert.equal(check('- a\n- b‸', (s) => pageTab(s, 1)), '- a\n  - b‸');
  // A whole toggle goes into the one before it.
  const nested = check(`${T}\n\n<details>\n<summary>Two‸</summary>\n\n</details>`, (s) => pageTab(s, 1));
  assert.equal(found(nested.replace('‸', '')).length, 2);
});

test('block commands move blocks in and out of toggles', () => {
  const doc = `${T}\n\nlast`;
  const state = at(doc, true);
  const t = toggles(state.doc)[0];
  const into = run(state, (s) => moveBlocks(s, 8, 8, { before: t.close }));
  assert.equal(into.doc.toString(), '<details>\n<summary>Title</summary>\n\nbody\n\nlast\n\n</details>');
  const out = run(into, (s) => moveBlocks(s, 4, 4, { before: null }));
  assert.equal(out.doc.toString(), '<details>\n<summary>Title</summary>\n\nlast\n\n</details>\n\nbody');
  const empty = run(out, (s) => moveBlocks(s, 4, 4, { before: null }));
  assert.equal(empty.doc.toString(), '<details>\n<summary>Title</summary>\n\n</details>\n\nbody\n\nlast');
  assert.equal(run(state, (s) => duplicateBlocks(s, 1, 6)).doc.toString(), `${T}\n\n${T}\n\nlast`);
  assert.equal(run(state, (s) => deleteBlocks(s, 1, 6)).doc.toString(), 'last');
  assert.equal(run(state, (s) => duplicateBlocks(s, 4, 4)).doc.toString(), '<details>\n<summary>Title</summary>\n\nbody\n\nbody\n\n</details>\n\nlast');
  assert.equal(run(state, (s) => turnInto(s, 4, 4, 'h2')).doc.toString(), '<details>\n<summary>Title</summary>\n\n## body\n\n</details>\n\nlast');
  assert.equal(run(state, (s) => insertEmpty(s, 4)).doc.toString(), '<details>\n<summary>Title</summary>\n\nbody\n\n\n\n</details>\n\nlast');
  assert.equal(run(state, (s) => moveStep(s, 4, 4, 1)), null);
  // The toggle moves as one, and stays open.
  const moved = run(state, (s) => moveStep(s, 1, 6, 1));
  assert.equal(moved.doc.toString(), `last\n\n${T}`);
  assert.equal(openLines(moved).length, 1);
});

test('deleting a part of a toggle keeps its structure', () => {
  const doc = 'before\n\n<details>\n<summary>Title</summary>\n\nbody one\n\n</details>\n\nafter';
  const places = [];
  for (let i = 0; i <= doc.length; i++) places.push(i);
  const whole = (next) => {
    const list = toggles(next.doc);
    const text = next.doc.toString();
    if (list.length === 1) return true;
    return !text.includes('details') && !text.includes('summary');
  };
  for (const from of places) {
    for (const to of places) {
      if (to <= from) continue;
      const state = make(doc);
      for (const userEvent of ['delete.selection', 'delete.cut', 'input.type']) {
        const next = state.update({ changes: { from, to, insert: userEvent === 'input.type' ? 'Z' : '' }, userEvent }).state;
        assert.ok(whole(next), `${userEvent} ${from}-${to}: ${JSON.stringify(next.doc.toString())}`);
      }
    }
  }
  // All of it selected, it goes.
  const state = make(doc);
  const gone = state.update({ changes: { from: state.doc.line(4).from, to: state.doc.line(6).to }, userEvent: 'delete.selection' }).state;
  assert.ok(!gone.doc.toString().includes('details'), gone.doc.toString());
});

// Random block commands and typing in pages with toggles holding blocks.
function random(seed) {
  let x = seed;
  return (n) => {
    x = (Math.imul(x, 1103515245) + 12345) >>> 0;
    return (x >>> 8) % n;
  };
}

const PIECES = ['para w1', '- w2\n- w3', '## w4', '| w5 | w6 |\n| --- | --- |\n| w7 | w8 |', '> w9', '```\nw10\n```', '$$\nw11\n$$',
  '<details>\n<summary>w12</summary>\n\nw13\n\n- w14\n\n</details>',
  '<details><summary><h2>w15</h2></summary>\n\n<details>\n<summary>w16</summary>\n\nw17\n\n</details>\n\n</details>',
  '<details>\n<summary>w18</summary>\n\n</details>', '<details>\n<summary>w19</summary>\nw20\n</details>'];
const words = (doc) => (doc.toString().match(/\bw\d+\b/g) ?? []).sort();

test('random commands with toggles: nothing is lost, the tags stay whole, undo gives the text back', () => {
  for (let seed = 1; seed <= 250; seed++) {
    const pick = random(seed);
    const doc = Array.from({ length: 2 + pick(5) }, () => PIECES[pick(PIECES.length)]).join('\n\n');
    let state = at(doc, pick(2) === 0);
    let steps = 0;
    const count = toggles(state.doc).length;
    for (let i = 0; i < 6; i++) {
      const n = 1 + pick(state.doc.lines);
      const block = blockOfLine(state, n);
      if (!block) continue;
      const pos = state.doc.line(n).from + pick(state.doc.line(n).length + 1);
      const moved = state.update({ selection: { anchor: pos } }).state;
      const op = pick(7);
      // Where the handles can drop: before a block, or at the end of a toggle.
      const places = toggles(state.doc).map((t) => t.close);
      for (let m = 1; m <= state.doc.lines; m++) if (blockOfLine(state, m)?.first === m) places.push(m);
      const before = places[pick(places.length)];
      const spec = op === 0 ? moveBlocks(moved, block.first, block.last, { before })
        : op === 1 ? moveStep(moved, block.first, block.last, pick(2) ? 1 : -1)
          : op === 2 ? pageTab(moved, pick(2) ? 1 : -1)
            : op === 3 ? pageEnter(moved)
              : op === 4 ? insertEmpty(moved, block.first, pick(2) === 0)
                : op === 5 ? pageBackspace(moved)
                  : { changes: { from: pos, to: Math.min(moved.doc.length, pos + pick(30)) }, userEvent: 'delete.selection' };
      if (!spec?.changes) continue;
      const next = moved.update(spec).state;
      if (next.doc.eq(state.doc)) continue;
      // A selection can take one ``` or $$ of a pair, which changes what all below it is.
      const fences = (d) => d.toString().match(/^(```|\$\$)/gm)?.length ?? 0;
      if (op === 6 && fences(next.doc) !== fences(state.doc)) continue;
      const where = `seed ${seed} step ${i} op ${op} line ${n} pos ${pos} before ${before}\n${JSON.stringify(state.doc.toString())}\n${JSON.stringify(next.doc.toString())}`;
      const text = next.doc.toString();
      assert.equal((text.match(/<details/g) ?? []).length, (text.match(/<\/details>/g) ?? []).length, where);
      // Everything a toggle had is still a toggle that can be edited in place.
      assert.equal(toggles(next.doc).length, (text.match(/<details/g) ?? []).length, where);
      // Only deleting a selection may lose words.
      // (Enter may split a word, so there the digits are counted.)
      const digits = (d) => (d.toString().replace(/<[^>]*>/g, '').match(/\d/g) ?? []).sort();
      if (op === 3) assert.deepEqual(digits(next.doc), digits(state.doc), where);
      else if (op !== 6 && op !== 5) assert.deepEqual(words(next.doc), words(state.doc), where);
      state = next;
      steps++;
    }
    for (let i = 0; i < steps + 2 && state.doc.toString() !== doc; i++) state = undone(state) ?? state;
    assert.equal(state.doc.toString(), doc, `seed ${seed} undo (${count} toggles)`);
  }
});
