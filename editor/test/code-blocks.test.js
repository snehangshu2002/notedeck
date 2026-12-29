import test from 'node:test';
import assert from 'node:assert/strict';
import { EditorState, EditorSelection } from '@codemirror/state';
import { history, undo } from '@codemirror/commands';
import {
  CODE_LANGUAGES,
  filterCodeLanguages,
  languageLabel,
  resolveCodeLanguage,
} from '../src/code-langs.js';
import {
  codeBlockBody,
  codeBlockPrefsField,
  deleteBlockSpec,
  duplicateBlockSpec,
  findFencedCodeBlocks,
  getBlockPref,
  isWidgetFenceLang,
  parseFenceOpen,
  replaceFenceLang,
  setCodeBlockPrefEffect,
  setLanguageSpec,
} from '../src/code-blocks.js';

function makeState(doc, selection = 0) {
  return EditorState.create({
    doc,
    selection: typeof selection === 'number' ? EditorSelection.single(selection) : selection,
    extensions: [history(), codeBlockPrefsField],
  });
}

test('resolveCodeLanguage covers required languages and aliases, null for plain/unknown', () => {
  const mustHighlight = [
    'javascript', 'js', 'mjs', 'cjs', 'jsx',
    'typescript', 'ts', 'tsx',
    'python', 'py',
    'rust', 'rs',
    'json', 'jsonc',
    'yaml', 'yml',
    'toml',
    'bash', 'sh', 'zsh', 'shell',
    'powershell', 'ps1', 'pwsh',
    'sql',
    'html', 'xml', 'svg',
    'css', 'scss',
    'go', 'golang',
    'c', 'cpp', 'c++', 'h', 'hpp',
    'java',
    'csharp', 'cs', 'c#',
    'ruby', 'rb',
    'php',
    'swift',
    'kotlin',
    'r',
    'lua',
    'markdown', 'md',
    'diff', 'patch',
    'dockerfile', 'docker',
    'ini', 'conf',
    'graphql',
    'python title="demo.py"',
    'js {1,3}',
  ];
  for (const name of mustHighlight) {
    assert.ok(resolveCodeLanguage(name), `expected parser for ${name}`);
  }
  for (const plain of ['', '  ', 'plaintext', 'plain', 'text', 'txt', 'unknownlang123', 'mermaid']) {
    assert.equal(resolveCodeLanguage(plain), null, `expected null for ${JSON.stringify(plain)}`);
  }
});

test('languageLabel and filterCodeLanguages handle aliases and unset', () => {
  assert.equal(languageLabel(''), 'Plain text');
  assert.equal(languageLabel('py'), 'Python');
  assert.equal(languageLabel('rs title="lib.rs"'), 'Rust');
  assert.equal(languageLabel('c#'), 'C#');
  assert.equal(languageLabel('customlang'), 'customlang');
  assert.ok(CODE_LANGUAGES.length >= 25);
  assert.ok(filterCodeLanguages('py').some((e) => e.id === 'python'));
  assert.ok(filterCodeLanguages('ps1').some((e) => e.id === 'powershell'));
  assert.ok(filterCodeLanguages('golang').some((e) => e.id === 'go'));
});

test('parseFenceOpen and replaceFenceLang preserve markers, indent, and info args', () => {
  assert.equal(parseFenceOpen('```js title="a.js"').lang, 'js');
  assert.equal(parseFenceOpen('```js title="a.js"').rest, ' title="a.js"');
  assert.equal(parseFenceOpen('~~~python {1-2}').marker, '~~~');
  assert.equal(parseFenceOpen('```inline```'), null);

  assert.equal(replaceFenceLang('```js', 'typescript'), '```typescript');
  assert.equal(replaceFenceLang('  ```js title="a.js"', 'ts'), '  ```ts title="a.js"');
  assert.equal(replaceFenceLang('~~~python {1,2}', 'rust'), '~~~rust {1,2}');
  assert.equal(replaceFenceLang('```python', ''), '```');
  assert.equal(replaceFenceLang('```python title="x"', ''), '``` title="x"');
  assert.equal(replaceFenceLang('```', 'go'), '```go');
});

test('findFencedCodeBlocks handles backticks, tildes, front matter, widgets, and unclosed blocks', () => {
  const doc = [
    '---',
    'editor: page',
    'icon: 📝',
    '---',
    'Hello',
    '```python',
    'print(1)',
    'print(2)',
    '```',
    '~~~bash',
    'echo hi',
    '~~~',
    '````markdown',
    '```js',
    'const x = 1;',
    '```',
    '````',
    '```mermaid',
    'graph TD; A-->B',
    '```',
    '```html-live',
    '<b>hi</b>',
    '```',
    '```',
    '```',
    '```unclosed',
    'nope',
  ].join('\n');

  const state = makeState(doc);
  const blocks = findFencedCodeBlocks(state.doc);
  assert.equal(blocks.length, 6);
  assert.equal(blocks[0].lang, 'python');
  assert.equal(codeBlockBody(state.doc, blocks[0]), 'print(1)\nprint(2)');
  assert.equal(blocks[1].lang, 'bash');
  assert.equal(blocks[1].marker, '~~~');
  assert.equal(codeBlockBody(state.doc, blocks[1]), 'echo hi');
  assert.equal(blocks[2].lang, 'markdown');
  assert.equal(codeBlockBody(state.doc, blocks[2]), '```js\nconst x = 1;\n```');
  assert.equal(isWidgetFenceLang(blocks[3].lang), true);
  assert.equal(isWidgetFenceLang(blocks[4].lang), true);
  assert.equal(codeBlockBody(state.doc, blocks[5]), '');
});

test('setLanguageSpec, duplicateBlockSpec, deleteBlockSpec are single undoable edits', () => {
  const orig = 'Intro\n\n```js\nconst a = 1;\n```\n\nOutro';
  const cursorInside = orig.indexOf('const a') + 3;
  let state = makeState(orig, cursorInside);
  const [block] = findFencedCodeBlocks(state.doc);

  // Set language
  const langSpec = setLanguageSpec(state, block, 'typescript');
  assert.equal(langSpec.scrollIntoView, false);
  state = state.update(langSpec).state;
  assert.equal(state.doc.toString(), 'Intro\n\n```typescript\nconst a = 1;\n```\n\nOutro');
  assert.equal(state.doc.sliceString(state.selection.main.from, state.selection.main.from + 5), 'st a ');

  let undone = null;
  undo({ state, dispatch: (tr) => { undone = tr.state; } });
  assert.equal(undone.doc.toString(), orig);

  // Duplicate
  const [b2] = findFencedCodeBlocks(makeState(orig).doc);
  let sDup = makeState(orig);
  sDup = sDup.update(duplicateBlockSpec(sDup, b2)).state;
  assert.equal(findFencedCodeBlocks(sDup.doc).length, 2);
  undo({ state: sDup, dispatch: (tr) => { undone = tr.state; } });
  assert.equal(undone.doc.toString(), orig);

  // Delete
  let sDel = makeState(orig);
  sDel = sDel.update(deleteBlockSpec(sDel, b2)).state;
  assert.equal(sDel.doc.toString(), 'Intro\n\nOutro');
  undo({ state: sDel, dispatch: (tr) => { undone = tr.state; } });
  assert.equal(undone.doc.toString(), orig);
});

test('codeBlockPrefsField remaps wrap/lineNumbers positions across edits above the block', () => {
  const orig = 'Line 1\n\n```js\nlet x = 1;\n```';
  let state = makeState(orig);
  const [block] = findFencedCodeBlocks(state.doc);

  state = state.update({
    effects: setCodeBlockPrefEffect.of({ from: block.from, patch: { wrap: true, lineNumbers: true } }),
  }).state;
  assert.deepEqual(getBlockPref(state, block.from), { wrap: true, lineNumbers: true });

  state = state.update({ changes: { from: 0, to: 0, insert: 'Added header\n\n' } }).state;
  const [moved] = findFencedCodeBlocks(state.doc);
  assert.notEqual(moved.from, block.from);
  assert.deepEqual(getBlockPref(state, moved.from), { wrap: true, lineNumbers: true });
});
