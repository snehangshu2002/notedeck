/**
 * Web bookmarks, saved so that other apps can read them:
 *
 *     <div class="nd-bookmark">
 *
 *     [Title](https://example.com/)
 *
 *     Description
 *
 *     </div>
 *
 * The website is contacted only when the user chooses to make or refresh a bookmark
 * (`onFetchBookmark`): never on paste, never when a note is opened or drawn.
 */

import { EditorSelection, StateEffect, StateField } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { WidgetType } from '@codemirror/view';
import { blockOfLine } from './blocks.js';
import { blockEdit, dispatchBlock, insertBlocks } from './block-commands.js';
import { popup } from './table-view.js';
import { appOf, button, element, notice, openForm } from './app.js';
import { BARE_RE, BOOKMARK_OPEN, LINK_RE, bookmarkAt, unescapeText } from './cards.js';

export { BOOKMARK_OPEN, bookmarkAt };

/** `text` as Markdown that only shows it: no marks, links, tags, embeds or tasks. */
export function escapeText(text) {
  return String(text).replace(/\s+/g, ' ').trim()
    .replace(/[\\`*_[\]<>#&~|=$^!@{}]/g, '\\$&')
    .replace(/:(?=\/\/)/g, '\\:')
    .replace(/www\./gi, (m) => `${m.slice(0, -1)}\\.`)
    .replace(/^[-+]/, '\\$&')
    .replace(/^(\d+)([.)])/, '$1\\$2');
}

/** A web address as a link takes it, or null. An address without `https://` gets it. */
export function webAddress(text) {
  let raw = String(text).trim();
  if (!raw || /\s/.test(raw)) return null;
  if (!/^[a-z][a-z0-9+.-]*:/i.test(raw)) {
    if (!/^[^/]+\.[^/]+/.test(raw)) return null;
    raw = `https://${raw}`;
  }
  try {
    const url = new URL(raw);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;
    return url.href.replace(/[()<>]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
  } catch (_err) {
    return null;
  }
}

export function bookmarkSource({ url, title, description }) {
  const about = escapeText(description ?? '');
  return [BOOKMARK_OPEN, '', `[${escapeText(title || url)}](${url})`, '', ...(about ? [about, ''] : []), '</div>'].join('\n');
}

/** The link around `pos`: `{from, to, url, label}`, or null. */
export function linkAt(state, pos) {
  const line = state.doc.lineAt(pos);
  for (const m of line.text.matchAll(/(?<!!)\[((?:\\.|[^\\\]])*)\]\((https?:\/\/[^\s()<>]+)\)|<(https?:\/\/[^\s<>]+)>|https?:\/\/[^\s<>()[\]]+/gi)) {
    const from = line.from + m.index;
    const to = from + m[0].length;
    if (pos < from || pos > to) continue;
    const url = webAddress(m[2] ?? m[3] ?? m[0]);
    return url && { from, to, url, label: unescapeText(m[1] ?? '') };
  }
  return null;
}

/** The link that is all there is on the line of a paragraph, or null. */
export function lineLink(state, n) {
  const line = state.doc.line(n);
  const text = line.text.trim();
  if (!LINK_RE.test(text) && !BARE_RE.test(text) && !/^<https?:\/\/[^\s<>]+>$/i.test(text)) return null;
  return linkAt(state, line.from + line.text.indexOf(text) + 1);
}

/**
 * The card for the link at `from`..`to`: in its place when the line has nothing else, else as a
 * block of its own after the one that holds it.
 */
export function placeCard(state, from, to, info) {
  if (state.readOnly) return null;
  const { doc } = state;
  const line = doc.lineAt(from);
  const source = bookmarkSource(info);
  if (line.text.trim() !== state.sliceDoc(from, to)) {
    const block = blockOfLine(state, line.number);
    return block && insertBlocks(state, block.last, source);
  }
  const above = line.number > 1 && doc.line(line.number - 1).text.trim() ? '\n' : '';
  const next = line.number < doc.lines ? doc.line(line.number + 1).text : null;
  const below = next === null || next.trim() ? '\n' : '';
  return {
    changes: { from: line.from, to: line.to, insert: above + source + below },
    selection: EditorSelection.cursor(line.from + above.length + source.length + 1),
    userEvent: 'input.bookmark',
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
    scrollIntoView: true,
  };
}

/** The card on lines `first`..`last` made a plain link again. */
export function unbookmark(state, n) {
  const found = !state.readOnly && bookmarkAt(state.doc, n);
  if (!found) return null;
  const from = state.doc.line(found.first).from;
  const link = `[${escapeText(found.title)}](${found.url})`;
  return {
    changes: { from, to: state.doc.line(found.last).to, insert: link },
    selection: EditorSelection.cursor(from + link.length),
    userEvent: 'input.bookmark',
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
  };
}

// ---------------------------------------------------------------------------
// Asking the website
// ---------------------------------------------------------------------------

const wait = StateEffect.define();
const answered = StateEffect.define();
let nextId = 1;

/** The places waiting for a website, followed through every change of the text. */
export const pendingBookmarks = StateField.define({
  create: () => [],
  update(value, tr) {
    let next = value;
    if (tr.docChanged) {
      next = next.map((p) => ({ ...p, from: tr.changes.mapPos(p.from, 1), to: Math.max(tr.changes.mapPos(p.from, 1), tr.changes.mapPos(p.to, -1)) }));
    }
    for (const e of tr.effects) {
      if (e.is(wait)) next = [...next, e.value];
      if (e.is(answered)) next = next.filter((p) => p.id !== e.value);
    }
    return next;
  },
});

/**
 * Ask the website at `url` about itself, then put a card where the text `from`..`to` is — if it
 * is still there as it was: undo, another change or closing the note cancels. A place already
 * waiting is not asked for twice.
 */
export async function makeBookmark(view, from, to, url, label = '') {
  const { onFetchBookmark } = appOf(view.state);
  const waiting = view.state.field(pendingBookmarks, false);
  if (view.state.readOnly || !onFetchBookmark || !waiting || waiting.some((p) => p.from === from && p.to === to)) return;
  const id = nextId++;
  const text = view.state.sliceDoc(from, to);
  view.dispatch({ effects: wait.of({ id, from, to }) });
  let info;
  try {
    info = await onFetchBookmark(url);
  } catch (e) {
    info = { error: String(e) };
  }
  const at = view.dom.isConnected && view.state.field(pendingBookmarks, false)?.find((p) => p.id === id);
  if (!at) return;
  view.dispatch({ effects: answered.of(id) });
  if (view.state.sliceDoc(at.from, at.to) !== text) return;
  const failed = !info || info.error;
  const spec = placeCard(view.state, at.from, at.to, {
    url,
    title: (!failed && info.title) || label || url,
    description: failed ? '' : info.description,
  });
  if (!spec) return;
  dispatchBlock(view, spec);
  if (failed) notice(view.state, `The bookmark shows the address only. ${info?.error ?? ''}`.trim());
}

/** Ask for an address and put a bookmark of it where the link line `insert` puts it. */
export function askBookmark(view, insert) {
  openForm(view, 'Web bookmark', [{ name: 'url', label: 'Address (NoteDeck visits it once)' }], 'Create bookmark', ({ url }) => {
    const address = webAddress(url);
    if (!address) return false;
    const line = insert(`[${escapeText(address)}](${address})`);
    if (line) makeBookmark(view, line.from, line.to, address);
    return true;
  });
}

async function refresh(view, n) {
  const { onFetchBookmark } = appOf(view.state);
  const found = bookmarkAt(view.state.doc, n);
  if (!found || !onFetchBookmark) return;
  const source = (doc, b) => doc.sliceString(doc.line(b.first).from, doc.line(b.last).to);
  const before = source(view.state.doc, found);
  let info;
  try {
    info = await onFetchBookmark(found.url);
  } catch (e) {
    info = { error: String(e) };
  }
  if (!view.dom.isConnected || view.state.readOnly) return;
  if (info.error) {
    notice(view.state, info.error);
    return;
  }
  const { doc } = view.state;
  for (let m = 1; m <= doc.lines; m++) {
    const now = bookmarkAt(doc, m);
    if (!now || source(doc, now) !== before) continue;
    const insert = bookmarkSource({ url: now.url, title: info.title || now.title, description: info.description });
    if (insert !== before) {
      dispatchBlock(view, {
        changes: { from: doc.line(now.first).from, to: doc.line(now.last).to, insert },
        userEvent: 'input.bookmark',
        annotations: [isolateHistory.of('full'), blockEdit.of(true)],
      });
    }
    notice(view.state, 'Bookmark refreshed');
    return;
  }
}

function edit(view, n) {
  const found = bookmarkAt(view.state.doc, n);
  if (!found) return;
  const before = view.state.sliceDoc(view.state.doc.line(found.first).from, view.state.doc.line(found.last).to);
  openForm(view, 'Edit bookmark', [
    { name: 'title', label: 'Title', value: found.title },
    { name: 'description', label: 'Description', value: found.description, type: 'area' },
  ], 'Save', ({ title, description }) => {
    const { doc } = view.state;
    for (let m = 1; m <= doc.lines; m++) {
      const now = bookmarkAt(doc, m);
      if (!now || view.state.sliceDoc(doc.line(now.first).from, doc.line(now.last).to) !== before) continue;
      if (!view.state.readOnly) {
        dispatchBlock(view, {
          changes: { from: doc.line(now.first).from, to: doc.line(now.last).to, insert: bookmarkSource({ url: now.url, title, description }) },
          userEvent: 'input.bookmark',
          annotations: [isolateHistory.of('full'), blockEdit.of(true)],
        });
      }
      break;
    }
    return true;
  });
}

export class BookmarkWidget extends WidgetType {
  constructor(found, readOnly) {
    super();
    this.found = found;
    this.readOnly = readOnly;
    this.key = `${found.url}\n${found.title}\n${found.description}`;
  }

  eq(other) {
    return other.key === this.key && other.readOnly === this.readOnly;
  }

  get estimatedHeight() {
    return 80;
  }

  toDOM(view) {
    const { url, title, description } = this.found;
    const box = element('div', 'nd-bookmark');
    const line = () => view.state.doc.lineAt(view.posAtDOM(box)).number;
    const open = () => appOf(view.state).onOpenLink?.(url);
    const card = button(box, 'nd-bookmark-card', undefined, open);
    card.title = url;
    card.appendChild(element('span', 'nd-bookmark-title', title || url));
    if (description) card.appendChild(element('span', 'nd-bookmark-desc', description));
    let host = url;
    try {
      host = new URL(url).host;
    } catch (_err) { /* the address */ }
    card.appendChild(element('span', 'nd-bookmark-host', host));
    const more = button(box, 'nd-block-more', '\u22ef', () => popup(view, more, [
      ['Open', open],
      ['Refresh details', !this.readOnly && (() => refresh(view, line()))],
      ['Edit title and description\u2026', !this.readOnly && (() => edit(view, line()))],
      ['Turn into link', !this.readOnly && (() => {
        const spec = unbookmark(view.state, line());
        if (spec) dispatchBlock(view, spec);
        view.focus();
      })],
    ], 'Bookmark'));
    more.title = 'Bookmark menu';
    more.setAttribute('aria-label', 'Bookmark menu');
    return box;
  }

  ignoreEvent() {
    return true;
  }
}

/** After a bare address was pasted on an empty line: keep the link, or make a bookmark of it. */
export function offerBookmark(view, from, to, url) {
  if (!appOf(view.state).onFetchBookmark) return;
  const text = view.state.sliceDoc(from, to);
  const box = element('div', 'ctx-menu nd-paste-offer');
  box.setAttribute('role', 'group');
  box.setAttribute('aria-label', 'Pasted link');
  const close = () => {
    document.removeEventListener('mousedown', outside, true);
    view.dom.removeEventListener('keydown', typed, true);
    view.contentDOM.removeEventListener('beforeinput', close, true);
    view.scrollDOM.removeEventListener('wheel', close);
    box.remove();
  };
  const outside = (e) => {
    if (!box.contains(e.target)) close();
  };
  // Typing on keeps the link.
  const typed = (e) => {
    if (e.key === 'Tab' && !e.shiftKey) {
      e.preventDefault();
      e.stopPropagation();
      box.querySelector('button').focus();
    } else if (!['Shift', 'Control', 'Alt', 'Meta'].includes(e.key)) close();
  };
  button(box, 'ctx-item', 'Keep as link', () => {
    close();
    view.focus();
  });
  button(box, 'ctx-item', 'Create bookmark', () => {
    close();
    view.focus();
    if (view.state.sliceDoc(from, to) === text) makeBookmark(view, from, to, url);
  });
  box.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      close();
      view.focus();
    }
  });
  document.body.appendChild(box);
  const at = view.coordsAtPos(to) ?? view.dom.getBoundingClientRect();
  box.style.left = `${Math.max(8, Math.min(window.innerWidth - box.offsetWidth - 8, at.left))}px`;
  box.style.top = `${Math.min(window.innerHeight - box.offsetHeight - 8, at.bottom + 4)}px`;
  document.addEventListener('mousedown', outside, true);
  view.dom.addEventListener('keydown', typed, true);
  view.contentDOM.addEventListener('beforeinput', close, true);
  view.scrollDOM.addEventListener('wheel', close, { passive: true });
}
