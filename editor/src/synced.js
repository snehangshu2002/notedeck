/**
 * Synced blocks: `![[Note#^id]]` shows a copy of a block, which is edited in the original only.
 * The app draws the copy (`onSynced`); nothing of the note it comes from runs here.
 */

import { isolateHistory } from '@codemirror/commands';
import { WidgetType } from '@codemirror/view';
import { blockOfLine, firstBodyLine } from './blocks.js';
import { blockEdit, dispatchBlock, idOf } from './block-commands.js';
import { BLOCK_TARGET_RE, isSyncId, newId, splitId } from './blockids.js';
import { blockInfo, isLocalAddress, pictureInsert, titleLineNumber } from './page-mode.js';
import { appOf, button, element, notice } from './app.js';

/** The name a `[[link]]` to the note `path` uses. */
export const linkName = (path) => path.replace(/\.(md|markdown|mdown|mkd)$/i, '');

/**
 * The id of the block that starts on line `n`, and the change that gives it one when it has
 * none: `{id, spec}` (`spec` null: nothing to change). `ids`: the document new ids must not be
 * in, which in a column or tab is the whole note.
 */
export function blockId(state, n, ids = state.doc) {
  const block = blockOfLine(state, n);
  if (!block || block.title || block.type === 'empty' || block.first < firstBodyLine(state)) return null;
  const has = idOf(state, block);
  // The id of a linked task's sync goes when the task is unlinked: the block gets its own.
  if (has && !isSyncId(has)) return { id: has, spec: null };
  if (state.readOnly) return null;
  const { doc } = state;
  const id = newId(ids);
  let changes;
  if (['paragraph', 'heading', 'item', 'picture'].includes(block.type)) {
    let at = block.type === 'heading' ? block.first : block.last;
    if (block.type === 'item') {
      at = block.first;
      while (at < block.last && (blockOfLine(state, at + 1)?.depth ?? 0) <= block.depth && doc.line(at + 1).text.trim()) at++;
    }
    const line = doc.line(at);
    const sync = has && splitId(line.text);
    const kept = (sync ? sync.text : line.text).replace(/[ \t]+$/, '').length;
    changes = sync
      ? { from: line.from + kept, to: line.from + kept, insert: ` ^${id}` }
      : { from: line.from + kept, to: line.to, insert: ` ^${id}` };
  } else {
    const line = doc.line(block.last);
    const next = block.last < doc.lines && doc.line(block.last + 1).text.trim() ? '\n' : '';
    changes = { from: line.to, insert: `\n\n^${id}${next}` };
  }
  return { id, spec: { changes, userEvent: 'input.blockid', annotations: [isolateHistory.of('full'), blockEdit.of(true)] } };
}

/**
 * Copy `[[Note#^id]]` (`embed`: `![[Note#^id]]`) of the block on line `n` of `view`; `main` is
 * the note's editor when `view` is that of a column or tab.
 */
export async function copyBlockLink(view, main, n, embed) {
  const app = appOf(view.state);
  const found = app.note && blockId(view.state, n, main.state.doc);
  if (!found) return;
  if (found.spec) dispatchBlock(view, found.spec);
  try {
    await navigator.clipboard.writeText(`${embed ? '!' : ''}[[${linkName(app.note)}#^${found.id}]]`);
    notice(view.state, embed ? 'Synced block copied. Paste it in a page of this folder.' : 'Link to the block copied');
  } catch (_err) {
    notice(view.state, 'The link could not be copied');
  }
}

/** The lines of the copy `![[target]]` on line `n` replaced by the block's `markdown`. */
export function unsync(state, n, target, markdown) {
  if (state.readOnly || n > state.doc.lines) return null;
  const { doc } = state;
  const line = doc.line(n);
  const found = [...line.text.matchAll(/!\[\[([^\]|\n]+)(?:\|[^\]\n]*)?\]\]/g)].find((m) => m[1].trim() === target);
  if (!found || !markdown) return null;
  const info = blockInfo(line.text);
  const before = line.text.slice(0, found.index);
  const rest = line.text.slice(found.index + found[0].length);
  const restText = splitId(rest)?.text ?? rest;
  const alone = !before.slice(info.contentFrom).trim() && !restText.trim();
  let text = markdown;
  let from = line.from + found.index;
  let to = from + found[0].length;
  if (alone) {
    // A list item that was only the copy becomes the items of the block.
    const items = info.marker && /^(?:[-*+]|\d+[.)])[ \t]/.test(markdown);
    // The lines after the first go under the text of the item or quote the copy was in.
    const indent = info.quote + (items ? info.indent : ' '.repeat(before.length - info.quote.length));
    text = text.split('\n').map((t, i) => (i && t ? indent + t : i ? indent.trimEnd() : t)).join('\n');
    if (!info.marker && !info.quote) {
      if (n > firstBodyLine(state) && doc.line(n - 1).text.trim()) text = `\n${text}`;
      if (n < doc.lines && doc.line(n + 1).text.trim()) text = `${text}\n`;
    }
    if (items) from = line.from + info.quote.length + info.indent.length;
  } else if (markdown.includes('\n')) text = `\n\n${markdown}\n\n`;
  return {
    changes: { from, to, insert: text },
    userEvent: 'input.unsync',
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
    scrollIntoView: true,
  };
}

// ---------------------------------------------------------------------------
// The copy as drawn
// ---------------------------------------------------------------------------

/** What was last drawn for each copy, so that drawing it again does not jump. */
const drawn = new Map();

/** Math, pictures and links of a drawn copy. */
function finish(view, body) {
  const app = appOf(view.state);
  for (const el of body.querySelectorAll('[data-math-style]')) {
    const source = el.textContent;
    try {
      window.katex?.render(source, el, { displayMode: el.getAttribute('data-math-style') === 'display', throwOnError: false });
    } catch (_err) {
      el.textContent = source;
    }
  }
  for (const img of body.querySelectorAll('img')) {
    const src = img.getAttribute('src') ?? '';
    // Nothing is fetched from the web for a copy.
    if (!app.baseUrl || !isLocalAddress(src)) {
      img.replaceWith(element('span', 'nd-embed-missing', img.alt || 'picture'));
      continue;
    }
    img.addEventListener('load', () => view.requestMeasure());
    img.src = new URL(src, app.baseUrl).href;
  }
  for (const link of body.querySelectorAll('a')) link.setAttribute('draggable', 'false');
}

/** A click on a link inside a copy: nothing may take the app's page elsewhere. */
function follow(view, e) {
  const link = e.target instanceof Element && e.target.closest('a');
  if (!link) return;
  e.preventDefault();
  let target = link.getAttribute('data-wikilink') ?? link.getAttribute('data-embed');
  if (!target) {
    target = link.getAttribute('href') ?? '';
    if (!/^[a-z][a-z0-9+.-]*:/i.test(target)) {
      try {
        target = decodeURIComponent(target);
      } catch (_err) { /* as written */ }
    }
  }
  if (target && target !== '#') appOf(view.state).onOpenLink?.(target);
}

export class SyncedWidget extends WidgetType {
  constructor(target, note, block, readOnly) {
    super();
    this.target = target;
    this.note = note;
    this.block = block;
    this.readOnly = readOnly;
  }

  eq(other) {
    return other.target === this.target && other.note === this.note && other.block === this.block && other.readOnly === this.readOnly;
  }

  toDOM(view) {
    const box = element(this.block ? 'div' : 'span', 'nd-synced');
    const body = box.appendChild(element('div', 'nd-synced-body', 'Synced block'));
    const key = `${this.note}\n${this.target}`;
    let shown = null;
    let asked = 0;
    const show = (html) => {
      if (html === shown) return;
      shown = html;
      body.innerHTML = html;
      finish(view, body);
      view.requestMeasure();
    };
    const load = async () => {
      const turn = ++asked;
      const { onSynced } = appOf(view.state);
      if (!onSynced) return null;
      let got;
      try {
        got = await onSynced(this.target);
      } catch (e) {
        got = { error: String(e), html: '' };
      }
      if (turn !== asked) return got;
      drawn.set(key, got.html);
      if (drawn.size > 200) drawn.delete(drawn.keys().next().value);
      if (got.html) show(got.html);
      else body.textContent = got.error ?? '';
      return got;
    };
    if (drawn.get(key)) show(drawn.get(key));
    box.ndReload = load;
    load();

    const bar = box.appendChild(element('span', 'nd-synced-bar'));
    button(bar, 'nd-synced-action', 'Edit original', () => appOf(view.state).onEditOriginal?.(this.target));
    if (!this.readOnly) {
      button(bar, 'nd-synced-action', 'Unsync', async () => {
        const got = await load();
        if (!box.isConnected) return;
        if (!got || got.error) {
          notice(view.state, got?.error ?? 'The block cannot be read');
          return;
        }
        const n = view.state.doc.lineAt(view.posAtDOM(box)).number;
        const spec = unsync(view.state, n, this.target, got.markdown);
        if (spec) {
          dispatchBlock(view, spec);
          view.focus();
        }
      });
    }
    body.addEventListener('click', (e) => follow(view, e));
    return box;
  }

  ignoreEvent() {
    return true;
  }
}

/** Read every copy on screen again; the text and the cursor stay as they are. */
export function refreshSynced(root) {
  for (const box of root.querySelectorAll('.nd-synced')) box.ndReload?.();
}

// ---------------------------------------------------------------------------
// Choosing a block ("/" Synced block)
// ---------------------------------------------------------------------------

/** The blocks of the note being edited, as the app lists those of another. */
export function ownBlocks(state) {
  const out = [];
  const title = titleLineNumber(state);
  for (let n = firstBodyLine(state); n <= state.doc.lines; n++) {
    const block = blockOfLine(state, n);
    if (!block || block.first !== n || n === title || block.type === 'empty') continue;
    const text = (splitId(state.doc.line(n).text)?.text ?? state.doc.line(n).text).replace(/<[^>]*>/g, '').trim();
    const id = idOf(state, block);
    out.push({ line: n, text: text.slice(0, 90) || block.type, id: isSyncId(id) ? null : id });
  }
  return out;
}

const PASTED_RE = /^!?\[\[([^\]|\n]+)(?:\|[^\]\n]*)?\]\]$/;

/** Ask for a note and a block of it, and put its copy at `pos`. */
export function openSyncPicker(view, pos) {
  const app = appOf(view.state);
  if (!app.onSynced || view.state.readOnly) return;
  const back = element('div', 'nd-form-back');
  const box = back.appendChild(element('div', 'ctx-menu nd-form nd-sync-picker'));
  box.setAttribute('role', 'dialog');
  box.setAttribute('aria-modal', 'true');
  box.setAttribute('aria-label', 'Synced block');
  const title = box.appendChild(element('div', 'nd-form-title', 'Synced block: choose a note of this folder'));
  const search = box.appendChild(element('input', ''));
  search.type = 'text';
  search.placeholder = 'Search notes, or paste a block link';
  search.setAttribute('aria-label', search.placeholder);
  const list = box.appendChild(element('div', 'nd-sync-list'));
  // The place follows the text while the dialog is open.
  const at = { pos, doc: view.state.doc };
  const close = () => {
    back.remove();
    view.focus();
  };
  const insert = (target) => {
    close();
    const from = Math.min(at.pos, view.state.doc.length);
    const put = pictureInsert(view.state, from, from, [`![[${target}]]`]);
    view.dispatch({
      changes: { from: put.from, to: put.to, insert: put.insert },
      selection: { anchor: put.end },
      userEvent: 'input.complete',
      annotations: isolateHistory.of('full'),
      scrollIntoView: true,
    });
  };
  const entry = (label, detail, run) => {
    const el = button(list, 'ctx-item', undefined, run);
    el.appendChild(element('span', '', label));
    if (detail) el.appendChild(element('kbd', '', detail));
    return el;
  };
  const choose = async (path, b) => {
    let { id } = b;
    try {
      if (!id && path === app.note) {
        const found = blockId(view.state, b.line);
        if (found?.spec) dispatchBlock(view, found.spec);
        id = found?.id;
      } else if (!id) id = await app.onBlockId(path, b.line, b.text);
      if (id) insert(`${linkName(path)}#^${id}`);
    } catch (e) {
      close();
      notice(view.state, String(e));
    }
  };
  const blocksOf = async (path) => {
    title.textContent = `Choose a block of ${linkName(path)}`;
    search.value = '';
    search.hidden = true;
    list.textContent = 'Reading\u2026';
    try {
      const blocks = path === app.note ? ownBlocks(view.state) : await app.onBlocks(path);
      list.textContent = blocks.length ? '' : 'This note has no blocks yet.';
      for (const b of blocks) entry(b.text, b.id ? `^${b.id}` : '', () => choose(path, b));
      list.querySelector('button')?.focus();
    } catch (e) {
      list.textContent = String(e);
    }
  };
  let turn = 0;
  const find = async () => {
    const mine = ++turn;
    const query = search.value.trim();
    const pasted = PASTED_RE.exec(query);
    if (pasted && BLOCK_TARGET_RE.test(pasted[1])) {
      list.textContent = '';
      entry('Insert this block', pasted[1], () => insert(pasted[1]));
      return;
    }
    const notes = ((await app.onQueryLinks?.(query)) ?? []).filter((p) => /\.(md|markdown|mdown|mkd)$/i.test(p.path));
    if (mine !== turn || search.hidden) return;
    list.textContent = notes.length ? '' : 'No notes found';
    for (const note of notes.slice(0, 30)) entry(note.title?.trim() || note.name || note.path, note.path, () => blocksOf(note.path));
  };
  search.addEventListener('input', find);
  back.addEventListener('keydown', (e) => {
    e.stopPropagation();
    const items = [...list.querySelectorAll('.ctx-item')];
    const now = items.indexOf(document.activeElement);
    if (e.key === 'Escape') close();
    else if (e.key === 'ArrowDown') items[Math.min(items.length - 1, now + 1)]?.focus();
    else if (e.key === 'ArrowUp') (now <= 0 ? search : items[now - 1]).focus();
    else if (e.key === 'Enter' && e.target === search) items[0]?.click();
    else return;
    e.preventDefault();
  });
  back.addEventListener('mousedown', (e) => {
    if (e.target === back) close();
  });
  document.body.appendChild(back);
  search.focus();
  find();
}
