// Every command of a page, at every position of short random strings of Markdown punctuation:
// nothing throws, the selection stays inside the text, and one undo gives the text back.
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorSelection, EditorState } from '@codemirror/state';
import { history, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import {
  pageBackspace, pageDelete, pageEnter, pageExtension, pageInput, pageMove, pageTab,
} from '../src/page-mode.js';
import { blockOfLine } from '../src/blocks.js';
import {
  TURN_KINDS, deleteBlocks, duplicateBlocks, insertBlocks, insertEmpty, moveBlocks, moveStep, turnInto,
} from '../src/block-commands.js';
import { setBlockColor, setColor, toggleMark, toggleUnderline } from '../src/format-commands.js';
import { blockId, unsync } from '../src/synced.js';
import { pressButton } from '../src/buttons.js';
import { linkAt, placeCard, unbookmark } from '../src/bookmarks.js';

const PARTS = [
  '*', '**', '-', '+', '1.', '1)', ' ', ' ', '#', '##', '>', '`', '```', '~', '=', '==', '[', ']', '(', ')', '|',
  '<u>', '</u>', '$$', '[ ]', '<details>', '</details>', '<summary>', '</summary>', '!', '[[', ']]', 'a', 'b', '\t',
  '<div class="nd-c-red">', '</div>', '<span class="nd-bg-red">', '</span>', ':', '\\', '_',
  ' ^a1', '\n\n^b2\n\n', '^', '![[n#^a1]]', '\n```nd-button\nlabel: l\n---\n- [ ] {{cursor}}\n```\n', '```nd-button\n', 'label: x\n', '\n---\n',
  '\n<div class="nd-bookmark">\n\n[t](https://e.com/)\n\n</div>\n', '<div class="nd-bookmark">', 'https://e.com/',
];
const BEFORE = ['', 'Start\n\n', '# T\n\n', '---\neditor: page\n---\n\n# T\n\n', '- a\n', '1. a\n\n', '> q\n'];
const AFTER = ['', '', '\n', '\n\nEnd', '\n- z', '\n2. z'];

function random(seed) {
  let s = seed;
  return (n) => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return Math.floor((s / 4294967296) * n);
  };
}

function sample(rnd) {
  let middle = '';
  const count = 1 + rnd(8);
  for (let i = 0; i < count; i++) middle += rnd(7) === 0 ? '\n' : PARTS[rnd(PARTS.length)];
  return BEFORE[rnd(BEFORE.length)] + middle + AFTER[rnd(AFTER.length)];
}

const extensions = [markdown({ extensions: [GFM] }), history(), pageExtension()];

/** Every command there is at `pos`, as `[name, (state) => spec]`; block commands use its line. */
function commands(state, pos, rnd) {
  const line = state.doc.lineAt(pos);
  const block = blockOfLine(state, line.number);
  const end = Math.min(state.doc.length, pos + 1 + rnd(8));
  const ranged = state.update({ selection: EditorSelection.range(pos, end) }).state;
  const list = [
    ['backspace', pageBackspace], ['delete', pageDelete], ['enter', pageEnter],
    ['tab', (s) => pageTab(s, 1)], ['untab', (s) => pageTab(s, -1)],
    ['left', (s) => pageMove(s, -1)], ['right', (s) => pageMove(s, 1)],
    ...[' ', '-', '*', '`', '[', 'x', '|'].map((c) => [`type ${c}`, (s) => pageInput(s, pos, pos, c)
      ?? { changes: { from: pos, insert: c }, selection: { anchor: pos + 1 }, userEvent: 'input.type' }]),
    ['delete selection', () => pageDelete(ranged), ranged],
    ['type over', () => pageInput(ranged, ranged.selection.main.from, ranged.selection.main.to, 'x'), ranged],
    ...['bold', 'italic', 'code', 'strike', 'math'].map((m) => [m, () => toggleMark(ranged, m), ranged]),
    ['underline', () => toggleUnderline(ranged), ranged],
    ['color', () => setColor(ranged, 'c', 'red'), ranged],
    ['block color', (s) => setBlockColor(s, line.number, 'bg', 'blue')],
    ['block id', (s) => blockId(s, line.number)?.spec],
    ['unsync', (s) => unsync(s, line.number, 'n#^a1', '| a |\n| - |')],
    ['press', (s) => pressButton(s, line.number, { date: 'D', time: 'T', title: 'N' })],
    ['card', (s) => {
      const link = linkAt(s, pos);
      return link && placeCard(s, link.from, link.to, { url: link.url, title: '*T*', description: 'd' });
    }],
    ['uncard', (s) => unbookmark(s, line.number)],
    // The keys without the page's own commands, which the id filter looks after.
    ['plain newline', () => ({ changes: { from: pos, insert: '\n' }, userEvent: 'input' })],
    ['plain delete', () => (pos < state.doc.length ? { changes: { from: pos, to: pos + 1 }, userEvent: 'delete.forward' } : null)],
    ['plain delete range', () => (end > pos ? { changes: { from: pos, to: end }, userEvent: 'delete.selection' } : null)],
    ['paste', () => ({ changes: { from: pos, insert: 'p ^a1\nq' }, userEvent: 'input.paste' })],
    ['click', () => ({ selection: { anchor: pos }, userEvent: 'select.pointer' })],
    ['select', () => ({ selection: { anchor: end, head: pos }, userEvent: 'select' })],
  ];
  if (block) {
    const { first, last } = block;
    list.push(
      ...TURN_KINDS.map(([kind]) => [`turn ${kind}`, (s) => turnInto(s, first, last, kind)]),
      ['up', (s) => moveStep(s, first, last, -1)], ['down', (s) => moveStep(s, first, last, 1)],
      ['move to end', (s) => moveBlocks(s, first, last, { before: null })],
      ['move to a line', (s) => moveBlocks(s, first, last, { before: 1 + rnd(s.doc.lines) })],
      ['duplicate', (s) => duplicateBlocks(s, first, last)],
      ['delete block', (s) => deleteBlocks(s, first, last)],
      ['insert below', (s) => insertEmpty(s, first)], ['insert above', (s) => insertEmpty(s, first, true)],
      ['paste below', (s) => insertBlocks(s, last, '- p\nq')],
    );
  }
  // Several blocks at once: from this line to a later one.
  const to = line.number + rnd(state.doc.lines - line.number + 1);
  list.push(
    ['turn many', (s) => turnInto(s, line.number, to, TURN_KINDS[rnd(TURN_KINDS.length)][0])],
    ['delete many', (s) => deleteBlocks(s, line.number, to)],
    ['duplicate many', (s) => duplicateBlocks(s, line.number, to)],
    ['move many', (s) => moveBlocks(s, line.number, to, { before: 1 + rnd(s.doc.lines) })],
    ['up many', (s) => moveStep(s, line.number, to, -1)], ['down many', (s) => moveStep(s, line.number, to, 1)],
  );
  return list;
}

const failures = [];

function tryAll(doc, rnd) {
  const base = EditorState.create({ doc, extensions });
  let runs = 0;
  for (let pos = 0; pos <= doc.length; pos++) {
    const at = base.update({ selection: { anchor: pos } }).state;
    let list;
    try {
      list = commands(at, at.selection.main.head, rnd);
    } catch (e) {
      failures.push({ name: 'blockOfLine', doc, pos, error: e });
      continue;
    }
    for (const [name, command, given] of list) {
      const state = given ?? at;
      try {
        const spec = command(state);
        if (!spec || (!spec.changes && !spec.selection)) continue;
        runs++;
        const tr = state.update(spec);
        const after = tr.state;
        for (const r of after.selection.ranges) assert.ok(r.from >= 0 && r.to <= after.doc.length, 'selection');
        if (!tr.docChanged) continue;
        let back = after;
        assert.ok(undo({ state: after, dispatch: (t) => { back = t.state; } }), 'nothing to undo');
        assert.equal(back.doc.toString(), doc, 'one undo');
      } catch (e) {
        failures.push({ name, doc, pos, error: e });
      }
    }
  }
  return runs;
}

test('every command at every position of random Markdown', (t) => {
  const rnd = random(Number(process.env.FUZZ_SEED ?? 1));
  const count = Number(process.env.FUZZ ?? 300);
  let runs = 0;
  for (let i = 0; i < count && failures.length < 2000; i++) runs += tryAll(sample(rnd), rnd);
  t.diagnostic(`${count} texts, ${runs} commands`);
  const kinds = new Map();
  for (const f of failures) {
    const where = f.error.stack.split('\n').find((l) => l.includes('/src/'))?.trim().replace(/.*\/src\//, '') ?? '';
    const key = `${f.name.replace(/ .*/, '')}: ${f.error.message.split('\n')[0]} @ ${where}`;
    if (!kinds.has(key) || kinds.get(key).doc.length > f.doc.length) kinds.set(key, f);
  }
  const report = [...kinds].map(([k, f]) => `${k} -- ${f.name} ${JSON.stringify(f.doc)} at ${f.pos}`);
  assert.equal(failures.length, 0, `\n${report.slice(0, 40).join('\n')}`);
});
