/**
 * The "/" menu of a page, grouped as in Notion, with the "@" menu (pages and dates) and the
 * ":smile" completion. The menus of normal notes are in slash-menu.js.
 */

import { EditorSelection } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { closeCompletion, startCompletion } from '@codemirror/autocomplete';
import { blockInfo, frontMatter, titleLineNumber } from './page-mode.js';
import { blockOfLine, isVerbatim } from './blocks.js';
import { TURN_KINDS, deleteBlocks, dispatchBlock, duplicateBlocks, insertBlocks, moveStep, turnInto } from './block-commands.js';
import { setBlockColor } from './format-commands.js';
import { BREADCRUMB, COLORS, TOC, codeRanges } from './formats.js';
import { daysFromNow, insertDate, insertEmoji, openDatePicker, openEmojiPicker, stored, store } from './pickers.js';
import { findEmoji } from './emoji.js';
import { columnsSource, tabsSource } from './containers.js';
import { fragmentFacet } from './fragment.js';
import { appOf } from './app.js';
import { openSyncPicker } from './synced.js';
import { editButton } from './buttons.js';
import { askBookmark } from './bookmarks.js';

const LIST_TYPES = new Set(['bullet', 'ordered', 'task']);
const RECENT = 'nd.slash.recent';
export const LAST_COLOR = 'nd.color.last';

/** Text of a template to where the cursor or the selection goes: `‸`, or `«` and `»`. */
function marked(text) {
  const at = text.indexOf('\u2038');
  if (at >= 0) return { text: text.slice(0, at) + text.slice(at + 1), anchor: at, head: at };
  const a = text.indexOf('«');
  if (a >= 0) {
    const b = text.indexOf('»') - 1;
    return { text: text.replace('«', '').replace('»', ''), anchor: a, head: b };
  }
  return { text, anchor: text.length, head: text.length };
}

/** Where "/query" begins with the spaces before it, which go with it at the end of a line. */
function queryStart(state, from, to) {
  const line = state.doc.lineAt(from);
  const floor = line.from + blockInfo(line.text.slice(0, from - line.from)).contentFrom;
  let start = from;
  if (to === line.to) while (start > floor && /[ \t]/.test(state.doc.sliceString(start - 1, start))) start--;
  return start;
}

const done = (changes, selection) => ({
  changes,
  selection,
  userEvent: 'input.complete',
  annotations: isolateHistory.of('full'),
  scrollIntoView: true,
});

/**
 * Put the block `template` where "/query" (`from`..`to`) was typed: in its place when the line
 * has nothing else, else as a block of its own after this one. Lists, quotes and indentation are
 * kept.
 */
export function slashBlock(state, from, to, template) {
  const { doc } = state;
  const line = doc.lineAt(from);
  const kept = line.text.slice(0, from - line.from) + line.text.slice(to - line.from);
  const info = blockInfo(kept);
  const inList = LIST_TYPES.has(info.type);
  const { quote } = info;
  const indent = inList ? info.indent : /^[ \t]*/.exec(kept.slice(quote.length))[0];
  const listed = /^(- |1\. )/.test(template);
  const blank = quote.trimEnd();
  const lines = (text) => text.split('\n').map((l) => (l ? quote + indent + l : (quote + indent).trimEnd())).join('\n');
  /** Whether the line beside the new block needs a blank one in between. */
  const apart = (n, above) => {
    if (n < 1 || n > doc.lines || (frontMatter(state)?.last ?? 0) >= n) return false;
    const { text } = doc.line(n);
    if (quote && !/^\s*>/.test(text)) return false;
    const other = blockInfo(quote ? text.replace(/^\s*(>[ \t]?)+/, '') : text);
    if (!(quote ? text.replace(/^\s*(>[ \t]?)+/, '') : text).trim()) return false;
    if (above && other.type === 'heading') return false;
    return !(listed && LIST_TYPES.has(other.type));
  };
  const isTitle = line.number === titleLineNumber(state);

  if (!isTitle && !kept.slice(info.contentFrom).trim()) {
    let body = template;
    // An item of a numbered list keeps its number.
    if (info.type === 'ordered' && body.startsWith('1. ')) body = `${info.number}${info.delimiter} ${body.slice(3)}`;
    const head = apart(line.number - 1, true) ? `${blank}\n` : '';
    const tail = apart(line.number + 1, false) ? `\n${blank}` : '';
    const out = marked(head + lines(body) + tail);
    if (!template) out.anchor = out.head = head.length + quote.length + indent.length;
    return done(
      { from: line.from, to: line.to, insert: out.text },
      EditorSelection.range(line.from + out.anchor, line.from + out.head),
    );
  }

  const removal = { from: queryStart(state, from, to), to };
  let last = line.number;
  if (!quote) {
    const without = state.update({ changes: removal }).state;
    last = Math.max(last, blockOfLine(without, line.number)?.last ?? last);
  }
  const sibling = listed && inList;
  let body = template || '\u2038';
  if (info.type === 'ordered' && body.startsWith('1. ')) body = `${info.number + 1}${info.delimiter} ${body.slice(3)}`;
  const tail = apart(last + 1, false) ? `\n${blank}` : '';
  const out = marked(`${sibling ? '\n' : `\n${blank}\n`}${lines(body)}${tail}`);
  const at = doc.line(last).to;
  const set = state.changes([removal, { from: at, insert: out.text }]);
  const base = set.mapPos(at, -1);
  return done(set, EditorSelection.range(base + out.anchor, base + out.head));
}

/** Take "/query" away, then do `command(state, line)`: together one step. */
export function slashThen(state, from, to, command) {
  const removal = state.update({ changes: { from: queryStart(state, from, to), to }, selection: { anchor: queryStart(state, from, to) } });
  const spec = command(removal.state, removal.state.doc.lineAt(queryStart(state, from, to)).number);
  if (!spec?.changes) return done(removal.changes, removal.state.selection);
  return done(removal.changes.compose(removal.state.changes(spec.changes)), spec.selection);
}

const onBlock = (command) => (state, n) => {
  const block = blockOfLine(state, n);
  return block && command(state, block);
};

export const slashTurn = (state, from, to, kind) => slashThen(state, from, to, onBlock((s, b) => turnInto(s, b.first, b.last, kind)));
export const slashColor = (state, from, to, kind, value) => slashThen(state, from, to, (s, n) => setBlockColor(s, n, kind, value));
export const slashAction = (state, from, to, action) => slashThen(state, from, to, onBlock((s, b) => ({
  duplicate: () => duplicateBlocks(s, b.first, b.last),
  delete: () => deleteBlocks(s, b.first, b.last),
  up: () => moveStep(s, b.first, b.last, -1),
  down: () => moveStep(s, b.first, b.last, 1),
})[action]()));

/** Replace "/query" with `text`; `‸` or `«»` say where the cursor goes. */
function inline(view, from, to, text) {
  const out = marked(text);
  view.dispatch(done({ from, to, insert: out.text }, EditorSelection.range(from + out.anchor, from + out.head)));
}

const block = (template) => (view, from, to) => {
  dispatchBlock(view, slashBlock(view.state, from, to, template));
  // A link or an embed still to be named: offer the names.
  if (template.includes('[[\u2038')) setTimeout(() => startCompletion(view), 0);
};

const link = (view, from, to) => {
  inline(view, from, to, '[[\u2038]]');
  setTimeout(() => startCompletion(view), 0);
};

/** Something the app does: it saves a file or makes a page, then fills in the link. */
const app = (name) => (view, from, to, ctx) => {
  inline(view, from, to, '');
  ctx.command(name);
};

const MERMAID = [
  ['flowchart', 'Flowchart', 'flowchart LR\n  A[«Start»] --> B{Choice}\n  B -->|Yes| C[Done]\n  B -->|No| A'],
  ['sequence', 'Sequence', 'sequenceDiagram\n  «Alice»->>Bob: Hello\n  Bob-->>Alice: Hi'],
  ['gantt', 'Gantt', 'gantt\n  title «Plan»\n  dateFormat YYYY-MM-DD\n  axisFormat %d %b\n  section Work\n  Task one :a1, 2027-01-01, 7d\n  Task two :after a1, 5d'],
  ['class', 'Class', 'classDiagram\n  «Animal» <|-- Dog\n  Animal : +String name'],
  ['state', 'State', 'stateDiagram-v2\n  [*] --> «Idle»\n  Idle --> Running\n  Running --> [*]'],
  ['mindmap', 'Mindmap', 'mindmap\n  root((«Topic»))\n    Idea A\n    Idea B'],
];

/** `source` as a block at `pos`: in place of an empty line, else after the block there. */
function putBlock(view, pos, source) {
  const { state } = view;
  if (state.readOnly) return null;
  const line = state.doc.lineAt(Math.min(pos, state.doc.length));
  let spec;
  if (!line.text.trim()) {
    const above = line.number > 1 && state.doc.line(line.number - 1).text.trim() ? '\n' : '';
    const below = line.number < state.doc.lines && state.doc.line(line.number + 1).text.trim() ? '\n' : '';
    spec = done({ from: line.from, to: line.to, insert: above + source + below }, EditorSelection.cursor(line.from + above.length + source.length));
  } else {
    const block = blockOfLine(state, line.number);
    spec = block && insertBlocks(state, block.last, source);
  }
  if (!spec) return null;
  dispatchBlock(view, spec);
  const at = view.state.doc.toString().indexOf(source, Math.max(0, line.from - 2));
  return at < 0 ? null : { from: at, to: at + source.length };
}

const newButton = (view, from, to) => {
  inline(view, from, to, '');
  editButton(view, null, (source) => putBlock(view, from, source));
};

const newBookmark = (view, from, to) => {
  inline(view, from, to, '');
  askBookmark(view, (link) => putBlock(view, from, link));
};

const synced = (view, from, to) => {
  inline(view, from, to, '');
  openSyncPicker(view, from);
};

const title = (name) => name[0].toUpperCase() + name.slice(1);
const item = (group, id, label, icon, desc, words, run, needsFiles = false) => ({ group, id, label, icon, desc, words, run, needsFiles });

const ITEMS = [
  item('Basic', 'text', 'Text', 'T', 'Plain text', 'paragraph plain', block('')),
  item('Basic', 'page', 'Page', '\u{1f4c4}', 'A page inside this one', 'subpage new', app('page'), true),
  item('Basic', 'todo', 'To-do list', '\u2611', 'Tick things off', 'checkbox task checklist', block('- [ ] \u2038')),
  item('Basic', 'h1', 'Heading 1', 'H1', 'Large heading', 'title #', block('# \u2038')),
  item('Basic', 'h2', 'Heading 2', 'H2', 'Medium heading', 'subtitle ##', block('## \u2038')),
  item('Basic', 'h3', 'Heading 3', 'H3', 'Small heading', '###', block('### \u2038')),
  item('Basic', 'h4', 'Heading 4', 'H4', 'Smallest heading', '####', block('#### \u2038')),
  item('Basic', 'table', 'Table', '\u25a6', 'Rows and columns', 'grid', block('| \u2038 |  |  |\n| --- | --- | --- |\n|  |  |  |\n|  |  |  |')),
  item('Basic', 'bullet', 'Bulleted list', '\u2022', 'A simple list', 'unordered ul', block('- \u2038')),
  item('Basic', 'number', 'Numbered list', '1.', 'A list with numbers', 'ordered ol', block('1. \u2038')),
  item('Basic', 'toggle', 'Toggle list', '\u25b8', 'Text that folds away', 'details collapse fold', block('<details>\n<summary>\u2038</summary>\n\n</details>')),
  ...[1, 2, 3].map((level) => item('Basic', `toggle-h${level}`, `Toggle heading ${level}`, `\u25b8H${level}`, 'A heading that folds away', 'collapse fold details',
    block(`<details><summary><h${level}>\u2038</h${level}></summary>\n\n</details>`))),
  item('Basic', 'quote', 'Quote', '\u275d', 'Words of someone', 'blockquote citation', block('> \u2038')),
  item('Basic', 'divider', 'Divider', '\u2014', 'A line between blocks', 'hr rule separator ---', block('---\n\n\u2038')),
  item('Basic', 'link', 'Link to page', '\u2197', 'Link to another note', 'wikilink', link),
  item('Basic', 'callout', 'Callout', '\u{1f4a1}', 'Text that stands out', 'note tip warning important caution', block('> [!NOTE]\n> \u2038')),

  item('Media', 'image', 'Image', '\u{1f5bc}', 'Add a picture', 'photo picture img upload', app('image'), true),
  item('Media', 'video', 'Video', '\u{1f3ac}', 'Add a video', 'movie mp4 upload', app('video'), true),
  item('Media', 'audio', 'Audio', '\u{1f3b5}', 'Add sound', 'music mp3 recording upload', app('audio'), true),
  item('Media', 'file', 'File', '\u{1f4ce}', 'Attach a file', 'attachment upload', app('file'), true),
  { ...item('Media', 'bookmark', 'Web bookmark', '\u{1f516}', 'A card for a web address', 'link url website', newBookmark), needs: 'onFetchBookmark' },
  item('Media', 'code', 'Code', '</>', 'A block of code', 'snippet fence pre', block('```\n\u2038\n```')),

  // Offered at the left margin of the page only: they don't go inside one another.
  ...[2, 3, 4, 5].map((count) => ({
    ...item('Advanced', `columns-${count}`, `${count} columns`, '\u25eb', 'Blocks side by side', 'columns layout side',
      block(columnsSource(['\u2038', ...Array(count - 1).fill('')]))),
    outermost: true,
  })),
  {
    ...item('Advanced', 'tabs', 'Tabs', '\u2397', 'Pages of blocks, one shown at a time', 'tab tabbed',
      block(tabsSource([{ name: 'Tab 1', text: '\u2038' }, { name: 'Tab 2' }]))),
    outermost: true,
  },
  { ...item('Advanced', 'synced', 'Synced block', '\u29c9', 'A copy of a block of a note', 'sync transclude copy', synced), needs: 'onSynced' },
  item('Advanced', 'button', 'Button', '\u23fa', 'Inserts its content on a click', 'template action', newButton),
  item('Advanced', 'toc', 'Table of contents', '\u2630', 'Links to the headings', 'toc outline contents', block(`${TOC}\n\n\u2038`)),
  item('Advanced', 'breadcrumb', 'Breadcrumb', '\u2023', 'Where this page is', 'path folder location', block(`${BREADCRUMB}\n\n\u2038`)),
  item('Advanced', 'equation', 'Equation block', '\u2211', 'A formula on its own line', 'math latex katex', block('$$\n\u2038\n$$')),
  item('Advanced', 'inline-equation', 'Inline equation', '\u221a', 'A formula in the text', 'math latex katex', (v, f, t) => inline(v, f, t, '$«x»$')),
  ...MERMAID.map(([id, name, body]) => item('Advanced', `mermaid-${id}`, `Mermaid ${name.toLowerCase()}`, '\u25c7', `${name} diagram`, 'diagram chart', block(`\`\`\`mermaid\n${body}\n\`\`\``))),
  item('Advanced', 'html-live', 'HTML live block', '<>', 'A small widget in a sandbox', 'embed widget sandbox', block('```html-live\n<div>\n  «Hello»\n</div>\n```')),
  item('Advanced', 'embed', 'Embed note', '\u29c9', 'Show a note, PDF or sheet here', 'transclude embed', block('![[\u2038]]')),

  item('Inline', 'date', 'Date', '\u{1f4c5}', 'Pick a date', 'today tomorrow calendar due', (view, from, to) => {
    inline(view, from, to, '');
    openDatePicker(view, from);
  }),
  item('Inline', 'emoji', 'Emoji', '\u{1f642}', 'Pick an emoji', 'icon smiley', (view, from, to) => {
    inline(view, from, to, '');
    openEmojiPicker(view, from);
  }),
  item('Inline', 'mention', 'Mention a page', '@', 'Link a page in the text', 'link wikilink', link),

  ...TURN_KINDS.map(([kind, name]) => item('Turn into', `turn-${kind}`, `Turn into ${name.toLowerCase()}`, '\u21bb', 'Change this block', `turn ${name}`,
    (view, from, to) => dispatchBlock(view, slashTurn(view.state, from, to, kind)))),

  item('Colours', 'color-default', 'Default colour', 'A', 'Take the colour off', 'color none remove', (view, from, to) => dispatchBlock(view, slashColor(view.state, from, to, null, null))),
  ...[['c', 'text', 'A'], ['bg', 'background', '\u25a0']].flatMap(([kind, what, icon]) => COLORS.map((color) => item(
    'Colours', `${kind}-${color}`, `${title(color)} ${what}`, icon, `${title(what)} colour`, `color colour ${color}`,
    (view, from, to) => {
      store(LAST_COLOR, [kind, color]);
      dispatchBlock(view, slashColor(view.state, from, to, kind, color));
    },
  ))),

  ...[['duplicate', 'Duplicate', '\u2750'], ['delete', 'Delete', '\u{1f5d1}'], ['up', 'Move up', '\u2191'], ['down', 'Move down', '\u2193']].map(
    ([action, name, icon]) => item('Actions', action, name, icon, 'This block', 'block remove', (view, from, to) => dispatchBlock(view, slashAction(view.state, from, to, action))),
  ),
];
const GROUPS = ['Recently used', 'Basic', 'Media', 'Advanced', 'Inline', 'Turn into', 'Colours', 'Actions'];
const section = (name) => ({ name, rank: GROUPS.indexOf(name) });

const matches = (entry, q) => entry.label.toLowerCase().includes(q)
  || entry.words.toLowerCase().split(' ').some((w) => w.startsWith(q))
  || entry.id.startsWith(q);

/**
 * The menu entries for the query. `where`: `{hasText, title, table}` of the line; `files`:
 * whether files can be added.
 */
export function slashEntries(query, where, files, recent = []) {
  const q = query.toLowerCase();
  const allowed = ITEMS.filter((entry) => {
    if (entry.needsFiles && !files) return false;
    if (entry.needs && !where.app?.[entry.needs]) return false;
    if (entry.outermost && !where.outermost) return false;
    if (where.table) return entry.group === 'Inline';
    if (entry.group === 'Turn into' || entry.group === 'Actions') return where.hasText && !where.title;
    if (entry.group === 'Colours') return !where.title;
    return true;
  });
  const found = allowed.filter((entry) => !q || matches(entry, q));
  if (q) return found.map((entry) => ({ entry, group: entry.group }));
  return [
    ...recent.map((id) => allowed.find((e) => e.id === id)).filter(Boolean).slice(0, 5).map((entry) => ({ entry, group: 'Recently used' })),
    ...found.map((entry) => ({ entry, group: entry.group })),
  ];
}

/** Whether "/", "@" or ":" at `pos` is ordinary text there: in code or in the front matter. */
function inCode(state, pos) {
  const line = state.doc.lineAt(pos);
  if ((frontMatter(state)?.last ?? 0) >= line.number) return true;
  if (codeRanges(line.text).some(([a, b]) => pos - line.from > a && pos - line.from < b)) return true;
  if ((line.text.slice(0, pos - line.from).match(/`/g)?.length ?? 0) % 2) return true;
  return isVerbatim(state, line.number);
}

/** `context`: `() => ({files, command(name), queryLinks})`. */
export function createPageSlashSource(context) {
  return (completion) => {
    const match = completion.matchBefore(/(?:^|\s)\/(?:[^\s/][^/\n]{0,30})?$/);
    if (!match) return null;
    const from = match.from + match.text.lastIndexOf('/');
    const { state } = completion;
    if (inCode(state, from)) return null;
    const query = state.sliceDoc(from + 1, completion.pos);
    const line = state.doc.lineAt(from);
    const rest = line.text.slice(0, from - line.from) + line.text.slice(completion.pos - line.from);
    const where = {
      hasText: Boolean(rest.slice(blockInfo(rest).contentFrom).trim()),
      title: line.number === titleLineNumber(state),
      table: /^\s*\|/.test(line.text),
      app: appOf(state),
      outermost: !state.facet(fragmentFacet) && !/^[\s>]|^(?:[-*+]|\d+[.)])\s/.test(rest),
    };
    const ctx = context();
    const options = slashEntries(query, where, ctx.files, stored(RECENT, [])).map(({ entry, group }) => ({
      label: entry.label,
      detail: entry.desc,
      ndIcon: entry.icon,
      section: section(group),
      apply: (view, _completion, at, to) => {
        store(RECENT, [entry.id, ...stored(RECENT, []).filter((id) => id !== entry.id)].slice(0, 5));
        entry.run(view, at, to, ctx);
      },
    }));
    if (!options.length) {
      if (/\s/.test(query)) return null;
      options.push({ label: 'No results', apply: (view) => closeCompletion(view) });
    }
    return { from, options, filter: false };
  };
}

/** "@": dates and pages. */
export function createMentionSource(context) {
  return async (completion) => {
    const match = completion.matchBefore(/(?:^|\s)@(?:[^\s@][^@\n]{0,30})?$/);
    if (!match) return null;
    const from = match.from + match.text.lastIndexOf('@');
    if (inCode(completion.state, from)) return null;
    const query = completion.state.sliceDoc(from + 1, completion.pos).toLowerCase();
    const options = [['Today', 0], ['Tomorrow', 1], ['Pick a date', null]]
      .filter(([name]) => name.toLowerCase().includes(query))
      .map(([name, days]) => ({
        label: name,
        ndIcon: '\u{1f4c5}',
        section: { name: 'Date', rank: 0 },
        apply: (view, _completion, at, to) => {
          view.dispatch(done({ from: at, to, insert: '' }, EditorSelection.cursor(at)));
          if (days === null) openDatePicker(view, at);
          else insertDate(view, at, daysFromNow(days));
        },
      }));
    let pages = [];
    try {
      pages = (await context().queryLinks?.(query)) ?? [];
    } catch (_err) { /* dates only */ }
    for (const page of pages.slice(0, 12)) {
      const name = page.title?.trim() || page.name || page.path;
      options.push({
        label: name,
        detail: page.path,
        ndIcon: '\u{1f4c4}',
        section: { name: 'Pages', rank: 1 },
        apply: (view, _completion, at, to) => inline(view, at, to, `[[${page.path}]]`),
      });
    }
    return options.length ? { from, options, filter: false } : null;
  };
}

/** ":smile" becomes the emoji. */
export function emojiSource(completion) {
  const match = completion.matchBefore(/(?:^|\s):[a-z0-9_]{2,30}$/);
  if (!match) return null;
  const from = match.from + match.text.lastIndexOf(':');
  if (inCode(completion.state, from)) return null;
  const options = findEmoji(completion.state.sliceDoc(from + 1, completion.pos), 8).map((e) => ({
    label: `:${e.name}:`,
    ndIcon: e.char,
    apply: (view, _completion, at, to) => insertEmoji(view, at, to, e.char),
  }));
  return options.length ? { from, options, filter: false } : null;
}

/** How the menus of a page are drawn. */
export const pageCompletionConfig = {
  icons: false,
  maxRenderedOptions: 300,
  tooltipClass: () => 'nd-page-menu',
  addToOptions: [{
    position: 20,
    render: (completion) => {
      if (!completion.ndIcon) return null;
      const icon = document.createElement('span');
      icon.className = 'nd-menu-icon';
      icon.setAttribute('aria-hidden', 'true');
      icon.textContent = completion.ndIcon;
      return icon;
    },
  }],
};
