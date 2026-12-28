// Block finding and block commands on an EditorState, without a browser.
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorState } from '@codemirror/state';
import { history, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';
import * as Y from 'yjs';

import { isGapLine, pageBackspace, pageDelete, pageExtension, pageInput, pageMove, pictureInsert } from '../src/page-mode.js';
import { blockAt, blockOfLine, blockSelection, setBlockSelection, selectedLines, wholeBlocks } from '../src/blocks.js';
import {
  deleteBlocks, dispatchBlock, dropPlace, duplicateBlocks, insertBlocks, insertEmpty, moveBlocks,
  moveStep, turnInto, turnKinds, undoBoundary, insertAtEnd,
} from '../src/block-commands.js';

const make = (doc, extra = []) => EditorState.create({
  doc,
  extensions: [history(), markdown({ extensions: [GFM] }), pageExtension(), blockSelection, extra],
});

/** The blocks of a text as `type first-last`. */
function blocks(doc) {
  const state = make(doc);
  const out = [];
  for (let n = 1; n <= state.doc.lines; n++) {
    const b = blockOfLine(state, n);
    if (b && b.first === n) out.push(`${b.type}${b.type === 'item' ? b.depth : ''} ${b.first}-${b.last}`);
  }
  return out;
}

const apply = (state, spec) => (spec ? state.update(spec).state : null);
/** The text after `command`, or null when it does nothing. */
const text = (doc, command) => apply(make(doc), command(make(doc)))?.doc.toString() ?? null;

function undone(state) {
  let out = null;
  undo({ state, dispatch: (tr) => { out = tr.state; } });
  return out;
}

/** One command is one undo step: a single undo gives the text back. */
function oneStep(doc, command) {
  const state = make(doc);
  const next = apply(state, command(state));
  assert.ok(next, 'the command did something');
  assert.equal(undone(next).doc.toString(), state.doc.toString());
}

const FM = '---\neditor: page\n---\n';

test('blocks of every kind', () => {
  const doc = '# Title\n\npara one\ncontinued\n\n## H2\n> quote\n> more\n\n> [!NOTE]\n> body\n\n```js\n# not a heading\n\n- x\n```\n\n$$\na\n\nb\n$$\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\n<details>\n<summary>S</summary>\n\nhidden\n\n</details>\n\n<div>\nhtml\n</div>\n\n---\n\n![](a.png)\n\n![[b.jpg]]';
  assert.deepEqual(blocks(doc), [
    'heading 1-1', 'paragraph 3-4', 'heading 6-6', 'quote 7-8', 'callout 10-11', 'code 13-17',
    'math 19-23', 'table 25-27', 'details 29-34', 'paragraph 32-32', 'html 36-38', 'divider 40-40', 'picture 42-42',
    'picture 44-44',
  ]);
});

test('lists: nested and ordered items are blocks with their children', () => {
  const doc = '- a\n  - b\n    - c\n  - d\n- [ ] e\n\n1. one\n2. two\n   more\n\n   ```\n   x\n   ```';
  assert.deepEqual(blocks(doc), [
    'item0 1-4', 'item1 2-3', 'item2 3-3', 'item1 4-4', 'item0 5-5', 'item0 7-7', 'item0 8-13',
  ]);
  const state = make(doc);
  assert.equal(blockOfLine(state, 3).parent, 2);
  assert.equal(blockOfLine(state, 2).parent, 1);
  assert.equal(blockOfLine(state, 4).indent, '  ');
  assert.equal(blockOfLine(state, 5).list, 'todo');
});

test('front matter is never a block; CRLF text and a last line without a newline', () => {
  const state = make(`${FM}\n# T\n\nlast`);
  for (let pos = 0; pos < FM.length; pos++) assert.equal(blockAt(state, pos), null);
  assert.equal(blockOfLine(state, 5).title, true);
  assert.equal(blockAt(state, state.doc.length).type, 'paragraph');
  assert.equal(blockAt(state, state.doc.length).to, state.doc.length);
  // The editor splits CRLF into the same lines.
  const crlf = make('# T\r\n\r\n- a\r\n  - b\r\n\r\n$$\r\nx\r\n$$\r\n');
  assert.deepEqual(blocks(crlf.doc.toString()), ['heading 1-1', 'item0 3-4', 'item1 4-4', 'math 6-8']);
});

test('blank lines: separators are no block, an extra one is an empty paragraph', () => {
  const doc = 'a\n\nb\n\n\n\nc\n';
  assert.deepEqual(blocks(doc), ['paragraph 1-1', 'paragraph 3-3', 'empty 5-5', 'paragraph 7-7']);
  const state = make(doc);
  assert.deepEqual([2, 4, 5, 6, 8].map((n) => isGapLine(state, n)), [true, true, false, true, true]);
  assert.equal(isGapLine(make(`${FM}\n# T`), 4), true);
});

test('text the tree joins to maths or a toggle stays its own block', () => {
  assert.deepEqual(blocks('before\n$$\nx\n$$\nafter'), ['paragraph 1-1', 'math 2-4', 'paragraph 5-5']);
  assert.deepEqual(blocks('<details>\n<summary>a</summary>\n<details>\n</details>\n</details>\ntail'), ['details 1-5', 'details 3-4', 'html 6-6']);
});

const move = (first, before, indent) => (s) => {
  const b = blockOfLine(s, first);
  return moveBlocks(s, b.first, b.last, { before, indent });
};

test('move a paragraph above another', () => {
  assert.equal(text('one\n\ntwo\n\nthree', move(5, 1)), 'three\n\none\n\ntwo');
  assert.equal(text('one\n\ntwo\n\nthree\n', move(1, null)), 'two\n\nthree\n\none\n');
  assert.equal(text(`${FM}\n# T\n\none\n\ntwo\n`, move(9, 7)), `${FM}\n# T\n\ntwo\n\none\n`);
  oneStep('one\n\ntwo', move(3, 1));
});

test('moving to the same place changes nothing', () => {
  assert.equal(text('one\n\ntwo\n\nthree', move(3, 3)), null);
  assert.equal(text('one\n\ntwo\n\nthree', move(3, 5)), null);
  assert.equal(text('one\n\ntwo', move(3, null)), null);
  assert.equal(text('- a\n  - b\n- c', move(2, 3)), null);
});

test('nothing moves above the title, and the title does not move', () => {
  const doc = '# T\n\none\n\ntwo';
  assert.equal(text(doc, move(5, 1)), '# T\n\ntwo\n\none');
  assert.equal(text(doc, move(1, null)), null);
  assert.equal(text(doc, (s) => deleteBlocks(s, 1, 1)), null);
  assert.equal(text(doc, (s) => duplicateBlocks(s, 1, 1)), null);
  assert.deepEqual(turnKinds(blockOfLine(make(doc), 1)), []);
});

test('moving a heading moves only the heading', () => {
  assert.equal(text('## A\n\nunder a\n\n## B\n\nunder b', move(5, 1)), '## B\n\n## A\n\nunder a\n\nunder b');
});

test('list items move with their children and are renumbered', () => {
  assert.equal(text('1. a\n2. b\n3. c', move(3, 1)), '1. c\n2. a\n3. b');
  assert.equal(text('1. a\n2. b\n3. c', move(1, null)), '1. b\n2. c\n3. a');
  assert.equal(text('- a\n  - x\n- b', move(1, null)), '- b\n- a\n  - x');
  assert.equal(text('1. a\n1. b\n1. c', move(3, 1)), '1. c\n1. a\n1. b');
  assert.equal(text('3. a\n4. b', move(2, 1)), '3. b\n4. a');
  oneStep('1. a\n2. b\n3. c', move(3, 1));
});

test('a list item changes level', () => {
  assert.equal(text('- a\n- b\n- c', move(2, 3, '  ')), '- a\n  - b\n- c');
  assert.equal(text('- a\n  - b\n- c', move(2, 3, '')), '- a\n- b\n- c');
  assert.equal(text('1. a\n2. b\n3. c', move(2, 3, '   ')), '1. a\n   1. b\n2. c');
  assert.equal(text('- a\n\n- b\n  - child\n\n- c', move(3, 1, '')), '- b\n  - child\n\n- a\n\n- c');
});

test('where a drop may go and how deep', () => {
  const state = make('- a\n  - b\n- c\n\npara');
  const range = { first: 3, last: 3 };
  assert.deepEqual(dropPlace(state, range, 5, 5), { before: 5, indent: '    ', level: 2 });
  assert.deepEqual(dropPlace(state, range, 5, -3), { before: 5, indent: '', level: 0 });
  assert.deepEqual(dropPlace(state, range, 2, 0), { before: 2, indent: '  ', level: 1 });
  // A paragraph does not split a nested list.
  assert.equal(dropPlace(state, { first: 5, last: 5 }, 2, 3).before, 3);
});

test('a moved paragraph stays apart from lists, quotes and tables', () => {
  assert.equal(text('- a\n- b\n\npara', move(4, 2)), '- a\n\npara\n\n- b');
  assert.equal(text('> q\n\ntext\n\nmore', move(3, null)), '> q\n\nmore\n\ntext');
  assert.equal(text('| a |\n| - |\n| 1 |\n\ntext', move(5, 1)), 'text\n\n| a |\n| - |\n| 1 |');
  // Removing what kept two quotes apart still keeps them apart.
  assert.equal(text('> a\n\nx\n\n> b', (s) => deleteBlocks(s, 3, 3)), '> a\n\n> b');
  assert.equal(text('p\n- x\n# q', move(2, null)), 'p\n# q\n\n- x');
});

test('blocks are not moved into an unclosed code block', () => {
  assert.equal(text('a\n\n```\ncode', move(1, null)), null);
});

test('move up and down among siblings', () => {
  const up = (n) => (s) => moveStep(s, n, blockOfLine(s, n).last, -1);
  const down = (n) => (s) => moveStep(s, n, blockOfLine(s, n).last, 1);
  assert.equal(text('one\n\ntwo', up(3)), 'two\n\none');
  assert.equal(text('one\n\ntwo', down(1)), 'two\n\none');
  assert.equal(text('one\n\ntwo', down(3)), null);
  assert.equal(text('- a\n  - x\n  - y\n- b', up(3)), '- a\n  - y\n  - x\n- b');
  assert.equal(text('- a\n  - x\n- b', up(2)), null);
  assert.equal(text('- a\n  - x\n- b', down(1)), '- b\n- a\n  - x');
  assert.equal(text('- a\n- b\n\nafter', down(2)), '- a\n\nafter\n\n- b');
});

test('delete', () => {
  const del = (a, b = a) => (s) => deleteBlocks(s, a, b);
  assert.equal(text('one\n\ntwo\n\nthree', del(3)), 'one\n\nthree');
  assert.equal(text('one\n\ntwo\n', del(3)), 'one\n');
  assert.equal(text('one\n\ntwo', del(1)), 'two');
  assert.equal(text('only', del(1)), '');
  assert.equal(text('1. a\n2. b\n3. c', del(1)), '1. b\n2. c');
  assert.equal(text('- a\n  - x\n- b', del(1)), '- b');
  assert.equal(text('a\n\n\n\nb', del(3)), 'a\n\nb');
  assert.equal(text(`${FM}\n# T\n\nx\n`, del(7)), `${FM}\n# T\n`);
  oneStep('one\n\ntwo\n\nthree', del(3));
});

test('duplicate', () => {
  const dup = (a, b = a) => (s) => duplicateBlocks(s, a, b);
  assert.equal(text('one\n\ntwo', dup(1)), 'one\n\none\n\ntwo');
  assert.equal(text('- a\n- b', dup(1)), '- a\n- a\n- b');
  assert.equal(text('1. a\n2. b', dup(1)), '1. a\n2. a\n3. b');
  assert.equal(text('- a\n  - x', dup(1)), '- a\n  - x\n- a\n  - x');
  assert.equal(text('| a |\n| - |', dup(1)), '| a |\n| - |\n\n| a |\n| - |');
  oneStep('one\n\ntwo', dup(1));
});

test('insert an empty block below or above', () => {
  const at = (doc, n, above) => {
    const state = make(doc);
    const spec = insertEmpty(state, n, above);
    const next = state.update(spec).state;
    const { head } = next.selection.main;
    return `${next.doc.sliceString(0, head)}|${next.doc.sliceString(head)}`;
  };
  assert.equal(at('a\n\nb', 1), 'a\n\n|\n\nb');
  assert.equal(at('a', 1), 'a\n\n|');
  assert.equal(at('a\n', 1), 'a\n\n|');
  assert.equal(at('a\n\nb', 3, true), 'a\n\n|\n\nb');
  assert.equal(at('a', 1, true), '|\n\na');
  assert.equal(at('- a\n- b', 1), '- a\n- |\n- b');
  assert.equal(at('- [x] a', 1), '- [x] a\n- [ ] |');
  assert.equal(at('1. a\n2. b', 1), '1. a\n2. |\n3. b');
  assert.equal(at('a\n\n\n\nb', 3), 'a\n\n|\n\nb');
  // Above the title means below it.
  assert.equal(at('# T\n\nx', 1, true), '# T\n\n|\n\nx');
  oneStep('a\n\nb', (s) => insertEmpty(s, 1));
});

test('insert pasted blocks', () => {
  assert.equal(text('a\n\nb', (s) => insertBlocks(s, 1, 'x\ny\n')), 'a\n\nx\ny\n\nb');
  assert.equal(text('- a\n- b', (s) => insertBlocks(s, 1, '- x')), '- a\n- x\n- b');
});

const turn = (n, kind) => (s) => turnInto(s, n, blockOfLine(s, n).last, kind);

test('turn into', () => {
  const p = 'a **b**';
  assert.equal(text(p, turn(1, 'h2')), '## a **b**');
  assert.equal(text(p, turn(1, 'bullet')), '- a **b**');
  assert.equal(text(p, turn(1, 'number')), '1. a **b**');
  assert.equal(text(p, turn(1, 'todo')), '- [ ] a **b**');
  assert.equal(text(p, turn(1, 'quote')), '> a **b**');
  assert.equal(text(p, turn(1, 'callout')), '> [!NOTE]\n> a **b**');
  assert.equal(text(p, turn(1, 'code')), '```\na **b**\n```');
  assert.equal(text(p, turn(1, 'toggle')), '<details>\n<summary>a **b**</summary>\n\n</details>');
  assert.equal(text(p, turn(1, 'text')), null);
  assert.equal(text('## H ##', turn(1, 'text')), 'H');
  assert.equal(text('one\ntwo', turn(1, 'h1')), '# one two');
  assert.equal(text('one\ntwo', turn(1, 'todo')), '- [ ] one\n  two');
  assert.equal(text('> a\n> b', turn(1, 'text')), 'a\nb');
  assert.equal(text('> [!TIP] Note\n> b', turn(1, 'quote')), '> Note\n> b');
  assert.equal(text('```js\n  x\n\ny\n```', turn(1, 'text')), '  x\n\ny');
  assert.equal(text('<details>\n<summary>S</summary>\n\nbody\n</details>', turn(1, 'text')), 'S\n\nbody');
});

test('turn into: lists keep what is nested and the text around stays apart', () => {
  assert.equal(text('- a\n  - x\n- b', turn(1, 'number')), '1. a\n   - x\n- b');
  assert.equal(text('- a\n  - x\n- b', turn(1, 'h2')), '## a\n\n- x\n- b');
  assert.equal(text('- a\n- b\n- c', turn(2, 'text')), '- a\n\nb\n\n- c');
  assert.equal(text('1. a\n2. b', turn(2, 'todo')), '1. a\n- [ ] b');
  assert.equal(text('text\n> q\nmore', turn(1, 'bullet')), '- text\n\n> q\nmore');
  assert.equal(text('one\n\ntwo\n\nthree', (s) => turnInto(s, 1, 5, 'number')), '1. one\n2. two\n3. three');
  assert.equal(text('- a\n  - x', turn(2, 'text')), '- a\n\n  x');
  oneStep('- a\n  - x\n- b', turn(1, 'h2'));
  oneStep('one\n\ntwo', (s) => turnInto(s, 1, 3, 'bullet'));
});

test('turn into is only offered where it makes sense', () => {
  for (const doc of ['| a |\n| - |', '$$\nx\n$$', '---', '![](a.png)', '<div>x</div>']) {
    assert.deepEqual(turnKinds(blockOfLine(make(doc), 1)), [], doc);
  }
  assert.deepEqual(turnKinds(blockOfLine(make('```\nx\n```'), 1)), ['text']);
});

test('a read-only page refuses every command', () => {
  const state = make('a\n\n- b\n- c', EditorState.readOnly.of(true));
  assert.equal(deleteBlocks(state, 1, 1), null);
  assert.equal(duplicateBlocks(state, 1, 1), null);
  assert.equal(moveBlocks(state, 1, 1, { before: null }), null);
  assert.equal(moveStep(state, 3, 3, 1), null);
  assert.equal(turnInto(state, 1, 1, 'h1'), null);
  assert.equal(insertEmpty(state, 1), null);
  assert.equal(insertBlocks(state, 1, 'x'), null);
});

test('text outside the blocks concerned stays byte for byte', () => {
  const head = `${FM}\n# T\n\n*  odd   spacing \n\n\n\n`;
  const tail = '\n\nlast\t\n   \n';
  const doc = `${head}one\n\ntwo${tail}`;
  const n = make(head).doc.lines;
  assert.equal(text(doc, move(n + 2, n)), `${head}two\n\none${tail}`);
});

test('block selection covers whole blocks and follows changes', () => {
  let state = make('- a\n  - b\n- c\n\nd');
  assert.deepEqual(wholeBlocks(state, 1, 1), { first: 1, last: 2 });
  state = state.update({ effects: setBlockSelection.of({ anchor: state.doc.line(3).from, head: state.doc.line(5).from }) }).state;
  assert.deepEqual(selectedLines(state), { first: 3, last: 5 });
  state = state.update({ changes: { from: 0, insert: 'new\n\n' } }).state;
  assert.deepEqual(selectedLines(state), { first: 5, last: 7 });
  state = state.update({ selection: { anchor: 0 } }).state;
  assert.equal(selectedLines(state), null);
});

test('pictures: deleted whole, stepped over, typed beside', () => {
  const run = (doc, command) => {
    const at = doc.indexOf('|');
    const state = make(doc.replace('|', '')).update({ selection: { anchor: at } }).state;
    const spec = command(state);
    if (!spec) return null;
    const next = state.update(spec).state;
    const { head } = next.selection.main;
    return `${next.doc.sliceString(0, head)}|${next.doc.sliceString(head)}`;
  };
  for (const pic of ['![](assets/x.png)', '![[x.png]]']) {
    assert.equal(run(`a\n\n${pic}|\n\nb`, pageBackspace), 'a|\n\nb');
    assert.equal(run(`a\n\n|${pic}\n\nb`, pageDelete), 'a|\n\nb');
    assert.equal(run(`${pic}|\n\nb`, pageBackspace), '|b');
    assert.equal(run(`see ${pic}|`, pageBackspace), 'see |');
    assert.equal(run(`${pic}\n\n|b`, pageBackspace), `${pic}|\n\nb`);
    assert.equal(run(`a|\n\n${pic}`, pageDelete), `a\n\n|${pic}`);
    assert.equal(run(`${pic}|`, (s) => pageMove(s, -1)), `|${pic}`);
    assert.equal(run(`|${pic}`, (s) => pageMove(s, 1)), `${pic}|`);
    const typed = (s) => pageInput(s, s.selection.main.from, s.selection.main.to, 'x');
    assert.equal(run(`${pic}|`, typed), `${pic}\n\nx|`);
    assert.equal(run(`|${pic}`, typed), `x|\n\n${pic}`);
  }
});

test('a pasted picture gets a block of its own', () => {
  const paste = (doc) => {
    const at = doc.indexOf('|');
    const state = make(doc.replace('|', ''));
    const put = pictureInsert(state, at, at, ['![](p.png)']);
    const next = state.update({ changes: { from: put.from, to: put.to, insert: put.insert }, selection: { anchor: put.end } }).state;
    const { head } = next.selection.main;
    return `${next.doc.sliceString(0, head)}|${next.doc.sliceString(head)}`;
  };
  assert.equal(paste('text |'), 'text\n\n![](p.png)|');
  assert.equal(paste('te|xt'), 'te\n\n![](p.png)|\n\nxt');
  assert.equal(paste('|'), '![](p.png)|');
  assert.equal(paste('a\n\n|'), 'a\n\n![](p.png)|');
  assert.equal(paste('a\n|'), 'a\n\n![](p.png)|');
  assert.equal(paste('a|\nb'), 'a\n\n![](p.png)|\n\nb');
  assert.equal(paste('- item|'), '- item\n\n  ![](p.png)|');
  assert.equal(paste('- |'), '- ![](p.png)|');
});

/** What `y-codemirror.next` does with a transaction: its changes, in one Yjs transaction. */
function withYjs(doc) {
  const ydoc = new Y.Doc();
  const ytext = ydoc.getText('text');
  ytext.insert(0, doc);
  const origin = {};
  const manager = new Y.UndoManager(ytext, { trackedOrigins: new Set([origin]) });
  const view = {
    state: make(doc, undoBoundary.of(() => manager.stopCapturing())),
    dispatch(...specs) {
      const tr = this.state.update(...specs);
      ydoc.transact(() => {
        let shift = 0;
        tr.changes.iterChanges((from, to, _a, _b, insert) => {
          if (to > from) ytext.delete(from + shift, to - from);
          if (insert.length) ytext.insert(from + shift, insert.toString());
          shift += insert.length - (to - from);
        });
      }, origin);
      this.state = tr.state;
    },
  };
  return { view, ytext, manager };
}

test('co-editing: each command is an undo step of its own, however quick', () => {
  const doc = 'one\n\ntwo\n\nthree';
  const { view, ytext, manager } = withYjs(doc);
  // Typing just before must not be undone along with the command.
  view.dispatch({ changes: { from: view.state.doc.length, insert: '!' } });
  dispatchBlock(view, moveStep(view.state, 1, 1, 1));
  dispatchBlock(view, duplicateBlocks(view.state, 1, 1));
  view.dispatch({ changes: { from: 0, insert: '?' } });
  const texts = () => ytext.toString();
  assert.equal(texts(), '?two\n\ntwo\n\none\n\nthree!');
  manager.undo();
  assert.equal(texts(), 'two\n\ntwo\n\none\n\nthree!');
  manager.undo();
  assert.equal(texts(), 'two\n\none\n\nthree!');
  manager.undo();
  assert.equal(texts(), 'one\n\ntwo\n\nthree!');
  manager.undo();
  assert.equal(texts(), doc);
});

// ---------------------------------------------------------------------------
// Many random commands
// ---------------------------------------------------------------------------

const VARIED = `${FM}
# Title

Intro **bold** text
on two lines.

## Section

- one
  - one a
    - one a i
  - one b
- two
- [ ] three
  more of three

1. first
2. second
   1. inner
3. third

> quoted
> more

> [!NOTE]
> a callout

\`\`\`sh
# not a heading

- not a list
1. not a number
\`\`\`

$$
x = 1
$$

| a | b |
| - | - |
| 1 | 2 |

<details>
<summary>toggle</summary>

inside

</details>

---

![](assets/x.png)

<div class="nd-bg-red">

red words
and more

</div>

<details><summary><h2>Toggle heading</h2></summary>

under it

</details>

<nav class="nd-toc"></nav>

<div class="nd-c-blue">

## Blue heading

</div>



last line
`;

function random(seed) {
  let x = seed;
  return (n) => {
    x = (x * 1103515245 + 12345) % 2147483648;
    return Math.floor((x / 2147483648) * n);
  };
}

/** The lines that hold something, without what a move may change: indent and list numbers. */
const content = (doc) => doc.toString().split('\n').map((l) => l.trim().replace(/^\d+([.)])/, '#$1')).filter(Boolean).sort();

const starts = (state) => {
  const out = [];
  for (let n = 1; n <= state.doc.lines; n++) {
    const b = blockOfLine(state, n);
    if (b && b.first === n && b.type !== 'empty') out.push(b);
  }
  return out;
};
const types = (state) => starts(state).map((b) => b.type).sort();

test('random moves lose and invent nothing, and undo gives the text back', () => {
  let moves = 0;
  for (let seed = 1; seed <= 40; seed++) {
    const pick = random(seed);
    let state = make(VARIED);
    for (let i = 0; i < 25; i++) {
      const all = starts(state).filter((b) => !b.title);
      const from = all[pick(all.length)];
      let spec;
      if (pick(3) === 0) {
        spec = moveStep(state, from.first, from.last, pick(2) ? 1 : -1);
      } else {
        const to = pick(all.length + 1);
        const place = dropPlace(state, from, to === all.length ? null : all[to].first, pick(4));
        spec = moveBlocks(state, from.first, from.last, place);
      }
      if (!spec) continue;
      const next = state.update(spec).state;
      const where = `seed ${seed} step ${i}: ${from.type} ${from.first}\n${state.doc}\n=>\n${next.doc}`;
      assert.deepEqual(content(next.doc), content(state.doc), where);
      assert.deepEqual(types(next), types(state), where);
      assert.ok(next.doc.toString().startsWith(`${FM}\n# Title\n`), where);
      state = next;
      moves++;
    }
    for (let back; (back = undone(state));) state = back;
    assert.equal(state.doc.toString(), VARIED);
  }
  assert.ok(moves > 500, `${moves} moves`);
});

test('random commands of every kind, then undo, give the text back', () => {
  const kinds = ['text', 'h1', 'h2', 'bullet', 'number', 'todo', 'toggle', 'quote', 'callout', 'code'];
  let done = 0;
  for (let seed = 100; seed < 130; seed++) {
    const pick = random(seed);
    let state = make(VARIED);
    for (let i = 0; i < 25; i++) {
      const all = starts(state).filter((b) => !b.title);
      if (!all.length) break;
      const from = all[pick(all.length)];
      const to = all[pick(all.length + 1)]?.first ?? null;
      const spec = [
        () => moveBlocks(state, from.first, from.last, dropPlace(state, from, to, pick(3))),
        () => duplicateBlocks(state, from.first, from.last),
        () => deleteBlocks(state, from.first, from.last),
        () => turnInto(state, from.first, from.last, kinds[pick(kinds.length)]),
        () => insertEmpty(state, from.first, pick(2) === 1),
      ][pick(5)]();
      if (!spec?.changes) continue;
      state = state.update(spec).state;
      assert.ok(state.doc.toString().startsWith(`${FM}\n# Title`));
      done++;
    }
    for (let back; (back = undone(state));) state = back;
    assert.equal(state.doc.toString(), VARIED);
  }
  assert.ok(done > 400, `${done} commands`);
});

test('lists of two kinds next to each other stay two lists', () => {
  const doc = '- one\n- two\n- three\n\n1. first\n2. second\n3. third\n\nend';
  const move = (from, before) => text(doc, (s) => moveBlocks(s, from, from, { before, indent: '' }));
  assert.equal(move(7, 5), '- one\n- two\n- three\n\n1. third\n2. first\n3. second\n\nend');
  assert.equal(move(5, 9), '- one\n- two\n- three\n\n1. second\n2. third\n3. first\n\nend');
  assert.equal(move(3, 1), '- three\n- one\n- two\n\n1. first\n2. second\n3. third\n\nend');
  assert.equal(move(1, 5), '- two\n- three\n- one\n\n1. first\n2. second\n3. third\n\nend');
  // A list with blank lines between its items keeps them.
  assert.equal(text('- a\n\n- b\n\n- c', (s) => moveBlocks(s, 5, 5, { before: 1, indent: '' })), '- c\n\n- a\n\n- b');
});

test('a numbered item under a nested bullet stays an item', () => {
  const doc = '- one\n  - a\n    - deep\n\nx\n\n1. first\n2. second';
  const moved = text(doc, (s) => moveBlocks(s, 8, 8, { before: 5, indent: '  ' }));
  assert.equal(moved, '- one\n  - a\n    - deep\n\n  1. second\n\nx\n\n1. first');
  assert.equal(blocks(moved).filter((b) => b.startsWith('item')).length, 5);
  // Inside a list of numbers nothing changes.
  assert.equal(text('1. a\n   - b\n2. c\n3. d', (s) => moveBlocks(s, 4, 4, { before: 3, indent: '' })), '1. a\n   - b\n2. d\n3. c');
});

test('a numbered item nested under a bullet starts at 1', () => {
  const doc = '- a\n  - b\n- c\n\nx\n\n2. second\n   1. inner\n\nend';
  const moved = text(doc, (s) => moveBlocks(s, 7, 8, { before: 3, indent: '    ' }));
  assert.equal(moved, '- a\n  - b\n    1. second\n       1. inner\n- c\n\nx\n\nend');
  assert.equal(blocks(moved).filter((b) => b.startsWith('item')).length, 5);
});

test('a click below a last block that is no text starts a paragraph after it', () => {
  const columns = '<div class="nd-columns">\n\n<div class="nd-column">\n\na\n\n</div>\n\n<div class="nd-column">\n\nb\n\n</div>\n\n</div>';
  for (const last of ['| a |\n| - |\n| 1 |', '```js\nx\n```', '---', '![](a.png)', '<details>\n<summary>S</summary>\n\nx\n\n</details>', columns]) {
    for (const end of ['', '\n']) {
      const state = make(`x\n\n${last}${end}`);
      const spec = insertAtEnd(state);
      assert.ok(spec, last);
      const next = state.update(spec).state;
      const at = next.selection.main.head;
      assert.ok(next.doc.toString().startsWith(`x\n\n${last}\n`), last);
      assert.equal(blockAt(next, at).type, 'empty', JSON.stringify(next.doc.toString()));
      assert.ok(at > last.length + 3 && next.doc.sliceString(at).trim() === '', last);
    }
  }
  for (const text of ['x', '- a', '> q', '## h', '']) assert.equal(insertAtEnd(make(text)), null, text);
});
