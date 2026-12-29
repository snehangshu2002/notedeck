/**
 * What a page adds to a selection: the toolbar's buttons and the formatting keys.
 */

import { Prec } from '@codemirror/state';
import { keymap } from '@codemirror/view';
import { insertLink } from './format.js';
import { blockOfLine } from './blocks.js';
import { TURN_KINDS, dispatchBlock, turnInto, turnKinds } from './block-commands.js';
import { isActive, setColor, stylesAt, toggleMark, toggleUnderline } from './format-commands.js';
import { COLORS } from './formats.js';
import { LAST_COLOR } from './page-slash.js';
import { cellFacet } from './table-view.js';
import { stored, store } from './pickers.js';
import { appOf } from './app.js';
import { linkAt, makeBookmark } from './bookmarks.js';
import { commentField, requestComment } from './comments.js';

const run = (command) => (view) => {
  const spec = command(view.state);
  if (spec) view.dispatch(spec);
  return true;
};

/** Colour the selection with `[kind, value]` and remember it. */
function paint(view, choice) {
  const [kind, value] = choice;
  if (value) store(LAST_COLOR, choice);
  run((state) => setColor(state, kind, value))(view);
}

const paintLast = (view) => {
  paint(view, stored(LAST_COLOR, ['bg', 'yellow']));
  return true;
};

export const pageFormatKeymap = Prec.high(keymap.of([
  { key: 'Mod-b', run: run((s) => toggleMark(s, 'bold')) },
  { key: 'Mod-i', run: run((s) => toggleMark(s, 'italic')) },
  { key: 'Mod-`', run: run((s) => toggleMark(s, 'code')) },
  { key: 'Mod-u', run: run(toggleUnderline), preventDefault: true },
  { key: 'Mod-Shift-s', run: run((s) => toggleMark(s, 'strike')), preventDefault: true },
  { key: 'Mod-Shift-h', run: paintLast, preventDefault: true },
]));

const element = (tag, cls, text) => {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text) el.textContent = text;
  return el;
};

function button(parent, cls, label, title, press) {
  const el = parent.appendChild(element('button', cls, label));
  el.type = 'button';
  el.title = title;
  el.setAttribute('aria-label', title);
  // The selection and the focus stay in the text.
  el.addEventListener('mousedown', (e) => {
    e.preventDefault();
    e.stopPropagation();
  });
  el.addEventListener('click', (e) => {
    e.preventDefault();
    press(el);
  });
  return el;
}

export const colorName = (name) => name[0].toUpperCase() + name.slice(1);

function colorPanel(view, panel, close) {
  const pick = (choice) => {
    close();
    paint(view, choice);
  };
  const swatch = (parent, kind, value, label) => {
    const cls = `nd-swatch${value ? ` nd-${kind}-${value}` : ''}`;
    return button(parent, cls, 'A', label, () => pick([kind, value]));
  };
  const last = stored(LAST_COLOR, null);
  const now = stylesAt(view.state, view.state.selection.main.from, view.state.selection.main.to);
  if (last) {
    panel.appendChild(element('div', 'nd-panel-title', 'Last used (Ctrl+Shift+H)'));
    swatch(panel.appendChild(element('div', 'nd-swatches')), last[0], last[1], `${colorName(last[1])} ${last[0] === 'c' ? 'text' : 'background'}`);
  }
  for (const [kind, what] of [['c', 'text'], ['bg', 'background']]) {
    panel.appendChild(element('div', 'nd-panel-title', `${colorName(what)} colour`));
    const grid = panel.appendChild(element('div', 'nd-swatches'));
    for (const value of [null, ...COLORS]) {
      const el = swatch(grid, kind, value, `${value ? colorName(value) : 'Default'} ${what}`);
      el.classList.toggle('is-active', now[kind] === value);
    }
  }
}

/** The blocks under the selection, when they can be turned into something. */
function turnable(state) {
  // Words in a table cell are no block.
  if (state.facet(cellFacet)) return null;
  const { from, to } = state.selection.main;
  const first = blockOfLine(state, state.doc.lineAt(from).number);
  const last = blockOfLine(state, state.doc.lineAt(to).number);
  return first && last ? { first: first.first, last: last.last, kinds: turnKinds(first) } : null;
}

function turnPanel(view, panel, close) {
  const blocks = turnable(view.state);
  panel.appendChild(element('div', 'nd-panel-title', 'Turn into'));
  for (const [kind, name] of TURN_KINDS) {
    const el = button(panel, 'ctx-item', name, name, () => {
      close();
      const spec = turnInto(view.state, blocks.first, blocks.last, kind);
      if (spec) dispatchBlock(view, spec);
    });
    el.disabled = !blocks?.kinds.includes(kind);
  }
}

const BUTTONS = [
  ['bold', 'B', 'Bold (Ctrl+B)', (v) => run((s) => toggleMark(s, 'bold'))(v)],
  ['italic', 'I', 'Italic (Ctrl+I)', (v) => run((s) => toggleMark(s, 'italic'))(v)],
  ['underline', 'U', 'Underline (Ctrl+U)', (v) => run(toggleUnderline)(v)],
  ['strike', 'S', 'Strikethrough (Ctrl+Shift+S)', (v) => run((s) => toggleMark(s, 'strike'))(v)],
  ['code', '</>', 'Code (Ctrl+`)', (v) => run((s) => toggleMark(s, 'code'))(v)],
  ['link', 'Link', 'Link (Ctrl+K)', (v) => insertLink(v)],
  ['math', '\u221ax', 'Equation', (v) => run((s) => toggleMark(s, 'math'))(v)],
];

/** The page's buttons for the selection toolbar (`createSelectionBubbleExtension`). */
export const pageToolbar = {
  // `note`: the note's editor, when `view` is that of a column, tab or table cell.
  build(view, dom, note = view) {
    let open = null;
    const close = () => {
      open?.panel.remove();
      open?.opener.setAttribute('aria-expanded', 'false');
      open = null;
    };
    const dropdown = (cls, label, title, fill) => {
      const opener = button(dom, `nd-bubble-btn ${cls}`, label, title, () => {
        const was = open?.opener === opener;
        close();
        if (was) return;
        const panel = dom.appendChild(element('div', `ctx-menu nd-bubble-panel ${cls}-panel`));
        panel.addEventListener('mousedown', (e) => e.preventDefault());
        open = { panel, opener };
        opener.setAttribute('aria-expanded', 'true');
        fill(view, panel, close);
        // Above when there is no room below.
        if (panel.getBoundingClientRect().bottom > window.innerHeight) panel.classList.add('is-above');
      });
      opener.setAttribute('aria-haspopup', 'true');
      opener.setAttribute('aria-expanded', 'false');
      return opener;
    };
    const turn = dropdown('nd-bubble-turn', 'Turn into \u25be', 'Turn into', turnPanel);
    const toggles = BUTTONS.map(([name, label, title, press]) => [name, button(dom, `nd-bubble-btn nd-bubble-${name}`, label, title, () => {
      close();
      press(view);
    })]);
    const color = dropdown('nd-bubble-color', 'A \u25be', 'Colour', colorPanel);
    const bookmark = button(dom, 'nd-bubble-btn nd-bubble-bookmark', 'Bookmark', 'Turn into bookmark', () => {
      const link = linkAt(view.state, view.state.selection.main.from);
      close();
      if (!link) return;
      view.dispatch({ selection: { anchor: link.to } });
      makeBookmark(view, link.from, link.to, link.url, link.label);
    });
    bookmark.hidden = true;
    const comment = button(dom, 'nd-bubble-btn nd-bubble-comment', 'Comment', 'Comment (Ctrl+Shift+M)', () => {
      close();
      requestComment(note);
    });
    comment.hidden = !note.state.field(commentField, false);
    return {
      close,
      refresh() {
        for (const [name, el] of toggles) {
          const on = isActive(view.state, name);
          el.classList.toggle('is-active', on);
          el.setAttribute('aria-pressed', String(on));
        }
        turn.disabled = !turnable(view.state)?.kinds.length;
        bookmark.hidden = Boolean(view.state.facet(cellFacet)) || !appOf(view.state).onFetchBookmark
          || !linkAt(view.state, view.state.selection.main.from);
        const now = stylesAt(view.state, view.state.selection.main.from, view.state.selection.main.to);
        color.className = `nd-bubble-btn nd-bubble-color${now.c ? ` nd-c-${now.c}` : ''}${now.bg ? ` nd-bg-${now.bg}` : ''}`;
      },
    };
  },
};

