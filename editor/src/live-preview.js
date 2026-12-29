/**
 * Live-preview Markdown decorations for CodeMirror 6.
 *
 * Byte-for-byte lossless: raw Markdown text is always the sole source of truth.
 * Decorations only style/render lines & blocks outside the active cursor range;
 * moving the cursor into a line or block reveals its raw Markdown syntax.
 */

import { StateField, StateEffect } from '@codemirror/state';
import { Decoration, EditorView, ViewPlugin, WidgetType } from '@codemirror/view';
import { syntaxTree } from '@codemirror/language';
import { cycleHeading, insertLink, toggleInlineWrap } from './format.js';
import { blockInfo, frontMatter, isGapLine, isPictureTarget, pageModeFacet, titleLineNumber } from './page-mode.js';
import { blockSelection, detailsEnd, mathEnd, setBlockSelection, tableEnd } from './blocks.js';
import { CLASSES, NAV_LINE, colorWrappers, tagPairs, wrapperAt } from './formats.js';
import { pageTableEnd } from './tables.js';
import { boxDepth, flip, isOpen, setToggle, showSource, sourceState, toggles } from './toggles.js';
import { insertChild } from './toggle-commands.js';
import { PageTableWidget } from './table-view.js';
import { containerWidget } from './container-view.js';
import { containers } from './containers.js';
import { setTab } from './panes.js';
import { fragmentFacet, paneIdle, setPaneFocus } from './fragment.js';
import { BLOCK_TARGET_RE, idAt, isLoneId, splitId } from './blockids.js';
import { SyncedWidget } from './synced.js';
import { ButtonWidget, buttonAt } from './buttons.js';
import { BookmarkWidget, bookmarkAt } from './bookmarks.js';
import { appOf } from './app.js';
import { analyze } from './inline.js';
import {
  codeBlockPrefsField,
  getBlockPref,
  isWidgetFenceLang,
  setCodeBlockPrefEffect,
} from './code-blocks.js';
import { createCodeToolbarExtension } from './code-toolbar.js';

export const setLivePreviewModeEffect = StateEffect.define();

/** The five looks of a callout; other names (Obsidian's) share the closest one. Same table as
 *  `callout_kind` in src-tauri/src/markdown.rs. */
const CALLOUT_ALIASES = {
  tip: 'tip', hint: 'tip', success: 'tip', check: 'tip', done: 'tip',
  important: 'important', question: 'important', help: 'important', faq: 'important',
  warning: 'warning', attention: 'warning',
  caution: 'caution', danger: 'caution', error: 'caution', failure: 'caution', fail: 'caution', missing: 'caution', bug: 'caution',
};
const calloutKind = (name) => CALLOUT_ALIASES[name.toLowerCase()] || 'note';
const CALLOUT_ICONS = {
  note: '<circle cx="12" cy="12" r="10"/><path d="M12 16v-4M12 8h.01"/>',
  tip: '<path d="M9 18h6M10 22h4M15.1 14c.2-1 .7-1.7 1.4-2.5A6 6 0 1 0 6 8c0 1.3.5 2.6 1.5 3.5.8.8 1.2 1.5 1.4 2.5"/>',
  important: '<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2Z"/><path d="M12 7v3M12 13h.01"/>',
  warning: '<path d="m21.7 18-8-14a2 2 0 0 0-3.4 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.7-3Z"/><path d="M12 9v4M12 17h.01"/>',
  caution: '<path d="M7.9 2h8.2L22 7.9v8.2L16.1 22H7.9L2 16.1V7.9Z"/><path d="M12 8v4M12 16h.01"/>',
};

const HEADING_RE = /^(#{1,6})(\s+)/;
const TASK_RE = /^(\s*(?:>\s?)*)((?:[-*+]|\d+[.)])\s+)\[([ xX])\](\s?)/;
const CALLOUT_HEAD_RE = /^(\s*>\s*)\[!([A-Za-z0-9-]+)\][-+]?([^\n]*)$/;
const QUOTE_RE = /^\s*(?:>\s?)+/;
const BULLET_RE = /^(\s*(?:>\s?)*)([-*+])(\s+)/;
const HIGHLIGHT_RE = /==(?![\s=])([^=\n]*[^\s=])==/g;
const HR_RE = /^\s*(?:-\s*-\s*-[-\s]*|\*\s*\*\s*\*[\*\s]*|_\s*_\s*_[_\s]*)$/;
const WIKILINK_RE = /(!?)\[\[([^\]|\n]+)(?:\|([^\]\n]*))?\]\]/g;
const INLINE_MATH_RE = /(?<!\\)\$(?!\s)((?:\\\$|[^$\n])+?)(?<!\s)(?<!\\)\$/g;

function selectionTouches(state, from, to) {
  // While whole blocks are picked they all stay drawn; no Markdown shows.
  if (state.field(blockSelection, false)) return false;
  // A column or tab that is not written in has its cursor nowhere.
  if (state.field(paneIdle, false)) return false;
  for (const range of state.selection.ranges) {
    if (range.from <= to && range.to >= from) {
      return true;
    }
  }
  return false;
}

function escapeHtml(str) {
  return String(str)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

const SIMPLE_SPAN_RE = new RegExp(`&lt;span class=&quot;(${CLASSES})&quot;&gt;((?:(?!&lt;span)[\\s\\S])*?)&lt;/span&gt;`, 'g');

function renderInlineSimple(text) {
  // Lightweight safe HTML preview for table cells and <details> content.
  let out = escapeHtml(text);
  out = out.replace(/`([^`]+)`/g, '<code class="nd-inline-code">$1</code>');
  out = out.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  out = out.replace(/~~([^~]+)~~/g, '<del>$1</del>');
  out = out.replace(/(?<!\*)\*([^*\n]+)\*(?!\*)/g, '<em>$1</em>');
  // Only the exact underline and colour tags become tags again.
  for (let before = ''; before !== out;) {
    before = out;
    out = out.replace(/&lt;u&gt;([\s\S]*?)&lt;\/u&gt;/g, '<u>$1</u>')
      .replace(SIMPLE_SPAN_RE, '<span class="$1">$2</span>');
  }
  out = out.replace(
    /(!?)\[\[([^\]|]+)(?:\|([^\]]+))?\]\]/g,
    (_m, bang, target, alias) => {
      const label = alias || target;
      const cls = bang ? 'nd-embed-pill' : 'nd-wikilink';
      return `<span class="${cls}" data-wikilink="${target.trim()}">${label}</span>`;
    }
  );
  return out;
}

function renderKatexToElement(container, expr, displayMode) {
  const katex = typeof window !== 'undefined' ? window.katex : null;
  if (katex && typeof katex.renderToString === 'function') {
    try {
      container.innerHTML = katex.renderToString(expr, {
        displayMode,
        throwOnError: false,
        strict: false,
      });
      container.classList.add('nd-math-rendered');
      return;
    } catch (_err) {
      // Fall through to graceful fallback text.
    }
  }
  container.classList.add('nd-math-fallback');
  container.textContent = displayMode ? `$$\n${expr}\n$$` : `$${expr}$`;
}

// ---------------------------------------------------------------------------
// Widgets
// ---------------------------------------------------------------------------

/** A block widget's own box: CodeMirror measures it without margins, so they stay inside. */
function spaced(el) {
  const box = document.createElement('div');
  box.className = 'nd-block-space';
  box.appendChild(el);
  return box;
}

class TaskCheckboxWidget extends WidgetType {
  constructor(checked, bracketFrom, wide = false) {
    super();
    this.checked = checked;
    this.bracketFrom = bracketFrom;
    this.wide = wide;
  }

  eq(other) {
    return other.checked === this.checked && other.bracketFrom === this.bracketFrom && other.wide === this.wide;
  }

  toDOM(view) {
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.className = 'nd-task-checkbox';
    input.checked = this.checked;
    input.setAttribute('aria-label', this.checked ? 'Mark task incomplete' : 'Mark task complete');
    input.addEventListener('mousedown', (e) => {
      e.preventDefault();
      e.stopPropagation();
      const next = this.checked ? ' ' : 'x';
      view.dispatch({
        changes: { from: this.bracketFrom + 1, to: this.bracketFrom + 2, insert: next },
      });
    });
    if (!this.wide) return input;
    const box = document.createElement('span');
    box.className = 'nd-li-mark';
    box.appendChild(input);
    return box;
  }

  ignoreEvent() {
    return true;
  }
}

class TextWidget extends WidgetType {
  constructor(cls, text) {
    super();
    this.cls = cls;
    this.text = text;
  }

  eq(other) {
    return other.cls === this.cls && other.text === this.text;
  }

  toDOM() {
    const el = document.createElement('span');
    el.className = this.cls;
    el.textContent = this.text;
    return el;
  }

  ignoreEvent() {
    return false;
  }
}

const BULLET = new TextWidget('nd-bullet', '\u2022');

/** Faint words in an empty block of a page. */
class PlaceholderWidget extends WidgetType {
  constructor(text) {
    super();
    this.text = text;
  }

  eq(other) {
    return other.text === this.text;
  }

  toDOM() {
    const el = document.createElement('span');
    el.className = 'nd-placeholder';
    el.setAttribute('aria-hidden', 'true');
    el.textContent = this.text;
    return el;
  }

  ignoreEvent() {
    return false;
  }
}

/** A picture of the note: `![alt](file.png)`. */
class ImageWidget extends WidgetType {
  constructor(src, alt) {
    super();
    this.src = src;
    this.alt = alt;
  }

  eq(other) {
    return other.src === this.src && other.alt === this.alt;
  }

  toDOM(view) {
    // The widget's own element must stay: replacing it would be read as typing, and the note's
    // link would turn into the message.
    const box = document.createElement('span');
    const img = box.appendChild(document.createElement('img'));
    img.className = 'nd-image';
    img.alt = this.alt;
    img.title = this.alt;
    img.src = this.src;
    img.addEventListener('load', () => view.requestMeasure());
    img.addEventListener('error', () => {
      const miss = document.createElement('span');
      miss.className = 'nd-embed-missing';
      miss.textContent = `Image not found: ${this.alt || 'no description'}`;
      img.replaceWith(miss);
      view.requestMeasure();
    });
    return box;
  }

  ignoreEvent() {
    return false;
  }
}

/** `![[file]]` shown in place. The app builds the markup (`onEmbed`). */
class EmbedWidget extends WidgetType {
  constructor(target, label, getCallbacks) {
    super();
    this.target = target;
    this.label = label;
    this.getCallbacks = getCallbacks;
  }

  eq(other) {
    return other.target === this.target && other.label === this.label;
  }

  toDOM(view) {
    const box = document.createElement('span');
    box.className = 'nd-embed-box';
    box.textContent = this.label;
    Promise.resolve(this.getCallbacks().onEmbed(this.target))
      .then((html) => {
        if (!html) return;
        box.innerHTML = html;
        const img = box.querySelector('img');
        if (img) {
          img.addEventListener('load', () => view.requestMeasure());
          if (/^\d{1,4}(x\d{1,4})?$/.test(this.label)) img.style.width = `${parseInt(this.label, 10)}px`;
        }
        for (const el of box.querySelectorAll('header, img, .nd-embed-missing, .nd-file-info')) {
          el.setAttribute('data-wikilink', this.target);
        }
        view.requestMeasure();
      })
      .catch(() => {});
    return box;
  }

  ignoreEvent(event) {
    return !(event.target instanceof Element && event.target.closest('[data-wikilink]'));
  }
}

class CalloutBadgeWidget extends WidgetType {
  constructor(type, extraTitle) {
    super();
    this.type = type;
    this.extraTitle = extraTitle;
  }

  eq(other) {
    return other.type === this.type && other.extraTitle === this.extraTitle;
  }

  toDOM() {
    const wrap = document.createElement('span');
    wrap.className = `nd-callout-badge nd-callout-badge-${calloutKind(this.type)}`;

    const icon = document.createElement('span');
    icon.className = 'nd-callout-icon';
    icon.innerHTML = `<svg viewBox="0 0 24 24" aria-hidden="true">${CALLOUT_ICONS[calloutKind(this.type)]}</svg>`;
    wrap.appendChild(icon);

    const label = document.createElement('span');
    label.className = 'nd-callout-title';
    label.textContent = this.extraTitle.trim() || this.type[0].toUpperCase() + this.type.slice(1).toLowerCase();
    wrap.appendChild(label);

    return wrap;
  }

  ignoreEvent() {
    return false;
  }
}

class MathWidget extends WidgetType {
  constructor(expr, displayMode, sourceFrom) {
    super();
    this.expr = expr;
    this.displayMode = displayMode;
    this.sourceFrom = sourceFrom;
  }

  eq(other) {
    return (
      other.expr === this.expr &&
      other.displayMode === this.displayMode &&
      other.sourceFrom === this.sourceFrom
    );
  }

  toDOM(view) {
    const el = document.createElement(this.displayMode ? 'div' : 'span');
    el.className = this.displayMode ? 'nd-math-block' : 'nd-math-inline';
    el.title = 'Click to edit LaTeX';
    renderKatexToElement(el, this.expr, this.displayMode);
    el.addEventListener('mousedown', (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      view.dispatch({
        selection: { anchor: this.sourceFrom },
        scrollIntoView: true,
      });
      view.focus();
    });
    return this.displayMode ? spaced(el) : el;
  }

  ignoreEvent() {
    return true;
  }
}

class TableWidget extends WidgetType {
  constructor(headers, rows, alignments, sourceFrom, rowLineStarts) {
    super();
    this.headers = headers;
    this.rows = rows;
    this.alignments = alignments;
    this.sourceFrom = sourceFrom;
    this.rowLineStarts = rowLineStarts;
  }

  eq(other) {
    return (
      other.sourceFrom === this.sourceFrom &&
      other.headers.join('\0') === this.headers.join('\0') &&
      other.alignments.join('\0') === this.alignments.join('\0') &&
      other.rowLineStarts.join('\0') === this.rowLineStarts.join('\0') &&
      other.rows.map((r) => r.join('\0')).join('\n') ===
        this.rows.map((r) => r.join('\0')).join('\n')
    );
  }

  toDOM(view) {
    const wrap = document.createElement('div');
    wrap.className = 'nd-table-widget';

    const table = document.createElement('table');
    const thead = document.createElement('thead');
    const htr = document.createElement('tr');
    this.headers.forEach((cell, idx) => {
      const th = document.createElement('th');
      if (this.alignments[idx]) th.style.textAlign = this.alignments[idx];
      th.innerHTML = renderInlineSimple(cell);
      th.addEventListener('mousedown', (e) => {
        if (e.target instanceof Element && e.target.closest('[data-wikilink]')) return;
        e.preventDefault();
        view.dispatch({ selection: { anchor: this.sourceFrom }, scrollIntoView: true });
        view.focus();
      });
      htr.appendChild(th);
    });
    thead.appendChild(htr);
    table.appendChild(thead);

    const tbody = document.createElement('tbody');
    this.rows.forEach((row, rIdx) => {
      const tr = document.createElement('tr');
      const linePos = this.rowLineStarts[rIdx] ?? this.sourceFrom;
      this.headers.forEach((_h, cIdx) => {
        const td = document.createElement('td');
        if (this.alignments[cIdx]) td.style.textAlign = this.alignments[cIdx];
        td.innerHTML = renderInlineSimple(row[cIdx] ?? '');
        td.addEventListener('mousedown', (e) => {
          if (e.target instanceof Element && e.target.closest('[data-wikilink]')) return;
          e.preventDefault();
          view.dispatch({ selection: { anchor: linePos }, scrollIntoView: true });
          view.focus();
        });
        tr.appendChild(td);
      });
      tbody.appendChild(tr);
    });
    table.appendChild(tbody);
    wrap.appendChild(table);
    return spaced(wrap);
  }

  ignoreEvent(event) {
    // Let wikilink clicks bubble to the editor's wikilink click handler.
    if (event.target instanceof Element && event.target.closest('[data-wikilink]')) {
      return false;
    }
    return true;
  }
}

class DetailsWidget extends WidgetType {
  constructor(summary, body, sourceFrom) {
    super();
    this.summary = summary;
    this.body = body;
    this.sourceFrom = sourceFrom;
  }

  eq(other) {
    return (
      other.summary === this.summary &&
      other.body === this.body &&
      other.sourceFrom === this.sourceFrom
    );
  }

  toDOM(view) {
    const details = document.createElement('details');
    details.className = 'nd-details-widget';

    const sum = document.createElement('summary');
    sum.className = 'nd-details-summary';
    const sumText = document.createElement('span');
    const heading = /^<h([1-6])>([\s\S]*)<\/h\1>$/.exec(this.summary);
    if (heading) sumText.className = `nd-toggle-h nd-toggle-h${heading[1]}`;
    sumText.innerHTML = renderInlineSimple(heading ? heading[2] || 'Heading' : this.summary);
    sum.appendChild(sumText);

    const editBtn = document.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'nd-details-edit';
    editBtn.textContent = 'Edit';
    editBtn.title = 'Edit raw HTML toggle';
    editBtn.addEventListener('mousedown', (e) => {
      e.preventDefault();
      e.stopPropagation();
      view.dispatch({ selection: { anchor: this.sourceFrom }, scrollIntoView: true });
      view.focus();
    });
    sum.appendChild(editBtn);

    const content = document.createElement('div');
    content.className = 'nd-details-body';
    const lines = this.body.split('\n');
    content.innerHTML = lines.map((l) => renderInlineSimple(l)).join('<br>');

    details.appendChild(sum);
    details.appendChild(content);
    return spaced(details);
  }

  ignoreEvent(event) {
    if (event.target instanceof Element && event.target.closest('[data-wikilink]')) {
      return false;
    }
    return true;
  }
}

/** The triangle before the title of a toggle of a page. */
class ToggleMark extends WidgetType {
  constructor(open) {
    super();
    this.open = open;
  }

  eq(other) {
    return other.open === this.open;
  }

  toDOM(view) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = `nd-toggle-mark${this.open ? ' is-open' : ''}`;
    button.setAttribute('aria-expanded', String(this.open));
    button.setAttribute('aria-label', this.open ? 'Close toggle' : 'Open toggle');
    button.title = 'Open or close (Ctrl+Enter)';
    button.addEventListener('mousedown', (e) => e.preventDefault());
    button.addEventListener('click', () => {
      const n = view.state.doc.lineAt(view.posAtDOM(button)).number;
      const t = toggles(view.state.doc).find((x) => x.sum === n);
      if (t) view.dispatch(flip(view.state, t));
    });
    return button;
  }

  ignoreEvent() {
    return true;
  }
}

/** What an open toggle with nothing in it shows. */
class EmptyToggle extends WidgetType {
  constructor(readOnly) {
    super();
    this.readOnly = readOnly;
  }

  eq(other) {
    return other.readOnly === this.readOnly;
  }

  toDOM(view) {
    const box = document.createElement('div');
    box.className = 'nd-block-space';
    const button = box.appendChild(document.createElement('button'));
    button.type = 'button';
    button.className = 'nd-toggle-empty';
    button.textContent = this.readOnly ? 'Empty toggle.' : 'Empty toggle. Click to add a block.';
    button.disabled = this.readOnly;
    button.addEventListener('mousedown', (e) => e.preventDefault());
    button.addEventListener('click', () => {
      const pos = view.posAtDOM(box);
      const t = toggles(view.state.doc).filter((x) => x.from <= pos && view.state.doc.line(x.close).to >= pos).pop();
      if (!t || view.state.readOnly) return;
      view.dispatch(insertChild(view.state, t));
      view.focus();
    });
    return box;
  }

  ignoreEvent() {
    return true;
  }
}

/** A block widget inside a toggle or a coloured block: moved in, and coloured. */
class Placed extends WidgetType {
  constructor(widget, indent, cls) {
    super();
    this.widget = widget;
    this.indent = indent;
    this.cls = cls;
  }

  eq(other) {
    return other.indent === this.indent && other.cls === this.cls
      && other.widget.constructor === this.widget.constructor && this.widget.eq(other.widget);
  }

  get estimatedHeight() {
    return this.widget.estimatedHeight;
  }

  place(dom) {
    dom.style.marginLeft = this.indent ? `${this.indent}px` : '';
    for (const c of [...dom.classList]) {
      if (/^nd-(c|bg)-/.test(c) || c === 'nd-colored-widget') dom.classList.remove(c);
    }
    if (this.cls) dom.classList.add('nd-colored-widget', ...this.cls.split(' '));
    return dom;
  }

  toDOM(view) {
    return this.place(this.widget.toDOM(view));
  }

  updateDOM(dom, view) {
    if (!this.widget.updateDOM(dom, view)) return false;
    this.place(dom);
    return true;
  }

  ignoreEvent(event) {
    return this.widget.ignoreEvent(event);
  }

  destroy(dom) {
    this.widget.destroy(dom);
  }
}

const HTML_LIVE_DEFAULT_HEIGHT = 260;
const HTML_LIVE_MIN_HEIGHT = 140;
const HTML_LIVE_MAX_HEIGHT = 900;
const htmlLiveHeights = new Map();

function clampHtmlLiveHeight(px) {
  return Math.max(HTML_LIVE_MIN_HEIGHT, Math.min(HTML_LIVE_MAX_HEIGHT, Math.round(px)));
}

class HtmlLiveWidget extends WidgetType {
  constructor(html, sourceFrom, getHtmlLiveCallbacks) {
    super();
    this.html = html;
    this.sourceFrom = sourceFrom;
    this.getHtmlLiveCallbacks = getHtmlLiveCallbacks;
  }

  eq(other) {
    return other.html === this.html && other.sourceFrom === this.sourceFrom;
  }

  toDOM(view) {
    const heightKey = `${this.sourceFrom}:${this.html.length}`;
    let currentHeight = htmlLiveHeights.has(heightKey)
      ? clampHtmlLiveHeight(htmlLiveHeights.get(heightKey))
      : HTML_LIVE_DEFAULT_HEIGHT;

    const wrap = document.createElement('div');
    wrap.className = 'nd-html-live-widget';
    wrap.__ndDestroyed = false;
    wrap.__ndStagedUrl = null;
    wrap.__ndStageSeq = 0;

    const header = document.createElement('div');
    header.className = 'nd-html-live-header';

    const badge = document.createElement('span');
    badge.className = 'nd-html-live-badge';
    badge.textContent = 'HTML · sandboxed';
    header.appendChild(badge);

    const actions = document.createElement('div');
    actions.className = 'nd-html-live-actions';

    const refreshBtn = document.createElement('button');
    refreshBtn.type = 'button';
    refreshBtn.className = 'nd-html-live-btn';
    refreshBtn.textContent = 'Refresh';
    refreshBtn.title = 'Reload sandboxed HTML preview';

    const resetBtn = document.createElement('button');
    resetBtn.type = 'button';
    resetBtn.className = 'nd-html-live-btn';
    resetBtn.textContent = 'Reset height';
    resetBtn.title = `Reset height to ${HTML_LIVE_DEFAULT_HEIGHT}px`;

    const editBtn = document.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'nd-html-live-btn nd-html-live-edit';
    editBtn.textContent = 'Edit';
    editBtn.title = 'Edit raw html-live block';
    editBtn.addEventListener('mousedown', (e) => {
      e.preventDefault();
      e.stopPropagation();
      view.dispatch({ selection: { anchor: this.sourceFrom }, scrollIntoView: true });
      view.focus();
    });

    actions.appendChild(refreshBtn);
    actions.appendChild(resetBtn);
    actions.appendChild(editBtn);
    header.appendChild(actions);
    wrap.appendChild(header);

    const body = document.createElement('div');
    body.className = 'nd-html-live-body';
    body.style.height = `${currentHeight}px`;
    wrap.appendChild(body);

    const applyHeight = (px) => {
      currentHeight = clampHtmlLiveHeight(px);
      body.style.height = `${currentHeight}px`;
      htmlLiveHeights.set(heightKey, currentHeight);
    };

    const resetHeight = () => {
      currentHeight = HTML_LIVE_DEFAULT_HEIGHT;
      body.style.height = `${currentHeight}px`;
      htmlLiveHeights.delete(heightKey);
    };

    resetBtn.addEventListener('mousedown', (e) => {
      e.preventDefault();
      e.stopPropagation();
      resetHeight();
    });

    const getCallbacks = () =>
      typeof this.getHtmlLiveCallbacks === 'function' ? this.getHtmlLiveCallbacks() : {};

    const cbs = getCallbacks();
    const onStageHtml = cbs && typeof cbs.onStageHtml === 'function' ? cbs.onStageHtml : null;

    if (!onStageHtml) {
      refreshBtn.disabled = true;
      const notice = document.createElement('div');
      notice.className = 'nd-html-live-fallback';
      const label = document.createElement('div');
      label.className = 'nd-html-live-fallback-label';
      label.textContent = 'Sandboxed HTML preview unavailable (no host staging callback).';
      notice.appendChild(label);
      const pre = document.createElement('pre');
      pre.className = 'nd-html-live-fallback-src';
      pre.textContent = this.html;
      notice.appendChild(pre);
      body.appendChild(notice);
    } else {
      const iframe = document.createElement('iframe');
      iframe.className = 'nd-html-live-frame';
      iframe.setAttribute('sandbox', 'allow-scripts');
      iframe.setAttribute('referrerpolicy', 'no-referrer');
      iframe.title = 'Sandboxed HTML live block';
      body.appendChild(iframe);

      const loading = document.createElement('div');
      loading.className = 'nd-html-live-loading';
      loading.textContent = 'Loading sandboxed preview…';

      const releaseCurrentUrl = () => {
        const url = wrap.__ndStagedUrl;
        wrap.__ndStagedUrl = null;
        if (url) {
          const curCbs = getCallbacks();
          if (curCbs && typeof curCbs.onReleaseHtml === 'function') {
            try { curCbs.onReleaseHtml(url); } catch (_err) { /* ignore */ }
          }
        }
      };

      const clearError = () => {
        const prev = body.querySelector('.nd-html-live-fallback');
        if (prev && prev.parentNode) prev.parentNode.removeChild(prev);
      };

      const loadPreview = () => {
        const curCbs = getCallbacks();
        const stager = curCbs && typeof curCbs.onStageHtml === 'function' ? curCbs.onStageHtml : null;
        if (!stager || wrap.__ndDestroyed) return;
        const seq = ++wrap.__ndStageSeq;
        clearError();
        if (!iframe.parentNode) body.appendChild(iframe);
        if (!loading.parentNode) body.appendChild(loading);
        releaseCurrentUrl();

        Promise.resolve()
          .then(() => stager(this.html))
          .then((url) => {
            if (wrap.__ndDestroyed || seq !== wrap.__ndStageSeq) {
              if (url && curCbs && typeof curCbs.onReleaseHtml === 'function') {
                try { curCbs.onReleaseHtml(url); } catch (_err) { /* ignore */ }
              }
              return;
            }
            if (loading.parentNode) loading.parentNode.removeChild(loading);
            if (typeof url === 'string' && url.length > 0) {
              wrap.__ndStagedUrl = url;
              iframe.src = url;
            } else {
              if (iframe.parentNode) iframe.parentNode.removeChild(iframe);
              const err = document.createElement('div');
              err.className = 'nd-html-live-fallback';
              err.textContent = 'Preview could not be staged.';
              body.appendChild(err);
            }
          })
          .catch((e) => {
            if (wrap.__ndDestroyed || seq !== wrap.__ndStageSeq) return;
            if (loading.parentNode) loading.parentNode.removeChild(loading);
            if (iframe.parentNode) iframe.parentNode.removeChild(iframe);
            const err = document.createElement('div');
            err.className = 'nd-html-live-fallback';
            err.textContent = `Preview error: ${e && e.message ? e.message : String(e)}`;
            body.appendChild(err);
          });
      };

      refreshBtn.addEventListener('mousedown', (e) => {
        e.preventDefault();
        e.stopPropagation();
        loadPreview();
      });

      loadPreview();
    }

    // Bottom pointer-event resize handle (no HTML5 drag-and-drop)
    const handle = document.createElement('div');
    handle.className = 'nd-html-live-resize';
    handle.title = 'Drag to resize height (double-click to reset)';
    handle.setAttribute('role', 'separator');
    handle.setAttribute('aria-orientation', 'horizontal');

    const grip = document.createElement('span');
    grip.className = 'nd-html-live-resize-grip';
    handle.appendChild(grip);

    let dragging = false;
    let pointerId = null;
    let startY = 0;
    let startHeight = currentHeight;

    const finishDrag = (e) => {
      if (!dragging) return;
      dragging = false;
      wrap.classList.remove('is-resizing');
      if (pointerId != null && typeof handle.releasePointerCapture === 'function') {
        try {
          if (handle.hasPointerCapture(pointerId)) {
            handle.releasePointerCapture(pointerId);
          }
        } catch (_err) { /* ignore */ }
      }
      pointerId = null;
      if (e) e.stopPropagation();
    };

    handle.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();
      dragging = true;
      pointerId = e.pointerId;
      startY = e.clientY;
      startHeight = body.getBoundingClientRect().height || currentHeight;
      wrap.classList.add('is-resizing');
      if (typeof handle.setPointerCapture === 'function') {
        try { handle.setPointerCapture(e.pointerId); } catch (_err) { /* ignore */ }
      }
    });

    handle.addEventListener('pointermove', (e) => {
      if (!dragging || e.pointerId !== pointerId) return;
      e.preventDefault();
      e.stopPropagation();
      applyHeight(startHeight + (e.clientY - startY));
    });

    handle.addEventListener('pointerup', finishDrag);
    handle.addEventListener('pointercancel', finishDrag);
    handle.addEventListener('dblclick', (e) => {
      e.preventDefault();
      e.stopPropagation();
      resetHeight();
    });

    wrap.appendChild(handle);
    return spaced(wrap);
  }

  destroy(outer) {
    const dom = outer.firstChild;
    dom.__ndDestroyed = true;
    const url = dom.__ndStagedUrl;
    dom.__ndStagedUrl = null;
    if (url) {
      const cbs = typeof this.getHtmlLiveCallbacks === 'function'
        ? this.getHtmlLiveCallbacks()
        : {};
      if (cbs && typeof cbs.onReleaseHtml === 'function') {
        try { cbs.onReleaseHtml(url); } catch (_err) { /* ignore */ }
      }
    }
  }

  ignoreEvent() {
    return true;
  }
}

const DIAGRAM_MIN_HEIGHT = 80;
const DIAGRAM_MAX_HEIGHT = 1200;
const diagramHeights = new Map();

/** A ```mermaid block, drawn in its own sandboxed frame (the host stages the page). The frame
 *  has no access to the app: it only reports its height and asks for the Copy or save menu. */
class MermaidWidget extends WidgetType {
  constructor(source, getCallbacks) {
    super();
    this.source = source;
    this.getCallbacks = getCallbacks;
  }

  // Not the position: typing above the block must not reload the frame.
  eq(other) {
    return other.source === this.source;
  }

  toDOM(view) {
    const wrap = document.createElement('div');
    wrap.className = 'nd-mermaid-widget';

    const edit = document.createElement('button');
    edit.type = 'button';
    edit.className = 'nd-mermaid-edit';
    edit.textContent = 'Edit';
    edit.title = 'Edit the diagram source';
    edit.addEventListener('mousedown', (e) => {
      e.preventDefault();
      e.stopPropagation();
      view.dispatch({ selection: { anchor: view.posAtDOM(wrap) }, scrollIntoView: true });
      view.focus();
    });
    wrap.appendChild(edit);

    const iframe = document.createElement('iframe');
    iframe.className = 'nd-mermaid-frame';
    iframe.setAttribute('sandbox', 'allow-scripts');
    iframe.setAttribute('referrerpolicy', 'no-referrer');
    iframe.title = 'Diagram';
    // Start small: the page never reports less than the height it is given.
    iframe.style.height = `${diagramHeights.get(this.source) || DIAGRAM_MIN_HEIGHT}px`;
    wrap.appendChild(iframe);

    const host = view.dom.closest('[data-theme]');
    const theme = () => (host && host.getAttribute('data-theme') === 'light' ? 'light' : 'dark');
    let token = null;
    const release = [];
    const onMessage = (e) => {
      if (e.source !== iframe.contentWindow) return;
      const d = e.data;
      if (!d || d.nd !== true || d.token !== token) return;
      if (d.type === 'size' && Number.isFinite(d.height)) {
        const h = Math.max(DIAGRAM_MIN_HEIGHT, Math.min(DIAGRAM_MAX_HEIGHT, Math.ceil(d.height)));
        iframe.style.height = `${h}px`;
        if (diagramHeights.size > 200) diagramHeights.clear();
        diagramHeights.set(this.source, h);
        view.requestMeasure();
      } else if (d.type === 'diagram' && typeof d.svg === 'string') {
        const cb = this.getCallbacks().onDiagram;
        if (cb) {
          const at = iframe.getBoundingClientRect();
          cb(d.svg, at.left + (Number(d.x) || 0), at.top + (Number(d.y) || 0));
        }
      }
    };
    window.addEventListener('message', onMessage);
    release.push(() => window.removeEventListener('message', onMessage));

    if (host && typeof MutationObserver !== 'undefined') {
      const watch = new MutationObserver(() => {
        if (iframe.contentWindow && token) {
          iframe.contentWindow.postMessage({ nd: true, token, type: 'theme', theme: theme() }, '*');
        }
      });
      watch.observe(host, { attributes: true, attributeFilter: ['data-theme'] });
      release.push(() => watch.disconnect());
    }

    wrap.__ndRelease = () => {
      wrap.__ndGone = true;
      release.forEach((f) => f());
    };

    const stage = this.getCallbacks().onStageDiagram;
    Promise.resolve(stage(this.source, theme())).then((url) => {
      if (!url) return;
      const cbs = this.getCallbacks();
      const drop = () => cbs.onReleaseHtml && cbs.onReleaseHtml(url);
      if (wrap.__ndGone) {
        drop();
        return;
      }
      release.push(drop);
      token = decodeURIComponent((url.split('__preview/')[1] || '').split('?')[0]);
      iframe.src = url;
    });
    return spaced(wrap);
  }

  destroy(outer) {
    const dom = outer.firstChild;
    if (dom.__ndRelease) dom.__ndRelease();
  }

  ignoreEvent() {
    return true;
  }
}

class HorizontalRuleWidget extends WidgetType {
  eq() {
    return true;
  }

  toDOM() {
    const hr = document.createElement('hr');
    hr.className = 'nd-hr-widget';
    return hr;
  }

  ignoreEvent() {
    return false;
  }
}

class WikilinkPillWidget extends WidgetType {
  constructor(target, label, isEmbed) {
    super();
    this.target = target;
    this.label = label;
    this.isEmbed = isEmbed;
  }

  eq(other) {
    return (
      other.target === this.target &&
      other.label === this.label &&
      other.isEmbed === this.isEmbed
    );
  }

  toDOM() {
    const span = document.createElement('span');
    span.className = this.isEmbed ? 'nd-embed-pill' : 'nd-wikilink';
    span.setAttribute('data-wikilink', this.target);
    span.title = this.isEmbed ? `Embed: ${this.target}` : `Open: ${this.target}`;
    span.textContent = this.isEmbed ? `${this.label}` : this.label;
    return span;
  }

  ignoreEvent() {
    return false;
  }
}

/** A heading's words without their marks, for the table of contents. */
const plainWords = (text) => text
  .replace(/<[^>]*>/g, '')
  .replace(/!?\[\[([^\]|]*\|)?([^\]]*)\]\]/g, '$2')
  .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
  .replace(/\*\*|__|~~|==|[*`]/g, '')
  .replace(/[ \t]+#+[ \t]*$/, '')
  .trim();

/** The headings of the note, toggle headings included: `{level, words, pos}`. */
function headings(state, page) {
  const { doc } = state;
  const found = [];
  const title = page ? titleLineNumber(state) : 0;
  const fm = frontMatter(state);
  let fence = null;
  let n = 0;
  let pos = 0;
  for (const text of doc.iterLines()) {
    n++;
    const from = pos;
    pos += text.length + 1;
    const mark = /^\s*(`{3,}|~{3,})/.exec(text);
    if (mark) {
      if (!fence) fence = mark[1];
      else if (mark[1][0] === fence[0] && mark[1].length >= fence.length) fence = null;
      continue;
    }
    if (fence || n === title || (fm && n <= fm.last)) continue;
    const m = /^ {0,3}(#{1,4})[ \t]+(.*)$/.exec(text) ?? /^<details><summary><h([1-4])>(.*)<\/h\1><\/summary>/.exec(text);
    if (!m) continue;
    const words = plainWords(splitId(m[2])?.text ?? m[2]);
    if (words) found.push({ level: m[1].startsWith('#') ? m[1].length : Number(m[1]), words, pos: from });
  }
  return found;
}

/** `<nav class="nd-toc"></nav>`: the headings, which follow the text; a click goes there. */
class TocWidget extends WidgetType {
  constructor(items) {
    super();
    this.items = items;
    this.key = items.map((i) => `${i.level}:${i.pos}:${i.words}`).join('\n');
  }

  eq(other) {
    return other.key === this.key;
  }

  toDOM(view) {
    const nav = document.createElement('div');
    nav.className = 'nd-toc';
    nav.setAttribute('role', 'navigation');
    nav.setAttribute('aria-label', 'Table of contents');
    if (!this.items.length) nav.textContent = 'Table of contents: add headings to fill it';
    const top = Math.min(...this.items.map((i) => i.level));
    for (const item of this.items) {
      const link = document.createElement('button');
      link.type = 'button';
      link.className = 'nd-toc-item';
      link.style.paddingLeft = `${(item.level - top) * 24}px`;
      link.textContent = item.words;
      link.addEventListener('mousedown', (e) => e.preventDefault());
      link.addEventListener('click', () => {
        view.dispatch({ effects: EditorView.scrollIntoView(Math.min(item.pos, view.state.doc.length), { y: 'start', yMargin: 12 }) });
      });
      nav.appendChild(link);
    }
    return spaced(nav);
  }

  ignoreEvent() {
    return true;
  }
}

/** `<nav class="nd-breadcrumb"></nav>`: where the note is. */
class CrumbWidget extends WidgetType {
  constructor(names) {
    super();
    this.names = names;
  }

  eq(other) {
    return other.names.join('/') === this.names.join('/');
  }

  toDOM() {
    const nav = document.createElement('div');
    nav.className = 'nd-breadcrumb';
    nav.setAttribute('role', 'navigation');
    nav.setAttribute('aria-label', 'Breadcrumb');
    (this.names.length ? this.names : ['Breadcrumb']).forEach((name, i) => {
      if (i) nav.appendChild(document.createElement('span')).className = 'nd-crumb-sep';
      nav.appendChild(document.createElement('span')).textContent = name;
    });
    for (const sep of nav.querySelectorAll('.nd-crumb-sep')) sep.textContent = '/';
    return spaced(nav);
  }

  ignoreEvent() {
    return false;
  }
}

/** A list marker of a page, one level wide. */
const pageMarker = (text, cls) => new TextWidget(`nd-li-mark ${cls}`, text);
const BULLETS = ['\u2022', '\u25e6', '\u25aa'];

/** `1.`, `a.`, `i.` by level, as the number of the item. */
function numberLabel(number, depth, delimiter) {
  let label = String(number);
  if (depth % 3 === 1 && number > 0) {
    label = '';
    for (let n = number; n > 0; n = Math.floor((n - 1) / 26)) label = String.fromCharCode(97 + ((n - 1) % 26)) + label;
  } else if (depth % 3 === 2 && number > 0 && number < 400) {
    label = '';
    let n = number;
    for (const [value, roman] of [[100, 'c'], [90, 'xc'], [50, 'l'], [40, 'xl'], [10, 'x'], [9, 'ix'], [5, 'v'], [4, 'iv'], [1, 'i']]) {
      for (; n >= value; n -= value) label += roman;
    }
  }
  return `${label}${delimiter}`;
}

/** How deep in lists each line is (line number to 0, 1, ...). */
function listDepths(state) {
  const depths = new Map();
  let depth = 0;
  syntaxTree(state).iterate({
    enter(node) {
      if (node.name !== 'ListItem') return;
      const last = state.doc.lineAt(node.to).number;
      for (let n = state.doc.lineAt(node.from).number; n <= last; n++) depths.set(n, depth);
      depth++;
    },
    leave(node) {
      if (node.name === 'ListItem') depth--;
    },
  });
  return depths;
}

// ---------------------------------------------------------------------------
// Parsing helpers
// ---------------------------------------------------------------------------

function parseTableRow(lineText) {
  let trimmed = lineText.trim();
  if (trimmed.startsWith('|')) trimmed = trimmed.slice(1);
  if (trimmed.endsWith('|')) trimmed = trimmed.slice(0, -1);
  return trimmed.split('|').map((c) => c.trim());
}

function parseTableAlignments(sepText) {
  return parseTableRow(sepText).map((cell) => {
    const left = cell.startsWith(':');
    const right = cell.endsWith(':');
    if (left && right) return 'center';
    if (right) return 'right';
    if (left) return 'left';
    return '';
  });
}

/** Address of a local picture; pictures from the web are never loaded. */
function imageUrl(href, getCallbacks) {
  const base = typeof getCallbacks === 'function' ? getCallbacks().baseUrl : null;
  if (!base || /^[a-z][a-z0-9+.-]*:|^\/|^\\/i.test(href)) return null;
  try {
    return new URL(href, base).href;
  } catch (_err) {
    return null;
  }
}

function overlapsRange(ranges, from, to) {
  for (const r of ranges) {
    if (from < r.to && to > r.from) return true;
  }
  return false;
}

// ---------------------------------------------------------------------------
// Decoration builder
// ---------------------------------------------------------------------------

function buildLiveDecorations(state, getHtmlLiveCallbacks) {
  const getCallbacks = () => (getHtmlLiveCallbacks ? getHtmlLiveCallbacks() : {});
  const doc = state.doc;
  const decos = [];
  const blockReplaced = []; // { from, to } for multi-line replaced widgets
  const codeBlockLines = new Set(); // 1-based line numbers inside fenced code blocks
  const inlineReplaced = []; // { from, to } for inline replaced widgets/marks
  // In a page the marks stay hidden on the cursor's line too, and the cursor steps over them.
  const page = state.facet(pageModeFacet);
  const atomic = [];
  const hide = (from, to, spec = {}) => {
    const deco = Decoration.replace(spec).range(from, to);
    decos.push(deco);
    if (page && from < to) atomic.push(deco);
  };

  // Pass 1: Identify fenced code blocks, $$...$$ math blocks, <details> blocks, and GFM tables.
  let inFence = false;
  let fenceChar = '';
  let fenceLen = 0;
  let fenceHidden = false;
  let fencePref = { wrap: false, lineNumbers: false };
  let fenceIsWidget = false;
  let fenceBodyLine = 0;

  let lineNo = 1;

  // Front matter: shown as a quiet block, never as a rule and a heading. A page hides it.
  const fm = page ? frontMatter(state) : null;
  if (fm) {
    for (let i = 1; i <= fm.last; i++) codeBlockLines.add(i);
    hide(0, fm.to, { block: true });
    blockReplaced.push({ from: 0, to: fm.to });
    lineNo = fm.last + 1;
  } else if (!state.facet(fragmentFacet) && /^---\s*$/.test(doc.line(1).text)) {
    for (let n = 2; n <= Math.min(doc.lines, 200); n++) {
      if (!/^(---|\.\.\.)\s*$/.test(doc.line(n).text)) continue;
      for (let i = 1; i <= n; i++) {
        codeBlockLines.add(i);
        const cls = `nd-frontmatter${i === 1 ? ' nd-block-first' : ''}${i === n ? ' nd-block-last' : ''}`;
        decos.push(Decoration.line({ class: cls }).range(doc.line(i).from));
      }
      lineNo = n + 1;
      break;
    }
  }

  // Coloured blocks: the lines between the tags get the colour, and the tags are put away.
  const wrappers = new Map(colorWrappers(doc).map((w) => [w.open, w]));
  const hideLines = (first, last) => {
    const from = doc.line(first).from;
    const to = doc.line(last).to;
    const deco = Decoration.replace({ block: true }).range(from, to);
    decos.push(deco);
    if (page) atomic.push(deco);
    blockReplaced.push({ from, to });
  };

  // Toggles of a page are edited where they stand: only their tags are put away.
  const source = page ? state.field(sourceState, false) : null;
  const inSource = (from, to) => source && source.from <= to && source.to >= from;
  const inPlace = new Map();
  const closing = new Map();
  if (page) {
    for (const t of toggles(doc)) {
      if (inSource(t.from, doc.line(t.close).to)) continue;
      inPlace.set(t.open, t);
    }
  }

  // Columns and tabs: one widget for the whole block, with editors for its panes.
  const panes = page && !state.facet(fragmentFacet)
    ? new Map(containers(doc).map((b) => [b.open, b])) : null;

  while (lineNo <= doc.lines) {
    const line = doc.line(lineNo);
    const text = line.text;

    const block = !inFence && panes?.get(lineNo);
    if (block && !inSource(block.from, block.to)) {
      const widget = containerWidget(state, block);
      const deco = Decoration.replace({ widget, block: true }).range(block.from, block.to);
      decos.push(deco);
      atomic.push(deco);
      blockReplaced.push({ from: block.from, to: block.to });
      lineNo = block.close + 1;
      continue;
    }

    const ending = closing.get(lineNo);
    if (ending) {
      hideLines(lineNo, ending.close);
      lineNo = ending.close + 1;
      continue;
    }
    const toggle = inPlace.get(lineNo);
    if (toggle && !inFence) {
      lineNo = drawToggle(state, toggle, { decos, atomic, hide, hideLines, blockReplaced, closing });
      continue;
    }

    const wrapper = !inFence && wrappers.get(lineNo);
    if (wrapper) {
      for (let n = wrapper.first; n <= wrapper.last; n++) {
        decos.push(Decoration.line({ class: `nd-colored ${wrapper.cls}` }).range(doc.line(n).from));
      }
      if (page || !selectionTouches(state, line.from, doc.line(wrapper.close).to)) {
        hideLines(wrapper.open, wrapper.first - 1);
        hideLines(wrapper.last + 1, wrapper.close);
        lineNo = wrapper.first;
        continue;
      }
    }

    // Buttons and bookmarks of a page are drawn as cards.
    const card = page && !inFence && (bookmarkAt(doc, lineNo) ?? buttonAt(doc, lineNo));
    if (card) {
      const end = doc.line(card.last).to;
      if (!inSource(line.from, end)) {
        const widget = card.button ? new ButtonWidget(card, state.readOnly) : new BookmarkWidget(card, state.readOnly);
        const deco = Decoration.replace({ widget, block: true }).range(line.from, end);
        decos.push(deco);
        atomic.push(deco);
        blockReplaced.push({ from: line.from, to: end });
        for (let n = lineNo; n <= card.last; n++) codeBlockLines.add(n);
        lineNo = card.last + 1;
        continue;
      }
    }

    const nav = !inFence && NAV_LINE.exec(text);
    if (nav) {
      if (page || !selectionTouches(state, line.from, line.to)) {
        const widget = nav[1] === 'toc'
          ? new TocWidget(headings(state, page))
          : new CrumbWidget(getCallbacks().crumbs ?? []);
        const deco = Decoration.replace({ widget, block: true }).range(line.from, line.to);
        decos.push(deco);
        if (page) atomic.push(deco);
        blockReplaced.push({ from: line.from, to: line.to });
      }
      lineNo++;
      continue;
    }

    // Fenced code block tracking (including sandboxed `html-live` blocks)
    const fenceMatch = /^\s*(`{3,}|~{3,})(.*)$/.exec(text);
    if (fenceMatch) {
      const marker = fenceMatch[1];
      const info = (fenceMatch[2] || '').trim().toLowerCase();
      if (!inFence) {
        // Detect fenced `html-live` block when cursor is outside.
        if (info === 'html-live' || info.startsWith('html-live ')) {
          let endNo = lineNo + 1;
          let foundClose = false;
          while (endNo <= doc.lines) {
            const eText = doc.line(endNo).text;
            const eMatch = /^\s*(`{3,}|~{3,})\s*$/.exec(eText);
            if (eMatch && eMatch[1][0] === marker[0] && eMatch[1].length >= marker.length) {
              foundClose = true;
              break;
            }
            endNo++;
          }
          if (foundClose) {
            const endLine = doc.line(endNo);
            if (!selectionTouches(state, line.from, endLine.to)) {
              const html = line.to + 1 <= endLine.from
                ? doc.sliceString(line.to + 1, endLine.from)
                : '';
              decos.push(
                Decoration.replace({
                  widget: new HtmlLiveWidget(html, line.from, getHtmlLiveCallbacks),
                  block: true,
                }).range(line.from, endLine.to)
              );
              blockReplaced.push({ from: line.from, to: endLine.to });
              lineNo = endNo + 1;
              continue;
            }
          }
        }
        // A ```mermaid block is drawn when the cursor is outside it.
        if ((info === 'mermaid' || info.startsWith('mermaid ')) && getCallbacks().onStageDiagram) {
          const close = new RegExp(`^\\s*${marker[0]}{${marker.length},}\\s*$`);
          let endNo = lineNo + 1;
          while (endNo <= doc.lines && !close.test(doc.line(endNo).text)) endNo++;
          if (endNo <= doc.lines && !selectionTouches(state, line.from, doc.line(endNo).to)) {
            const indent = /^\s*/.exec(text)[0].length;
            const body = [];
            for (let n = lineNo + 1; n < endNo; n++) {
              const t = doc.line(n).text;
              body.push(t.slice(Math.min(indent, t.length - t.trimStart().length)));
            }
            decos.push(
              Decoration.replace({ widget: new MermaidWidget(body.join('\n'), getCallbacks), block: true })
                .range(line.from, doc.line(endNo).to)
            );
            blockReplaced.push({ from: line.from, to: doc.line(endNo).to });
            lineNo = endNo + 1;
            continue;
          }
        }
        inFence = true;
        fenceChar = marker[0];
        fenceLen = marker.length;
        const langToken = (fenceMatch[2] || '').trim().split(/[\s{]/)[0];
        fenceIsWidget = isWidgetFenceLang(langToken);
        fencePref = fenceIsWidget ? { wrap: true, lineNumbers: false } : getBlockPref(state, line.from);
        fenceBodyLine = 0;
        codeBlockLines.add(lineNo);
        // Away from the block, the fences give way to a quiet header row for the floating pill.
        let endNo = lineNo + 1;
        const close = new RegExp(`^\\s*${fenceChar}{${fenceLen},}\\s*$`);
        while (endNo <= doc.lines && !close.test(doc.line(endNo).text)) endNo++;
        fenceHidden = endNo <= doc.lines && !selectionTouches(state, line.from, doc.line(endNo).to);
        const openCls = `nd-codeblock-line nd-block-first${fencePref.wrap ? ' nd-code-wrap' : ' nd-code-nowrap'}${fenceHidden ? ' nd-fence-head-hidden' : ''}${!fenceIsWidget ? ' nd-code-has-tb' : ''}`;
        decos.push(Decoration.line({ class: openCls }).range(line.from));
        if (fenceHidden) {
          const widget = fenceIsWidget
            ? new TextWidget('nd-code-lang', langToken)
            : new TextWidget('nd-code-head-spacer', '');
          decos.push(
            Decoration.replace({ widget }).range(line.from, line.to)
          );
        }
        lineNo++;
        continue;
      } else if (marker[0] === fenceChar && marker.length >= fenceLen && /^\s*(`{3,}|~{3,})\s*$/.test(text)) {
        codeBlockLines.add(lineNo);
        const closeCls = `nd-codeblock-line nd-block-last${fencePref.wrap ? ' nd-code-wrap' : ' nd-code-nowrap'}${fenceHidden ? ' nd-fence-hidden' : ''}`;
        decos.push(Decoration.line({ class: closeCls }).range(line.from));
        if (fenceHidden) decos.push(Decoration.replace({}).range(line.from, line.to));
        inFence = false;
        fenceChar = '';
        fenceLen = 0;
        fenceIsWidget = false;
        fenceBodyLine = 0;
        lineNo++;
        continue;
      }
    }

    if (inFence) {
      codeBlockLines.add(lineNo);
      fenceBodyLine++;
      const showLn = fencePref.lineNumbers && !fenceIsWidget;
      const bodyCls = `nd-codeblock-line${fencePref.wrap ? ' nd-code-wrap' : ' nd-code-nowrap'}${showLn ? ' nd-code-ln' : ''}`;
      const spec = showLn
        ? { class: bodyCls, attributes: { 'data-ln': String(fenceBodyLine) } }
        : { class: bodyCls };
      decos.push(Decoration.line(spec).range(line.from));
      lineNo++;
      continue;
    }

    // Block math: $$ ... $$ (single-line or multi-line)
    const mathLast = mathEnd(doc, lineNo);
    if (mathLast !== null) {
      const endLine = doc.line(mathLast);
      const expr = mathLast === lineNo
        ? text.trim().slice(2, -2).trim()
        : doc.sliceString(line.to + 1, endLine.from).trim();
      if (!selectionTouches(state, line.from, endLine.to)) {
        decos.push(
          Decoration.replace({
            widget: new MathWidget(expr, true, line.from),
            block: true,
          }).range(line.from, endLine.to)
        );
        blockReplaced.push({ from: line.from, to: endLine.to });
      }
      lineNo = mathLast + 1;
      continue;
    }

    // Collapsible <details><summary>...</summary>...</details> block
    {
      const endNo = inSource(line.from, line.to) ? null : detailsEnd(doc, lineNo, page);
      if (endNo !== null) {
        const endLine = doc.line(endNo);
        const rawBlock = doc.sliceString(line.from, endLine.to);
        const sumMatch = /<summary[^>]*>([\s\S]*?)<\/summary>/i.exec(rawBlock);
        const summary = sumMatch ? sumMatch[1].trim() : 'Details';
        const afterSum = sumMatch
          ? rawBlock.slice(sumMatch.index + sumMatch[0].length)
          : rawBlock.replace(/^[\s\S]*?<details[^>]*>/i, '');
        const body = afterSum.replace(/<\/details>\s*$/i, '').trim();

        if (!selectionTouches(state, line.from, endLine.to)) {
          decos.push(
            Decoration.replace({
              widget: new DetailsWidget(summary, body, line.from),
              block: true,
            }).range(line.from, endLine.to)
          );
          blockReplaced.push({ from: line.from, to: endLine.to });
        }
        lineNo = endNo + 1;
        continue;
      }
    }

    // A table of a page is edited in its cells.
    if (page) {
      const endNo = pageTableEnd(doc, lineNo);
      if (endNo !== null) {
        const to = doc.line(endNo).to;
        if (!inSource(line.from, to)) {
          const widget = new PageTableWidget(doc.sliceString(line.from, to), state.readOnly);
          const deco = Decoration.replace({ widget, block: true }).range(line.from, to);
          decos.push(deco);
          atomic.push(deco);
          blockReplaced.push({ from: line.from, to });
        }
        lineNo = endNo + 1;
        continue;
      }
    }

    // GFM Table: header row with `|` followed by separator row `| --- | --- |`
    if (!page) {
      const endNo = tableEnd(doc, lineNo);
      if (endNo !== null) {
        const headers = parseTableRow(text);
        const alignments = parseTableAlignments(doc.line(lineNo + 1).text);
        const rows = [];
        const rowLineStarts = [];
        for (let n = lineNo + 2; n <= endNo; n++) {
          rows.push(parseTableRow(doc.line(n).text));
          rowLineStarts.push(doc.line(n).from);
        }
        const endLine = doc.line(endNo);
        if (!selectionTouches(state, line.from, endLine.to)) {
          decos.push(
            Decoration.replace({
              widget: new TableWidget(headers, rows, alignments, line.from, rowLineStarts),
              block: true,
            }).range(line.from, endLine.to)
          );
          blockReplaced.push({ from: line.from, to: endLine.to });
        }
        lineNo = endNo + 1;
        continue;
      }
    }

    lineNo++;
  }

  // A page hides block ids; a line of its own goes with the blank lines above it.
  if (page) {
    for (let n = fm ? fm.last + 2 : 2; n <= doc.lines; n++) {
      if (!isLoneId(doc, n) || overlapsRange(blockReplaced, doc.line(n).from, doc.line(n).to)) continue;
      let first = n;
      while (first - 1 > (fm ? fm.last : 1) && !doc.line(first - 1).text.trim()) first--;
      hideLines(first, n);
      for (let m = first; m <= n; m++) codeBlockLines.add(m);
    }
  }

  // A page indents lists by level and draws its own markers.
  const depths = page ? listDepths(state) : null;

  // Pass 2: Line-level decorations (headings, tasks, callouts, blockquotes, horizontal rules)
  let activeCallout = null;
  for (let n = 1; n <= doc.lines; n++) {
    if (codeBlockLines.has(n)) {
      activeCallout = null;
      continue;
    }
    const line = doc.line(n);
    if (overlapsRange(blockReplaced, line.from, line.to)) {
      activeCallout = null;
      continue;
    }

    const text = line.text;
    const isActiveLine = selectionTouches(state, line.from, line.to);
    const shown = isActiveLine && !page; // the line shows its Markdown signs

    // Callout header
    const calloutMatch = CALLOUT_HEAD_RE.exec(text);
    if (calloutMatch) {
      const type = calloutMatch[2];
      {
        activeCallout = calloutKind(type);
        decos.push(
          Decoration.line({
            class: `nd-callout nd-callout-head nd-callout-${activeCallout}`,
          }).range(line.from)
        );
        if (!isActiveLine) {
          decos.push(
            Decoration.replace({
              widget: new CalloutBadgeWidget(type, (page ? splitId(calloutMatch[3] || '')?.text : null) ?? (calloutMatch[3] || '')),
            }).range(line.from, line.to)
          );
          inlineReplaced.push({ from: line.from, to: line.to });
        }
        continue;
      }
    }

    // Callout continuation or plain blockquote
    if (/^\s*>/.test(text)) {
      if (activeCallout) {
        decos.push(
          Decoration.line({
            class: `nd-callout nd-callout-body nd-callout-${activeCallout}`,
          }).range(line.from)
        );
      } else {
        decos.push(Decoration.line({ class: 'nd-blockquote-line' }).range(line.from));
      }
      const mark = QUOTE_RE.exec(text);
      // Callouts show their source on the cursor's line in a page too.
      if (mark && !(activeCallout ? isActiveLine : shown)) {
        const to = line.from + mark[0].length;
        hide(line.from, to);
        inlineReplaced.push({ from: line.from, to });
      }
    } else {
      activeCallout = null;
    }

    // Headings
    const hMatch = HEADING_RE.exec(text);
    if (hMatch) {
      const level = hMatch[1].length;
      decos.push(Decoration.line({ class: `nd-heading nd-h${level}` }).range(line.from));
      if (!shown) {
        const markerEnd = line.from + hMatch[0].length;
        hide(line.from, markerEnd);
        inlineReplaced.push({ from: line.from, to: markerEnd });
      }
      continue;
    }

    // In a page a list item: its indentation is drawn, not typed, and the marker is one level wide.
    const item = page ? blockInfo(text) : null;
    if (item && item.indent !== undefined && !item.quote) {
      const depth = depths.get(n) ?? 0;
      const from = line.from + item.indent.length;
      const to = line.from + item.contentFrom;
      decos.push(Decoration.line({ class: 'nd-li', attributes: { style: `padding-left:${(depth + 1) * 24}px;text-indent:-24px` } }).range(line.from));
      if (from > line.from) hide(line.from, from);
      let widget;
      if (item.type === 'task') {
        const bracket = from + text.slice(item.indent.length).indexOf('[');
        const checked = /[xX]/.test(doc.sliceString(bracket + 1, bracket + 2));
        widget = new TaskCheckboxWidget(checked, bracket, true);
        if (checked && to < line.to) decos.push(Decoration.mark({ class: 'nd-task-done' }).range(to, line.to));
      } else if (item.type === 'bullet') widget = pageMarker(BULLETS[depth % 3], 'nd-bullet');
      else widget = pageMarker(numberLabel(item.number, depth, item.delimiter), 'nd-ol-mark');
      hide(from, to, { widget });
      inlineReplaced.push({ from: line.from, to });
      continue;
    }
    // A further line of an item lines up with its text.
    const indented = page && depths.has(n) ? /^[ \t]+(?=\S)/.exec(text)?.[0].length : 0;
    if (indented) {
      decos.push(Decoration.line({ class: 'nd-li', attributes: { style: `padding-left:${(depths.get(n) + 1) * 24}px` } }).range(line.from));
      hide(line.from, line.from + indented);
    }

    // Task checkboxes (clickable even on active line unless cursor is right inside `[ ]`)
    const taskMatch = TASK_RE.exec(text);
    if (taskMatch) {
      const markerFrom = line.from + taskMatch[1].length;
      const bracketFrom = markerFrom + taskMatch[2].length;
      const bracketTo = bracketFrom + 3;
      const checked = taskMatch[3].toLowerCase() === 'x';
      const textFrom = line.from + taskMatch[0].length;
      if (checked && textFrom < line.to) {
        decos.push(Decoration.mark({ class: 'nd-task-done' }).range(textFrom, line.to));
      }
      const cursorInBracket = state.selection.ranges.some(
        (r) => r.from >= bracketFrom && r.to <= bracketTo && r.empty
      );
      if (!cursorInBracket || page) {
        // The list marker is hidden too, unless the cursor is on the line.
        const from = shown ? bracketFrom : markerFrom;
        hide(from, bracketTo, { widget: new TaskCheckboxWidget(checked, bracketFrom) });
        inlineReplaced.push({ from, to: bracketTo });
      }
    } else if (!shown && !HR_RE.test(text)) {
      const bullet = BULLET_RE.exec(text);
      if (bullet) {
        const from = line.from + bullet[1].length;
        hide(from, from + 1, { widget: BULLET });
        inlineReplaced.push({ from, to: from + 1 });
      }
    }
    // A page shows the number of an item upright.
    const numbered = page ? blockInfo(text) : null;
    if (numbered?.type === 'ordered') {
      const from = line.from + numbered.quote.length + numbered.indent.length;
      const to = from + String(numbered.number).length + 1;
      decos.push(Decoration.mark({ class: 'nd-ol-mark' }).range(from, to));
    }

    // Horizontal rule
    if (HR_RE.test(text) && !shown) {
      hide(line.from, line.to, { widget: new HorizontalRuleWidget() });
      inlineReplaced.push({ from: line.from, to: line.to });
      continue;
    }
  }

  // Pass 3: Inline syntax-tree marks (bold, italic, strikethrough, inline code)
  const tree = syntaxTree(state);
  tree.iterate({
    enter(node) {
      if (
        node.name === 'StrongEmphasis' ||
        node.name === 'Emphasis' ||
        node.name === 'Strikethrough' ||
        node.name === 'InlineCode'
      ) {
        // Only the inline nodes are filtered: the Document and other ancestors
        // start on, or overlap, code and widget blocks but must still be walked.
        if (codeBlockLines.has(doc.lineAt(node.from).number)) return false;
        if (overlapsRange(blockReplaced, node.from, node.to)) return false;

        const cls =
          node.name === 'StrongEmphasis'
            ? 'nd-strong'
            : node.name === 'Emphasis'
              ? 'nd-em'
              : node.name === 'Strikethrough'
                ? 'nd-strike'
                : 'nd-inline-code';

        decos.push(Decoration.mark({ class: cls }).range(node.from, node.to));

        if (page || !selectionTouches(state, node.from, node.to)) {
          const markName =
            node.name === 'InlineCode'
              ? 'CodeMark'
              : node.name === 'Strikethrough'
                ? 'StrikethroughMark'
                : 'EmphasisMark';
          let child = node.node.firstChild;
          while (child) {
            if (child.name === markName && !overlapsRange(inlineReplaced, child.from, child.to)) {
              hide(child.from, child.to);
              inlineReplaced.push({ from: child.from, to: child.to });
            }
            child = child.nextSibling;
          }
        }
      }
      if (node.name === 'Image' || node.name === 'Link') {
        if (codeBlockLines.has(doc.lineAt(node.from).number)) return false;
        if (overlapsRange(blockReplaced, node.from, node.to)) return false;
        const url = node.node.getChild('URL');
        const marks = node.node.getChildren('LinkMark');
        if (!url || marks.length < 2 || overlapsRange(inlineReplaced, node.from, node.to)) return undefined;
        let href = doc.sliceString(url.from, url.to).replace(/^<|>$/g, '');
        const label = doc.sliceString(marks[0].to, marks[1].from);
        const touched = selectionTouches(state, node.from, node.to);
        if (node.name === 'Image') {
          // A page always shows the picture; the cursor goes before or after it.
          const src = touched && !page ? null : imageUrl(href, getHtmlLiveCallbacks);
          if (src) {
            const picture = Decoration.replace({ widget: new ImageWidget(src, label) }).range(node.from, node.to);
            decos.push(picture);
            if (page) atomic.push(picture);
            inlineReplaced.push({ from: node.from, to: node.to });
            return false;
          }
          return undefined;
        }
        // A page shows the address only while it is being typed (a link that was just made).
        const editing = page
          ? marks[0].to >= marks[1].from
            || state.selection.ranges.some((r) => r.from > marks[1].from && r.to < node.to)
          : touched;
        if (editing) return undefined;
        try { href = decodeURIComponent(href); } catch (_err) { /* not encoded */ }
        hide(marks[0].from, marks[0].to);
        hide(marks[1].from, node.to);
        inlineReplaced.push({ from: marks[0].from, to: marks[0].to }, { from: marks[1].from, to: node.to });
        if (marks[0].to < marks[1].from) {
          decos.push(
            Decoration.mark({
              class: 'nd-wikilink nd-link',
              attributes: { 'data-wikilink': href, title: `Open: ${href}` },
            }).range(marks[0].to, marks[1].from)
          );
        }
      }
      return undefined;
    },
  });

  // Pass 4: Inline math ($...$) and wikilinks ([[...]] / ![[...]]) on non-code lines
  for (let n = 1; n <= doc.lines; n++) {
    if (codeBlockLines.has(n)) continue;
    const line = doc.line(n);
    if (overlapsRange(blockReplaced, line.from, line.to)) continue;
    if (line.from === line.to) continue;

    const text = line.text;

    // Inline KaTeX math
    INLINE_MATH_RE.lastIndex = 0;
    let m;
    while ((m = INLINE_MATH_RE.exec(text)) !== null) {
      const from = line.from + m.index;
      const to = from + m[0].length;
      if (overlapsRange(inlineReplaced, from, to)) continue;
      if (selectionTouches(state, from, to)) continue;
      // Avoid matching inside inline code spans
      const before = text.slice(0, m.index);
      const backticksBefore = (before.match(/`/g) || []).length;
      if (backticksBefore % 2 === 1) continue;

      decos.push(
        Decoration.replace({
          widget: new MathWidget(m[1], false, from),
        }).range(from, to)
      );
      inlineReplaced.push({ from, to });
    }

    // ==highlights==
    HIGHLIGHT_RE.lastIndex = 0;
    while ((m = HIGHLIGHT_RE.exec(text)) !== null) {
      const from = line.from + m.index;
      const to = from + m[0].length;
      if (((text.slice(0, m.index).match(/`/g) || []).length) % 2 === 1) continue;
      decos.push(Decoration.mark({ class: 'nd-highlight' }).range(from, to));
      if (!page && selectionTouches(state, from, to)) continue;
      for (const [a, b] of [[from, from + 2], [to - 2, to]]) {
        if (overlapsRange(inlineReplaced, a, b)) continue;
        hide(a, b);
        inlineReplaced.push({ from: a, to: b });
      }
    }

    // Underline and colour
    for (const pair of tagPairs(text)) {
      const from = line.from + pair.open[0];
      const to = line.from + pair.close[1];
      const inner = line.from + pair.open[1];
      const end = line.from + pair.close[0];
      if (inner < end) decos.push(Decoration.mark({ class: pair.cls }).range(inner, end));
      if (!page && selectionTouches(state, from, to)) continue;
      for (const [a, b] of [[from, inner], [end, to]]) {
        if (overlapsRange(inlineReplaced, a, b)) continue;
        hide(a, b);
        inlineReplaced.push({ from: a, to: b });
      }
    }

    // Wikilinks & embeds
    WIKILINK_RE.lastIndex = 0;
    while ((m = WIKILINK_RE.exec(text)) !== null) {
      const from = line.from + m.index;
      const to = from + m[0].length;
      if (overlapsRange(inlineReplaced, from, to)) continue;
      const before = text.slice(0, m.index);
      const backticksBefore = (before.match(/`/g) || []).length;
      if (backticksBefore % 2 === 1) continue;

      const isEmbed = m[1] === '!';
      const target = (m[2] || '').trim();
      // A page shows the name of the note it links to, not the folders nor the block id.
      const short = page && !isEmbed ? target.replace(BLOCK_TARGET_RE, '').split('/').pop().replace(/\.md$/i, '') || 'block' : target;
      const label = (m[3] && m[3].trim()) || short;

      // A copy of a block: drawn in place, also while the cursor is beside it.
      if (page && isEmbed && BLOCK_TARGET_RE.test(target) && appOf(state).onSynced) {
        const alone = (splitId(text)?.text ?? text).trim() === m[0];
        const widget = new SyncedWidget(target, appOf(state).note, alone, state.readOnly);
        const deco = alone
          ? Decoration.replace({ widget, block: true }).range(line.from, line.to)
          : Decoration.replace({ widget }).range(from, to);
        decos.push(deco);
        atomic.push(deco);
        inlineReplaced.push({ from: alone ? line.from : from, to: alone ? line.to : to });
        continue;
      }

      const inPlace = isEmbed && typeof getHtmlLiveCallbacks === 'function' && getHtmlLiveCallbacks().onEmbed;
      const picture = page && inPlace && isPictureTarget(target);
      if (picture || !selectionTouches(state, from, to)) {
        const deco = Decoration.replace({
          widget: inPlace
            ? new EmbedWidget(target, label, getHtmlLiveCallbacks)
            : new WikilinkPillWidget(target, label, isEmbed),
        }).range(from, to);
        decos.push(deco);
        if (picture) atomic.push(deco);
        inlineReplaced.push({ from, to });
      } else {
        decos.push(
          Decoration.mark({
            class: isEmbed ? 'nd-embed-raw' : 'nd-wikilink-raw',
            attributes: { 'data-wikilink': target },
          }).range(from, to)
        );
      }
    }
  }

  if (page) {
    for (let n = 1; n <= doc.lines; n++) {
      if (codeBlockLines.has(n)) continue;
      const line = doc.line(n);
      if (overlapsRange(blockReplaced, line.from, line.to)) continue;
      const found = idAt(doc, n);
      if (found && !overlapsRange(inlineReplaced, found.from, found.to)) hide(found.from, found.to);
    }
    decoratePage(state, codeBlockLines, blockReplaced, decos);
    placeInToggles(state, decos, atomic);
  }

  return { decos: Decoration.set(decos, true), atomic: Decoration.set(atomic, true) };
}

/** The decorations of the toggle that starts at line `t.open`; returns the line to go on from. */
function drawToggle(state, t, { decos, atomic, hide, hideLines, blockReplaced, closing }) {
  const { doc } = state;
  const open = isOpen(state, t);
  const sum = doc.line(t.sum);
  if (t.open !== t.sum) hideLines(t.open, t.open);
  decos.push(Decoration.line({ class: `nd-toggle-title${t.level ? ` nd-heading nd-h${t.level}` : ''}` }).range(sum.from));
  hide(sum.from, t.titleFrom, { widget: new ToggleMark(open) });
  hide(t.titleTo, sum.to);
  if (t.titleFrom === t.titleTo) {
    const words = new PlaceholderWidget(t.level ? `Heading ${t.level}` : 'Toggle');
    decos.push(Decoration.widget({ widget: words, side: 1 }).range(t.titleFrom));
  }
  if (t.level) titleMarks(state, t, decos, hide);
  if (!open) {
    hideLines(t.sum + 1, t.close);
    return t.close + 1;
  }
  if (t.first > t.last) {
    const from = doc.line(t.sum + 1).from;
    const to = doc.line(t.close).to;
    const deco = Decoration.replace({ widget: new EmptyToggle(state.readOnly), block: true }).range(from, to);
    decos.push(deco);
    atomic.push(deco);
    blockReplaced.push({ from, to });
    return t.close + 1;
  }
  if (t.first > t.sum + 1) hideLines(t.sum + 1, t.first - 1);
  closing.set(t.last + 1, t);
  return t.first;
}

/** The title of a toggle heading is Markdown: style it and hide its marks. */
function titleMarks(state, t, decos, hide) {
  for (const w of analyze(state.doc.sliceString(t.titleFrom, t.titleTo)).wraps) {
    // Underline and colour are drawn with those of every line.
    if (!['strong', 'em', 'del', 'code'].includes(w.tag)) continue;
    const at = t.titleFrom;
    decos.push(Decoration.mark({ class: w.cls }).range(at + w.a, at + w.b));
    hide(at + w.from, at + w.a);
    hide(at + w.b, at + w.to);
  }
}

/** What a toggle holds is moved in under its title; widgets also take the colour around them. */
function placeInToggles(state, decos, atomic) {
  const { doc } = state;
  const hasToggles = toggles(doc).length > 0;
  if (!hasToggles && !colorWrappers(doc).length) return;
  for (let i = 0; i < decos.length; i++) {
    const { from, to, value } = decos[i];
    if (!value.spec.block || !value.spec.widget) continue;
    const n = doc.lineAt(from).number;
    const depth = hasToggles ? boxDepth(doc, n) + (value.spec.widget instanceof EmptyToggle ? 1 : 0) : 0;
    const cls = wrapperAt(doc, n)?.cls ?? '';
    if (!depth && !cls) continue;
    const deco = Decoration.replace({ widget: new Placed(value.spec.widget, depth * 24, cls), block: true }).range(from, to);
    const at = atomic.indexOf(decos[i]);
    if (at >= 0) atomic[at] = deco;
    decos[i] = deco;
  }
  if (!hasToggles) return;
  let n = 0;
  for (let pos = 0; n < doc.lines;) {
    const line = doc.line(++n);
    pos = line.from;
    const depth = boxDepth(doc, n);
    if (depth) decos.push(Decoration.line({ attributes: { style: `margin-left:${depth * 24}px` } }).range(pos));
  }
}

/** Placeholders, and less room for the blank lines that only separate blocks. */
function decoratePage(state, codeBlockLines, blockReplaced, decos) {
  const doc = state.doc;
  const title = titleLineNumber(state);
  const head = state.selection.main.head;
  for (let n = 1; n <= doc.lines; n++) {
    const line = doc.line(n);
    if (codeBlockLines.has(n) || overlapsRange(blockReplaced, line.from, line.to)) continue;
    const cursor = head >= line.from && head <= line.to;
    let words = '';
    if (!line.text) {
      if (cursor) words = 'Write, or press / for commands';
      else if (isGapLine(state, n)) decos.push(Decoration.line({ class: 'nd-page-gap' }).range(line.from));
    } else {
      const info = blockInfo(line.text);
      if (info.contentFrom === line.text.length) {
        if (info.type === 'heading') words = n === title ? 'Untitled' : `Heading ${info.level}`;
        else if (info.type === 'task') words = 'To-do';
        else if (info.type === 'bullet' || info.type === 'ordered') words = 'List';
      }
    }
    if (words) decos.push(Decoration.widget({ widget: new PlaceholderWidget(words), side: 1 }).range(line.to));
    if (n === title) decos.push(Decoration.line({ class: 'nd-page-title' }).range(line.from));
  }
}

/**
 * StateField providing live-preview decorations whenever enabled.
 */
export function createLivePreviewExtension(initialEnabled = true, getHtmlLiveCallbacks = null) {
  const modeField = StateField.define({
    create: () => initialEnabled,
    update(value, tr) {
      for (const e of tr.effects) {
        if (e.is(setLivePreviewModeEffect)) return Boolean(e.value);
      }
      return value;
    },
  });

  const off = { decos: Decoration.none, atomic: Decoration.none };

  const decoField = StateField.define({
    create(state) {
      return state.field(modeField) ? buildLiveDecorations(state, getHtmlLiveCallbacks) : off;
    },
    update(value, tr) {
      const enabled = tr.state.field(modeField);
      if (!enabled) return off;
      const modeChanged = tr.effects.some((e) => e.is(setLivePreviewModeEffect) || e.is(setBlockSelection)
        || e.is(setToggle) || e.is(showSource) || e.is(setTab) || e.is(setPaneFocus)
        || e.is(setCodeBlockPrefEffect))
        || tr.state.field(codeBlockPrefsField, false) !== tr.startState.field(codeBlockPrefsField, false)
        || tr.startState.facet(pageModeFacet) !== tr.state.facet(pageModeFacet)
        || tr.startState.readOnly !== tr.state.readOnly
        // Panes are editors with a theme of their own.
        || (tr.state.facet(pageModeFacet) && tr.startState.facet(EditorView.darkTheme) !== tr.state.facet(EditorView.darkTheme));
      // Long notes are parsed in steps; links and marks appear when their part is done.
      const parsed = syntaxTree(tr.state) !== syntaxTree(tr.startState);
      if (tr.docChanged || tr.selection || modeChanged || parsed) {
        return buildLiveDecorations(tr.state, getHtmlLiveCallbacks);
      }
      return value;
    },
    provide: (f) => [
      EditorView.decorations.from(f, (value) => value.decos),
      EditorView.atomicRanges.of((view) => view.state.field(f).atomic),
    ],
  });

  return [modeField, codeBlockPrefsField, decoField, createCodeToolbarExtension((s) => s.field(modeField))];
}

// ---------------------------------------------------------------------------
// Floating Selection Bubble Toolbar
// ---------------------------------------------------------------------------

const BUBBLE_ACTIONS = [
  {
    id: 'bold',
    label: 'B',
    title: 'Bold (Ctrl+B)',
    cls: 'nd-bubble-bold',
    run: (view) => toggleInlineWrap(view, '**'),
  },
  {
    id: 'italic',
    label: 'I',
    title: 'Italic (Ctrl+I)',
    cls: 'nd-bubble-italic',
    run: (view) => toggleInlineWrap(view, '*'),
  },
  {
    id: 'code',
    label: '</>',
    title: 'Code (Ctrl+`)',
    cls: 'nd-bubble-code',
    run: (view) => toggleInlineWrap(view, '`'),
  },
  {
    id: 'link',
    label: 'Link',
    title: 'Link (Ctrl+K)',
    cls: 'nd-bubble-link',
    svg: '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6.8 9.2a3 3 0 0 0 4.24 0l2.12-2.12a3 3 0 0 0-4.24-4.24L7.7 4.06"/><path d="M9.2 6.8a3 3 0 0 0-4.24 0L2.84 8.92a3 3 0 0 0 4.24 4.24L8.3 11.94"/></svg>',
    run: insertLink,
  },
  {
    id: 'math',
    label: '$',
    title: 'Math ($…$)',
    cls: 'nd-bubble-math',
    run: (view) => toggleInlineWrap(view, '$'),
  },
  {
    id: 'highlight',
    label: 'Mark',
    title: 'Highlight (==text==)',
    cls: 'nd-bubble-highlight',
    svg: '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9.5 2.5l4 4L6.2 13.8H2.2v-4L9.5 2.5z"/><path d="M2 14.5h12"/></svg>',
    run: (view) => toggleInlineWrap(view, '=='),
  },
  {
    id: 'heading',
    label: 'H',
    title: 'Heading',
    cls: 'nd-bubble-heading',
    run: cycleHeading,
  },
];

/**
 * Floating selection bubble toolbar for Markdown modes (`live` and `raw`).
 * Stays clamped within the editor viewport bounds and flips below selection near top edge.
 */
export function createSelectionBubbleExtension(getMode, custom = null, host = null) {
  // `host`: the editor the toolbar is drawn in and kept inside (a table cell is too small).
  return ViewPlugin.fromClass(
    class SelectionBubblePlugin {
      constructor(view) {
        this.view = view;
        this.dom = document.createElement('div');
        this.dom.className = 'nd-bubble-toolbar';
        this.dom.setAttribute('role', 'toolbar');
        this.dom.setAttribute('aria-label', 'Text formatting');
        this.dom.hidden = true;

        // `custom`: the buttons of a page, which shows its own in place of these.
        this.extra = custom?.build(view, this.dom, host ?? view) ?? null;
        (custom ? [] : BUBBLE_ACTIONS).forEach((act) => {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = `nd-bubble-btn ${act.cls || ''}`.trim();
          btn.title = act.title;
          btn.setAttribute('aria-label', act.title);
          if (act.svg) {
            btn.innerHTML = act.svg;
          } else {
            btn.textContent = act.label;
          }
          btn.addEventListener('mousedown', (e) => {
            e.preventDefault();
            e.stopPropagation();
            act.run(this.view);
          });
          this.dom.appendChild(btn);
        });

        (host ?? view).dom.appendChild(this.dom);

        this.rafId = null;
        this.onScroll = () => this.schedulePosition();
        this.onResize = () => this.schedulePosition();
        view.scrollDOM.addEventListener('scroll', this.onScroll, { passive: true });
        window.addEventListener('resize', this.onResize, { passive: true });
        this.schedulePosition();
      }

      update(update) {
        if (
          update.selectionSet ||
          update.docChanged ||
          update.geometryChanged ||
          update.focusChanged ||
          update.viewportChanged
        ) {
          this.schedulePosition();
        }
      }

      schedulePosition() {
        if (this.rafId != null) return;
        this.rafId = requestAnimationFrame(() => {
          this.rafId = null;
          this.position();
        });
      }

      hide() {
        this.extra?.close();
        this.dom.hidden = true;
        this.dom.classList.remove('is-visible');
      }

      position() {
        const view = this.view;
        const mode = typeof getMode === 'function' ? getMode() : 'live';
        if (mode !== 'live' && mode !== 'raw') {
          this.hide();
          return;
        }
        if (view.state.readOnly || !view.hasFocus || view.state.facet(pageModeFacet) !== Boolean(custom)) {
          this.hide();
          return;
        }

        const sel = view.state.selection.main;
        if (sel.empty) {
          this.hide();
          return;
        }
        const selectedText = view.state.sliceDoc(sel.from, sel.to);
        if (!selectedText || !selectedText.trim()) {
          this.hide();
          return;
        }

        const fromCoords = view.coordsAtPos(sel.from);
        const toCoords = view.coordsAtPos(sel.to);
        if (!fromCoords || !toCoords) {
          this.hide();
          return;
        }

        const editorRect = (host ?? view).dom.getBoundingClientRect();
        const boundsTop = Math.max(4, editorRect.top + 6);
        const boundsBottom = Math.min(window.innerHeight - 4, editorRect.bottom - 6);
        const boundsLeft = Math.max(4, editorRect.left + 8);
        const boundsRight = Math.min(window.innerWidth - 4, editorRect.right - 8);

        const selTop = Math.min(fromCoords.top, toCoords.top);
        const selBottom = Math.max(fromCoords.bottom, toCoords.bottom);

        // Hide if selection is completely scrolled outside the editor viewport
        if (selBottom < boundsTop || selTop > boundsBottom) {
          this.hide();
          return;
        }

        // Measure toolbar dimensions without flashing
        this.dom.hidden = false;
        this.dom.style.visibility = 'hidden';
        const tbRect = this.dom.getBoundingClientRect();
        const tbWidth = tbRect.width || 220;
        const tbHeight = tbRect.height || 34;

        // Horizontal center: handle multi-line selections cleanly
        let anchorX;
        if (Math.abs(fromCoords.top - toCoords.top) < 8) {
          anchorX = (fromCoords.left + toCoords.right) / 2;
        } else {
          anchorX = (fromCoords.left + Math.min(boundsRight, editorRect.left + editorRect.width / 2)) / 2;
        }
        let left = anchorX - tbWidth / 2;
        left = Math.max(boundsLeft, Math.min(boundsRight - tbWidth, left));

        // Vertical: prefer above selection; flip below if near top edge
        const gap = 8;
        let top = selTop - tbHeight - gap;
        if (top < boundsTop) {
          top = selBottom + gap;
        }
        top = Math.max(boundsTop, Math.min(boundsBottom - tbHeight, top));

        this.dom.style.left = `${Math.round(left)}px`;
        this.dom.style.top = `${Math.round(top)}px`;
        this.dom.style.visibility = 'visible';
        this.dom.classList.add('is-visible');
        this.extra?.refresh();
      }

      destroy() {
        if (this.rafId != null) {
          cancelAnimationFrame(this.rafId);
          this.rafId = null;
        }
        this.view.scrollDOM.removeEventListener('scroll', this.onScroll);
        window.removeEventListener('resize', this.onResize);
        if (this.dom.parentNode) {
          this.dom.parentNode.removeChild(this.dom);
        }
      }
    }
  );
}
