import { test } from 'node:test';
import assert from 'node:assert/strict';
import { EditorSelection, EditorState } from '@codemirror/state';
import { history, isolateHistory, redo, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';
import { makeAnchor, resolve, sourceRange, visibleRange, visibleText } from '../src/anchor.js';
import {
  DRAFT, anchorOf, commentField, commentMoves, commentsExtension, findAnchor, requestComment, rereadText, setComments,
} from '../src/comments.js';
import { forwardSpec } from '../src/panes.js';
import { containers } from '../src/containers.js';
import { setCell, tableChanges } from '../src/tables.js';
import { idAt, noteIds, splitId, withoutIds } from '../src/blockids.js';
import { blockId } from '../src/synced.js';

const hooks = [];

/** An editor without a page: the state, and `dispatch` as a view would have it. */
function editor(doc) {
  const asked = [];
  const view = {
    state: EditorState.create({
      doc,
      extensions: [history(), markdown({ extensions: [GFM] }), commentsExtension({ onComment: (a) => asked.push(a) })],
    }),
    dispatch: (...specs) => {
      view.state = view.state.update(...specs).state;
    },
    asked,
  };
  return view;
}

const at = (doc, words, nth = 0) => {
  let from = -1;
  for (let i = 0; i <= nth; i++) from = doc.indexOf(words, from + 1);
  assert.ok(from >= 0, `no ${words}`);
  return { from, to: from + words.length };
};

const textAt = (view, id) => {
  const { range } = view.state.field(commentField).items.get(id);
  return range && view.state.sliceDoc(range.from, range.to);
};

/** Comment on `words`, as the app would keep it. */
function comment(view, words, id = 'a', nth = 0) {
  const { from, to } = at(view.state.doc.toString(), words, nth);
  const anchor = anchorOf(view.state, from, to);
  setComments(view, [...[...view.state.field(commentField).items].map(([i, v]) => ({ id: i, anchor: v.anchor })), { id, anchor }]);
  return anchor;
}

const change = (view, from, to, insert, userEvent = 'input.type') => view.dispatch({ changes: { from, to, insert }, userEvent });

test('the visible text has no marks, and one space for any white space', () => {
  const source = [
    '---', 'editor: page', '---', '# A **bold** title', '', '> - [ ] do <span class="nd-c-red">red</span> [a link](http://x.y/(z)) and [[Note|label]] ^abc ^gt-ab12cd',
    '', '| one | two |', '| --- | :-: |', '| `a * b` | ==mark== ~~gone~~ 2 * 3 snake_case_name |', '', '```js', '**not bold**', '```', '![[pic.png]] <u>under</u>',
    '<div class="nd-column">', '', 'in a column', '', '</div>',
  ].join('\n');
  const v = visibleText(source);
  assert.equal(v.text, 'A bold title do red a link and label one two a * b mark gone 2 * 3 snake_case_name **not bold** under in a column');
  for (let i = 0; i < v.text.length; i++) {
    if (v.text[i] !== ' ') assert.equal(source[v.at[i]], v.text[i]);
  }
});

test('formatting, links, colour and line breaks inside the quote do not break it', () => {
  const before = 'Some words before. The quick brown fox jumps over the dog. And after it.';
  const range = at(before, 'quick brown fox jumps');
  const anchor = makeAnchor(visibleText(before), range.from, range.to);
  for (const after of [
    before.replace('quick brown', '**quick** _brown_'),
    before.replace('brown fox', '<span class="nd-bg-red">brown fox</span>'),
    before.replace('fox', '[fox](https://example.org)'),
    before.replace('brown fox', 'brown\nfox'),
    before.replace('quick brown fox jumps', '<u>quick brown fox</u> ~~jumps~~'),
    before.replace('brown', '[[brown]]'),
  ]) {
    const v = visibleText(after);
    const found = resolve(v, anchor, { live: true });
    assert.ok(found, after);
    assert.equal(v.text.slice(found.i, found.j), 'quick brown fox jumps', after);
  }
});

test('the block with its id wins, then the surroundings, then the old place', () => {
  const doc = 'Buy milk today.\n\nSell milk tomorrow. ^s1\n\nKeep milk forever.';
  const view = editor(doc);
  const range = at(doc, 'milk', 1);
  const anchor = anchorOf(view.state, range.from, range.to);
  assert.equal(anchor.block, 's1');
  // The blocks swapped: the id says which.
  const moved = EditorState.create({ doc: 'Sell milk tomorrow. ^s1\n\nBuy milk today.\n\nKeep milk forever.', extensions: [markdown()] });
  assert.deepEqual(findAnchor(moved, anchor), at(moved.doc.toString(), 'milk'));
  // Without the id, the words around it.
  assert.deepEqual(findAnchor(moved, { ...anchor, block: '' }), at(moved.doc.toString(), 'milk'));
});

test('a place that is only a guess is "removed"', () => {
  const doc = 'The budget for the spring fair is small. We will meet on Friday to talk about the budget.';
  const range = at(doc, 'spring fair');
  const anchor = makeAnchor(visibleText(doc), range.from, range.to);
  const gone = 'We will meet on Friday to talk about the budget. A spring cleaning is planned and fairly soon.';
  assert.equal(resolve(visibleText(gone), anchor), null);
  // A short word that is elsewhere too is not taken from there.
  const short = makeAnchor(visibleText(doc), ...Object.values(at(doc, 'small')));
  assert.equal(resolve(visibleText('Nothing alike, but a small thing. small small'), short), null);
  // A small change of the words between their surroundings is followed.
  const edited = doc.replace('spring fair', 'spring fete');
  const v = visibleText(edited);
  const found = resolve(v, anchor);
  assert.equal(v.text.slice(found.i, found.j), 'spring fete');
  assert.equal(resolve(v, anchor, { live: true }), null, 'while typing only the exact words count');
});

test('a long quote keeps its start and end', () => {
  const doc = `Intro line.\n\n${'word number '.repeat(100)}the very end.\n\nOutro.`;
  const from = doc.indexOf('word');
  const to = doc.indexOf('Outro') - 2;
  const anchor = makeAnchor(visibleText(doc), from, to);
  assert.equal(anchor.quote.length, 600);
  assert.ok(anchor.len > 600 && anchor.tail.endsWith('the very end.'));
  const moved = `New first paragraph.\n\n${doc}`;
  const v = visibleText(moved);
  const found = sourceRange(v, resolve(v, anchor));
  assert.equal(moved.slice(found.from, found.to), doc.slice(from, to));
});

test('places follow edits, a deletion is "removed", undo brings the highlight back', () => {
  const view = editor('# Title\n\nAlpha beta gamma delta.\n\nSecond paragraph.');
  comment(view, 'beta gamma');
  change(view, 0, 0, 'New line\n\n');
  assert.equal(textAt(view, 'a'), 'beta gamma');
  const inside = view.state.doc.toString().indexOf('gamma');
  change(view, inside, inside, 'very ');
  assert.equal(textAt(view, 'a'), 'beta very gamma');
  const { from, to } = at(view.state.doc.toString(), 'beta very gamma ');
  view.dispatch({ changes: { from, to }, userEvent: 'delete.selection', annotations: isolateHistory.of('full') });
  assert.equal(textAt(view, 'a'), null);
  undo(view);
  assert.equal(textAt(view, 'a'), 'beta very gamma');
  redo(view);
  assert.equal(textAt(view, 'a'), null);
});

test('cut and paste elsewhere is found again; typing over the words is not', () => {
  const view = editor('One paragraph with a marked phrase inside it.\n\nAnother one.');
  comment(view, 'a marked phrase');
  const doc = view.state.doc.toString();
  const cut = at(doc, 'One paragraph with a marked phrase inside it.\n\n');
  change(view, cut.from, cut.to, '', 'delete.cut');
  assert.equal(textAt(view, 'a'), null);
  change(view, view.state.doc.length, view.state.doc.length, `\n\n${doc.slice(cut.from, cut.to).trim()}`, 'input.paste');
  assert.equal(textAt(view, 'a'), 'a marked phrase');
  const now = at(view.state.doc.toString(), 'a marked phrase');
  change(view, now.from, now.to, 'something else');
  assert.equal(textAt(view, 'a'), null);
});

test('a block and a page comment', () => {
  const view = editor('# T\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\nAfter.');
  view.dispatch({ selection: { anchor: view.state.doc.toString().indexOf('1') } });
  requestComment(view);
  assert.equal(view.asked[0].kind, 'block');
  const draft = view.state.field(commentField).items.get(DRAFT);
  assert.equal(view.state.sliceDoc(draft.range.from, draft.range.to), '| a | b |\n| - | - |\n| 1 | 2 |');
  assert.equal(anchorOf(view.state, 0, 0, 'page').kind, 'page');
});

test('a selection starts a draft that keeps its place while it is written', () => {
  const view = editor('Hello wide world.');
  view.dispatch({ selection: EditorSelection.range(6, 10) });
  requestComment(view);
  change(view, 0, 0, 'Oh. ');
  assert.equal(textAt(view, DRAFT), 'wide');
});

test('the text read again from disk is searched, not mapped', () => {
  const view = editor('First thing.\n\nThe important sentence stays.\n\nLast.');
  comment(view, 'important sentence');
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: 'The important sentence stays.\n\nAll else is new.' }, effects: rereadText.of(null) });
  assert.equal(textAt(view, 'a'), 'important sentence');
});

test('anchors are handed out for storing only when they changed', () => {
  const view = editor('Some text with a target in it.');
  comment(view, 'target');
  assert.deepEqual(commentMoves(view), []);
  change(view, 0, 0, 'Much ');
  const moves = commentMoves(view);
  assert.equal(moves.length, 1);
  assert.equal(moves[0].anchor.before, 'Much Some text with a ');
  assert.deepEqual(commentMoves(view), []);
});

test('typing in a column or tab, and in a table cell, moves the places', () => {
  const columns = '<div class="nd-columns">\n\n<div class="nd-column">\n\nleft words here\n\n</div>\n\n<div class="nd-column">\n\nright side text\n\n</div>\n\n</div>';
  const view = editor(columns);
  comment(view, 'words', 'l');
  comment(view, 'side text', 'r');
  const pane = containers(view.state.doc)[0].panes[0];
  const sub = EditorState.create({ doc: view.state.sliceDoc(pane.from, pane.to) });
  const tr = sub.update({ changes: { from: 0, insert: 'very ' }, userEvent: 'input.type' });
  view.dispatch(forwardSpec(view.state.doc.length, pane.from, tr));
  assert.equal(textAt(view, 'l'), 'words');
  assert.equal(textAt(view, 'r'), 'side text');

  const table = editor('| head | other |\n| ---- | ----- |\n| one two | three |\n');
  comment(table, 'two', 'x');
  comment(table, 'three', 'y');
  const lines = table.state.doc.toString().split('\n').slice(0, 3);
  table.dispatch({ changes: tableChanges(0, lines, setCell(lines, 1, 0, 'a much longer one two', [' ', ' '])), userEvent: 'input.type' });
  assert.equal(textAt(table, 'x'), 'two');
  assert.equal(textAt(table, 'y'), 'three');
});

test('random edits: the tracked place and the place found again agree', () => {
  let seed = 7;
  const random = (n) => {
    seed = (seed * 48271) % 2147483647;
    return seed % n;
  };
  const words = ['apple', 'river', 'stone', 'cloud', 'maple', 'ember', 'otter', 'quartz', 'lantern', 'meadow', 'harbor', 'violet'];
  const sentence = () => Array.from({ length: 6 + random(6) }, () => words[random(words.length)] + random(1000)).join(' ');
  let tracked = 0;
  let found = 0;
  for (let round = 0; round < 60; round++) {
    const doc = Array.from({ length: 6 }, sentence).join('.\n\n');
    const view = editor(doc);
    const parts = doc.split(' ');
    const start = 3 + random(parts.length - 8);
    const quote = parts.slice(start, start + 3).join(' ');
    if (quote.includes('\n')) continue;
    comment(view, quote);
    const anchor = view.state.field(commentField).items.get('a').anchor;
    for (let step = 0; step < 12; step++) {
      const { range } = view.state.field(commentField).items.get('a');
      const length = view.state.doc.length;
      const from = random(length);
      const to = Math.min(length, from + (random(3) === 0 ? random(12) : 0));
      // Not into the quote itself: then both must still say the same words.
      if (range && from < range.to && to > range.from) continue;
      if (range && from === to && from > range.from && from < range.to) continue;
      const insert = [' ', 'x', '\n\n', '**', 'fern ', ''][random(6)];
      if (insert === '**') view.dispatch({ changes: [{ from: range.from, insert: '**' }, { from: range.to, insert: '**' }], userEvent: 'input.format' });
      else change(view, from, to, insert);
    }
    const { range } = view.state.field(commentField).items.get('a');
    assert.ok(range, `round ${round}: the quote was not touched, so it is still there`);
    tracked++;
    const again = findAnchor(view.state, anchor);
    if (!again) continue;
    const words2 = (r) => visibleText(view.state.sliceDoc(r.from, r.to)).text;
    // Where it is found again, it is the same place (unless the words next to it were typed into).
    const overlap = again.from < range.to && again.to > range.from;
    assert.ok(overlap, `round ${round}: found elsewhere: ${words2(again)} / ${words2(range)}`);
    found++;
  }
  assert.ok(tracked >= 30, `${tracked}`);
  assert.ok(found >= tracked * 0.9, `${found} of ${tracked}`);
});

test('the visible range of a selection with marks at its ends', () => {
  const source = 'say **very loud** words';
  const v = visibleText(source);
  const r = visibleRange(v, source.indexOf('**'), source.indexOf(' words'));
  assert.equal(v.text.slice(r.i, r.j), 'very loud');
});

test('a block id before the sync id of a linked task', () => {
  const doc = EditorState.create({ doc: '- [ ] pay ^k3f9a2 ^gt-ab12cd\n- [ ] old ^gt-zz99zz\ntext ^a ^b' }).doc;
  assert.deepEqual(splitId(doc.line(1).text), { text: '- [ ] pay', id: 'k3f9a2', ids: ['k3f9a2', 'gt-ab12cd'], whole: '^k3f9a2 ^gt-ab12cd' });
  assert.equal(splitId(doc.line(2).text).id, 'gt-zz99zz');
  assert.equal(splitId(doc.line(3).text).id, 'b', 'two ids of no sync are read as before');
  const hidden = idAt(doc, 1);
  assert.equal(doc.sliceString(doc.line(1).from, hidden.from), '- [ ] pay');
  assert.deepEqual([...noteIds(doc).keys()], ['k3f9a2', 'gt-ab12cd', 'gt-zz99zz', 'b']);
  assert.deepEqual(withoutIds([doc.line(1).text]), ['- [ ] pay']);
  assert.deepEqual(withoutIds([doc.line(1).text], (id) => id === 'k3f9a2'), ['- [ ] pay ^gt-ab12cd']);
});

test('a linked task gets its own id before the sync id', () => {
  const state = EditorState.create({ doc: '- [ ] pay ^gt-ab12cd', extensions: [markdown({ extensions: [GFM] })] });
  const found = blockId(state, 1);
  assert.match(found.id, /^[a-z0-9]{6}$/);
  assert.equal(state.update(found.spec).state.doc.toString(), `- [ ] pay ^${found.id} ^gt-ab12cd`);
  const again = state.update(found.spec).state;
  assert.equal(blockId(again, 1).id, found.id);
  assert.equal(blockId(again, 1).spec, null);
});

test('a block comment in a column or tab is on that block, not on the whole columns', () => {
  const columns = '<div class="nd-columns">\n\n<div class="nd-column">\n\nfirst here\n\nsecond here ^s2\n\n</div>\n\n<div class="nd-column">\n\nother side\n\n</div>\n\n</div>';
  const view = editor(columns);
  view.dispatch({ selection: { anchor: columns.indexOf('second') + 2 } });
  requestComment(view);
  assert.deepEqual([view.asked[0].kind, view.asked[0].quote, view.asked[0].block], ['block', 'second here', 's2']);
  const range = findAnchor(view.state, view.asked[0]);
  assert.equal(view.state.sliceDoc(range.from, range.to), 'second here ^s2');
});
