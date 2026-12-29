/**
 * What the blocks that need the app (synced blocks, buttons, bookmarks) share: the calls into
 * the app, and a small dialog.
 */

import { Facet } from '@codemirror/state';

/**
 * `() => ({note, onSynced, onEditOriginal, onBlocks, onBlockId, onBlockCopies, onFetchBookmark,
 * onOpenLink, onQueryLinks, onNotice, baseUrl})`; `note` is the path of the note in its folder.
 */
export const appFacet = Facet.define({ combine: (values) => values[0] ?? (() => ({})) });

export const appOf = (state) => state.facet(appFacet)();

export const notice = (state, text) => appOf(state).onNotice?.(text);

export function element(tag, cls, text) {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
}

export function button(parent, cls, text, run) {
  const el = parent.appendChild(element('button', cls, text));
  el.type = 'button';
  // The editor keeps the focus and its selection until something is chosen.
  el.addEventListener('mousedown', (e) => e.preventDefault());
  if (run) el.addEventListener('click', run);
  return el;
}

/**
 * A dialog in the middle of the window. `fields`: `{name, label, value, type, options}` with
 * type `text` (default), `area` or `select`. `submit(values)` closes it unless it answers false.
 */
export function openForm(view, title, fields, submitLabel, submit) {
  const back = element('div', 'nd-form-back');
  const form = back.appendChild(element('form', 'ctx-menu nd-form'));
  form.setAttribute('role', 'dialog');
  form.setAttribute('aria-modal', 'true');
  form.setAttribute('aria-label', title);
  form.appendChild(element('div', 'nd-form-title', title));
  const inputs = fields.map(({ name, label, value = '', type = 'text', options }) => {
    const row = form.appendChild(element('label', 'nd-form-row'));
    row.appendChild(element('span', '', label));
    const input = row.appendChild(element(type === 'area' ? 'textarea' : type === 'select' ? 'select' : 'input'));
    if (type === 'select') {
      for (const [v, text] of options) input.appendChild(element('option', '', text)).value = v;
    } else if (type === 'area') {
      input.rows = 8;
      input.spellcheck = false;
    } else input.type = 'text';
    input.value = value;
    input.dataset.name = name;
    return input;
  });
  const row = form.appendChild(element('div', 'nd-form-buttons'));
  const close = () => {
    back.remove();
    view.focus();
  };
  button(row, 'btn', 'Cancel', close);
  const ok = button(row, 'btn primary', submitLabel);
  ok.type = 'submit';
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    if (submit(Object.fromEntries(inputs.map((i) => [i.dataset.name, i.value]))) !== false) close();
  });
  back.addEventListener('keydown', (e) => {
    e.stopPropagation();
    if (e.key === 'Escape') {
      e.preventDefault();
      close();
    }
  });
  back.addEventListener('mousedown', (e) => {
    if (e.target === back) close();
  });
  document.body.appendChild(back);
  inputs[0]?.focus();
  inputs[0]?.select?.();
}
