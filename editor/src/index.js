/**
 * NoteDeckEditor — CodeMirror 6 live-preview editor bundle.
 * Exposes `window.NoteDeckEditor`.
 */

import {
  Annotation,
  Compartment,
  EditorSelection,
  EditorState,
  StateEffect,
  StateField,
} from '@codemirror/state';
import {
  Decoration,
  EditorView,
  drawSelection,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers as cmLineNumbers,
} from '@codemirror/view';
import {
  defaultKeymap,
  history,
  historyKeymap,
  indentWithTab,
  isolateHistory,
  deleteCharBackward,
  insertNewline,
} from '@codemirror/commands';
import {
  HighlightStyle,
  StreamLanguage,
  bracketMatching,
  syntaxHighlighting,
} from '@codemirror/language';
import { markdown } from '@codemirror/lang-markdown';
import { GFM } from '@lezer/markdown';
import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  completionKeymap,
} from '@codemirror/autocomplete';
import {
  highlightSelectionMatches,
  openSearchPanel,
  searchKeymap,
} from '@codemirror/search';
import { setDiagnostics as cmSetDiagnostics } from '@codemirror/lint';
import { tags as t } from '@lezer/highlight';

import { stex } from '@codemirror/legacy-modes/mode/stex';
import { javascript } from '@codemirror/legacy-modes/mode/javascript';
import { python } from '@codemirror/legacy-modes/mode/python';
import { rust } from '@codemirror/legacy-modes/mode/rust';
import { c, cpp, java } from '@codemirror/legacy-modes/mode/clike';
import { go } from '@codemirror/legacy-modes/mode/go';
import { shell } from '@codemirror/legacy-modes/mode/shell';
import { yaml } from '@codemirror/legacy-modes/mode/yaml';
import { toml } from '@codemirror/legacy-modes/mode/toml';
import { sql } from '@codemirror/legacy-modes/mode/sql';
import { css } from '@codemirror/legacy-modes/mode/css';
import { xml } from '@codemirror/legacy-modes/mode/xml';

import {
  createLivePreviewExtension,
  createSelectionBubbleExtension,
  setLivePreviewModeEffect,
} from './live-preview.js';
import { formatKeymap, runFormat } from './format.js';
import { slashCommandSource } from './slash-menu.js';
import {
  createMentionSource, createPageSlashSource, emojiSource, pageCompletionConfig,
} from './page-slash.js';
import { pageFormatKeymap, pageToolbar } from './page-toolbar.js';
import { initialCursor, pageExtension, pictureInsert } from './page-mode.js';
import { blockSelectExtension } from './block-select.js';
import { blockGutterExtension } from './block-gutter.js';
import { pageTableExtension, tableContext } from './table-view.js';
import { openLines, restoreOpen } from './toggles.js';
import { paneEditors, paneExtension, paneLineAt, paneLineTop, paneStats, paneTarget, place, setTab, slotAt } from './panes.js';
import { paneAt } from './containers.js';
import { fragmentFacet } from './fragment.js';
import { appFacet } from './app.js';
import {
  activateComment, commentBlock, commentMoves, commentPage, commentsCell, commentsExtension, commentsPane,
  commentField, draftAnchor, endDraft, requestComment, rereadText, revealComment, setComments,
} from './comments.js';
import { refreshSynced } from './synced.js';
import { blockOfLine } from './blocks.js';
import { offerBookmark, pendingBookmarks, webAddress } from './bookmarks.js';
import { dragHost } from './block-gutter.js';
import { dropPlan } from './drop.js';
import { pageBackspace, pageEnter, pageInput } from './page-mode.js';
import { latexCompletion } from './latex-complete.js';
import { startCollab } from './collab.js';
import {
  createWikilinkClickExtension,
  createWikilinkSource,
} from './wikilinks.js';

export const version = '1.0.0';

const externalChangeAnnotation = Annotation.define();
const setRevealLineEffect = StateEffect.define();

const darkHighlight = HighlightStyle.define([
  { tag: t.heading, fontWeight: '700', color: '#e6edf7' },
  { tag: [t.keyword, t.controlKeyword, t.modifier], color: '#c792ea' },
  { tag: [t.name, t.deleted, t.character, t.macroName], color: '#ffcb6b' },
  { tag: [t.function(t.variableName), t.labelName], color: '#82aaff' },
  { tag: [t.color, t.constant(t.name), t.standard(t.name)], color: '#f78c6c' },
  { tag: [t.definition(t.name), t.separator], color: '#e6e8ef' },
  { tag: [t.typeName, t.className, t.number, t.changed, t.annotation, t.namespace], color: '#f78c6c' },
  { tag: [t.operator, t.operatorKeyword, t.url, t.escape, t.regexp], color: '#89ddff' },
  { tag: [t.meta, t.comment], color: '#7f8c9f', fontStyle: 'italic' },
  { tag: [t.string, t.inserted], color: '#c3e88d' },
  { tag: t.link, color: '#5b9cf6', textDecoration: 'underline' },
  { tag: t.strong, fontWeight: '700' },
  { tag: t.emphasis, fontStyle: 'italic' },
  { tag: t.strikethrough, textDecoration: 'line-through' },
  { tag: t.invalid, color: '#ff5370' },
]);

const lightHighlight = HighlightStyle.define([
  { tag: t.heading, fontWeight: '700', color: '#111827' },
  { tag: [t.keyword, t.controlKeyword, t.modifier], color: '#7c3aed' },
  { tag: [t.name, t.deleted, t.character, t.macroName], color: '#b45309' },
  { tag: [t.function(t.variableName), t.labelName], color: '#2563eb' },
  { tag: [t.color, t.constant(t.name), t.standard(t.name)], color: '#c2410c' },
  { tag: [t.definition(t.name), t.separator], color: '#1e232c' },
  { tag: [t.typeName, t.className, t.number, t.changed, t.annotation, t.namespace], color: '#c2410c' },
  { tag: [t.operator, t.operatorKeyword, t.url, t.escape, t.regexp], color: '#0369a1' },
  { tag: [t.meta, t.comment], color: '#6b7280', fontStyle: 'italic' },
  { tag: [t.string, t.inserted], color: '#15803d' },
  { tag: t.link, color: '#2563eb', textDecoration: 'underline' },
  { tag: t.strong, fontWeight: '700' },
  { tag: t.emphasis, fontStyle: 'italic' },
  { tag: t.strikethrough, textDecoration: 'line-through' },
  { tag: t.invalid, color: '#dc2626' },
]);

const revealLineField = StateField.define({
  create: () => Decoration.none,
  update(value, tr) {
    for (const e of tr.effects) {
      if (e.is(setRevealLineEffect)) {
        if (e.value == null) return Decoration.none;
        const lineNum = Math.max(1, Math.min(tr.state.doc.lines, e.value));
        const line = tr.state.doc.line(lineNum);
        return Decoration.set([
          Decoration.line({ class: 'nd-reveal-line' }).range(line.from),
        ]);
      }
    }
    return value.map(tr.changes);
  },
  provide: (f) => EditorView.decorations.from(f),
});

function resolveLanguageExtension(mode, lang) {
  if (mode === 'live' || mode === 'raw') {
    return markdown({ extensions: [GFM] });
  }
  if (mode === 'latex') {
    return StreamLanguage.define(stex);
  }

  const key = String(lang || '')
    .trim()
    .toLowerCase()
    .replace(/^.*\./, '');

  switch (key) {
    case 'tex':
    case 'latex':
    case 'sty':
    case 'cls':
    case 'bib':
      return StreamLanguage.define(stex);
    case 'js':
    case 'mjs':
    case 'cjs':
    case 'jsx':
    case 'ts':
    case 'tsx':
    case 'json':
    case 'jsonc':
      return StreamLanguage.define(javascript);
    case 'py':
    case 'python':
      return StreamLanguage.define(python);
    case 'rs':
    case 'rust':
      return StreamLanguage.define(rust);
    case 'c':
    case 'h':
      return StreamLanguage.define(c);
    case 'cpp':
    case 'cc':
    case 'cxx':
    case 'hpp':
      return StreamLanguage.define(cpp);
    case 'java':
      return StreamLanguage.define(java);
    case 'go':
      return StreamLanguage.define(go);
    case 'sh':
    case 'bash':
    case 'zsh':
    case 'shell':
      return StreamLanguage.define(shell);
    case 'yml':
    case 'yaml':
      return StreamLanguage.define(yaml);
    case 'toml':
      return StreamLanguage.define(toml);
    case 'sql':
      return StreamLanguage.define(sql);
    case 'css':
    case 'scss':
      return StreamLanguage.define(css);
    case 'html':
    case 'htm':
    case 'xml':
    case 'svg':
      return StreamLanguage.define(xml);
    case 'md':
    case 'markdown':
      return markdown({ extensions: [GFM] });
    default:
      return [];
  }
}

function computeStats(state) {
  const text = state.doc.toString();
  const trimmed = text.trim();
  const words = trimmed ? trimmed.split(/\s+/).length : 0;
  const cursor = state.selection.main.head;
  const line = state.doc.lineAt(cursor);
  return {
    chars: state.doc.length,
    words,
    lines: state.doc.lines,
    cursorLine: line.number,
    cursorCol: cursor - line.from + 1,
  };
}

/**
 * Create a NoteDeckEditor instance inside `container`.
 */
export function create(container, options = {}) {
  if (!container) {
    throw new Error('NoteDeckEditor.create requires a DOM container element');
  }

  let currentMode = options.mode || 'live';
  let currentLang = options.lang || '';
  let currentTheme = options.theme === 'light' ? 'light' : 'dark';
  let currentWrap = options.wrap !== undefined ? Boolean(options.wrap) : true;
  let currentLineNumbers =
    options.lineNumbers !== undefined
      ? Boolean(options.lineNumbers)
      : currentMode === 'latex' || currentMode === 'code';
  // A page (`editor: page` in the note): only the Live view looks and behaves like one.
  let currentPage = Boolean(options.page);
  const pageActive = () => currentPage && currentMode === 'live';

  const callbacks = {
    onChange: options.onChange || null,
    onSave: options.onSave || null,
    onFind: options.onFind || null,
    onToggleMode: options.onToggleMode || null,
    onOpenLink: options.onOpenLink || null,
    onQueryLinks: options.onQueryLinks || null,
    onLineClick: options.onLineClick || null,
    onStats: options.onStats || null,
    onStageHtml: options.onStageHtml || null,
    onReleaseHtml: options.onReleaseHtml || null,
    onStageDiagram: options.onStageDiagram || null,
    onDiagram: options.onDiagram || null,
    onScroll: options.onScroll || null,
    onEmbed: options.onEmbed || null,
    onPasteImage: options.onPasteImage || null,
    onTitleLeave: options.onTitleLeave || null,
    onCommand: options.onCommand || null,
    // One way to ask the app for what blocks need: `(what, args)`, answered by a promise.
    onApp: options.onApp || null,
    onComment: options.onComment || null,
    onOpenComment: options.onOpenComment || null,
    onCommentPlaces: options.onCommentPlaces || null,
  };
  // Where the note is in its folder, for links to its blocks.
  let notePath = options.note || '';
  const appContext = () => {
    const ask = callbacks.onApp && ((what, args) => callbacks.onApp(what, args));
    return {
      note: notePath,
      baseUrl,
      onSynced: ask && ((target) => ask('synced', { target })),
      onEditOriginal: ask && ((target) => ask('edit-original', { target })),
      onBlocks: ask && ((path) => ask('blocks', { path })),
      onBlockId: ask && ((path, line, text) => ask('block-id', { path, line, text })),
      onBlockCopies: ask && ((id) => ask('block-copies', { id })),
      onFetchBookmark: ask && ((url) => ask('bookmark', { url })),
      onNotice: ask && ((text) => ask('notice', { text })),
      onOpenLink: callbacks.onOpenLink,
      onQueryLinks: callbacks.onQueryLinks,
    };
  };
  // The folders and the name a breadcrumb shows.
  let crumbs = Array.isArray(options.crumbs) ? options.crumbs : [];
  let baseUrl = options.baseUrl || null;
  const isMarkdown = () => currentMode === 'live' || currentMode === 'raw';

  const hostEl = document.createElement('div');
  hostEl.className = 'nd-editor-host';
  hostEl.setAttribute('data-theme', currentTheme);
  hostEl.setAttribute('data-mode', currentMode);
  if (pageActive()) hostEl.setAttribute('data-page', '');
  container.innerHTML = '';
  container.appendChild(hostEl);

  // The co-editing session, once there is one; the editors of columns and tabs ask for it.
  let collab = null;

  const langCompartment = new Compartment();
  const themeCompartment = new Compartment();
  const wrapCompartment = new Compartment();
  const gutterCompartment = new Compartment();
  const autocompleteCompartment = new Compartment();
  const collabCompartment = new Compartment();
  const historyCompartment = new Compartment();
  const readOnlyCompartment = new Compartment();
  const pageCompartment = new Compartment();
  const commentCompartment = new Compartment();
  // Comments are for Markdown notes, when the app keeps them.
  const buildCommentExtension = () => (isMarkdown() && callbacks.onComment ? commentsExtension({
    onComment: (anchor) => callbacks.onComment(anchor),
    onOpen: (id) => callbacks.onOpenComment?.(id),
    onPlaces: (places) => callbacks.onCommentPlaces?.(places),
  }) : []);

  function buildPageExtension() {
    if (!pageActive()) return [];
    // Picked blocks come first: they take the arrows, Enter and Backspace over.
    return [paneExtension({ extensions: paneExtensions, presence: () => collab?.presence ?? null }),
      dragHost.of({ note: () => view, drop: dropPlan }),
      blockSelectExtension, blockGutterExtension, pageFormatKeymap, pendingBookmarks,
      pageTableExtension,
      tableContext.of(cellContext),
      createSelectionBubbleExtension(() => currentMode, pageToolbar), pageExtension({
      onTitleLeave: (title) => {
        if (typeof callbacks.onTitleLeave === 'function' && !view.state.readOnly) callbacks.onTitleLeave(title);
      },
    })];
  }

  /** Put page mode on or off as the mode and the note ask; the text stays as it is. */
  function applyPage(effects) {
    const active = pageActive();
    hostEl.toggleAttribute('data-page', active);
    view.dispatch({
      effects: [...effects, pageCompartment.reconfigure(buildPageExtension()),
        autocompleteCompartment.reconfigure(buildAutocompleteExtension(currentMode))],
    });
    // The cursor may not stay where a page hides the text.
    if (active) view.dispatch({ selection: view.state.selection });
  }

  const wikilinkSource = createWikilinkSource(() => callbacks.onQueryLinks);

  /** What the menus of a page can ask of the app. */
  const pageContext = () => ({
    files: Boolean(options.files) && !view.state.readOnly && typeof callbacks.onCommand === 'function',
    command: (name) => {
      const at = view.state.selection.main.head;
      const id = beginInsert(at);
      if (id) callbacks.onCommand(name, id);
    },
    queryLinks: callbacks.onQueryLinks,
  });
  const menuSources = [wikilinkSource, createPageSlashSource(pageContext), createMentionSource(pageContext), emojiSource];
  // The note sees what is typed in a column or tab too; only the pane's editor offers its menus.
  const pageSources = menuSources.map((source) => (c) => (
    !c.state.facet(fragmentFacet) && paneAt(c.state.doc, c.pos) ? null : source(c)));
  /** What the editor of a table cell shares with the page. */
  const cellContext = () => ({
    baseUrl: () => baseUrl,
    openLink: callbacks.onOpenLink,
    sources: [wikilinkSource, createMentionSource(pageContext), emojiSource],
    extensions: (main) => [pageFormatKeymap, commentsCell(main),
      createSelectionBubbleExtension(() => currentMode, pageToolbar, main)],
  });

  /** What the editor of a column or tab is made of: the page's editor, without title and front
   *  matter. `main` is the note's. */
  const paneExtensions = (main) => [
    dragHost.of({ note: () => main, drop: dropPlan }),
    paneEvents,
    drawSelection(),
    highlightSelectionMatches(),
    closeBrackets(),
    EditorView.lineWrapping,
    buildThemeExtension(currentTheme),
    markdown({ extensions: [GFM] }),
    autocompletion({ override: menuSources, activateOnTyping: true, closeOnBlur: true, ...pageCompletionConfig }),
    blockSelectExtension,
    blockGutterExtension,
    pageFormatKeymap,
    pendingBookmarks,
    appFacet.of(appContext),
    pageTableExtension,
    tableContext.of(cellContext),
    createSelectionBubbleExtension(() => currentMode, pageToolbar, main),
    commentsPane(main),
    pageExtension(),
    createLivePreviewExtension(true, previewContext),
    createWikilinkClickExtension(() => callbacks.onOpenLink, () => currentMode),
    keymap.of([...formatKeymap(isMarkdown), ...closeBracketsKeymap, ...defaultKeymap, ...completionKeymap]),
  ];

  const previewContext = () => ({
    onStageHtml: callbacks.onStageHtml,
    onReleaseHtml: callbacks.onReleaseHtml,
    onStageDiagram: callbacks.onStageDiagram,
    onDiagram: callbacks.onDiagram,
    onEmbed: callbacks.onEmbed,
    baseUrl,
    crumbs,
  });

  function buildAutocompleteExtension(mode) {
    if (mode === 'live' && currentPage) {
      return autocompletion({ override: pageSources, activateOnTyping: true, closeOnBlur: true, ...pageCompletionConfig });
    }
    if (mode === 'live' || mode === 'raw') {
      return autocompletion({
        override: [wikilinkSource, slashCommandSource],
        activateOnTyping: true,
        closeOnBlur: true,
      });
    }
    if (mode === 'latex') return latexCompletion();
    return autocompletion({ activateOnTyping: false });
  }

  function buildGutterExtension(enabled) {
    return enabled ? [cmLineNumbers(), highlightActiveLineGutter()] : [];
  }

  function buildThemeExtension(theme) {
    return [
      EditorView.theme(
        {
          '&': { height: '100%' },
          '.cm-scroller': { overflow: 'auto' },
        },
        { dark: theme === 'dark' }
      ),
      syntaxHighlighting(theme === 'light' ? lightHighlight : darkHighlight),
    ];
  }

  const customKeymap = keymap.of([
    ...formatKeymap(isMarkdown),
    {
      key: 'Mod-s',
      run: () => {
        if (typeof callbacks.onSave === 'function') {
          callbacks.onSave();
          return true;
        }
        return false;
      },
    },
    {
      key: 'Mod-f',
      run: (view) => {
        if (typeof callbacks.onFind === 'function') {
          callbacks.onFind();
          return true;
        }
        return openSearchPanel(view);
      },
    },
    {
      key: 'Mod-e',
      run: () => {
        if (typeof callbacks.onToggleMode === 'function') {
          callbacks.onToggleMode();
          return true;
        }
        if (currentMode === 'live' || currentMode === 'raw') {
          handle.setMode(currentMode === 'live' ? 'raw' : 'live');
          return true;
        }
        return false;
      },
    },
  ]);

  let statsTimer = null;
  let cursorTimer = null;
  let revealTimer = null;

  let destroyed = false;

  const updateListener = EditorView.updateListener.of((update) => {
    if (update.docChanged) {
      // Typing at the place itself goes after the pictures, and doesn't widen a selection.
      for (const at of pending.values()) {
        const empty = at.from === at.to;
        at.from = update.changes.mapPos(at.from, empty ? -1 : 1);
        at.to = empty ? at.from : Math.max(at.from, update.changes.mapPos(at.to, -1));
      }
      const isExternal = update.transactions.some((tr) =>
        tr.annotation(externalChangeAnnotation)
      );
      if (!isExternal && typeof callbacks.onChange === 'function') {
        callbacks.onChange(update.state.doc.toString());
      }
    }
    if (options.collab && (update.selectionSet || update.focusChanged)
      && (update.view.hasFocus || (pageActive() && paneTarget(update.state)))) {
      // Tell the presence bar where this cursor is, so others can jump to it.
      if (cursorTimer) clearTimeout(cursorTimer);
      cursorTimer = setTimeout(() => {
        cursorTimer = null;
        const st = update.view.state;
        const line = st.doc.lineAt(st.selection.main.head).number;
        window.dispatchEvent(new CustomEvent('nd-cursor', { detail: { root: options.collab.root, path: options.collab.path, line } }));
      }, 400);
    }
    if ((update.docChanged || update.selectionSet) && typeof callbacks.onStats === 'function') {
      if (statsTimer) clearTimeout(statsTimer);
      statsTimer = setTimeout(() => {
        statsTimer = null;
        if (typeof callbacks.onStats === 'function') {
          callbacks.onStats(computeStats(update.view.state));
        }
      }, 120);
    }
  });

  // Places where pictures are still being saved for, kept up to date while the text changes.
  const pending = new Map();
  let nextInsert = 1;

  function beginInsert(from, to = from) {
    if (view.state.readOnly) return 0;
    const id = nextInsert++;
    pending.set(id, { from, to, text: view.state.sliceDoc(from, to) });
    return id;
  }

  /** Put links to `dests` (none: give up) at a place from `beginInsert`; false if it can't. */
  function finishInsert(id, dests) {
    const at = pending.get(id);
    pending.delete(id);
    if (!at || destroyed || view.state.readOnly) return false;
    if (!dests.length) return true;
    // Embeds and links come written; the rest are addresses of pictures.
    const links = dests.map((d) => (/^!?\[/.test(d) ? d : `![](${d})`));
    const insert = links.join('\n\n');
    // Selected text is replaced only if it is still what was selected.
    const from = view.state.sliceDoc(at.from, at.to) === at.text ? at.from : at.to;
    const sel = view.state.selection.main;
    const follow = sel.from === at.from && sel.to === at.to;
    let put = { from, to: at.to, insert, end: from + insert.length };
    // In a page a picture is a block of its own.
    if (pageActive()) put = pictureInsert(view.state, from, at.to, links);
    view.dispatch({
      changes: { from: put.from, to: put.to, insert: put.insert },
      selection: follow ? { anchor: put.end } : undefined,
      scrollIntoView: follow,
      userEvent: 'input.paste',
      annotations: isolateHistory.of('full'),
    });
    return true;
  }

  async function pasteImages(view, files) {
    const sel = view.state.selection.main;
    const id = beginInsert(sel.from, sel.to);
    if (!id) return;
    const dests = [];
    for (const file of files) {
      const ext = { 'image/jpeg': 'jpg', 'image/svg+xml': 'svg' }[file.type] || file.type.slice(6);
      try {
        const bytes = new Uint8Array(await file.arrayBuffer());
        // The app saves the file and answers with the link to it ('' when it failed).
        const dest = await callbacks.onPasteImage(ext, bytes);
        if (dest) dests.push(dest);
      } catch (e) {
        console.warn('cannot paste the picture', e);
      }
    }
    finishInsert(id, dests);
  }

  let quietScroll = 0; // don't report scrolling the app asked for
  let scrollFrame = null;
  /** Line at the top of the editor, with the part of it that is scrolled away. */
  function topLine() {
    const top = view.scrollDOM.getBoundingClientRect().top;
    const y = top - view.documentTop;
    if (y <= 0) return 1;
    const block = view.lineBlockAtHeight(y);
    // In columns and tabs, by the lines of the pane that is there.
    const inside = pageActive() && paneLineAt(view, block.from, top);
    if (inside) return inside;
    const first = view.state.doc.lineAt(block.from).number;
    const last = view.state.doc.lineAt(block.to).number;
    return first + Math.min(0.99, Math.max(0, (y - block.top) / (block.height || 1))) * (last - first + 1);
  }

  /** A paste in `editor`; pictures are put in through the note, `main`, which saves them. */
  function paste(e, editor, main) {
    if (!isMarkdown() || editor.state.readOnly || !e.clipboardData) return false;
    const files = [...e.clipboardData.files].filter((f) => /^image\/(png|jpeg|gif|webp|bmp|svg\+xml)$/.test(f.type));
    const text = e.clipboardData.getData('text/plain');
    if (files.length && !text && typeof callbacks.onPasteImage === 'function') {
      e.preventDefault();
      pasteImages(main, files);
      return true;
    }
    const sel = editor.state.selection.main;
    // In a page a copy of a block gets a line of its own, and a bare address on an empty line
    // may become a bookmark. Nothing is fetched unless that is chosen.
    if (pageActive() && sel.empty) {
      const pasted = text.trim();
      if (/^!\[\[[^\]|\n]+#\^[A-Za-z0-9-]+\]\]$/.test(pasted)) {
        e.preventDefault();
        const put = pictureInsert(editor.state, sel.from, sel.to, [pasted]);
        editor.dispatch({ changes: { from: put.from, to: put.to, insert: put.insert }, selection: { anchor: put.end }, userEvent: 'input.complete', scrollIntoView: true });
        return true;
      }
      if (/^https?:\/\/\S+$/i.test(pasted) && !editor.state.doc.lineAt(sel.from).text.trim() && webAddress(pasted)) {
        e.preventDefault();
        editor.dispatch({ ...editor.state.replaceSelection(pasted), userEvent: 'input.paste', scrollIntoView: true });
        const end = editor.state.selection.main.head;
        offerBookmark(editor, end - pasted.length, end, webAddress(pasted));
        return true;
      }
    }
    // An address pasted over selected text makes that text a link.
    if (!sel.empty && /^https?:\/\/\S+$/i.test(text.trim())) {
      const label = editor.state.sliceDoc(sel.from, sel.to);
      if (!/[\n[\]]|^https?:/.test(label)) {
        e.preventDefault();
        editor.dispatch({ ...editor.state.replaceSelection(`[${label}](${text.trim()})`), userEvent: 'input.paste' });
        return true;
      }
    }
    return false;
  }

  const paneEvents = EditorView.domEventHandlers({
    dragstart(e) {
      e.preventDefault();
      return true;
    },
    paste: (e, editor) => paste(e, editor, view),
  });

  const domEvents = EditorView.domEventHandlers({
    // Disable HTML5 drag-and-drop inside the editor content.
    dragstart(e) {
      e.preventDefault();
      return true;
    },
    paste: (e, editor) => paste(e, editor, editor),
    dblclick(e, view) {
      if (typeof callbacks.onLineClick !== 'function') return false;
      const pos = view.posAtCoords({ x: e.clientX, y: e.clientY });
      if (pos != null) {
        const line = view.state.doc.lineAt(pos).number;
        callbacks.onLineClick(line);
        return true;
      }
      return false;
    },
    click(e, view) {
      if (currentMode !== 'latex' || typeof callbacks.onLineClick !== 'function') {
        return false;
      }
      if (e.altKey || e.ctrlKey || e.metaKey) {
        const pos = view.posAtCoords({ x: e.clientX, y: e.clientY });
        if (pos != null) {
          const line = view.state.doc.lineAt(pos).number;
          callbacks.onLineClick(line);
          return true;
        }
      }
      return false;
    },
  });

  const state = EditorState.create({
    doc: typeof options.value === 'string' ? options.value : '',
    extensions: [
      appFacet.of(appContext),
      customKeymap,
      historyCompartment.of(history()),
      collabCompartment.of([]),
      drawSelection(),
      highlightActiveLine(),
      bracketMatching(),
      closeBrackets(),
      highlightSelectionMatches(),
      gutterCompartment.of(buildGutterExtension(currentLineNumbers)),
      wrapCompartment.of(currentWrap ? EditorView.lineWrapping : []),
      themeCompartment.of(buildThemeExtension(currentTheme)),
      langCompartment.of(resolveLanguageExtension(currentMode, currentLang)),
      autocompleteCompartment.of(buildAutocompleteExtension(currentMode)),
      // Before the page's extension, whose toolbar asks whether there are comments.
      commentCompartment.of(buildCommentExtension()),
      // After the completion keys, which take Enter and the arrows while the menu is open.
      pageCompartment.of([]),
      createLivePreviewExtension(currentMode === 'live', previewContext),
      createSelectionBubbleExtension(() => currentMode),
      createWikilinkClickExtension(() => callbacks.onOpenLink, () => currentMode),
      revealLineField,
      readOnlyCompartment.of(EditorState.readOnly.of(Boolean(options.readOnly))),
      EditorView.editable.of(!options.readOnly),
      updateListener,
      domEvents,
      keymap.of([
        ...closeBracketsKeymap,
        ...defaultKeymap,
        ...historyKeymap,
        ...searchKeymap,
        ...completionKeymap,
        indentWithTab,
      ]),
    ],
  });

  const view = new EditorView({ state, parent: hostEl });
  if (pageActive()) {
    view.dispatch({ effects: pageCompartment.reconfigure(buildPageExtension()) });
    view.dispatch({ selection: { anchor: initialCursor(view.state) } });
  }

  view.scrollDOM.addEventListener('scroll', () => {
    if (typeof callbacks.onScroll !== 'function' || scrollFrame) return;
    scrollFrame = requestAnimationFrame(() => {
      scrollFrame = null;
      if (performance.now() > quietScroll) callbacks.onScroll(topLine());
    });
  }, { passive: true });

  // Files of SSH libraries are edited together with everyone who has them open.
  if (options.collab && !options.readOnly) {
    try {
      collab = startCollab(view, {
        root: options.collab.root,
        path: options.collab.path,
        compartment: collabCompartment,
        historyCompartment,
        readOnlyCompartment,
        hostEl,
      });
    } catch (e) {
      console.warn('collaboration unavailable', e);
    }
  }

  /** A mark over the block on line `n` for a moment. */
  function flashBlock(n) {
    if (destroyed || n > view.state.doc.lines) return;
    const block = blockOfLine(view.state, n);
    const from = view.state.doc.line(block?.first ?? n).from;
    const to = view.state.doc.line(block?.last ?? n).to;
    const top = view.lineBlockAt(from).top;
    const scroller = view.scrollDOM.getBoundingClientRect();
    const content = view.contentDOM.getBoundingClientRect();
    const style = getComputedStyle(view.contentDOM);
    const left = parseFloat(style.paddingLeft) || 0;
    const mark = document.createElement('div');
    mark.className = 'nd-block-flash';
    Object.assign(mark.style, {
      top: `${view.documentTop + top - scroller.top + view.scrollDOM.scrollTop}px`,
      left: `${content.left - scroller.left + view.scrollDOM.scrollLeft + left - 6}px`,
      width: `${content.width - left - (parseFloat(style.paddingRight) || 0) + 12}px`,
      height: `${view.lineBlockAt(to).bottom - top}px`,
    });
    view.scrollDOM.appendChild(mark);
    setTimeout(() => mark.remove(), 1600);
  }

  const handle = {
    /** The editors of the columns and tabs on screen, and counters, for tests. */
    paneEditors: () => paneEditors(view),
    paneStats,
    view,

    getValue() {
      return view.state.doc.toString();
    },

    setValue(value, preserveCursor = false) {
      const next = typeof value === 'string' ? value : '';
      const current = view.state.doc.toString();
      if (next === current) return;

      const curSel = view.state.selection.main;
      const clampedAnchor = Math.min(curSel.anchor, next.length);
      const clampedHead = Math.min(curSel.head, next.length);

      // Replace only the part that changed (keeps others' cursors in place when collaborating).
      let start = 0;
      const max = Math.min(current.length, next.length);
      while (start < max && current.charCodeAt(start) === next.charCodeAt(start)) start++;
      let endCur = current.length;
      let endNext = next.length;
      while (endCur > start && endNext > start && current.charCodeAt(endCur - 1) === next.charCodeAt(endNext - 1)) {
        endCur--;
        endNext--;
      }
      view.dispatch({
        changes: { from: start, to: endCur, insert: next.slice(start, endNext) },
        selection: preserveCursor
          ? EditorSelection.single(clampedAnchor, clampedHead)
          : EditorSelection.single(0),
        effects: rereadText.of(null),
        annotations: externalChangeAnnotation.of(true),
      });
    },

    /** The comments of the note, and what is done with them (`comments.js`). */
    setComments: (list) => setComments(view, list),
    activateComment: (id) => activateComment(view, id),
    revealComment: (id) => revealComment(view, id),
    comment: () => requestComment(view),
    commentPage: () => commentPage(view),
    commentBlock: (line) => commentBlock(view, line),
    draftAnchor: () => draftAnchor(view),
    endDraft: () => endDraft(view),
    commentMoves: () => commentMoves(view),

    setMode(mode) {
      if (!mode || mode === currentMode) return;
      currentMode = mode;
      hostEl.setAttribute('data-mode', currentMode);

      const defaultLines =
        options.lineNumbers !== undefined
          ? Boolean(options.lineNumbers)
          : currentMode === 'latex' || currentMode === 'code';
      currentLineNumbers = defaultLines;

      const commented = Boolean(view.state.field(commentField, false));
      applyPage([
        ...(commented === isMarkdown() && callbacks.onComment ? [] : [commentCompartment.reconfigure(buildCommentExtension())]),
        langCompartment.reconfigure(resolveLanguageExtension(currentMode, currentLang)),
        gutterCompartment.reconfigure(buildGutterExtension(currentLineNumbers)),
        autocompleteCompartment.reconfigure(buildAutocompleteExtension(currentMode)),
        setLivePreviewModeEffect.of(currentMode === 'live'),
      ]);
    },

    setPage(page) {
      if (Boolean(page) === currentPage) return;
      currentPage = Boolean(page);
      applyPage([]);
    },

    setLineNumbers(enabled) {
      currentLineNumbers = Boolean(enabled);
      view.dispatch({
        effects: gutterCompartment.reconfigure(buildGutterExtension(currentLineNumbers)),
      });
    },

    setWrap(wrap) {
      currentWrap = Boolean(wrap);
      view.dispatch({
        effects: wrapCompartment.reconfigure(currentWrap ? EditorView.lineWrapping : []),
      });
    },

    setTheme(theme) {
      currentTheme = theme === 'light' ? 'light' : 'dark';
      hostEl.setAttribute('data-theme', currentTheme);
      view.dispatch({
        effects: themeCompartment.reconfigure(buildThemeExtension(currentTheme)),
      });
    },

    focus() {
      view.focus();
    },

    /** For dropped pictures: the place at (x, y), or the cursor when the point is outside. */
    beginInsert(x, y) {
      const box = view.dom.getBoundingClientRect();
      const inside = x >= box.left && x <= box.right && y >= box.top && y <= box.bottom;
      // Over a column or tab: the place in its text.
      const slot = inside && pageActive() ? slotAt(view, x, y) : null;
      const pane = slot && place(view, slot)?.pane;
      if (pane) return beginInsert(pane.from + slot.mount().posAtCoords({ x, y }, false));
      return beginInsert(inside ? view.posAtCoords({ x, y }, false) : view.state.selection.main.head);
    },

    finishInsert,

    destroy() {
      destroyed = true;
      if (statsTimer) clearTimeout(statsTimer);
      if (revealTimer) clearTimeout(revealTimer);
      if (cursorTimer) clearTimeout(cursorTimer);
      if (scrollFrame) cancelAnimationFrame(scrollFrame);
      callbacks.onScroll = null;
      if (collab) collab.destroy();
      view.destroy();
      if (hostEl.parentNode) {
        hostEl.parentNode.removeChild(hostEl);
      }
    },

    revealLine(line) {
      const target = Math.max(1, Math.min(view.state.doc.lines, Number(line) || 1));
      const lineObj = view.state.doc.line(target);
      // CodeMirror's own scrolling re-measures as it goes; heights of lines that
      // have not been drawn yet are only estimates, so a computed offset falls short.
      view.dispatch({
        selection: { anchor: lineObj.from },
        effects: [
          setRevealLineEffect.of(target),
          EditorView.scrollIntoView(lineObj.from, { y: 'center' }),
        ],
      });
      // In a page the whole block is marked: a table or a copy is drawn over its lines.
      if (pageActive()) setTimeout(() => flashBlock(target), 80);
      if (revealTimer) clearTimeout(revealTimer);
      revealTimer = setTimeout(() => {
        revealTimer = null;
        view.dispatch({ effects: setRevealLineEffect.of(null) });
      }, 1250);
    },

    jumpToLine(line) {
      this.revealLine(line);
    },

    getTopLine: topLine,

    /** The toggles that are open, by the line of their title; and putting them back. */
    openToggles() {
      return pageActive() ? openLines(view.state) : [];
    },

    setOpenToggles(lines) {
      if (pageActive() && Array.isArray(lines)) view.dispatch(restoreOpen(view.state, lines));
    },

    /** Keys typed before the editor was there, as `Enter`, `Backspace` or the text. */
    replayKeys(keys) {
      for (const key of keys) {
        if (view.state.readOnly) return;
        const { from, to } = view.state.selection.main;
        if (key === 'Enter' || key === 'Backspace') {
          const spec = pageActive() && (key === 'Enter' ? pageEnter : pageBackspace)(view.state);
          if (spec) view.dispatch(spec);
          else (key === 'Enter' ? insertNewline : deleteCharBackward)(view);
        } else {
          const spec = pageActive() && pageInput(view.state, from, to, key);
          view.dispatch(spec || { ...view.state.replaceSelection(key), userEvent: 'input.type', scrollIntoView: true });
        }
      }
    },

    /** Scroll so that `line` (may be fractional) is at the top; the cursor stays. */
    scrollToLine(line) {
      const n = Math.max(1, Math.min(view.state.doc.lines, Math.floor(line) || 1));
      quietScroll = performance.now() + 150;
      const pos = view.state.doc.line(n).from;
      if (line <= 1) {
        view.scrollDOM.scrollTop = 0;
        return;
      }
      // In a column or tab: the block first, then the line inside it once it is drawn.
      const inside = pageActive() && paneAt(view.state.doc, pos);
      if (inside) {
        view.dispatch({
          effects: [EditorView.scrollIntoView(pos, { y: 'start', yMargin: 0 }),
            ...(inside.block.type === 'tabs' ? [setTab.of({ pos: inside.block.from, index: inside.index })] : [])],
        });
        const settle = (tries) => requestAnimationFrame(() => {
          if (destroyed) return;
          const top = paneLineTop(view, n);
          if (top !== null) view.scrollDOM.scrollTop += top - view.scrollDOM.getBoundingClientRect().top;
          quietScroll = performance.now() + 150;
          if (tries) settle(tries - 1);
        });
        settle(2);
        return;
      }
      view.dispatch({ effects: EditorView.scrollIntoView(pos, { y: 'start', yMargin: 0 }) });
      const block = view.lineBlockAt(pos);
      const lines = view.state.doc.lineAt(block.to).number - view.state.doc.lineAt(block.from).number + 1;
      const part = (line - view.state.doc.lineAt(block.from).number) / lines;
      if (part > 0) {
        view.requestMeasure({
          read: () => 0,
          write: () => { view.scrollDOM.scrollTop += part * block.height; },
        });
      }
    },

    /** Put the cursor on a line without scrolling. */
    setCursorLine(line) {
      const n = Math.max(1, Math.min(view.state.doc.lines, Math.floor(line) || 1));
      view.dispatch({ selection: { anchor: view.state.doc.line(n).from } });
    },

    /** Run a command of `format.js` (toolbar buttons). */
    format(name) {
      return runFormat(view, name);
    },

    setBaseUrl(url) {
      baseUrl = url;
    },

    setNote(path) {
      notePath = path || '';
      view.dispatch({ effects: setLivePreviewModeEffect.of(currentMode === 'live') });
    },

    /** The originals of copies may have changed: read them again. */
    refreshSynced() {
      refreshSynced(hostEl);
    },

    setCrumbs(names) {
      crumbs = Array.isArray(names) ? names : [];
      view.dispatch({ effects: setLivePreviewModeEffect.of(currentMode === 'live') });
    },

    getCursorLine() {
      return view.state.doc.lineAt(view.state.selection.main.head).number;
    },

    getSelection() {
      const sel = view.state.selection.main;
      return {
        from: sel.from,
        to: sel.to,
        text: view.state.sliceDoc(sel.from, sel.to),
      };
    },

    replaceSelection(text) {
      const insert = typeof text === 'string' ? text : '';
      const sel = view.state.selection.main;
      view.dispatch({
        changes: { from: sel.from, to: sel.to, insert },
        selection: { anchor: sel.from + insert.length },
        scrollIntoView: true,
      });
    },

    openSearch() {
      openSearchPanel(view);
    },

    setDiagnostics(items) {
      const list = Array.isArray(items) ? items : [];
      const doc = view.state.doc;
      const mapped = list.map((d) => {
        let from = typeof d.from === 'number' ? d.from : 0;
        let to = typeof d.to === 'number' ? d.to : from;
        if (typeof d.line === 'number' && d.line >= 1) {
          const ln = doc.line(Math.min(doc.lines, Math.max(1, d.line)));
          from = ln.from;
          to = ln.to;
        }
        from = Math.max(0, Math.min(doc.length, from));
        to = Math.max(from, Math.min(doc.length, to));
        const severity =
          d.severity === 'warning' || d.severity === 'info' ? d.severity : 'error';
        return {
          from,
          to,
          severity,
          message: String(d.message || ''),
        };
      });
      view.dispatch(cmSetDiagnostics(view.state, mapped));
    },
  };

  return handle;
}
