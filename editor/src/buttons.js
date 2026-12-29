/**
 * Buttons: a fenced `nd-button` block with a label and the Markdown a click inserts. A click only
 * inserts text; nothing is run and no link is opened. The backend's rules for the fence are
 * `parse_button` in `crates/notedeck-types/src/page.rs`.
 *
 *     ```nd-button
 *     label: Add task
 *     icon: ✅
 *     insert: below
 *     ---
 *     - [ ] {{cursor}}
 *     ```
 */

import { EditorSelection } from '@codemirror/state';
import { isolateHistory } from '@codemirror/commands';
import { WidgetType } from '@codemirror/view';
import { blockOfLine } from './blocks.js';
import { blockEdit, deleteBlocks, dispatchBlock, insertBlocks } from './block-commands.js';
import { popup } from './table-view.js';
import { showSource } from './toggles.js';
import { appOf, button, element, openForm } from './app.js';
import { PLACES, buttonAt, parseButton } from './cards.js';

export { PLACES, buttonAt, parseButton };

/** A button as its fence, which is longer than any fence in what it inserts. */
export function buttonSource({ label, icon, insert, body }) {
  const one = (text) => String(text).replace(/[\r\n]+/g, ' ').trim();
  const longest = Math.max(2, ...body.split('\n').map((l) => /^\s*(`*)/.exec(l)[1].length));
  const fence = '`'.repeat(longest + 1);
  return [
    `${fence}nd-button`,
    `label: ${one(label)}`,
    ...(one(icon) ? [`icon: ${one(icon)}`] : []),
    ...(insert && insert !== 'below' ? [`insert: ${insert}`] : []),
    '---',
    ...body.replace(/\r\n?/g, '\n').replace(/\s+$/, '').split('\n'),
    fence,
  ].join('\n');
}

/**
 * `{{date}}`, `{{time}}`, `{{title}}` and `{{cursor}}`, by the rules of templates
 * (`daily::expand`): anything else stays, and values are never filled in again.
 */
export function expandTemplate(text, vars) {
  let cursor = null;
  let out = '';
  let last = 0;
  for (const m of text.matchAll(/\{\{(date|time|title|cursor)\}\}/g)) {
    out += text.slice(last, m.index);
    last = m.index + m[0].length;
    if (m[1] === 'cursor') cursor ??= out.length;
    else out += vars[m[1]] ?? '';
  }
  return { text: out + text.slice(last), cursor };
}

const two = (n) => String(n).padStart(2, '0');

export function templateVars(note, now = new Date()) {
  return {
    date: `${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}`,
    time: `${two(now.getHours())}:${two(now.getMinutes())}`,
    title: (note ?? '').split('/').pop().replace(/\.(md|markdown|mdown|mkd)$/i, ''),
  };
}

/** A click on the button that starts on line `n`: its content as blocks, one undo step. */
export function pressButton(state, n, vars) {
  const found = !state.readOnly && buttonAt(state.doc, n);
  const block = found && blockOfLine(state, n);
  if (!block) return null;
  const filled = expandTemplate(found.button.body, vars);
  const lead = /^(?:[ \t]*\n)*/.exec(filled.text)[0].length;
  const text = filled.text.slice(lead);
  const { insert } = found.button;
  const after = insert === 'end' ? state.doc.lines : insert === 'above' ? block.first - 1 : block.last;
  const spec = insertBlocks(state, after, text);
  if (spec && filled.cursor !== null) {
    const doc = state.changes(spec.changes).apply(state.doc);
    const at = spec.blocks.from + Math.max(0, filled.cursor - lead);
    if (doc.sliceString(spec.blocks.from, at) === text.slice(0, at - spec.blocks.from)) spec.selection = EditorSelection.cursor(at);
  }
  return spec;
}

/** Lines `first`..`last` become `values`. */
function rewrite(state, first, last, values) {
  return {
    changes: { from: state.doc.line(first).from, to: state.doc.line(last).to, insert: buttonSource(values) },
    selection: EditorSelection.cursor(state.doc.line(first).from),
    userEvent: 'input.button',
    annotations: [isolateHistory.of('full'), blockEdit.of(true)],
    scrollIntoView: true,
  };
}

const fields = (b) => [
  { name: 'label', label: 'Label', value: b.label },
  { name: 'icon', label: 'Icon (an emoji, optional)', value: b.icon },
  { name: 'insert', label: 'A click inserts', type: 'select', options: PLACES, value: b.insert },
  { name: 'body', label: 'Content (Markdown; {{date}}, {{time}}, {{title}}, {{cursor}})', type: 'area', value: b.body },
];

const complete = (v) => Boolean(v.label.trim() && v.body.trim());

/** Change the button on line `n`, or make one (`insert(source)`) when `n` is null. */
export function editButton(view, n, insert = null) {
  const found = n === null ? null : buttonAt(view.state.doc, n);
  if (n !== null && !found) return;
  const was = found?.button ?? { label: 'Add task', icon: '\u2705', insert: 'below', body: '- [ ] {{cursor}}' };
  const before = found && view.state.sliceDoc(view.state.doc.line(found.first).from, view.state.doc.line(found.last).to);
  openForm(view, found ? 'Edit button' : 'New button', fields(was), found ? 'Save' : 'Add button', (values) => {
    if (!complete(values)) return false;
    if (!found) {
      insert(buttonSource(values));
      return true;
    }
    // The note may have changed while the dialog was open: the same button is looked for.
    const { doc } = view.state;
    for (let m = 1; m <= doc.lines; m++) {
      const now = buttonAt(doc, m);
      if (now && view.state.sliceDoc(doc.line(now.first).from, doc.line(now.last).to) === before) {
        if (!view.state.readOnly) dispatchBlock(view, rewrite(view.state, now.first, now.last, values));
        return true;
      }
    }
    return true;
  });
}

export class ButtonWidget extends WidgetType {
  constructor(found, readOnly) {
    super();
    this.button = found.button;
    this.readOnly = readOnly;
    this.key = JSON.stringify(found.button);
  }

  eq(other) {
    return other.key === this.key && other.readOnly === this.readOnly;
  }

  get estimatedHeight() {
    return 40;
  }

  toDOM(view) {
    const box = element('div', 'nd-button-block');
    const line = () => view.state.doc.lineAt(view.posAtDOM(box)).number;
    const press = button(box, 'nd-button', `${this.button.icon ? `${this.button.icon} ` : ''}${this.button.label}`, () => {
      const spec = pressButton(view.state, line(), templateVars(appOf(view.state).note));
      if (!spec) return;
      dispatchBlock(view, spec);
      view.focus();
    });
    press.disabled = this.readOnly;
    press.title = 'Insert the content of this button';
    if (!this.readOnly) {
      const more = button(box, 'nd-block-more', '\u22ef', () => popup(view, more, [
        ['Edit button\u2026', () => editButton(view, line())],
        ['Edit source', () => {
          const found = buttonAt(view.state.doc, line());
          if (!found) return;
          const from = view.state.doc.line(found.first).from;
          view.dispatch({ selection: { anchor: from }, effects: showSource.of({ from, to: view.state.doc.line(found.last).to }) });
          view.focus();
        }],
        null,
        ['Delete', () => {
          const spec = deleteBlocks(view.state, line(), line());
          if (spec) dispatchBlock(view, spec);
          view.focus();
        }, { danger: true }],
      ], 'Button'));
      more.title = 'Button menu';
      more.setAttribute('aria-label', 'Button menu');
    }
    return box;
  }

  ignoreEvent() {
    return true;
  }
}
