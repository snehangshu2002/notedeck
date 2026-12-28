/**
 * The small popups of a page: a date picker and an emoji picker. Both are drawn over the editor,
 * close on Escape or a press outside, and give the cursor back.
 */

import { EditorSelection } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { blockInfo } from './page-mode.js';
import { EMOJI, findEmoji } from './emoji.js';

const element = (tag, cls, text) => {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text) el.textContent = text;
  return el;
};

export function stored(key, fallback) {
  try {
    return JSON.parse(window.localStorage.getItem(key)) ?? fallback;
  } catch (_err) {
    return fallback;
  }
}

export function store(key, value) {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch (_err) { /* no storage */ }
}

/** A date the way the rest of the app writes dates. */
export const readableDate = (date) => date.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
const isoDate = (date) => [date.getFullYear(), date.getMonth() + 1, date.getDate()]
  .map((part) => String(part).padStart(2, '0')).join('-');

export const daysFromNow = (days) => {
  const date = new Date();
  date.setDate(date.getDate() + days);
  return date;
};

/** A date at `pos`: readable text, or the due date of the to-do it is put in. */
export function insertDate(view, pos, date) {
  const { state } = view;
  if (state.readOnly) return;
  const at = Math.min(pos, state.doc.length);
  const line = state.doc.lineAt(at);
  const task = blockInfo(line.text).type === 'task';
  const space = task && at > line.from && !/\s/.test(line.text[at - line.from - 1]) ? ' ' : '';
  const text = task ? `${space}\u{1f4c5} ${isoDate(date)}` : readableDate(date);
  view.dispatch({
    changes: { from: at, insert: text },
    selection: EditorSelection.cursor(at + text.length),
    userEvent: 'input.complete',
    annotations: isolateHistory.of('full'),
    scrollIntoView: true,
  });
}

/** Put `content` in a box beside `pos`; returns the function that closes it. */
function popup(view, pos, content, label) {
  const box = element('div', 'ctx-menu nd-picker');
  box.setAttribute('role', 'dialog');
  box.setAttribute('aria-label', label);
  box.appendChild(content);
  document.body.appendChild(box);
  const at = view.coordsAtPos(Math.min(pos, view.state.doc.length)) ?? view.dom.getBoundingClientRect();
  const size = box.getBoundingClientRect();
  const top = at.bottom + 4 + size.height > window.innerHeight ? Math.max(8, at.top - size.height - 4) : at.bottom + 4;
  box.style.left = `${Math.max(8, Math.min(window.innerWidth - size.width - 8, at.left))}px`;
  box.style.top = `${top}px`;
  const close = () => {
    document.removeEventListener('mousedown', outside, true);
    box.remove();
    view.focus();
  };
  const outside = (e) => {
    if (!box.contains(e.target)) close();
  };
  document.addEventListener('mousedown', outside, true);
  box.addEventListener('keydown', (e) => {
    e.stopPropagation();
    if (e.key === 'Escape') {
      e.preventDefault();
      close();
    }
  });
  return close;
}

export function openDatePicker(view, pos) {
  const root = element('div', 'nd-datepick');
  const quick = root.appendChild(element('div', 'nd-datepick-quick'));
  const head = root.appendChild(element('div', 'nd-datepick-head'));
  const grid = root.appendChild(element('div', 'nd-datepick-grid'));
  let close = null;
  const pick = (date) => {
    close();
    insertDate(view, pos, date);
  };
  const button = (parent, text, run, cls = 'ctx-item') => {
    const el = parent.appendChild(element('button', cls, text));
    el.type = 'button';
    el.addEventListener('click', run);
    return el;
  };
  button(quick, 'Today', () => pick(daysFromNow(0)));
  button(quick, 'Tomorrow', () => pick(daysFromNow(1)));
  button(quick, 'Next week', () => pick(daysFromNow(7)));
  const today = new Date();
  let month = new Date(today.getFullYear(), today.getMonth(), 1);
  const draw = () => {
    head.textContent = '';
    button(head, '\u2039', () => { month = new Date(month.getFullYear(), month.getMonth() - 1, 1); draw(); }, 'nd-datepick-step')
      .setAttribute('aria-label', 'Previous month');
    head.appendChild(element('span', '', month.toLocaleDateString(undefined, { month: 'long', year: 'numeric' })));
    button(head, '\u203a', () => { month = new Date(month.getFullYear(), month.getMonth() + 1, 1); draw(); }, 'nd-datepick-step')
      .setAttribute('aria-label', 'Next month');
    grid.textContent = '';
    for (const name of ['Mo', 'Tu', 'We', 'Th', 'Fr', 'Sa', 'Su']) grid.appendChild(element('span', 'nd-datepick-name', name));
    const blanks = (month.getDay() + 6) % 7;
    for (let i = 0; i < blanks; i++) grid.appendChild(element('span'));
    const days = new Date(month.getFullYear(), month.getMonth() + 1, 0).getDate();
    for (let d = 1; d <= days; d++) {
      const date = new Date(month.getFullYear(), month.getMonth(), d);
      const el = button(grid, String(d), () => pick(date), 'nd-datepick-day');
      el.setAttribute('aria-label', readableDate(date));
      if (date.toDateString() === today.toDateString()) el.classList.add('is-today');
    }
  };
  draw();
  close = popup(view, pos, root, 'Pick a date');
  quick.querySelector('button').focus();
}

const RECENT = 'nd.emoji.recent';

export function insertEmoji(view, from, to, char) {
  if (view.state.readOnly) return;
  store(RECENT, [char, ...stored(RECENT, []).filter((c) => c !== char)].slice(0, 16));
  view.dispatch({
    changes: { from, to, insert: char },
    selection: EditorSelection.cursor(from + char.length),
    userEvent: 'input.complete',
    annotations: isolateHistory.of('full'),
    scrollIntoView: true,
  });
}

export function openEmojiPicker(view, pos) {
  const root = element('div', 'nd-emojipick');
  const search = root.appendChild(element('input', 'nd-emojipick-search'));
  search.type = 'text';
  search.placeholder = 'Search emoji';
  search.setAttribute('aria-label', 'Search emoji');
  const list = root.appendChild(element('div', 'nd-emojipick-list'));
  let close = null;
  const pick = (char) => {
    close();
    const at = Math.min(pos, view.state.doc.length);
    insertEmoji(view, at, at, char);
  };
  const group = (title, entries) => {
    if (!entries.length) return;
    list.appendChild(element('div', 'nd-emojipick-title', title));
    const grid = list.appendChild(element('div', 'nd-emojipick-grid'));
    for (const e of entries) {
      const el = grid.appendChild(element('button', 'nd-emojipick-item', e.char));
      el.type = 'button';
      el.title = `:${e.name}:`;
      el.setAttribute('aria-label', e.name.replaceAll('_', ' '));
      el.addEventListener('click', () => pick(e.char));
    }
  };
  const draw = () => {
    list.textContent = '';
    const q = search.value.trim();
    if (q) {
      const found = findEmoji(q);
      group('Found', found);
      if (!found.length) list.appendChild(element('div', 'nd-emojipick-title', 'No results'));
      return;
    }
    group('Recently used', stored(RECENT, []).map((char) => EMOJI.find((e) => e.char === char)).filter(Boolean));
    for (const name of new Set(EMOJI.map((e) => e.group))) group(name, EMOJI.filter((e) => e.group === name));
  };
  search.addEventListener('input', draw);
  root.addEventListener('keydown', (e) => {
    const items = [...list.querySelectorAll('.nd-emojipick-item')];
    const at = items.indexOf(document.activeElement);
    if (e.key === 'Enter' && e.target === search) {
      e.preventDefault();
      items[0]?.click();
      return;
    }
    const step = { ArrowRight: 1, ArrowLeft: -1, ArrowDown: at < 0 ? 1 : 8, ArrowUp: -8 }[e.key];
    if (step === undefined || (at < 0 && e.key !== 'ArrowDown')) return;
    e.preventDefault();
    if (at + step < 0) search.focus();
    else items[at < 0 ? 0 : Math.min(items.length - 1, at + step)]?.focus();
  });
  draw();
  close = popup(view, pos, root, 'Pick an emoji');
  search.focus();
}
