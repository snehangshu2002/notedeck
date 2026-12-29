// Block ids, synced blocks, buttons and bookmarks on an EditorState, without a browser.
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorState } from '@codemirror/state';
import { history, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import { pageBackspace, pageDelete, pageEnter, pageExtension, pageInput } from '../src/page-mode.js';
import { blockOfLine, blockSelection } from '../src/blocks.js';
import {
  deleteBlocks, duplicateBlocks, insertBlocks, insertEmpty, moveBlocks, moveStep, turnInto,
} from '../src/block-commands.js';
import { idAt, isLoneId } from '../src/blockids.js';
import { blockId, unsync } from '../src/synced.js';
import { buttonAt, buttonSource, expandTemplate, parseButton, pressButton, templateVars } from '../src/buttons.js';
import {
  bookmarkAt, bookmarkSource, escapeText, lineLink, linkAt, placeCard, unbookmark, webAddress,
} from '../src/bookmarks.js';
import { addPane, containers, duplicatePane } from '../src/containers.js';

const make = (doc, at = 0, extra = []) => EditorState.create({
  doc,
  selection: { anchor: at },
  extensions: [history(), markdown({ extensions: [GFM] }), pageExtension(), blockSelection, extra],
});
const apply = (state, spec) => (spec ? state.update(spec).state : null);
const text = (doc, command, at = 0) => {
  const state = make(doc, at);
  return apply(state, command(state))?.doc.toString() ?? null;
};
const undone = (state) => {
  let out = null;
  undo({ state, dispatch: (tr) => { out = tr.state; } });
  return out?.doc.toString();
};
/** The text with the cursor where `|` is. */
const cursor = (marked) => make(marked.replace('|', ''), marked.indexOf('|'));
const shown = (state) => {
  const s = state.doc.toString();
  return `${s.slice(0, state.selection.main.head)}|${s.slice(state.selection.main.head)}`;
};
const run = (marked, command) => shown(apply(cursor(marked), command(cursor(marked))));
const typed = (marked, c) => run(marked, (s) => {
  const at = s.selection.main.head;
  return pageInput(s, at, at, c) ?? { changes: { from: at, insert: c }, selection: { anchor: at + 1 }, userEvent: 'input.type' };
});

test('typing, Enter and Delete beside an id leave it at the end of its line', () => {
  assert.equal(typed('one| ^abc', 'x'), 'onex| ^abc');
  assert.equal(run('one| ^abc', pageEnter), 'one ^abc\n\n|');
  assert.equal(run('- one| ^abc', pageEnter), '- one ^abc\n- |');
  assert.equal(run('# one| ^abc\n\ntext', pageEnter).split('\n')[0], '# one ^abc');
  assert.equal(run('one| ^abc\ntwo', pageDelete).replace('|', ''), 'onetwo ^abc');
  assert.equal(run('one ^abc\n\n|two', pageBackspace).replace('|', ''), 'onetwo ^abc');
  assert.equal(run('- one ^abc\n- |two', pageBackspace).split('\n')[0], '- one ^abc');
  assert.equal(make('one ^abc').update({ changes: { from: 2, to: 3 }, userEvent: 'delete.backward' }).state.doc.toString(), 'on ^abc');
});

test('plain edits of the default keys are repaired too', () => {
  const edit = (doc, changes, userEvent) => make(doc).update({ changes, userEvent }).state.doc.toString();
  assert.equal(edit('one ^abc', { from: 3, insert: '\n' }, 'input'), 'one ^abc\n');
  assert.equal(edit('one ^abc', { from: 3, to: 8 }, 'delete.forward'), 'one ^abc');
  assert.equal(edit('one ^abc\ntwo', { from: 8, to: 9 }, 'delete.backward'), 'onetwo ^abc');
  assert.equal(edit('a ^x\nb ^y', { from: 4, to: 5 }, 'delete.backward'), 'ab ^x');
  // With its line an id goes.
  assert.equal(edit('one ^abc\ntwo', { from: 0, to: 9 }, 'delete'), 'two');
  assert.equal(edit('one ^abc', { from: 0, to: 8 }, 'delete'), '');
  // Undo, a reload and co-editing are not touched.
  assert.equal(make('one ^abc').update({ changes: { from: 3, to: 8 } }).state.doc.toString(), 'one');
});

test('the cursor does not go into an id, and passes it', () => {
  const move = (doc, from, to, userEvent) => make(doc, from).update({ selection: { anchor: to }, userEvent }).state.selection.main.head;
  assert.equal(move('one ^abc\ntwo', 0, 8, 'select.pointer'), 3);
  assert.equal(move('one ^abc\ntwo', 3, 8, 'select'), 9);
  assert.equal(move('one ^abc\ntwo', 9, 8, 'select'), 3);
  const doc = '| a |\n| - |\n\n^abc\n\ntwo';
  assert.equal(move(doc, 0, doc.indexOf('^') + 1, 'select.pointer'), 11);
  assert.equal(move(doc, 11, doc.indexOf('^'), 'select'), doc.indexOf('two'));
});

const TABLE = '| a |\n| - |\n| 1 |\n\n^t1';

test('a line with the id of a block is part of the block', () => {
  for (const [doc, type, last] of [[`${TABLE}\n\nx`, 'table', 5], ['> q\n\n^q1\n\nx', 'quote', 3], ['```\n^no\n```\n\n^c1', 'code', 5]]) {
    const block = blockOfLine(make(doc), 1);
    assert.deepEqual([block.type, block.first, block.last], [type, 1, last], doc);
    assert.equal(blockOfLine(make(doc), last).first, 1);
  }
  assert.ok(isLoneId(make(TABLE).doc, 5));
  assert.ok(!isLoneId(make('```\n\n^x\n```').doc, 3));
  assert.equal(idAt(make('```\na ^x\n```').doc, 2), null);
  assert.equal(idAt(make('2^10').doc, 1), null);
});

test('every command keeps the id with its block, in one step', () => {
  const doc = `first ^p1\n\n${TABLE}\n\nlast`;
  const moved = text(doc, (s) => moveStep(s, 3, 7, -1));
  assert.equal(moved, `${TABLE}\n\nfirst ^p1\n\nlast`);
  assert.equal(text(doc, (s) => moveBlocks(s, 1, 1, { before: null })), `${TABLE}\n\nlast\n\nfirst ^p1`);
  assert.equal(text(doc, (s) => deleteBlocks(s, 3, 3)), 'first ^p1\n\nlast');
  assert.equal(text(doc, (s) => insertEmpty(s, 3)).indexOf('^t1') < text(doc, (s) => insertEmpty(s, 3)).indexOf('last'), true);
  const state = make(doc);
  assert.equal(undone(apply(state, moveStep(state, 3, 7, -1))), doc);
});

test('a copy of a block has no id', () => {
  assert.equal(text(`first ^p1\n\n${TABLE}`, (s) => duplicateBlocks(s, 1, 1)), `first ^p1\n\nfirst\n\n${TABLE}`);
  assert.equal(text(TABLE, (s) => duplicateBlocks(s, 1, 1)), `${TABLE}\n\n| a |\n| - |\n| 1 |`);
  assert.equal(text('- a ^x\n  - b ^y', (s) => duplicateBlocks(s, 1, 1)), '- a ^x\n  - b ^y\n- a\n  - b');
  // Pasting under picked blocks: what the note has already is dropped.
  assert.equal(text('a ^x', (s) => insertBlocks(s, 1, 'b ^x\n\nc ^new')), 'a ^x\n\nb\n\nc ^new');
  const paste = make('a ^x\n\n').update({ changes: { from: 6, insert: 'a ^x' }, userEvent: 'input.paste' }).state;
  assert.equal(paste.doc.toString(), 'a ^x\n\na');
  const columns = '<div class="nd-columns">\n\n<div class="nd-column">\n\nl ^x\n\n</div>\n\n<div class="nd-column">\n\nr\n\n</div>\n\n</div>';
  const doc = make(columns).doc;
  const out = make(columns).update({ changes: duplicatePane(doc, containers(doc)[0], 0) }).state.doc.toString();
  assert.equal(out.match(/\^x/g).length, 1);
});

test('turning a block into another keeps its id in the right place', () => {
  const turn = (doc, kind) => text(doc, (s) => turnInto(s, 1, 1, kind));
  assert.equal(turn('words ^x', 'h2'), '## words ^x');
  assert.equal(turn('words ^x', 'bullet'), '- words ^x');
  assert.equal(turn('- words ^x', 'number'), '1. words ^x');
  assert.equal(turn('words ^x', 'quote'), '> words\n\n^x');
  assert.equal(turn('words ^x', 'code'), '```\nwords\n```\n\n^x');
  assert.equal(turn('words ^x', 'toggle'), '<details>\n<summary>words</summary>\n\n</details>\n\n^x');
  assert.equal(turn('> words\n\n^x', 'text'), 'words ^x');
  assert.equal(turn('- a ^x\n  - b ^y', 'h1'), '# a ^x\n\n- b ^y');
});

test('a block is given an id in the form of its kind', () => {
  const give = (doc, n) => {
    const state = make(doc);
    const found = blockId(state, n);
    return (found.spec ? apply(state, found.spec).doc.toString() : doc).replace(found.id, 'ID');
  };
  assert.equal(give('words', 1), 'words ^ID');
  assert.equal(give('two\nlines', 1), 'two\nlines ^ID');
  assert.equal(give('## Head', 1), '## Head ^ID');
  assert.equal(give('- a\n  more\n  - b', 1), '- a\n  more ^ID\n  - b');
  assert.equal(give('| a |\n| - |\ntail', 1), '| a |\n| - |\n\n^ID\n\ntail');
  assert.equal(give('> q\n\nnext', 1), '> q\n\n^ID\n\nnext');
  assert.equal(give('words ^mine', 1), 'words ^ID');
  assert.match(blockId(make('w'), 1).id, /^[a-z0-9]{6}$/);
});

test('unsync puts the text in place of the copy, in one step', () => {
  const put = (doc, n, markdownText) => text(doc, (s) => unsync(s, n, 'N#^a', markdownText));
  assert.equal(put('![[N#^a]]', 1, 'words'), 'words');
  assert.equal(put('x\n![[N#^a]]\ny', 2, '| a |\n| - |'), 'x\n\n| a |\n| - |\n\ny');
  assert.equal(put('- ![[N#^a]]', 1, 'two\nlines'), '- two\n  lines');
  assert.equal(put('- ![[N#^a]]', 1, '- one\n  - sub'), '- one\n  - sub');
  assert.equal(put('> ![[N#^a]]', 1, 'a\nb'), '> a\n> b');
  assert.equal(put('![[N#^a|label]] ^own', 1, 'words'), 'words ^own');
  assert.equal(put('see ![[N#^a]] here', 1, 'words'), 'see words here');
  assert.equal(put('![[Other#^a]]', 1, 'words'), null);
  const state = make('![[N#^a]]');
  assert.equal(undone(apply(state, unsync(state, 1, 'N#^a', 'words'))), '![[N#^a]]');
});

test('a button is read strictly and written with a longer fence', () => {
  const values = { label: 'Add', icon: '\u2705', insert: 'end', body: 'a\n```js\n1\n```' };
  const source = buttonSource(values);
  assert.ok(source.startsWith('````nd-button\nlabel: Add\n'), source);
  assert.deepEqual(buttonAt(make(source).doc, 1).button, values);
  assert.equal(blockOfLine(make(source), 3).type, 'button');
  for (const broken of [['label: a'], ['label: a', '---'], ['label: a', 'run: x', '---', 'y'], ['---', 'y']]) {
    assert.equal(parseButton(broken), null, broken.join());
  }
  assert.equal(buttonAt(make('```nd-button\nlabel: a\n---\nx').doc, 1), null);
});

test('template variables are filled in as in templates', () => {
  const vars = templateVars('a/b/My note.md', new Date(2026, 2, 5, 9, 7));
  assert.deepEqual(vars, { date: '2026-03-05', time: '09:07', title: 'My note' });
  assert.deepEqual(expandTemplate('{{date}} {{time}} {{title}} {{nope}} {{ date }} {{cursor}}!{{cursor}}', { ...vars, title: '{{date}}' }),
    { text: '2026-03-05 09:07 {{date}} {{nope}} {{ date }} !', cursor: '2026-03-05 09:07 {{date}} {{nope}} {{ date }} '.length });
});

const BUTTON = buttonSource({ label: 'Add task', icon: '', insert: 'below', body: '- [ ] {{cursor}}' });
const vars = { date: 'D', time: 'T', title: 'N' };

test('pressing a button inserts its blocks below, above or at the end, in one step', () => {
  const doc = `before\n\n${BUTTON}\n\nafter`;
  const state = make(doc);
  const next = apply(state, pressButton(state, 3, vars));
  assert.equal(next.doc.toString(), `before\n\n${BUTTON}\n\n- [ ] \n\nafter`);
  assert.equal(next.selection.main.head, next.doc.toString().lastIndexOf('- [ ] ') + 6);
  assert.equal(undone(next), doc);
  const above = doc.replace('---\n', '---\n').replace('label: Add task', 'label: Add task\ninsert: above');
  assert.equal(text(above, (s) => pressButton(s, 3, vars)).indexOf('- [ ]'), 8);
  const end = doc.replace('label: Add task', 'label: Add task\ninsert: end');
  assert.ok(text(end, (s) => pressButton(s, 3, vars)).endsWith('after\n\n- [ ] '));
  const words = buttonSource({ label: 'w', body: '## {{title}} {{date}}\n\ntext ^kept' });
  assert.ok(text(words, (s) => pressButton(s, 1, vars)).endsWith('\n\n## N D\n\ntext ^kept'));
  // The id of the button stays with it, and an id of the content that is taken is dropped.
  const twice = `x ^k\n\n${words.replace('^kept', '^k')}\n\n^btn`;
  const out = text(twice, (s) => pressButton(s, 3, vars));
  assert.equal(out.match(/\^k\b/g).length, 2);
  assert.ok(out.indexOf('^btn') < out.indexOf('## N D'));
});

test('a bookmark is written so that it only shows its words', () => {
  const hostile = 'A [b](c) ![[s]] **x** <i> # - [ ] ==h== `c` $1$ http://x.y www.z a@b.c {{date}}';
  const source = bookmarkSource({ url: 'https://example.com/', title: `-${hostile}\n\nsecond`, description: `1. ${hostile}` });
  assert.equal(source.split('\n').length, 7);
  const found = bookmarkAt(make(source).doc, 1);
  assert.equal(found.title, `-${hostile} second`);
  assert.equal(found.description, `1. ${hostile}`);
  assert.equal(found.url, 'https://example.com/');
  for (const raw of ['![[', '**', '<i>', '==h', '[b](', 'http://', 'www.']) assert.ok(!source.includes(raw), raw);
  assert.equal(escapeText('- a'), '\\- a');
  assert.equal(blockOfLine(make(`x\n\n${source}\n\ny`), 5).type, 'bookmark');
  assert.equal(bookmarkAt(make('<div class="nd-bookmark">\n\ntext\n\n</div>').doc, 1), null);
});

test('addresses are web addresses only', () => {
  assert.equal(webAddress('example.com/a (1)'), null);
  assert.equal(webAddress('example.com/a(1)'), 'https://example.com/a%281%29');
  for (const no of ['javascript:alert(1)', 'file:///x', 'just words', 'ftp://a.b', 'word']) assert.equal(webAddress(no), null, no);
});

test('a link becomes a card in its place, or after its block', () => {
  const info = { url: 'https://example.com/', title: 'T', description: '' };
  const card = bookmarkSource(info);
  const link = '[x](https://example.com/)';
  assert.equal(text(link, (s) => placeCard(s, 0, link.length, info)), `${card}\n`);
  assert.equal(text(`a\n${link}\nb`, (s) => placeCard(s, 2, 2 + link.length, info)), `a\n\n${card}\n\nb`);
  const inline = `see ${link} now`;
  assert.equal(text(inline, (s) => placeCard(s, 4, 4 + link.length, info)), `${inline}\n\n${card}`);
  assert.equal(linkAt(make(inline), 6).url, 'https://example.com/');
  assert.equal(lineLink(make(inline), 1), null);
  assert.equal(lineLink(make('https://example.com/x'), 1).url, 'https://example.com/x');
  assert.equal(text(card, (s) => unbookmark(s, 1)), '[T](https://example.com/)');
});

test('buttons and bookmarks move, duplicate and delete as one block', () => {
  for (const block of [BUTTON, bookmarkSource({ url: 'https://example.com/', title: 'T', description: 'd' })]) {
    const doc = `a\n\n${block}\n\nb`;
    const last = blockOfLine(make(doc), 3).last;
    assert.equal(text(doc, (s) => moveStep(s, 3, last, -1)), `${block}\n\na\n\nb`);
    assert.equal(text(doc, (s) => duplicateBlocks(s, 3, last)), `a\n\n${block}\n\n${block}\n\nb`);
    assert.equal(text(doc, (s) => deleteBlocks(s, 3, last)), 'a\n\nb');
    assert.equal(turnInto(make(doc), 3, last, 'h1'), null);
  }
});
