// Page-mode commands on an EditorState, without a browser. `|` marks the cursor, `[` `]` a selection.
import test from 'node:test';
import assert from 'node:assert/strict';

import { Compartment, EditorState } from '@codemirror/state';
import { history, redo, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import {
  blockInfo, cleanDelete, frontMatter, initialCursor, pageBackspace, pageDelete, pageEnter,
  pageExtension, pageInput, pageMove, titleText,
} from '../src/page-mode.js';
import { createLivePreviewExtension } from '../src/live-preview.js';

const FM = '---\neditor: page\n---\n';

function make(text, extra = []) {
  const anchor = text.indexOf('|');
  const doc = text.replace('|', '');
  return EditorState.create({
    doc,
    selection: { anchor: Math.max(0, anchor) },
    extensions: [history(), markdown({ extensions: [GFM] }), pageExtension(), extra],
  });
}

const show = (state) => {
  const { head } = state.selection.main;
  const doc = state.doc.toString();
  return `${doc.slice(0, head)}|${doc.slice(head)}`;
};

/** Run a command; `null` (left to the editor) stays `null`. */
function run(state, command) {
  const spec = command(state);
  return spec ? state.update(spec).state : null;
}

const after = (text, command) => {
  const next = run(make(text), command);
  return next ? show(next) : null;
};

const typed = (text, ch) => {
  const state = make(text);
  const { from, to } = state.selection.main;
  const spec = pageInput(state, from, to, ch);
  return spec ? show(state.update(spec).state) : null;
};

test('Backspace at the start of a block makes it a plain paragraph', () => {
  assert.equal(after('# T\n\n## |Head', pageBackspace), '# T\n\n|Head');
  assert.equal(after('- |item', pageBackspace), '|item');
  assert.equal(after('- [ ] |todo', pageBackspace), '|todo');
  assert.equal(after('1. |one', pageBackspace), '|one');
  assert.equal(after('> |said', pageBackspace), '|said');
  assert.equal(after('- |', pageBackspace), '|');
});

test('Backspace keeps the new paragraph apart from its neighbours', () => {
  assert.equal(after('- a\n- |b', pageBackspace), '- a\n\n|b');
  assert.equal(after('text\n> |said\nmore', pageBackspace), 'text\n\n|said\n\nmore');
  // A heading above needs no blank line.
  assert.equal(after('# T\n- |b', pageBackspace), '# T\n|b');
});

test('Backspace moves a nested item out first', () => {
  assert.equal(after('- a\n  - |b', pageBackspace), '- a\n- |b');
});

test('the title is not turned into text', () => {
  assert.equal(after(`${FM}\n# |Name`, pageBackspace), `${FM}\n# |Name`);
});

test('Backspace joins paragraphs over the blank line, and undoes an Enter', () => {
  assert.equal(after('one\n\n|two', pageBackspace), 'one|two');
  assert.equal(after('one\n\n|', pageBackspace), 'one|');
  assert.equal(after('a\n\n---\n|b', pageBackspace), 'a\n\n|b');
});

test('Backspace beside hidden marks leaves no stray mark', () => {
  assert.equal(after('a **bold**|', pageBackspace), 'a **bol|**');
  assert.equal(after('a **b|**', pageBackspace), 'a |');
  assert.equal(after('a **b**|', pageBackspace), 'a |');
  assert.equal(after('x *i|* y', pageBackspace), 'x | y');
  assert.equal(after('`c|`', pageBackspace), '|');
  assert.equal(after('==h|==', pageBackspace), '|');
  // At the start of bold text it takes the character before.
  assert.equal(after('ab **|cd**', pageBackspace), 'ab|**cd**');
  // A space may not end up inside the marks.
  assert.equal(after('**ab c|**', pageBackspace), '**ab** |');
});

test('Delete is the mirror of Backspace', () => {
  assert.equal(after('|**b** x', pageDelete), '| x');
  assert.equal(after('a|\n- b', pageDelete), 'a|b');
});

test('deleting a selection keeps pairs of marks whole', () => {
  const state = make('plain **bold** text');
  const clean = (from, to) => state.update({ changes: cleanDelete(state, from, to).changes }).state.doc.toString();
  assert.equal(clean(2, 10), 'pl**ld** text');
  assert.equal(clean(8, 12), 'plain  text');
  assert.equal(clean(10, 17), 'plain **bo**xt');
});

test('typing over all the text of a bold word removes its marks', () => {
  const state = make('a **bold** b');
  const spec = pageInput(state, 4, 8, 'x');
  assert.equal(state.update(spec).state.doc.toString(), 'a x b');
});

test('Enter continues lists and leaves them from an empty item', () => {
  assert.equal(after('- a|', pageEnter), '- a\n- |');
  assert.equal(after('- [x] a|', pageEnter), '- [x] a\n- [ ] |');
  assert.equal(after('2. a|\n3. b', pageEnter), '2. a\n3. |\n4. b');
  assert.equal(after('> a|', pageEnter), '> a\n> |');
  assert.equal(after('- a\n- |', pageEnter), '- a\n\n|');
  assert.equal(after('- |', pageEnter), '|');
  assert.equal(after('- [ ] |', pageEnter), '|');
  assert.equal(after('- a\n  - |', pageEnter), '- a\n- |');
});

test('Enter after a heading or paragraph starts a new paragraph', () => {
  assert.equal(after('## H|', pageEnter), '## H\n\n|');
  // The empty line of a new page is used.
  assert.equal(after(`${FM}\n# Name|\n\n`, pageEnter), `${FM}\n# Name\n\n|`);
  assert.equal(after('one|', pageEnter), 'one\n\n|');
  assert.equal(after('one|\nnext', pageEnter), 'one\n\n|\n\nnext');
  assert.equal(after('on|e', pageEnter), 'on\n\n|e');
  assert.equal(after('## ab|cd', pageEnter), '## ab\n|cd');
});

test('Enter inside bold text closes and reopens it', () => {
  assert.equal(after('**ab|cd**', pageEnter), '**ab**\n\n**|cd**');
  assert.equal(after('- **ab|**', pageEnter), '- **ab**\n- |');
});

test('Enter is left to the editor in code, maths and callouts', () => {
  assert.equal(after('```\n- a|\n```', pageEnter), null);
  assert.equal(after('$$\na|\n$$', pageEnter), null);
  assert.equal(after('> [!NOTE]\n> a|', pageEnter), null);
});

test('typing shortcuts', () => {
  assert.equal(typed('[]|', ' '), '- [ ] |');
  assert.equal(typed('- []|', ' '), '- [ ] |');
  assert.equal(typed('--|', '-'), '---\n|');
  assert.equal(typed('text\n--|', '-'), 'text\n\n---\n|');
  assert.equal(typed('``|', '`'), '```\n|\n```');
  assert.equal(typed('a []|', ' '), null);
  assert.equal(typed('```\n[]|\n```', ' '), null);
});

test('a space at the edge of bold text goes outside it', () => {
  assert.equal(typed('**ab|**', ' '), '**ab** |');
  assert.equal(typed('**|ab**', ' '), ' **|ab**');
  assert.equal(typed('**a|b**', ' '), null);
});

test('an autoformat is one undo step', () => {
  let state = make('text\n\n[]|');
  const spec = pageInput(state, state.doc.length, state.doc.length, ' ');
  state = state.update(spec).state;
  assert.equal(state.doc.toString(), 'text\n\n- [ ] ');
  let undone;
  undo({ state, dispatch: (tr) => { undone = tr.state; } });
  assert.equal(undone.doc.toString(), 'text\n\n[]');
  let redone;
  redo({ state: undone, dispatch: (tr) => { redone = tr.state; } });
  assert.equal(redone.doc.toString(), 'text\n\n- [ ] ');
});

test('Backspace on a heading is one undo step too', () => {
  const state = run(make('a\n\n## |b'), pageBackspace);
  let undone;
  undo({ state, dispatch: (tr) => { undone = tr.state; } });
  assert.equal(undone.doc.toString(), 'a\n\n## b');
});

test('Left and Right step over hidden marks', () => {
  assert.equal(after('a|**bc** d', (s) => pageMove(s, 1)), 'a**b|c** d');
  assert.equal(after('a**bc**| d', (s) => pageMove(s, -1)), 'a**b|c** d');
  assert.equal(after('one\n\n## |H', (s) => pageMove(s, -1)), 'one\n|\n## H');
  assert.equal(after('plain| text', (s) => pageMove(s, 1)), null);
});

test('the cursor cannot enter the front matter', () => {
  const state = make(`${FM}\n# T\n|`);
  const moved = state.update({ selection: { anchor: 2 } }).state;
  assert.equal(moved.selection.main.head, FM.length);
  // A click in front of a heading's hidden `# ` lands behind it.
  const at = state.doc.toString().indexOf('# T');
  assert.equal(state.update({ selection: { anchor: at } }).state.selection.main.head, at + 2);
});

test('select all and delete leaves the front matter', () => {
  const state = make(`${FM}\n# T\nbody|`);
  const all = state.update({ selection: { anchor: 0, head: state.doc.length } }).state;
  assert.equal(all.selection.main.from, FM.length);
  const { from, to } = all.selection.main;
  const gone = all.update({ changes: { from, to }, userEvent: 'delete.selection' }).state;
  assert.equal(gone.doc.toString(), FM);
  // Typing then starts a line of its own even without the last line break.
  const bare = make('---\neditor: page\n---');
  const at = bare.doc.length;
  const next = bare.update({ changes: { from: at, insert: 'x' }, userEvent: 'input.type' }).state;
  assert.equal(next.doc.toString(), '---\neditor: page\n---\nx');
});

test('keys do not delete into the front matter', () => {
  assert.equal(after(`${FM}|text`, pageBackspace), `${FM}|text`);
  const state = make(`${FM}text|`);
  const tried = state.update({ changes: { from: 0, to: 4 }, userEvent: 'delete' }).state;
  assert.equal(tried.doc.toString(), `${FM}text`);
  // A reload from disk (no user event) may change it.
  const reload = state.update({ changes: { from: 4, to: 16, insert: 'x: y' } }).state;
  assert.equal(reload.doc.toString(), '---\nx: y\n---\ntext');
});

test('page mode on and off leaves the text identical', () => {
  const body = '# Title\r\n\r\n**b** *i* ~~s~~ `c` ==h== [l](u)\r\n\r\n- [ ] t\r\n> q\r\n---\r\n$$\r\nx\r\n$$\r\n|a|b|\r\n|-|-|\r\n';
  for (const text of [`---\r\neditor: page\r\n---\r\n${body}`, body.replaceAll('\r', ''), '', '---\neditor: page\n---']) {
    const page = new Compartment();
    let state = EditorState.create({
      doc: text,
      extensions: [markdown({ extensions: [GFM] }), page.of([]), createLivePreviewExtension(true)],
    });
    const before = state.doc.toString();
    state = state.update({ effects: page.reconfigure(pageExtension()) }).state;
    state = state.update({ selection: state.selection }).state;
    assert.equal(state.doc.toString(), before);
    state = state.update({ effects: page.reconfigure([]) }).state;
    assert.equal(state.doc.toString(), before);
  }
});

test('reading blocks, titles and where the cursor starts', () => {
  assert.deepEqual(blockInfo('  - [x] a').contentFrom, 8);
  assert.equal(blockInfo('- - -').type, 'hr');
  assert.equal(blockInfo('#tag').type, 'paragraph');
  assert.equal(frontMatter(make('---\nno end').doc), null);
  const empty = make(`${FM}\n# \n\n`);
  assert.equal(initialCursor(empty), FM.length + 3);
  assert.equal(titleText(empty.doc), '');
  assert.equal(titleText(make(`${FM}\n# My **page** ##\n`).doc), 'My **page**');
  assert.equal(titleText(make('text\n# later').doc), '');
});

test('a read-only page is left alone', () => {
  const state = make('- |a', EditorState.readOnly.of(true));
  for (const command of [pageBackspace, pageDelete, pageEnter]) assert.equal(command(state), null);
  assert.equal(pageInput(state, 2, 2, ' '), null);
});
