/**
 * Markdown formatting commands shared by the toolbar, the selection bubble and the keyboard.
 */

import { EditorSelection } from '@codemirror/state';

/** Wrap the selection in marks, or take them off again. An empty selection wraps the word. */
export function toggleInlineWrap(view, openMark, closeMark = openMark) {
  const { state } = view;
  let { from, to } = state.selection.main;
  if (from === to) {
    const word = state.wordAt(from);
    if (word) ({ from, to } = word);
  }
  const oLen = openMark.length;
  const cLen = closeMark.length;
  const text = state.sliceDoc(from, to);

  // Marks inside the selection.
  if (text.length >= oLen + cLen && text.startsWith(openMark) && text.endsWith(closeMark)) {
    const inner = text.slice(oLen, text.length - cLen);
    view.dispatch({
      changes: { from, to, insert: inner },
      selection: { anchor: from, head: from + inner.length },
    });
    view.focus();
    return true;
  }
  // Marks right outside it. `*` next to another `*` belongs to bold, not italic.
  const before = state.sliceDoc(Math.max(0, from - oLen), from);
  const after = state.sliceDoc(to, to + cLen);
  const doubled =
    openMark === '*' && state.sliceDoc(Math.max(0, from - 2), from) === '**' && state.sliceDoc(Math.max(0, from - 3), from) !== '***';
  if (before === openMark && after === closeMark && !doubled) {
    view.dispatch({
      changes: [
        { from: from - oLen, to: from },
        { from: to, to: to + cLen },
      ],
      selection: { anchor: from - oLen, head: to - oLen },
    });
    view.focus();
    return true;
  }
  view.dispatch({
    changes: [
      { from, insert: openMark },
      { from: to, insert: closeMark },
    ],
    selection: { anchor: from + oLen, head: to + oLen },
    scrollIntoView: true,
  });
  view.focus();
  return true;
}

export function insertLink(view) {
  const { state } = view;
  const { from, to } = state.selection.main;
  const text = state.sliceDoc(from, to);
  const isUrl = /^https?:\/\/\S+$/i.test(text);
  const label = isUrl || !text ? 'text' : text;
  const url = isUrl ? text : 'https://';
  // Select what still has to be typed: the label, or the address.
  const labelFirst = isUrl || !text;
  const anchor = labelFirst ? from + 1 : from + label.length + 3;
  view.dispatch({
    changes: { from, to, insert: `[${label}](${url})` },
    selection: { anchor, head: anchor + (labelFirst ? label : url).length },
    scrollIntoView: true,
  });
  view.focus();
  return true;
}

const HEADING = /^(#{1,6})\s+/;

/** None, #, ##, ###, none again. */
export function cycleHeading(view) {
  const { state } = view;
  const sel = state.selection.main;
  const line = state.doc.lineAt(sel.from);
  const m = HEADING.exec(line.text);
  const level = m ? m[1].length : 0;
  const prefix = level >= 3 ? '' : `${'#'.repeat(level + 1)} `;
  const cut = m ? m[0].length : 0;
  const delta = prefix.length - cut;
  view.dispatch({
    changes: { from: line.from, to: line.from + cut, insert: prefix },
    selection: { anchor: Math.max(line.from, sel.from + delta), head: Math.max(line.from, sel.to + delta) },
  });
  view.focus();
  return true;
}

const BLOCKS = {
  bullet: { has: /^(\s*)[-*+]\s+(?!\[[ xX]\])/, prefix: '- ' },
  task: { has: /^(\s*)[-*+]\s+\[[ xX]\]\s?/, prefix: '- [ ] ' },
  quote: { has: /^(\s*)>\s?/, prefix: '> ' },
};
const ANY_LIST = /^(\s*)(?:[-*+]\s+(?:\[[ xX]\]\s?)?|\d+[.)]\s+)/;

/** Make every selected line a list item, task or quote, or plain again when all of them are. */
export function toggleBlock(view, kind) {
  const { state } = view;
  const { has, prefix } = BLOCKS[kind];
  const sel = state.selection.main;
  const first = state.doc.lineAt(sel.from).number;
  const last = state.doc.lineAt(sel.to).number;
  const lines = [];
  for (let n = first; n <= last; n++) {
    const line = state.doc.line(n);
    if (line.text.trim() || first === last) lines.push(line);
  }
  if (!lines.length) return false;
  const off = lines.every((l) => has.test(l.text));
  const changes = lines.map((l) => {
    const m = (off || kind === 'quote' ? has : ANY_LIST).exec(l.text);
    const indent = (m ? m[1] : /^\s*/.exec(l.text)[0]).length;
    const cut = off || (m && kind !== 'quote') ? m[0].length : indent;
    return { from: l.from + indent, to: l.from + cut, insert: off ? '' : prefix };
  });
  const set = state.changes(changes);
  view.dispatch({
    changes: set,
    selection: EditorSelection.range(set.mapPos(sel.anchor, 1), set.mapPos(sel.head, 1)),
    scrollIntoView: true,
  });
  view.focus();
  return true;
}

const TASK = /^(\s*(?:>\s?)*(?:[-*+]|\d+[.)])\s+\[)([ xX])\]/;

/** Tick or untick the tasks of the selected lines; false when there are none. */
export function toggleTask(view) {
  const { state } = view;
  const changes = [];
  const sel = state.selection.main;
  for (let n = state.doc.lineAt(sel.from).number; n <= state.doc.lineAt(sel.to).number; n++) {
    const line = state.doc.line(n);
    const m = TASK.exec(line.text);
    if (m) {
      const at = line.from + m[1].length;
      changes.push({ from: at, to: at + 1, insert: m[2] === ' ' ? 'x' : ' ' });
    }
  }
  if (!changes.length) return false;
  view.dispatch({ changes });
  return true;
}

const COMMANDS = {
  bold: (v) => toggleInlineWrap(v, '**'),
  italic: (v) => toggleInlineWrap(v, '*'),
  code: (v) => toggleInlineWrap(v, '`'),
  math: (v) => toggleInlineWrap(v, '$'),
  highlight: (v) => toggleInlineWrap(v, '=='),
  link: insertLink,
  heading: cycleHeading,
  bullet: (v) => toggleBlock(v, 'bullet'),
  task: (v) => toggleBlock(v, 'task'),
  quote: (v) => toggleBlock(v, 'quote'),
  toggleTask,
};

export function runFormat(view, name) {
  const cmd = COMMANDS[name];
  return cmd && !view.state.readOnly ? cmd(view) : false;
}

/** Key bindings that only apply while `isMarkdown()`. */
export function formatKeymap(isMarkdown) {
  const bind = (key, name) => ({
    key,
    run: (view) => isMarkdown() && runFormat(view, name),
  });
  return [
    bind('Mod-b', 'bold'),
    bind('Mod-i', 'italic'),
    bind('Mod-`', 'code'),
    bind('Mod-k', 'link'),
    bind('Mod-Enter', 'toggleTask'),
  ];
}
