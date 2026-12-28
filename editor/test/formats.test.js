// Underline, colours, coloured blocks and the slash menu of a page, without a browser.
// `|` marks the cursor, `[` `]` a selection (written `⟦` `⟧` where the text has brackets).
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorSelection, EditorState } from '@codemirror/state';
import { history, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import { pageBackspace, pageDelete, pageEnter, pageExtension, pageInput, pageMove, pageTab } from '../src/page-mode.js';
import { blockOfLine, blockSelection } from '../src/blocks.js';
import { deleteBlocks, duplicateBlocks, moveStep, turnInto } from '../src/block-commands.js';
import { COLORS, colorWrappers, tagPairs } from '../src/formats.js';
import { isActive, setBlockColor, setColor, stylesAt, toggleMark, toggleUnderline } from '../src/format-commands.js';
import { slashAction, slashBlock, slashColor, slashEntries, slashTurn } from '../src/page-slash.js';

function make(text) {
  let doc = text;
  let anchor = doc.indexOf('⟦');
  let head;
  if (anchor >= 0) {
    doc = doc.replace('⟦', '');
    head = doc.indexOf('⟧');
    doc = doc.replace('⟧', '');
  } else {
    anchor = doc.indexOf('‸');
    doc = doc.replace('‸', '');
    anchor = Math.max(0, anchor);
    head = anchor;
  }
  return EditorState.create({
    doc,
    selection: EditorSelection.single(anchor, head),
    extensions: [history(), markdown({ extensions: [GFM] }), pageExtension(), blockSelection],
  });
}

const show = (state) => {
  const { from, to } = state.selection.main;
  const doc = state.doc.toString();
  return from === to
    ? `${doc.slice(0, from)}‸${doc.slice(from)}`
    : `${doc.slice(0, from)}⟦${doc.slice(from, to)}⟧${doc.slice(to)}`;
};

function undone(state) {
  let out = null;
  undo({ state, dispatch: (tr) => { out = tr.state; } });
  return out;
}

/** Run a command; it must be one undo step. Returns the new state, or null. */
function run(state, command) {
  const spec = command(state);
  if (!spec) return null;
  const next = state.update(spec).state;
  if (next.doc.toString() !== state.doc.toString()) {
    assert.equal(undone(next).doc.toString(), state.doc.toString(), 'one undo step');
  }
  return next;
}
const after = (text, command) => {
  const next = run(make(text), command);
  return next ? show(next) : null;
};
const color = (kind, value) => (state) => setColor(state, kind, value);
const span = (cls, text) => `<span class="${cls}">${text}</span>`;

test('underline and colours are saved as their exact tags', () => {
  assert.equal(after('a ⟦word⟧ b', toggleUnderline), 'a <u>⟦word⟧</u> b');
  assert.equal(after('a <u>⟦word⟧</u> b', toggleUnderline), 'a ⟦word⟧ b');
  for (const c of COLORS) {
    assert.equal(after('⟦x⟧', color('c', c)), `<span class="nd-c-${c}">⟦x⟧</span>`);
    assert.equal(after('⟦x⟧', color('bg', c)), `<span class="nd-bg-${c}">⟦x⟧</span>`);
  }
});

test('text and background share one tag, recolouring replaces, Default removes', () => {
  const red = after('a ⟦word⟧ b', color('c', 'red'));
  const both = after(red, color('bg', 'blue'));
  assert.equal(both, 'a <span class="nd-c-red nd-bg-blue">⟦word⟧</span> b');
  assert.equal(after(both, color('c', 'green')), 'a <span class="nd-c-green nd-bg-blue">⟦word⟧</span> b');
  assert.equal(after(both, color('c', null)), 'a <span class="nd-bg-blue">⟦word⟧</span> b');
  assert.equal(after(both, color(null, null)), 'a ⟦word⟧ b');
});

test('a part of coloured or underlined text is cut out of it, never nested', () => {
  const state = make(`${span('nd-c-red', 'one ⟦two⟧ three')}`);
  const next = run(state, color('c', 'blue'));
  assert.equal(next.doc.toString(), `${span('nd-c-red', 'one ')}${span('nd-c-blue', 'two')}${span('nd-c-red', ' three')}`);
  assert.equal(after(`<u>one ⟦two⟧ three</u>`, toggleUnderline), '<u>one </u>⟦two⟧<u> three</u>');
  // Crossing an underline: underline outside, one colour span in each part.
  const crossed = run(make('<u>ab⟦cd</u>ef⟧'), color('c', 'red'));
  assert.equal(crossed.doc.toString(), `<u>ab${span('nd-c-red', 'cd')}</u>${span('nd-c-red', 'ef')}`);
});

test('several blocks are wrapped one by one, and tables cell by cell', () => {
  const next = run(make('# ⟦One\n\ntwo\n\n- three\n- [ ] four\n> five⟧'), color('c', 'red'));
  assert.equal(next.doc.toString(), [
    `# ${span('nd-c-red', 'One')}`, '', span('nd-c-red', 'two'), '', `- ${span('nd-c-red', 'three')}`,
    `- [ ] ${span('nd-c-red', 'four')}`, `> ${span('nd-c-red', 'five')}`,
  ].join('\n'));
  const table = run(make('| ⟦a | b |\n| - | - |\n| c | d⟧ |'), toggleUnderline);
  assert.equal(table.doc.toString(), '| <u>a</u> | <u>b</u> |\n| - | - |\n| <u>c</u> | <u>d</u> |');
});

test('code is never tagged inside, and no tag crosses a mark', () => {
  assert.equal(run(make('a `co⟦de`⟧ b'), color('c', 'red')).doc.toString(), `a ${span('nd-c-red', '`code`')} b`);
  assert.equal(run(make('```\n⟦x⟧\n```'), color('c', 'red')), null);
  assert.equal(run(make('$$\n⟦x⟧\n$$'), toggleUnderline), null);
  assert.equal(run(make('**bo⟦ld** and⟧'), color('c', 'red')).doc.toString(), `**bo${span('nd-c-red', 'ld')}**${span('nd-c-red', ' and')}`);
  assert.equal(run(make('see [⟦the](x.md) page⟧'), color('c', 'red')).doc.toString().includes('](x.md)'), true);
});

test('bold and the rest go outside tags and come off again', () => {
  const bold = (s) => toggleMark(s, 'bold');
  assert.equal(after('a <u>⟦word⟧</u>', bold), 'a <u>**⟦word⟧**</u>');
  assert.equal(after('a <u>**⟦word⟧**</u>', bold), 'a <u>⟦word⟧</u>');
  assert.equal(run(make('a⟦a <u>b⟧c</u>'), bold).doc.toString(), 'a**a <u>bc</u>**');
  assert.equal(run(make('⟦one\n\ntwo⟧'), (s) => toggleMark(s, 'strike')).doc.toString(), '~~one~~\n\n~~two~~');
  assert.ok(isActive(make('**<u>⟦x⟧</u>**'), 'bold'));
  assert.ok(isActive(make('<u>⟦x⟧</u>'), 'underline'));
  assert.equal(stylesAt(make(span('nd-bg-pink', '⟦x⟧')), 25, 26).bg, 'pink');
});

test('only the exact tags are read as tags', () => {
  assert.equal(tagPairs('<u>a</u> <span class="nd-c-red">b</span>').length, 2);
  assert.equal(tagPairs('<span class="nd-c-red" onclick="x()">b</span>').length, 0);
  assert.equal(tagPairs('<span class="nd-c-black">b</span> `<u>c</u>`').length, 0);
  assert.equal(tagPairs('<span class="nd-c-red"><span style="a">x</span>y</span>')[0].close[1], 55);
});

test('tags act like marks in a page', () => {
  const red = (t) => span('nd-c-red', t);
  // Backspace after the span takes its last letter, not the closing tag.
  assert.equal(after(`${red('ab')}‸`, pageBackspace), `${red('a‸')}`);
  assert.equal(after(`x ${red('a')}‸`, pageBackspace), 'x ‸');
  // Arrows step over a tag.
  assert.equal(after(`a‸${red('bc')}`, (s) => pageMove(s, 1)), 'a<span class="nd-c-red">b‸c</span>');
  // Enter in the middle closes the tag and opens it again.
  assert.equal(after(red('ab‸cd'), pageEnter), `${red('ab')}\n\n${red('‸cd')}`);
  assert.equal(after('- <u>ab‸cd</u>', pageEnter), '- <u>ab</u>\n- <u>‸cd</u>');
  // A half selection keeps the pair.
  assert.equal(after(`a⟦b <u>c⟧d</u>`, pageDelete), 'a‸<u>d</u>');
  assert.equal(after(`<u>ab⟦</u> cd⟧ e`, pageDelete), '<u>ab‸</u> e');
  // A space stays in an underline: it is underlined too.
  assert.equal(pageInput(make('<u>ab‸</u>'), 5, 5, ' '), null);
});

const WRAPPED = 'before\n\n<div class="nd-bg-red">\n\nred\n\n</div>\n\nafter';

test('a coloured block is one block', () => {
  const state = make(WRAPPED);
  assert.deepEqual(colorWrappers(state.doc), [{ open: 3, close: 7, first: 5, last: 5, cls: 'nd-bg-red' }]);
  const block = blockOfLine(state, 5);
  assert.deepEqual([block.type, block.first, block.last], ['color', 3, 7]);
  const up = run(state, (s) => moveStep(s, 3, 7, -1));
  assert.equal(up.doc.toString(), '<div class="nd-bg-red">\n\nred\n\n</div>\n\nbefore\n\nafter');
  assert.equal(run(state, (s) => duplicateBlocks(s, 3, 7)).doc.toString().match(/nd-bg-red/g).length, 2);
  assert.equal(run(state, (s) => deleteBlocks(s, 3, 7)).doc.toString(), 'before\n\nafter');
  assert.equal(run(state, (s) => turnInto(s, 3, 7, 'h2')).doc.toString(), WRAPPED.replace('\nred\n', '\n## red\n'));
});

test('the colour of a whole block', () => {
  const block = (n, kind, value) => (s) => setBlockColor(s, n, kind, value);
  assert.equal(run(make('before\n\nred\n\nafter'), block(3, 'bg', 'red')).doc.toString(), WRAPPED);
  assert.equal(run(make(WRAPPED), block(5, 'c', 'blue')).doc.toString(), WRAPPED.replace('nd-bg-red', 'nd-c-blue nd-bg-red'));
  assert.equal(run(make(WRAPPED), block(5, null, null)).doc.toString(), 'before\n\nred\n\nafter');
  // A list item is coloured in its own text, so the list stays one list.
  assert.equal(run(make('- a\n- b\n- c'), block(2, 'c', 'red')).doc.toString(), `- a\n- ${span('nd-c-red', 'b')}\n- c`);
});

test('keys at the edges of a coloured block leave its tags whole', () => {
  const doc = (inner) => `<div class="nd-c-red">\n\n${inner}\n\n</div>`;
  assert.equal(after(doc('‸red'), pageBackspace), '‸red');
  assert.equal(pageDelete(make(doc('red‸'))).changes, undefined);
  assert.equal(after(doc('red‸'), pageEnter), `${doc('red')}\n\n‸`);
  assert.equal(after(doc('ab‸cd'), pageEnter), `${doc('ab')}\n\n${doc('‸cd')}`);
  // From the line below, Backspace goes back in instead of joining the closing tag.
  assert.equal(after(`${doc('red')}\n\n‸after`, pageBackspace), `<div class="nd-c-red">\n\nred‸\n\n</div>\n\nafter`);
  assert.equal(run(make(`${doc('red')}\n\n‸`), pageBackspace).doc.toString(), `${doc('red')}\n`);
  // A selection over the edge keeps both tags.
  const cut = run(make(`a⟦a\n\n<div class="nd-c-red">\n\nre⟧d\n\n</div>`), pageDelete);
  assert.equal(colorWrappers(cut.doc).length, 1);
});

test('a table of contents is one object for the keys', () => {
  const nav = '<nav class="nd-toc"></nav>';
  assert.equal(after(`a\n\n${nav}\n\n‸b`, pageBackspace), `a\n\n${nav}‸\n\nb`);
  assert.equal(after(`a\n\n${nav}‸\n\nb`, pageBackspace), 'a‸\n\nb');
  const typed = make(`${nav}‸`);
  assert.equal(typed.update(pageInput(typed, nav.length, nav.length, 'x')).state.doc.toString(), `${nav}\n\nx`);
});

/** "/q" typed where `‸` is, then `command(state, from, to)`. */
function slash(text, command) {
  const at = text.indexOf('‸');
  const state = make(text.replace('‸', '/q‸'));
  return show(run(state, (s) => command(s, at, at + 2)));
}
const insert = (text, template) => slash(text, (s, from, to) => slashBlock(s, from, to, template));

test('slash: at the start of an empty line', () => {
  assert.equal(insert('‸', '# ‸'), '# ‸');
  assert.equal(insert('a\n‸\nb', '# ‸'), 'a\n\n# ‸\n\nb');
  assert.equal(insert('‸', '---\n\n‸'), '---\n\n‸');
  assert.equal(insert('‸', '<nav class="nd-toc"></nav>\n\n‸'), '<nav class="nd-toc"></nav>\n\n‸');
  assert.equal(insert('‸', '```\n‸\n```'), '```\n‸\n```');
  assert.equal(
    insert('‸', '<details><summary><h2>«Heading»</h2></summary>\n\n\n\n</details>'),
    '<details><summary><h2>⟦Heading⟧</h2></summary>\n\n\n\n</details>',
  );
});

test('slash: in lists', () => {
  // An empty item becomes the block.
  assert.equal(insert('- a\n- ‸', '- [ ] ‸'), '- a\n- [ ] ‸');
  assert.equal(insert('- a\n  - ‸', '```\n‸\n```'), '- a\n\n  ```\n  ‸\n  ```');
  assert.equal(insert('1. a\n2. ‸', '1. ‸'), '1. a\n2. ‸');
  // An item with text keeps it: the block comes after it and what is nested in it.
  assert.equal(insert('- a ‸\n  - sub\n- b', '- ‸'), '- a\n  - sub\n- ‸\n- b');
  assert.equal(insert('1. a ‸', '1. ‸'), '1. a\n2. ‸');
  assert.equal(insert('- a ‸\n- b', '> ‸'), '- a\n\n> ‸\n\n- b');
});

test('slash: in quotes and with text', () => {
  assert.equal(insert('> ‸', '```\n‸\n```'), '> ```\n> ‸\n> ```');
  assert.equal(insert('> a ‸', '- ‸'), '> a\n>\n> - ‸');
  assert.equal(insert('some words ‸', '## ‸'), 'some words\n\n## ‸');
  assert.equal(insert('one\ntwo ‸\nthree\n\nfour', '> ‸'), 'one\ntwo\nthree\n\n> ‸\n\nfour');
  assert.equal(insert('# Title‸', '<nav class="nd-toc"></nav>\n\n‸'), '# Title\n\n<nav class="nd-toc"></nav>\n\n‸');
  assert.equal(insert('some ‸words', ''), 'some words\n\n‸');
});

test('slash: turn into, colours and actions are one step with the query', () => {
  const turn = (kind) => (s, f, t) => slashTurn(s, f, t, kind);
  assert.equal(slash('words ‸', turn('h2')), '## ‸words');
  assert.equal(slash('- words ‸', turn('todo')), '- [ ] ‸words');
  assert.equal(slash('words ‸', (s, f, t) => slashColor(s, f, t, 'c', 'red')).replace('‸', ''), '<div class="nd-c-red">\n\nwords\n\n</div>');
  assert.equal(slash('a\n\nwords ‸', (s, f, t) => slashAction(s, f, t, 'delete')), 'a‸');
  assert.equal(slash('a\n\nwords ‸', (s, f, t) => slashAction(s, f, t, 'up')).replace('‸', ''), 'words\n\na');
  assert.equal(slash('words ‸', (s, f, t) => slashAction(s, f, t, 'duplicate')).replace('‸', ''), 'words\n\nwords');
});

test('slash menu: groups, aliases, recent and what is offered where', () => {
  const where = { hasText: false, title: false, table: false };
  const names = (q, w = where, files = true, recent = []) => slashEntries(q, w, files, recent).map((e) => e.entry.label);
  const groups = new Set(slashEntries('', { ...where, hasText: true }, true).map((e) => e.group));
  assert.deepEqual([...groups], ['Basic', 'Media', 'Advanced', 'Inline', 'Turn into', 'Colours', 'Actions']);
  assert.ok(!names('').some((n) => n.startsWith('Turn into')));
  assert.equal(slashEntries('', where, true, ['code', 'h1'])[0].group, 'Recently used');
  assert.ok(names('checkbox').includes('To-do list'));
  assert.ok(names('h2').includes('Heading 2'));
  assert.ok(names('red').includes('Red background'));
  assert.deepEqual(names('zzz'), []);
  assert.ok(!names('', where, false).some((n) => ['Page', 'Image', 'File'].includes(n)));
  assert.ok(names('', { ...where, table: true }).every((n) => ['Link to page', 'Date', 'Emoji', 'Inline equation', 'Mention a page'].includes(n)));
});

/** Random colour, underline and mark changes: the words never change, and undo gives all back. */
test('random formatting never loses text or leaves a stray tag', () => {
  const start = '# Title\n\nplain **bold** and `code` words [a link](x.md) here\n\n- item one\n- item *two*\n\n| a | b |\n| - | - |\n| c c | d |\n\n> quoted words';
  const words = (text) => text.replace(/<\/?(u|span)[^>]*>/g, '').replace(/\*\*|\*|~~|`/g, '');
  let x = 7;
  const pick = (n) => {
    x = (x * 1103515245 + 12345) % 2147483648;
    return Math.floor((x / 2147483648) * n);
  };
  let changes = 0;
  for (let seed = 0; seed < 60; seed++) {
    let state = make(start);
    for (let i = 0; i < 12; i++) {
      const a = pick(state.doc.length);
      const b = Math.min(state.doc.length, a + 1 + pick(40));
      state = state.update({ selection: EditorSelection.single(a, b) }).state;
      const kind = pick(5);
      const spec = kind === 0 ? toggleUnderline(state) : kind === 1 ? toggleMark(state, 'strike')
        : setColor(state, kind === 2 ? 'c' : kind === 3 ? 'bg' : null, pick(3) ? COLORS[pick(9)] : null);
      if (!spec) continue;
      state = state.update(spec).state;
      changes++;
      const text = state.doc.toString();
      const where = `seed ${seed} step ${i}:\n${text}`;
      assert.equal(words(text), words(start), where);
      for (const line of text.split('\n')) {
        const tags = line.match(/<\/?(u|span)\b[^>]*>/g)?.length ?? 0;
        assert.equal(tagPairs(line).length * 2, tags, where);
        assert.ok(!/<(u|span)[^>]*><\/(u|span)>/.test(line), where);
      }
    }
    for (let back; (back = undone(state));) state = back;
    assert.equal(state.doc.toString(), start);
  }
  assert.ok(changes > 300, `${changes}`);
});

test('Tab nests a list item as far as Markdown reads it, with what is in it', () => {
  const tab = (s) => pageTab(s, 1);
  const out = (s) => pageTab(s, -1);
  assert.equal(after('- a\n- b‸', tab), '- a\n  - b‸');
  assert.equal(after('1. a\n2. b‸\n3. c', tab), '1. a\n   1. b‸\n2. c');
  assert.equal(after('1. a\n   1. b\n2. c‸', tab), '1. a\n   1. b\n   2. c‸');
  assert.equal(after('10. a\n11. b‸', tab), '10. a\n    1. b‸');
  assert.equal(after('- a\n- b‸\n  - c\n- d', tab), '- a\n  - b‸\n    - c\n- d');
  assert.equal(after('- a\n  - b‸\n    - c', out), '- a\n- b‸\n  - c');
  assert.equal(after('1. a\n   1. b‸\n2. c', out), '1. a\n2. b‸\n3. c');
  // The first item of a list has nothing to go under.
  assert.equal(pageTab(make('- a‸'), 1).changes, undefined);
});
