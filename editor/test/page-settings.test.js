// Per-page Notion settings (`font`, `small_text`, `full_width`, `locked`) unit tests.
import test from 'node:test';
import assert from 'node:assert/strict';

import { EditorState } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import { history, redo, undo } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';

import {
  PAGE_SETTINGS_CLASSES,
  pageSettingsClasses,
  pageSettingsPatch,
  readPageSettings,
  samePageSettings,
  updateFrontMatter,
} from '../src/page-header.js';
import { fragmentFacet } from '../src/fragment.js';
import { pageExtension, pageInput, pageBackspace, pageSettingsField } from '../src/page-mode.js';

function make(doc, extra = []) {
  return EditorState.create({
    doc,
    extensions: [history(), markdown({ extensions: [GFM] }), pageExtension(), extra],
  });
}

test('readPageSettings returns defaults when absent or invalid', () => {
  const plain = make('# Hello\n\nWorld\n');
  assert.deepEqual(readPageSettings(plain), {
    font: 'sans',
    smallText: false,
    fullWidth: false,
    locked: false,
  });
  assert.deepEqual(pageSettingsClasses(readPageSettings(plain)), []);

  const invalid = make('---\neditor: page\nfont: comic\nsmall_text: yes\nfull_width: 1\nlocked: maybe\n---\n# Hi\n');
  assert.deepEqual(readPageSettings(invalid), {
    font: 'sans',
    smallText: false,
    fullWidth: false,
    locked: false,
  });
  assert.equal(invalid.readOnly, false);
  assert.equal(invalid.facet(EditorView.editable), true);
});

test('readPageSettings parses valid values including quotes, CRLF, BOM, and inline comments', () => {
  const state = make('\uFEFF---\r\neditor: page\r\nfont: "SERIF" # choice\r\nsmall_text: \'true\'\r\nfull_width: true\r\nlocked: TRUE\r\n...\r\n# Title\r\n');
  const s = readPageSettings(state);
  assert.deepEqual(s, {
    font: 'serif',
    smallText: true,
    fullWidth: true,
    locked: true,
  });
  assert.deepEqual(pageSettingsClasses(s), [
    'nd-font-serif',
    'nd-small-text',
    'nd-full-width',
    'nd-locked',
  ]);
  assert.equal(state.readOnly, true);
  assert.equal(state.facet(EditorView.editable), false);
});

test('pageSettingsPatch omits defaults and preserves unrelated front matter and body', () => {
  const start = '---\neditor: page\nicon: "🚀"\ncover: gradient:ocean\ncover_pos: 40\ntags:\n  - work\n---\n\n# My Page\n\nBody text.\n';
  let state = make(start);

  // Set all non-default settings in one undoable transaction.
  const spec = updateFrontMatter(state, pageSettingsPatch({
    font: 'mono',
    smallText: true,
    fullWidth: true,
    locked: true,
  }));
  state = state.update(spec).state;

  const doc = state.doc.toString();
  assert.match(doc, /^font: mono$/m);
  assert.match(doc, /^small_text: true$/m);
  assert.match(doc, /^full_width: true$/m);
  assert.match(doc, /^locked: true$/m);
  assert.match(doc, /^editor: page$/m);
  assert.match(doc, /^icon: "🚀"$/m);
  assert.match(doc, /^cover: gradient:ocean$/m);
  assert.match(doc, /^cover_pos: 40$/m);
  assert.match(doc, /  - work/);
  assert.ok(doc.endsWith('\n\n# My Page\n\nBody text.\n'));
  assert.equal(state.field(pageSettingsField).locked, true);
  assert.deepEqual(pageSettingsClasses(state.field(pageSettingsField)), [
    'nd-font-mono',
    'nd-small-text',
    'nd-full-width',
    'nd-locked',
  ]);

  // Resetting to defaults omits every settings key cleanly.
  const reset = updateFrontMatter(state, pageSettingsPatch({
    font: 'sans',
    smallText: false,
    fullWidth: false,
    locked: false,
  }));
  state = state.update(reset).state;
  const resetDoc = state.doc.toString();
  assert.equal(resetDoc, start);
  assert.equal(state.readOnly, false);
  assert.equal(state.facet(EditorView.editable), true);
  assert.equal(samePageSettings(readPageSettings(state), {
    font: 'sans',
    smallText: false,
    fullWidth: false,
    locked: false,
  }), true);
});

test('locked front matter blocks user edits via readOnly + editable facets while programmatic unlock works', () => {
  const doc = '---\neditor: page\nlocked: true\n---\n\n# Locked Page\n\nKeep me.\n';
  let state = make(doc);

  assert.equal(state.readOnly, true);
  assert.equal(state.facet(EditorView.editable), false);

  const end = state.doc.length;
  state = state.update({ selection: { anchor: end } }).state;
  assert.equal(pageInput(state, end, end, 'x'), null);
  assert.equal(pageBackspace(state), null);

  // Unlocking via updateFrontMatter succeeds even while locked and immediately unlocks both facets.
  const unlock = updateFrontMatter(state, pageSettingsPatch({ locked: false }));
  assert.ok(unlock);
  state = state.update(unlock).state;

  assert.equal(state.readOnly, false);
  assert.equal(state.facet(EditorView.editable), true);
  assert.equal(state.doc.toString(), '---\neditor: page\n---\n\n# Locked Page\n\nKeep me.\n');
});

test('settings changes are single-step undoable and redoable when unlocked', () => {
  const start = '---\neditor: page\n---\n\n# Page\n';
  let state = make(start);
  state = state.update(updateFrontMatter(state, pageSettingsPatch({ font: 'serif', smallText: true }))).state;
  assert.equal(state.field(pageSettingsField).font, 'serif');
  assert.equal(state.field(pageSettingsField).smallText, true);

  const dispatch = (tr) => { state = tr.state; };
  assert.equal(undo({ state, dispatch }), true);
  assert.equal(state.doc.toString(), start);
  assert.equal(state.field(pageSettingsField).font, 'sans');
  assert.equal(state.field(pageSettingsField).smallText, false);

  assert.equal(redo({ state, dispatch }), true);
  assert.equal(state.field(pageSettingsField).font, 'serif');
  assert.equal(state.field(pageSettingsField).smallText, true);
});

test('PAGE_SETTINGS_CLASSES matches CSS classes emitted for all non-default settings', () => {
  assert.deepEqual(PAGE_SETTINGS_CLASSES, [
    'nd-font-serif',
    'nd-font-mono',
    'nd-small-text',
    'nd-full-width',
    'nd-locked',
  ]);
});

test('unlocked page does not override host EditorState.readOnly or EditorView.editable', () => {
  const state = make('---\neditor: page\n---\n\n# Host RO\n', [
    EditorState.readOnly.of(true),
    EditorView.editable.of(false),
  ]);
  assert.equal(state.readOnly, true);
  assert.equal(state.facet(EditorView.editable), false);
});

test('the room for the page header is a class of the editor itself, not of a fragment', () => {
  const classes = (state) => state.facet(EditorView.editorAttributes).map((a) => a.class || '').join(' ');
  assert.match(classes(make('---\neditor: page\nicon: x\n---\n\n# T\n')), /nd-has-page-header/);
  assert.doesNotMatch(classes(make('# T\n', [fragmentFacet.of(true)])), /nd-has-page-header/);
});
