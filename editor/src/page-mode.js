/**
 * Page mode: a note with `editor: page` is written like a page. Markdown marks stay hidden
 * (`live-preview.js` draws that) and the keys below keep editing predictable without them.
 *
 * The commands are plain functions of an `EditorState` that return a transaction spec, or null
 * to leave the key to the editor, so they can be tested without a browser. The text stays the
 * only source of truth: turning page mode on or off never changes it.
 */

import { Annotation, EditorSelection, EditorState, Facet, Prec, StateField, Transaction, findClusterBreak } from '@codemirror/state';
import { EditorView, ViewPlugin, keymap } from '@codemirror/view';
import { ensureSyntaxTree, syntaxTree } from '@codemirror/language';
import { isolateHistory } from '@codemirror/commands';
import { completionStatus } from '@codemirror/autocomplete';
import { NAV_LINE, colorWrappers, isWrapperLine, tagPairs, wrapperAt } from './formats.js';
import {
  guardChanges, isHandEdit, isSourced, isTagLine, loosen, toggleOfSummary, toggleState, toggles,
} from './toggles.js';
import {
  keepLineShown, outsideTags, toggleBackspace, toggleDelete, toggleEnter, toggleFlip, toggleTab, titleStep,
} from './toggle-commands.js';
import { blockEdit } from './block-commands.js';
import { analyze } from './inline.js';
import { tableBackspace, tableDelete, tableStep } from './table-nav.js';
import { fragmentFacet } from './fragment.js';
import { BLOCK_TARGET_RE, besideId, idAt, idFilter, splitId } from './blockids.js';
import {
  PAGE_SETTINGS_CLASSES, pageHeaderExtension, pageSettingsClasses, readPageSettings, samePageSettings,
} from './page-header.js';

export const pageModeFacet = Facet.define({ combine: (values) => values.some(Boolean) });

/** Reactive per-page settings parsed from YAML front matter. */
export const pageSettingsField = StateField.define({
  create: (state) => readPageSettings(state),
  update(prev, tr) {
    if (!tr.docChanged) return prev;
    const next = readPageSettings(tr.state);
    return samePageSettings(prev, next) ? prev : next;
  },
});

function createPageSettingsPlugin() {
  return ViewPlugin.fromClass(class PageSettingsPlugin {
    constructor(view) {
      this.view = view;
      this.active = !view.state.facet(fragmentFacet);
      if (!this.active) return;
      this.hostEl = view.dom.closest('.nd-editor-host');
      this.lastKey = '';
      this.locked = false;

      // Also prevent typing/deleting inside nested column/tab pane editors while locked,
      // while still allowing selection, copying, and clicking Unlock in the page header.
      this.onBeforeInput = (e) => {
        if (!this.locked) return;
        if (e.target?.closest?.('.nd-page-header, .nd-ph-popover, .cm-search')) return;
        if (e.target?.closest?.('.nd-pane')) e.preventDefault();
      };
      this.hostEl?.addEventListener('beforeinput', this.onBeforeInput, true);
      this.apply();
    }

    apply() {
      if (!this.active) return;
      const settings = this.view.state.field(pageSettingsField);
      const classes = pageSettingsClasses(settings);
      const key = classes.join(' ');
      this.locked = settings.locked;
      if (key === this.lastKey) return;
      this.lastKey = key;
      for (const target of [this.view.dom, this.hostEl]) {
        if (!target) continue;
        for (const cls of PAGE_SETTINGS_CLASSES) {
          target.classList.toggle(cls, classes.includes(cls));
        }
      }
    }

    update(update) {
      if (!this.active) return;
      if (update.docChanged) this.apply();
    }

    destroy() {
      if (!this.active) return;
      this.hostEl?.removeEventListener('beforeinput', this.onBeforeInput, true);
      for (const target of [this.view.dom, this.hostEl]) {
        if (!target) continue;
        for (const cls of PAGE_SETTINGS_CLASSES) target.classList.remove(cls);
      }
    }
  });
}

const HR_RE = /^\s*(?:-\s*-\s*-[-\s]*|\*\s*\*\s*\*[\*\s]*|_\s*_\s*_[_\s]*)$/;
const QUOTE_RE = /^ {0,3}(?:>[ \t]?)+/;
const HEADING_RE = /^(#{1,6})[ \t]+/;
const TASK_RE = /^([ \t]*)([-*+]|\d{1,9}[.)])[ \t]+\[([ xX])\](?:[ \t]+|$)/;
const BULLET_RE = /^([ \t]*)([-*+])[ \t]+/;
const ORDERED_RE = /^([ \t]*)(\d{1,9})([.)])[ \t]+/;
const CALLOUT_RE = /^\s*>\s*\[![A-Za-z0-9-]+\]/;
const HIGHLIGHT_RE = /==(?![\s=])([^=\n]*[^\s=])==/g;
const RAW_NODES = new Set(['FencedCode', 'CodeBlock', 'HTMLBlock', 'CommentBlock', 'Table']);
const LIST_TYPES = new Set(['bullet', 'ordered', 'task']);
/** Spans whose marks are taken off or moved; a link keeps its marks around its label. */
const SPAN_MARKS = {
  StrongEmphasis: 'EmphasisMark',
  Emphasis: 'EmphasisMark',
  Strikethrough: 'StrikethroughMark',
  InlineCode: 'CodeMark',
};

// ---------------------------------------------------------------------------
// What is where
// ---------------------------------------------------------------------------

/** The front matter of a note: `to` is the end of its closing line, `bodyFrom` where text starts. */
export function frontMatter(state) {
  const { doc } = state;
  if (state.facet(fragmentFacet) || !/^\uFEFF?---\s*$/.test(doc.line(1).text)) return null;
  for (let n = 2; n <= Math.min(doc.lines, 200); n++) {
    const line = doc.line(n);
    if (!/^(---|\.\.\.)\s*$/.test(line.text)) continue;
    // `open`: nothing follows the closing line, not even a line break.
    const open = n === doc.lines;
    return { last: n, to: line.to, bodyFrom: open ? line.to : line.to + 1, open };
  }
  return null;
}

const bodyStart = (state) => frontMatter(state)?.bodyFrom ?? 0;

/** The block a line is: its kind and where its text starts (`contentFrom`, within the line). */
export function blockInfo(text) {
  if (HR_RE.test(text)) return { type: 'hr', quote: '', contentFrom: text.length };
  const quote = QUOTE_RE.exec(text)?.[0] ?? '';
  const rest = text.slice(quote.length);
  let m;
  if (HR_RE.test(rest)) return { type: 'hr', quote, contentFrom: text.length };
  if ((m = HEADING_RE.exec(rest))) {
    return { type: 'heading', level: m[1].length, quote, contentFrom: quote.length + m[0].length };
  }
  if ((m = TASK_RE.exec(rest))) {
    return { type: 'task', quote, indent: m[1], marker: m[2], contentFrom: quote.length + m[0].length };
  }
  if ((m = BULLET_RE.exec(rest))) {
    return { type: 'bullet', quote, indent: m[1], marker: m[2], contentFrom: quote.length + m[0].length };
  }
  if ((m = ORDERED_RE.exec(rest))) {
    return {
      type: 'ordered', quote, indent: m[1], number: Number(m[2]), delimiter: m[3],
      contentFrom: quote.length + m[0].length,
    };
  }
  return { type: quote ? 'quote' : 'paragraph', quote, contentFrom: quote.length };
}

/**
 * The marker of a line that the syntax tree has as a list item. Markdown also takes a marker with
 * nothing after it (`*`, `1.`), which `blockInfo` leaves as text while it is being typed. Always
 * answers with an item, so that commands on blocks never meet one without a marker.
 */
export function itemInfo(text) {
  const info = blockInfo(text);
  if (LIST_TYPES.has(info.type)) return info;
  const quote = QUOTE_RE.exec(text)?.[0] ?? '';
  const [all, indent, marker = '', number, delimiter] = /^([ \t]*)([-*+]|(\d{1,9})([.)]))?[ \t]*/.exec(text.slice(quote.length));
  return {
    type: number === undefined ? 'bullet' : 'ordered', quote, indent,
    marker: number === undefined ? marker || '-' : undefined,
    number: number === undefined ? undefined : Number(number), delimiter,
    contentFrom: quote.length + all.length,
  };
}

const treeTo = (state, pos) => ensureSyntaxTree(state, pos, 100) ?? syntaxTree(state);

/** A line of code, maths, HTML or a table: its source is edited as it is. */
export function isRawLine(state, lineNo) {
  const line = state.doc.line(lineNo);
  const tree = treeTo(state, line.to);
  for (const [pos, side] of [[line.from, 1], [line.to, -1]]) {
    for (let node = tree.resolveInner(pos, side); node; node = node.parent) {
      if (RAW_NODES.has(node.name)) return true;
    }
  }
  let inMath = false;
  for (let n = 1; n < lineNo; n++) {
    if (state.doc.line(n).text.trim() === '$$') inMath = !inMath;
  }
  return inMath || line.text.trimStart().startsWith('$$');
}

/** Callouts keep showing their source on the line being edited. */
export function isCalloutLine(doc, lineNo) {
  for (let n = lineNo; n >= 1; n--) {
    const text = doc.line(n).text;
    if (!/^\s*>/.test(text)) return false;
    if (CALLOUT_RE.test(text)) return true;
  }
  return false;
}

/** The number of the title line: the first text of the page, when it is a level 1 heading. */
export function titleLineNumber(state) {
  if (state.facet(fragmentFacet)) return 0;
  const { doc } = state;
  const fm = frontMatter(state);
  for (let n = fm ? fm.last + 1 : 1; n <= doc.lines; n++) {
    const text = doc.line(n).text;
    if (!text.trim()) continue;
    return /^#([ \t]|$)/.test(text) ? n : 0;
  }
  return 0;
}

export function titleText(state) {
  const n = titleLineNumber(state);
  if (!n) return '';
  const text = state.doc.line(n).text.slice(1);
  return (splitId(text)?.text ?? text).replace(/[ \t]+#+[ \t]*$/, '').trim();
}

/** A blank line that only keeps two blocks apart. Of a longer run, the ones between the first
 *  and the last are empty paragraphs. Lines of code are the caller's to leave out. */
export function isGapLine(state, n) {
  const { doc } = state;
  const blank = (m) => !doc.line(m).text.trim();
  if (!blank(n)) return false;
  const fm = frontMatter(state);
  const low = fm ? fm.last + 1 : 1;
  if (n < low) return false;
  if (n === low) return fm !== null && n < doc.lines;
  return !blank(n - 1) || (n < doc.lines && !blank(n + 1));
}

/** Where the cursor goes when a page is opened. */
export function initialCursor(state) {
  const { doc } = state;
  const title = titleLineNumber(state);
  if (title) return doc.line(title).to;
  let n = doc.lineAt(bodyStart(state)).number;
  while (n < doc.lines && !doc.line(n).text.trim()) n++;
  const line = doc.line(n);
  return line.from + blockInfo(line.text).contentFrom;
}

/** Formatting around the lines from `from` to `to`, as pairs of marks. */
export function inlineSpans(state, from, to = from) {
  const { doc } = state;
  const first = doc.lineAt(from);
  const last = doc.lineAt(to);
  const spans = [];
  const code = [];
  treeTo(state, last.to).iterate({
    from: first.from,
    to: last.to,
    enter(node) {
      const markName = SPAN_MARKS[node.name];
      if (markName) {
        const marks = node.node.getChildren(markName);
        if (marks.length >= 2) {
          const open = marks[0];
          const close = marks[marks.length - 1];
          spans.push({
            type: node.name,
            open: { from: open.from, to: open.to },
            close: { from: close.from, to: close.to },
          });
        }
        if (node.name === 'InlineCode') code.push(node);
      } else if (node.name === 'Link') {
        const marks = node.node.getChildren('LinkMark');
        if (node.node.getChild('URL') && marks.length >= 2 && marks[0].to < marks[1].from) {
          spans.push({
            type: 'Link',
            open: { from: marks[0].from, to: marks[0].to },
            close: { from: marks[1].from, to: node.to },
          });
        }
      }
    },
  });
  for (let n = first.number; n <= last.number; n++) {
    const line = doc.line(n);
    // The title of a toggle heading is Markdown inside HTML, which the tree does not read.
    const toggle = toggleOfSummary(doc, n);
    if (toggle?.level) {
      for (const w of analyze(doc.sliceString(toggle.titleFrom, toggle.titleTo)).wraps) {
        const type = { strong: 'StrongEmphasis', em: 'Emphasis', del: 'Strikethrough', code: 'InlineCode' }[w.tag];
        if (!type) continue;
        const at = toggle.titleFrom;
        spans.push({ type, open: { from: at + w.from, to: at + w.a }, close: { from: at + w.b, to: at + w.to } });
      }
    }
    for (const m of line.text.matchAll(HIGHLIGHT_RE)) {
      const a = line.from + m.index;
      const b = a + m[0].length;
      if (code.some((c) => a >= c.from && a < c.to)) continue;
      spans.push({ type: 'Highlight', open: { from: a, to: a + 2 }, close: { from: b - 2, to: b } });
    }
    // Underline and colour tags act like marks too.
    for (const pair of tagPairs(line.text)) {
      const [a, b] = pair.open;
      const [c, d] = pair.close;
      if (code.some((x) => line.from + a >= x.from && line.from + a < x.to)) continue;
      spans.push({
        type: pair.type,
        cls: pair.cls,
        open: { from: line.from + a, to: line.from + b },
        close: { from: line.from + c, to: line.from + d },
      });
    }
  }
  return spans;
}

const marksOf = (spans) => spans.flatMap((s) => [s.open, s.close]);

/** Past every hidden mark that ends (`dir` < 0) or starts (`dir` > 0) at `pos`. */
function skipMarks(marks, pos, dir) {
  for (;;) {
    const mark = marks.find((m) => (dir < 0 ? m.to === pos : m.from === pos));
    if (!mark) return pos;
    pos = dir < 0 ? mark.from : mark.to;
  }
}

function cluster(state, pos, dir) {
  const line = state.doc.lineAt(pos);
  if (dir < 0 ? pos === line.from : pos === line.to) return pos + dir;
  return line.from + findClusterBreak(line.text, pos - line.from, dir > 0);
}

// ---------------------------------------------------------------------------
// Pictures: in a page they are always shown, so the cursor is before or after one
// ---------------------------------------------------------------------------

const EXTENSION_RE = /\.([A-Za-z0-9]{1,8})$/;
/** Files whose embed shows their content as text; the rest are objects: pictures, players, cards. */
const TEXT_EMBEDS = new Set(['md', 'markdown', 'mdown', 'mkd', 'pdf', 'csv', 'tsv', 'xlsx', 'xlsm', 'xls', 'ods', 'tex', 'html', 'htm', 'xhtml']);
/** `![[target|label]]` that shows a picture, a player or a file card. */
export function isPictureTarget(target) {
  const ext = EXTENSION_RE.exec(target.split('#')[0].trim())?.[1].toLowerCase();
  return Boolean(ext) && !TEXT_EMBEDS.has(ext);
}
const EMBED_RE = /!\[\[([^\]|\n]+)(?:\|[^\]\n]*)?\]\]/g;
/** An address the preview shows a picture from: nothing from the web. */
export const isLocalAddress = (href) => !/^[a-z][a-z0-9+.-]*:|^\/|^\\/i.test(href);

/** The pictures on a line, as `{from, to}`. */
export function pictureRanges(state, lineNo) {
  const line = state.doc.line(lineNo);
  // A table of contents or breadcrumb is one object, like a picture.
  if (NAV_LINE.test(line.text)) return [{ from: line.from, to: line.to }];
  if (!line.text.includes('![')) return [];
  const found = [];
  const code = [];
  treeTo(state, line.to).iterate({
    from: line.from,
    to: line.to,
    enter(node) {
      if (/^(InlineCode|FencedCode|CodeBlock)$/.test(node.name)) code.push(node);
      if (node.name !== 'Image' || node.from < line.from || node.to > line.to) return;
      const url = node.node.getChild('URL');
      if (url && isLocalAddress(state.sliceDoc(url.from, url.to).replace(/^<|>$/g, ''))) {
        found.push({ from: node.from, to: node.to });
      }
    },
  });
  for (const m of line.text.matchAll(EMBED_RE)) {
    const from = line.from + m.index;
    // A copy of a block is one object too.
    if ((isPictureTarget(m[1]) || BLOCK_TARGET_RE.test(m[1])) && !code.some((c) => from >= c.from && from < c.to)) {
      found.push({ from, to: from + m[0].length });
    }
  }
  return found;
}

/** A line that is one picture and nothing else. */
export function isPictureLine(state, lineNo) {
  const line = state.doc.line(lineNo);
  const pictures = pictureRanges(state, lineNo);
  return pictures.length === 1 && line.text.trim() === state.sliceDoc(pictures[0].from, pictures[0].to);
}

/** The line with text before (`dir` < 0) or after line `n`, over one blank line at most. */
function neighbour(state, n, dir) {
  const { doc } = state;
  for (let m = n + dir, i = 0; i < 2 && m >= 1 && m <= doc.lines; m += dir, i++) {
    if (doc.line(m).from < bodyStart(state)) return null;
    if (doc.line(m).text.trim()) return doc.line(m);
  }
  return null;
}

const goTo = (pos) => ({ selection: EditorSelection.cursor(pos), scrollIntoView: true, userEvent: 'select' });

/** Take a picture out; one that is a block takes its line and a blank line with it. */
function removePicture(state, line, picture, forward) {
  const { doc } = state;
  if (!isPictureLine(state, line.number)) {
    return edit(change(picture.from, picture.to), picture.from, forward ? 'delete.forward' : 'delete');
  }
  const body = bodyStart(state);
  let above = line.number - 1;
  if (above >= 2 && !doc.line(above).text.trim()) above--;
  if (above >= 1 && doc.line(above).from >= body) {
    const from = doc.line(above).to;
    return edit(change(from, line.to), from, 'delete');
  }
  let below = line.number + 1;
  while (below <= doc.lines && !doc.line(below).text.trim()) below++;
  const to = below <= doc.lines ? doc.line(below).from : doc.length;
  return edit(change(line.from, to), line.from, 'delete');
}

/**
 * Where a pasted or dropped picture goes: on a line of its own, apart from the text around it.
 * Returns `{from, to, insert, end}`, `end` being after the last picture.
 */
export function pictureInsert(state, from, to, links) {
  const { doc } = state;
  const first = doc.lineAt(from);
  const last = doc.lineAt(to);
  let at = from;
  let before = first.text.slice(0, from - first.from);
  const after = last.text.slice(to - last.from);
  const plain = { from, to, insert: links.join('\n\n'), end: from + links.join('\n\n').length };
  if (isRawLine(state, first.number)) return plain;
  const info = blockInfo(first.text);
  let indent = '';
  if (LIST_TYPES.has(info.type)) indent = info.quote + ' '.repeat(info.indent.length + (info.marker.length + 1));
  else if (info.quote) indent = info.quote;
  const rest = first.text.slice(info.contentFrom, from - first.from);
  let head = '';
  const blankLine = indent.trimEnd();
  if (before.trim() && (rest.trim() || !info.contentFrom)) {
    while (at > first.from && /[ \t]/.test(doc.sliceString(at - 1, at))) at--;
    head = `\n${blankLine}\n${indent}`;
  } else if (!before.trim() && first.number > 1 && takesLazyText(state, first.number - 1)) {
    head = '\n';
  }
  const body = links.join(`\n${blankLine}\n${indent}`);
  let tail = '';
  let end = to;
  if (after.trim()) {
    while (/[ \t]/.test(doc.sliceString(end, end + 1))) end++;
    tail = `\n${blankLine}\n${indent}`;
  } else if (to === last.to && last.number < doc.lines && isPlainText(state, last.number + 1)) {
    tail = '\n';
  }
  return { from: at, to: end, insert: head + body + tail, end: at + head.length + body.length };
}

// ---------------------------------------------------------------------------
// Deleting
// ---------------------------------------------------------------------------

/** A line that starts with HTML that is not a tag around words. */
const BLOCK_HTML = /^\s*<(?!u>|\/u>|span\b|\/span>)/;
const change = (from, to, insert = '') => ({ from, to, insert });
const edit = (changes, anchor, userEvent) => ({
  changes,
  selection: EditorSelection.cursor(anchor),
  scrollIntoView: true,
  userEvent,
  annotations: isolateHistory.of('full'),
});
const NOTHING = {};

const isBlank = (line) => !line.text.trim();

/** A line of ordinary text, which Markdown would join with another one next to it. */
function isPlainText(state, lineNo) {
  const { text } = state.doc.line(lineNo);
  if (!text.trim() || blockInfo(text).type !== 'paragraph') return false;
  return !/^\s*(\||\$\$|```|~~~)/.test(text) && !BLOCK_HTML.test(text) && !isRawLine(state, lineNo);
}

/** Whether a paragraph right after this line would become part of it. */
function takesLazyText(state, lineNo) {
  const line = state.doc.line(lineNo);
  if (line.from < bodyStart(state) || isBlank(line)) return false;
  const { type } = blockInfo(line.text);
  return type !== 'heading' && type !== 'hr' && !isRawLine(state, lineNo);
}

/** How far a nested list item moves left: to the indent of the list around it. */
function outerIndent(state, lineNo, indent) {
  for (let n = lineNo - 1; n >= 1; n--) {
    const info = blockInfo(state.doc.line(n).text);
    if (!LIST_TYPES.has(info.type)) {
      if (isBlank(state.doc.line(n))) continue;
      break;
    }
    if (info.indent.length < indent.length) return info.indent;
  }
  return '';
}

/** Turn the block of `line` into the one around it: an outer list level, else plain text. */
function unmark(state, line, info) {
  const quoteEnd = line.from + info.quote.length;
  const contentFrom = line.from + info.contentFrom;
  if (LIST_TYPES.has(info.type) && info.indent) {
    const to = quoteEnd + info.indent.length;
    const indent = outerIndent(state, line.number, info.indent);
    return edit(change(quoteEnd, to, indent), contentFrom - info.indent.length + indent.length, 'delete.dedent');
  }
  // Inside a quote the list or heading mark goes first, then one `>` at a time.
  if (info.quote && info.type !== 'quote') {
    return edit(change(quoteEnd, contentFrom), quoteEnd, 'delete.format');
  }
  if (info.type === 'quote') {
    const rest = info.quote.replace(/>[ \t]?$/, '');
    if (rest.trim()) return edit(change(line.from, contentFrom, rest), line.from + rest.length, 'delete.format');
  }
  // Plain text now: blank lines keep Markdown from joining it to its neighbours.
  const before = line.number > 1 && takesLazyText(state, line.number - 1) ? '\n' : '';
  const changes = [change(line.from, contentFrom, before)];
  if (line.number < state.doc.lines && line.to > contentFrom && isPlainText(state, line.number + 1)) {
    changes.push(change(line.to, line.to, '\n'));
  }
  return edit(changes, line.from + before.length, 'delete.format');
}

/** Marks that may begin or end with a space. */
const NO_SPACE_RULE = new Set(['Link', 'InlineCode', 'Underline', 'Color']);

/** Delete the visible character from `a` to `b` without leaving a mark on its own behind. */
function deleteChar(state, spans, a, b, cursorAfter) {
  // The whole of a span's text: its marks go with it.
  for (;;) {
    const span = spans.find((s) => s.open.to === a && s.close.from === b);
    if (!span) break;
    a = span.open.from;
    b = span.close.to;
  }
  const text = state.sliceDoc(a, b);
  const space = (from, to) => from < to && /^[ \t]+$/.test(state.sliceDoc(from, to));
  // Bold text can't begin or end with a space: the space moves outside the marks.
  for (const s of spans) {
    if (NO_SPACE_RULE.has(s.type)) continue;
    if (b === s.close.from && a > s.open.to) {
      const kept = state.sliceDoc(s.open.to, a);
      const tail = kept.length - kept.trimEnd().length;
      if (tail && kept.trim()) {
        const changes = [change(a - tail, b), change(s.close.to, s.close.to, kept.slice(-tail))];
        // The cursor stays after the space, which is now outside.
        return edit(changes, s.close.to - (b - (a - tail)) + tail, 'delete');
      }
    }
    if (a === s.open.to && b < s.close.from) {
      let n = 0;
      while (space(b + n, b + n + 1)) n++;
      if (n && b + n < s.close.from) {
        const changes = [change(s.open.from, s.open.from, state.sliceDoc(b, b + n)), change(a, b + n)];
        return edit(changes, a + n, 'delete');
      }
    }
  }
  // The cursor keeps its place in what is left, also where marks before it go too.
  const at = cursorAfter ?? a;
  return text ? edit(change(a, b), at <= a ? at : Math.max(a, at - (b - a)), 'delete') : null;
}

/** `from`..`to` as deletions that keep half-selected pairs of marks whole. */
export function cleanDelete(state, from, to) {
  const spans = inlineSpans(state, from, to);
  // The tags of a coloured block are kept whole, or go with all of its content.
  const { doc } = state;
  for (const w of colorWrappers(doc)) {
    // With the blank line outside each tag: text never ends up on a tag's line.
    const above = w.open > 2 && !doc.line(w.open - 1).text.trim() ? doc.line(w.open - 1).from - 1 : doc.line(w.open).from;
    const below = w.close + 1 < doc.lines && !doc.line(w.close + 1).text.trim() ? doc.line(w.close + 1).to + 1 : doc.line(w.close).to;
    const open = { from: above, to: doc.line(w.first).from };
    const close = { from: doc.line(w.last).to, to: below };
    if (from < close.to && to > open.from) spans.push({ type: 'Wrapper', open, close });
  }
  const keep = [];
  let start = from;
  let end = to;
  for (const s of spans) {
    if (s.type === 'Link' && !(from <= s.open.from && to >= s.close.to) && from < s.close.to && to > s.open.from) {
      if (to > s.close.from) keep.push(s.close);
      if (from < s.open.to) keep.push(s.open);
      continue;
    }
    const inside = from >= s.open.to && to <= s.close.from;
    // All of the text of a span: the marks go too.
    if (from <= s.open.to && to >= s.close.from && from < s.close.to && to > s.open.from) {
      start = Math.min(start, s.open.from);
      end = Math.max(end, s.close.to);
      continue;
    }
    if (inside) continue;
    for (const mark of [s.open, s.close]) {
      if (from < mark.to && to > mark.from) keep.push(mark);
    }
  }
  keep.sort((x, y) => x.from - y.from);
  const changes = [];
  let at = start;
  for (const mark of keep) {
    if (mark.from > at) changes.push(change(at, Math.min(mark.from, end)));
    at = Math.max(at, mark.to);
  }
  if (at < end) changes.push(change(at, end));
  return { changes, from: start };
}

function deleteSelection(state) {
  const { from, to } = state.selection.main;
  if (from < bodyStart(state)) return NOTHING;
  const clean = cleanDelete(state, from, to);
  if (clean.changes.length === 1 && clean.changes[0].from === from && clean.changes[0].to === to) return null;
  return edit(clean.changes, clean.from, 'delete.selection');
}

export function pageBackspace(state) {
  if (state.readOnly) return null;
  const sel = state.selection.main;
  if (!sel.empty) return deleteSelection(state);
  const special = toggleBackspace(state) ?? tableBackspace(state);
  if (special) return special;
  const { doc } = state;
  const body = bodyStart(state);
  const line = doc.lineAt(sel.head);
  if (sel.head <= body) return NOTHING;
  const pictures = pictureRanges(state, line.number);
  const behind = pictures.find((p) => p.to === sel.head);
  if (behind) return removePicture(state, line, behind, false);
  if (!line.text.slice(0, sel.head - line.from).trim() && !isRawLine(state, line.number)) {
    const above = neighbour(state, line.number, -1);
    // Never join text onto a picture's line: go there, so the next press removes the picture.
    if (above && (isPictureLine(state, above.number) || isPictureLine(state, line.number))) {
      return goTo(above.to);
    }
  }
  const spans = inlineSpans(state, sel.head);
  const marks = marksOf(spans);
  const pos = skipMarks(marks, sel.head, -1);
  const info = blockInfo(line.text);
  const contentFrom = line.from + info.contentFrom;

  if (info.type === 'hr' && sel.head === line.to) {
    return edit(change(line.from, line.to), line.from, 'delete');
  }
  if (info.contentFrom && pos === contentFrom && !isRawLine(state, line.number)) {
    if (isCalloutLine(doc, line.number)) return null;
    // The title is the page's name, not a block to turn into text.
    if (line.number === titleLineNumber(state)) return NOTHING;
    return unmark(state, line, info);
  }
  const wrapper = wrapperAt(doc, line.number);
  // At the start of a coloured block the colour goes.
  if (wrapper && pos === line.from && line.number === wrapper.first) {
    const open = doc.line(wrapper.open);
    return edit(unwrapChanges(state, wrapper), open.from, 'delete.format');
  }
  if (pos === line.from) {
    if (line.number === 1 || line.from <= body) return NOTHING;
    const prev = doc.line(line.number - 1);
    if (prev.from >= body && blockInfo(prev.text).type === 'hr') {
      return edit(change(prev.from, line.from), prev.from, 'delete');
    }
    // Over the blank line between two blocks: back to the end of the one above.
    if (isBlank(prev) && prev.from > body && !isRawLine(state, line.number)) {
      const above = doc.line(line.number - 2);
      const joinable = above.from >= body && !isBlank(above) && blockInfo(above.text).type !== 'hr'
        && !isRawLine(state, above.number) && !BLOCK_HTML.test(above.text) && !above.text.startsWith('$$');
      if (joinable) return edit(change(above.to, line.from), above.to, 'delete');
      // Text is never joined onto a closing tag, which would take it into that block.
      if (/^<\/(div|details)>\s*$/.test(above.text)) {
        if (isBlank(line)) return edit(change(prev.from, line.from), above.to, 'delete');
        const ended = wrapperAt(doc, above.number);
        return ended ? goTo(doc.line(ended.last).to) : NOTHING;
      }
    }
    return pos === sel.head ? null : edit(change(line.from - 1, line.from), line.from - 1, 'delete');
  }
  const a = cluster(state, pos, -1);
  const touched = pos !== sel.head || marks.some((m) => m.to === a || m.from === pos);
  return touched ? deleteChar(state, spans, a, pos) : null;
}

export const pageDelete = (state) => besideId(state, forwardDelete) ?? pastId(state);

/** Delete at the end of a line with an id: the default would delete the hidden id, not the break. */
function pastId(state) {
  const sel = state.selection.main;
  const line = state.doc.lineAt(sel.head);
  if (state.readOnly || !sel.empty || line.number === state.doc.lines || idAt(state.doc, line.number)?.from !== sel.head) return null;
  return { changes: { from: line.to, to: line.to + 1 }, selection: { anchor: sel.head }, userEvent: 'delete.forward' };
}

function forwardDelete(state) {
  if (state.readOnly) return null;
  const sel = state.selection.main;
  if (!sel.empty) return deleteSelection(state);
  const special = toggleDelete(state) ?? tableDelete(state);
  if (special) return special;
  const { doc } = state;
  const line = doc.lineAt(sel.head);
  if (sel.head < bodyStart(state)) return NOTHING;
  const ahead = pictureRanges(state, line.number).find((p) => p.from === sel.head);
  if (ahead) return removePicture(state, line, ahead, true);
  if (!line.text.slice(sel.head - line.from).trim() && line.text.trim()) {
    const below = neighbour(state, line.number, 1);
    if (below && (isPictureLine(state, below.number) || isPictureLine(state, line.number))) {
      return goTo(below.from);
    }
  }
  const spans = inlineSpans(state, sel.head);
  const marks = marksOf(spans);
  const pos = skipMarks(marks, sel.head, 1);
  if (pos === line.to && wrapperAt(doc, line.number)?.last === line.number) return NOTHING;
  if (pos === line.to) {
    if (line.number === doc.lines) return pos === sel.head ? null : NOTHING;
    const next = doc.line(line.number + 1);
    const info = blockInfo(next.text);
    if (info.type === 'hr') return edit(change(line.to, next.to), sel.head, 'delete.forward');
    // The next block's mark is hidden: it joins as text.
    if (info.contentFrom && !isRawLine(state, next.number) && !isCalloutLine(doc, next.number)) {
      return edit(change(line.to, next.from + info.contentFrom), sel.head, 'delete.forward');
    }
    return pos === sel.head ? null : edit(change(pos, pos + 1), sel.head, 'delete.forward');
  }
  const b = cluster(state, pos, 1);
  const touched = pos !== sel.head || marks.some((m) => m.from === b || m.to === pos);
  return touched ? deleteChar(state, spans, pos, b, sel.head < pos ? sel.head : pos) : null;
}

// ---------------------------------------------------------------------------
// Enter
// ---------------------------------------------------------------------------

/** An empty block after `line`, with the blank lines Markdown needs around it. */
function blockAfter(state, line) {
  const { doc } = state;
  const next = line.number < doc.lines ? doc.line(line.number + 1) : null;
  if (!next) return edit(change(line.to, line.to, '\n\n'), line.to + 2, 'input');
  if (!isBlank(next)) {
    const insert = isPlainText(state, next.number) ? '\n\n\n' : '\n\n';
    return edit(change(line.to, line.to, insert), line.to + 2, 'input');
  }
  if (next.number === doc.lines) return edit(change(next.from, next.from, '\n'), next.from + 1, 'input');
  const second = doc.line(next.number + 1);
  // There is an empty line waiting already.
  if (isBlank(second)) return { selection: EditorSelection.cursor(second.from), scrollIntoView: true, userEvent: 'select' };
  return edit(change(next.from, next.from, '\n\n'), next.from + 1, 'input');
}

/** The ordered items after `line` in the same list, numbered on from `number`. */
function renumber(state, line, info, number) {
  const changes = [];
  for (let n = line.number + 1; n <= state.doc.lines; n++) {
    const next = state.doc.line(n);
    const other = blockInfo(next.text);
    if (other.quote !== info.quote) break;
    if (other.indent !== undefined && other.indent.length > info.indent.length) continue;
    if (other.type !== 'ordered' || other.indent !== info.indent) break;
    const at = next.from + info.quote.length + info.indent.length;
    changes.push(change(at, at + String(other.number).length, String(number++)));
  }
  return changes;
}

export const pageEnter = (state) => besideId(state, enter);

function enter(state) {
  if (state.readOnly) return null;
  const sel = state.selection.main;
  if (!sel.empty) return null;
  const toggled = toggleEnter(state);
  if (toggled) return toggled;
  const { doc } = state;
  let pos = sel.head;
  const line = doc.lineAt(pos);
  if (pos < bodyStart(state)) return NOTHING;
  if (NAV_LINE.test(line.text)) {
    return pos === line.from ? edit(change(pos, pos, '\n\n'), pos, 'input') : blockAfter(state, line);
  }
  if (isRawLine(state, line.number) || isCalloutLine(doc, line.number)) return null;
  const info = blockInfo(line.text);
  if (info.type === 'hr') {
    return pos === line.from
      ? edit(change(pos, pos, '\n'), pos + 1, 'input')
      : edit(change(line.to, line.to, '\n'), line.to + 1, 'input');
  }
  const contentFrom = line.from + info.contentFrom;
  pos = Math.max(pos, contentFrom);

  // Outside the marks at either end of a span, so none of them ends up alone on a line.
  const spans = inlineSpans(state, pos);
  for (let again = true; again;) {
    again = false;
    for (const s of spans) {
      if (pos === s.close.from) { pos = s.close.to; again = true; }
      else if (pos === s.open.to) { pos = s.open.from; again = true; }
    }
  }
  // In the middle of a span: close it here and open it again on the new line.
  const around = spans.filter((s) => s.type !== 'Link' && pos > s.open.to && pos < s.close.from)
    .sort((x, y) => x.open.from - y.open.from);
  const closeMarks = [...around].reverse().map((s) => state.sliceDoc(s.close.from, s.close.to)).join('');
  const openMarks = around.map((s) => state.sliceDoc(s.open.from, s.open.to)).join('');
  const split = (between) => {
    let from = pos;
    let to = pos;
    while (from > contentFrom && /[ \t]/.test(doc.sliceString(from - 1, from))) from--;
    while (to < line.to && /[ \t]/.test(doc.sliceString(to, to + 1))) to++;
    const insert = closeMarks + between + openMarks;
    return { changes: change(from, to, insert), anchor: from + insert.length };
  };

  const empty = !line.text.slice(info.contentFrom).trim();
  if (LIST_TYPES.has(info.type) || info.type === 'quote') {
    if (empty) return unmark(state, line, info);
    let marker = info.quote;
    let after = [];
    if (LIST_TYPES.has(info.type)) {
      const number = info.type === 'ordered' ? info.number + 1 : null;
      const ordered = /^(\d+)([.)])$/.exec(info.marker ?? '');
      const bullet = number !== null ? `${number}${info.delimiter}`
        : ordered ? `${Number(ordered[1]) + 1}${ordered[2]}` : info.marker;
      marker += `${info.indent}${bullet} ${info.type === 'task' ? '[ ] ' : ''}`;
      if (number !== null) after = renumber(state, line, info, number + 1);
    }
    const s = split(`\n${marker}`);
    return edit([s.changes, ...after], s.anchor, 'input');
  }

  if (info.type === 'heading') {
    if (pos === contentFrom && !empty) return edit(change(line.from, line.from, '\n'), pos + 1, 'input');
    if (pos === line.to) return blockAfter(state, line);
    const s = split('\n');
    const changes = [s.changes];
    if (line.number < doc.lines && isPlainText(state, line.number + 1)) changes.push(change(line.to, line.to, '\n'));
    return edit(changes, s.anchor, 'input');
  }

  if (empty) return null;
  const wrapper = wrapperAt(doc, line.number);
  if (pos === line.from) return edit(change(pos, pos, '\n\n'), pos + 2, 'input');
  // After a coloured block comes an ordinary one; split in the middle, both keep the colour.
  if (wrapper && pos === line.to && line.number === wrapper.last) return blockAfter(state, doc.line(wrapper.close));
  if (pos === line.to) return blockAfter(state, line);
  const s = split(wrapper ? `\n\n</div>\n\n<div class="${wrapper.cls}">\n\n` : '\n\n');
  return edit(s.changes, s.anchor, 'input');
}

/** Take the tags of a coloured block away, with the blank lines inside them. */
function unwrapChanges(state, w) {
  const { doc } = state;
  const inside = doc.sliceString(doc.line(w.first).from, doc.line(w.last).to);
  return change(doc.line(w.open).from, doc.line(w.close).to, inside);
}

// ---------------------------------------------------------------------------
// Nesting
// ---------------------------------------------------------------------------

/**
 * Tab and Shift+Tab on a list item: one level in, under the item above, or out to the list
 * around it. The item goes with what is nested in it. An item goes in only as far as Markdown
 * reads it as nested: to where the text of the item above begins.
 */
export function pageTab(state, dir) {
  const list = listTab(state, dir);
  // What no list takes goes into the toggle before it, or out of the one it is in.
  if (list && list.changes) return list;
  return toggleTab(state, dir) ?? list;
}

function listTab(state, dir) {
  if (state.readOnly || !state.selection.main.empty) return null;
  const { doc } = state;
  const head = state.selection.main.head;
  const line = doc.lineAt(head);
  const info = blockInfo(line.text);
  if (!LIST_TYPES.has(info.type) || info.quote || isRawLine(state, line.number)) return null;
  const width = info.indent.length;
  let indent = null;
  let number = 1;
  if (dir < 0) {
    if (!width) return NOTHING;
    indent = outerIndent(state, line.number, info.indent);
  } else {
    for (let n = line.number - 1; n >= 1; n--) {
      const { text } = doc.line(n);
      if (!text.trim()) continue;
      const other = blockInfo(text);
      const depth = /^[ \t]*/.exec(text)[0].length;
      if (!LIST_TYPES.has(other.type)) {
        if (depth > width) continue;
        break;
      }
      if (other.indent.length > width) {
        // The last item already nested: go in beside it.
        indent ??= other.indent;
        if (other.type === 'ordered' && other.indent === indent && number === 1) number = other.number + 1;
        continue;
      }
      if (other.indent.length === width) {
        indent ??= ' '.repeat(width + (other.type === 'ordered' ? String(other.number).length + 2 : 2));
      } else indent = null;
      break;
    }
    if (indent === null || indent.length <= width) return NOTHING;
  }
  const delta = indent.length - width;
  const changes = [];
  let landed = number;
  if (info.type === 'ordered') {
    const at = line.from + width;
    let next = number;
    if (dir < 0) {
      for (let n = line.number - 1; n >= 1; n--) {
        const other = blockInfo(doc.line(n).text);
        if (other.type !== 'ordered' || other.indent.length < indent.length) break;
        if (other.indent === indent) {
          next = other.number + 1;
          break;
        }
      }
    }
    changes.push(change(at, at + String(info.number).length, String(next)));
    landed = next;
  }
  for (let n = line.number; n <= doc.lines; n++) {
    const next = doc.line(n);
    if (n > line.number && next.text.trim() && /^[ \t]*/.exec(next.text)[0].length <= width) break;
    if (!next.text.trim()) continue;
    changes.push(delta > 0 ? change(next.from, next.from, ' '.repeat(delta)) : change(next.from, next.from - delta));
  }
  // The items that follow: after it in the list it joins, or closing the gap it left.
  if (info.type === 'ordered') {
    changes.push(...(dir < 0 ? renumber(state, line, { ...info, indent }, landed + 1) : renumber(state, line, info, info.number)));
  }
  const set = state.changes(changes);
  return {
    changes: set,
    selection: EditorSelection.cursor(set.mapPos(head, 1)),
    scrollIntoView: true,
    userEvent: 'input.indent',
    annotations: isolateHistory.of('full'),
  };
}

// ---------------------------------------------------------------------------
// Typing
// ---------------------------------------------------------------------------

/** What typing `text` over `from`..`to` does besides inserting it; null when nothing. */
export const pageInput = (state, from, to, text) => besideId(state, (s) => input(s, from, to, text));

function input(state, from, to, text) {
  if (state.readOnly) return null;
  const { doc } = state;
  if (from < bodyStart(state)) return NOTHING;
  if (from !== to) {
    const clean = cleanDelete(state, from, to);
    if (clean.changes.length === 1 && clean.changes[0].from === from && clean.changes[0].to === to) return null;
    const first = clean.changes[0]?.from ?? clean.from;
    const changes = clean.changes.length
      ? clean.changes.map((c, i) => (i ? c : change(c.from, c.to, text)))
      : [change(first, first, text)];
    return edit(changes, first + text.length, 'input.type');
  }
  const line = doc.lineAt(from);
  const before = line.text.slice(0, from - line.from);
  const after = line.text.slice(from - line.from);

  // Typing beside a picture that is a block of its own starts a new paragraph.
  if ((line.text.includes('![') || NAV_LINE.test(line.text)) && text.trim() && isPictureLine(state, line.number)) {
    if (!after.trim()) {
      const tail = line.number < doc.lines && isPlainText(state, line.number + 1) ? '\n' : '';
      return edit(change(line.to, line.to, `\n\n${text}${tail}`), line.to + 2 + text.length, 'input.type');
    }
    if (!before.trim()) {
      const head = line.number > 1 && takesLazyText(state, line.number - 1) ? '\n' : '';
      return edit(change(line.from, line.from, `${head}${text}\n\n`), line.from + head.length + text.length, 'input.type');
    }
  }
  if (text === ' ' && !after.trim()) {
    const box = /^((?:[ \t]*(?:[-*+]|\d{1,9}[.)])[ \t]+)?)([ \t]*)\[[ ]?\]$/.exec(before);
    if (box && !isRawLine(state, line.number)) {
      const at = line.from + box[1].length + box[2].length;
      const mark = box[1] ? '[ ] ' : '- [ ] ';
      return edit(change(at, line.to, mark), at + mark.length, 'input.format');
    }
  }
  if (text === '-' && before === '--' && !after && !isRawLine(state, line.number)) {
    const gap = line.number > 1 && takesLazyText(state, line.number - 1) ? '\n' : '';
    const next = line.number < doc.lines ? doc.line(line.number + 1) : null;
    // The cursor moves on to an empty line under the divider.
    const room = next && isBlank(next) ? '' : '\n';
    const insert = `${gap}---${room}`;
    return edit(change(line.from, line.to, insert), line.from + gap.length + 4, 'input.format');
  }
  if (text === '`' && /^[ \t]*``$/.test(before) && !after && !isRawLine(state, line.number)) {
    const indent = before.slice(0, -2);
    const insert = `\`\n${indent}\n${indent}\`\`\``;
    return edit(change(from, from, insert), from + 2 + indent.length, 'input.format');
  }
  if (blockInfo(line.text).type === 'hr' && !isRawLine(state, line.number)) {
    return from === line.from
      ? edit(change(from, from, `${text}\n`), from + text.length, 'input.type')
      : edit(change(line.to, line.to, `\n${text}`), line.to + 1 + text.length, 'input.type');
  }
  if (/^[ \t]+$/.test(text)) {
    // A space at the edge of bold text goes outside it, or the marks would stop working.
    const spans = inlineSpans(state, from).filter((s) => !NO_SPACE_RULE.has(s.type));
    let pos = from;
    for (let s; (s = spans.find((x) => x.close.from === pos && x.open.to < from));) pos = s.close.to;
    if (pos === from) {
      for (let s; (s = spans.find((x) => x.open.to === pos && x.close.from > from));) pos = s.open.from;
    }
    if (pos !== from) return edit(change(pos, pos, text), pos < from ? from + text.length : pos + text.length, 'input.type');
  }
  return null;
}

// ---------------------------------------------------------------------------
// Moving
// ---------------------------------------------------------------------------

/** Left and Right step over hidden marks as if they weren't there. */
export function pageMove(state, dir, extend = false) {
  const sel = state.selection.main;
  if (!sel.empty && !extend) return null;
  const step = !extend && titleStep(state, dir);
  if (step) return step;
  const { doc } = state;
  const head = sel.head;
  const line = doc.lineAt(head);
  const info = blockInfo(line.text);
  const contentFrom = line.from + info.contentFrom;
  let target = null;
  const picture = pictureRanges(state, line.number).find((p) => (dir < 0 ? p.to === head : p.from === head));
  if (picture) {
    target = dir < 0 ? picture.from : picture.to;
  } else if (dir < 0 && info.contentFrom && info.type !== 'hr' && head === contentFrom
    && !isRawLine(state, line.number) && !isCalloutLine(doc, line.number)) {
    target = line.number > 1 && line.from - 1 >= bodyStart(state) ? line.from - 1 : head;
  } else {
    const marks = marksOf(inlineSpans(state, head));
    const past = skipMarks(marks, head, dir);
    if (past === head) return null;
    const stop = dir < 0 ? (past === contentFrom) : past === doc.length;
    target = stop ? past : cluster(state, past, dir);
  }
  if (target < bodyStart(state)) target = head;
  return {
    selection: extend ? EditorSelection.range(sel.anchor, target) : EditorSelection.cursor(target),
    scrollIntoView: true,
    userEvent: 'select',
  };
}

// ---------------------------------------------------------------------------
// Keeping the cursor and the keys out of the front matter and the marks
// ---------------------------------------------------------------------------

/** Marks a transaction of this filter's own. */
const fromFilter = Annotation.define();

export const pageFilter = EditorState.transactionFilter.of((tr) => {
  if (tr.annotation(fromFilter)) return tr;
  let { selection } = tr;
  // Deleting and typing never halve the tags of a toggle.
  if (tr.docChanged && isHandEdit(tr) && !tr.annotation(blockEdit)) {
    const changes = [];
    tr.changes.iterChanges((from, to, _a, _b, inserted) => changes.push({ from, to, insert: inserted.toString() }));
    const safe = guardChanges(tr.startState, changes);
    if (safe) {
      const at = safe.length ? safe[0].from + safe[0].insert.length : tr.startState.selection.main.head;
      const set = tr.startState.changes(safe);
      return {
        changes: set,
        selection: { anchor: Math.min(at, set.newLength) },
        annotations: [Transaction.userEvent.of(tr.annotation(Transaction.userEvent))],
        scrollIntoView: true,
      };
    }
  }
  const oldBody = frontMatter(tr.startState);
  // Only what is typed or deleted here: reloads, undo and co-editing may change anything.
  if (tr.docChanged && oldBody && (tr.isUserEvent('input') || tr.isUserEvent('delete') || tr.isUserEvent('move'))) {
    const allowed = [];
    let blocked = false;
    let glued = false;
    tr.changes.iterChanges((from, to, _a, _b, inserted) => {
      if (from < oldBody.bodyFrom) blocked = true;
      else {
        if (oldBody.open && from === oldBody.bodyFrom && inserted.length && inserted.line(1).length) glued = true;
        allowed.push({ from, to, insert: inserted });
      }
    });
    const keep = { annotations: [fromFilter.of(true), Transaction.userEvent.of(tr.annotation(Transaction.userEvent))] };
    if (blocked) return tr.isUserEvent('input.replace.all') ? { changes: allowed, ...keep } : [];
    // Nothing but the closing line so far: what is typed starts a line of its own.
    if (glued) {
      const at = oldBody.bodyFrom;
      const insert = `\n${allowed[0].insert.toString()}`;
      return { changes: { from: at, insert }, selection: { anchor: at + insert.length }, ...keep };
    }
  }
  const { newDoc } = tr;
  // In a toggle: the blank lines that let Markdown read its content, and no hidden cursor line.
  if (tr.docChanged && (tr.isUserEvent('input') || tr.isUserEvent('delete')) && toggles(newDoc).length) {
    const ranges = [];
    tr.changes.iterChanges((_a, _b, from, to) => ranges.push([from, to]));
    const loose = tr.annotation(blockEdit) ? [] : loosen(tr.startState, newDoc, ranges);
    if (loose.length) {
      return [tr, { changes: loose, sequential: true, annotations: fromFilter.of(true) }];
    }
    const { head } = tr.newSelection.main;
    const shown = !isSourced(tr.startState, head, head) && keepLineShown(newDoc, head);
    if (shown) {
      return [tr, { changes: shown.changes, selection: { anchor: shown.anchor }, sequential: true, annotations: fromFilter.of(true) }];
    }
  }
  const body = bodyStart({ doc: newDoc, facet: (f) => tr.startState.facet(f) });
  const next = selection ?? tr.newSelection;
  const clamp = (pos) => Math.max(pos, body);
  let changed = false;
  const moved = !tr.docChanged && selection;
  const before = tr.startState.selection.main.head;
  /** A click or an arrow key never stops on the hidden tags of a coloured block. */
  const outside = (pos) => {
    let at = pos;
    for (let i = 0; i < 4; i++) {
      const n = newDoc.lineAt(at).number;
      if (!isWrapperLine(newDoc, n)) break;
      const w = wrapperAt(newDoc, n);
      const up = at < before;
      if (n < w.first) at = up && w.open > 1 && newDoc.line(w.open).from > body ? newDoc.line(w.open).from - 1 : newDoc.line(w.first).from;
      else at = !up && w.close < newDoc.lines && at > before ? newDoc.line(w.close).to + 1 : newDoc.line(w.last).to;
    }
    return at;
  };
  const ranges = next.ranges.map((range) => {
    let anchor = clamp(range.anchor);
    let head = clamp(range.head);
    if (moved) {
      const empty = anchor === head;
      const walking = (tr.isUserEvent('select') && !tr.isUserEvent('select.search'));
      head = outside(head);
      if (empty && !isSourced(tr.startState, head, head)) head = outsideTags(tr.startState, head, before, walking);
      anchor = empty ? head : outside(anchor);
    } else if (tr.docChanged && anchor === head && toggles(newDoc).length && !isSourced(tr.startState, head, head)
      && (tr.isUserEvent('input') || tr.isUserEvent('delete') || tr.isUserEvent('move'))) {
      // A command that left the cursor on a tag: to the title beside it.
      const n = newDoc.lineAt(head).number;
      const t = toggleOfSummary(newDoc, n);
      if (t) anchor = head = Math.max(t.titleFrom, Math.min(t.titleTo, head));
      else if (isTagLine(newDoc, n)) {
        const tag = toggles(newDoc).filter((x) => x.open <= n && x.close >= n).pop();
        anchor = head = n < tag.first || tag.first > tag.last ? tag.titleTo : newDoc.line(tag.last).to;
      }
    }
    // A click or an arrow key never stops in front of a hidden block mark.
    if (!tr.docChanged && selection && anchor === head) {
      const line = newDoc.lineAt(head);
      const info = blockInfo(line.text);
      if (info.type !== 'hr' && head - line.from < info.contentFrom
        && !isRawLine(tr.startState, line.number) && !isCalloutLine(newDoc, line.number)) {
        anchor = head = line.from + info.contentFrom;
      }
    }
    if (anchor === range.anchor && head === range.head) return range;
    changed = true;
    return EditorSelection.range(anchor, head);
  });
  if (!changed) return tr;
  return [tr, { selection: EditorSelection.create(ranges, next.mainIndex), sequential: true }];
});

// ---------------------------------------------------------------------------
// The extension
// ---------------------------------------------------------------------------

/** Up and Down go from block to block: the blank line that only separates two is no stop. */
const vertical = (forward, extend) => (view) => {
  const { state } = view;
  if (view.composing || completionStatus(state) === 'active') return false;
  const range = state.selection.main;
  if (!range.empty && !extend) return false;
  // A table next to the cursor is walked into, cell by cell.
  if (!extend) {
    const last = view.moveVertically(range, forward).head;
    if (state.doc.lineAt(last).number !== state.doc.lineAt(range.head).number || last === range.head) {
      const into = tableStep(state, forward);
      if (into) {
        view.dispatch(into);
        return true;
      }
    }
  }
  const gap = (pos) => {
    const line = state.doc.lineAt(pos);
    if (isTagLine(state.doc, line.number) && !isSourced(state, line.from, line.to)) return true;
    if (!isGapLine(state, line.number) || isRawLine(state, line.number)) return false;
    // The last lines of a note stay reachable: there is nothing to step over to.
    return forward ? state.sliceDoc(line.to).trim() !== '' : line.from > bodyStart(state);
  };
  let next = view.moveVertically(range, forward);
  if (!gap(next.head)) return false;
  for (let i = 0; i < 3 && gap(next.head); i++) {
    const further = view.moveVertically(next, forward);
    if (further.head === next.head) break;
    next = further;
  }
  view.dispatch({
    selection: extend ? EditorSelection.range(range.anchor, next.head) : EditorSelection.create([next]),
    scrollIntoView: true,
    userEvent: 'select',
  });
  return true;
};

const run = (command) => (view) => {
  if (view.composing || completionStatus(view.state) === 'active') return false;
  const spec = command(view.state);
  if (!spec) return false;
  if (spec !== NOTHING) view.dispatch(spec);
  return true;
};

/** Tells the app when the cursor or the focus leaves the title, which may name the file. */
function titleWatcher(onTitleLeave) {
  const onTitle = (state) => {
    const n = titleLineNumber(state);
    return n > 0 && state.doc.lineAt(state.selection.main.head).number === n;
  };
  return ViewPlugin.fromClass(class {
    constructor(view) {
      this.view = view;
      this.inTitle = onTitle(view.state);
      this.gone = false;
    }

    update(update) {
      if (update.docChanged || update.selectionSet) {
        const was = this.inTitle;
        this.inTitle = onTitle(update.state);
        // Only what is done here; a reload of the file is not leaving the title.
        const here = update.transactions.some((tr) => tr.annotation(Transaction.userEvent) || tr.selection);
        if (was && !this.inTitle && here) this.leave();
      }
      if (update.focusChanged && !update.view.hasFocus && this.inTitle) {
        setTimeout(() => {
          // Not when the whole window lost the focus: the title may be half typed.
          if (!this.gone && !this.view.hasFocus && document.hasFocus()) this.leave();
        }, 150);
      }
    }

    leave() {
      setTimeout(() => {
        const title = !this.gone && titleText(this.view.state);
        if (title) onTitleLeave(title);
      }, 0);
    }

    destroy() {
      this.gone = true;
    }
  });
}

export function pageExtension({ onTitleLeave } = {}) {
  return [
    pageModeFacet.of(true),
    pageSettingsField,
    Prec.highest(EditorState.readOnly.computeN([pageSettingsField], (state) => (
      state.field(pageSettingsField).locked ? [true] : []
    ))),
    Prec.highest(EditorView.editable.computeN([pageSettingsField], (state) => (
      state.field(pageSettingsField).locked ? [false] : []
    ))),
    createPageSettingsPlugin(),
    toggleState,
    // Listed before `pageFilter`, so that it sees what that one lets through.
    idFilter((tr) => tr.annotation(blockEdit)),
    pageFilter,
    pageHeaderExtension(),
    Prec.highest(keymap.of([
      { key: 'Backspace', run: run(pageBackspace) },
      { key: 'Delete', run: run(pageDelete) },
      { key: 'Enter', run: run(pageEnter) },
      { key: 'Tab', run: run((s) => pageTab(s, 1)), shift: run((s) => pageTab(s, -1)) },
      { key: 'Mod-Enter', run: run(toggleFlip) },
      { key: 'ArrowLeft', run: run((s) => pageMove(s, -1)), shift: run((s) => pageMove(s, -1, true)) },
      { key: 'ArrowUp', run: vertical(false, false), shift: vertical(false, true) },
      { key: 'ArrowDown', run: vertical(true, false), shift: vertical(true, true) },
      { key: 'ArrowRight', run: run((s) => pageMove(s, 1)), shift: run((s) => pageMove(s, 1, true)) },
      {
        // Saving also counts as leaving the title; the key itself goes on to the app.
        key: 'Mod-s',
        run: (view) => {
          const title = titleText(view.state);
          if (title && onTitleLeave) onTitleLeave(title);
          return false;
        },
      },
    ])),
    EditorView.inputHandler.of((view, from, to, text) => {
      if (view.composing || view.compositionStarted) return false;
      const spec = pageInput(view.state, from, to, text);
      if (!spec) return false;
      if (spec !== NOTHING) view.dispatch(spec);
      return true;
    }),
    onTitleLeave ? titleWatcher(onTitleLeave) : [],
  ];
}
