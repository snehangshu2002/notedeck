/**
 * Underline, colours and the Markdown marks over any selection: each line is wrapped on its own,
 * never across blocks, into code or through a table's cells, and no tag crosses another mark.
 * Each command returns one transaction spec, or null.
 */

import { EditorSelection } from '@codemirror/state';
import { syntaxTree, ensureSyntaxTree } from '@codemirror/language';
import { isolateHistory } from '@codemirror/commands';
import { blockInfo, frontMatter, inlineSpans } from './page-mode.js';
import { blockOfLine, isVerbatim } from './blocks.js';
import { toggleOfSummary } from './toggles.js';
import {
  NAV_LINE, TOGGLE_HEADING, classOf, codeRanges, colorWrappers, parseClasses, tagPairs, wrapperAt,
} from './formats.js';

const CALLOUT_HEAD = /^\s*>\s*\[![A-Za-z0-9-]+\][-+]?[ \t]*/;
const TABLE_SEP = /^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$/;
const MD_MARKS = { bold: ['StrongEmphasis', '**'], italic: ['Emphasis', '*'], strike: ['Strikethrough', '~~'], code: ['InlineCode', '`'], math: ['Math', '$'] };

function nodeNames(state, pos) {
  const tree = ensureSyntaxTree(state, Math.min(state.doc.length, pos + 1000), 100) ?? syntaxTree(state);
  const names = [];
  for (let node = tree.resolveInner(pos, -1); node; node = node.parent) names.push(node.name);
  return names;
}

/** The parts of line `n` that may be formatted, as columns. */
function lineParts(state, n) {
  const { doc } = state;
  const fm = frontMatter(state);
  const { text } = doc.line(n);
  if (fm && n <= fm.last) return [];
  if (!text.trim() || NAV_LINE.test(text) || /^\s*(`{3,}|~{3,}|\$\$)/.test(text) || isVerbatim(state, n)) return [];
  const title = toggleOfSummary(doc, n);
  if (title) return [[title.titleFrom - doc.line(n).from, title.titleTo - doc.line(n).from]];
  const toggle = TOGGLE_HEADING.exec(text);
  if (toggle) {
    const from = text.indexOf('<h') + 4;
    return [[from, from + toggle[2].length]];
  }
  if (/^\s*<\/?[a-zA-Z!]/.test(text) && !/^\s*<(u>|span\b)/.test(text)) return [];
  if (nodeNames(state, doc.line(n).to).some((name) => /^Table/.test(name)) || (/^\s*\|/.test(text) && text.trim().endsWith('|'))) {
    if (TABLE_SEP.test(text)) return [];
    const cells = [];
    let start = 0;
    for (let i = 0; i <= text.length; i++) {
      if (i === text.length || (text[i] === '|' && text[i - 1] !== '\\')) {
        if (i > start) cells.push([start, i]);
        start = i + 1;
      }
    }
    return cells;
  }
  let from = blockInfo(text).contentFrom;
  const callout = CALLOUT_HEAD.exec(text);
  if (callout) from = callout[0].length;
  return [[from, text.length]];
}

/** The pieces of text `from`..`to` covers, one per line or table cell: `{n, a, b}` as columns. */
export function segments(state, from, to) {
  const { doc } = state;
  const out = [];
  for (let n = doc.lineAt(from).number; n <= doc.lineAt(to).number; n++) {
    const line = doc.line(n);
    for (const [start, end] of lineParts(state, n)) {
      let a = Math.max(start, from - line.from);
      let b = Math.min(end, to - line.from);
      while (a < b && /\s/.test(line.text[a])) a++;
      while (b > a && /\s/.test(line.text[b - 1])) b--;
      if (a < b) out.push({ n, a, b });
    }
  }
  return out;
}

/** Things a tag may not be put into the middle of, as columns of a line. */
function atoms(text) {
  const out = codeRanges(text);
  for (const m of text.matchAll(/!?\[\[[^\]\n]*\]\]|(?<!\\)\$[^$\n]+\$|\]\([^)\n]*\)|<[^<>\n]*>|\\./g)) {
    out.push([m.index, m.index + m[0].length]);
  }
  return out;
}

/** A line without its underline and colour tags, with what each character had. */
function model(text) {
  const pairs = tagPairs(text);
  const tags = pairs.flatMap((p) => [p.open, p.close]).sort((x, y) => x[0] - y[0]);
  let plain = '';
  const at = new Array(text.length + 1); // column -> place in `plain`
  let col = 0;
  const add = (end) => {
    for (; col < end; col++) {
      at[col] = plain.length;
      plain += text[col];
    }
  };
  for (const [a, b] of tags) {
    add(a);
    for (; col < b; col++) at[col] = plain.length;
  }
  add(text.length);
  at[text.length] = plain.length;
  const attrs = Array.from({ length: plain.length }, () => ({ u: false, c: null, bg: null }));
  // Outer pairs first, so that an inner colour wins.
  for (const p of pairs) {
    for (let i = at[p.open[1]]; i < at[p.close[0]]; i++) {
      if (p.type === 'Underline') attrs[i].u = true;
      else {
        const { c, bg } = parseClasses(p.cls);
        if (c) attrs[i].c = c;
        if (bg) attrs[i].bg = bg;
      }
    }
  }
  return { plain, attrs, at };
}

/** The tagged line, and where each plain character went. */
function written(plain, attrs) {
  let out = '';
  const at = new Array(plain.length); // place in `plain` -> column
  let u = false;
  let cls = '';
  for (let i = 0; i < plain.length; i++) {
    const next = attrs[i];
    const nextCls = classOf(next);
    if (cls && (cls !== nextCls || u !== next.u)) {
      out += '</span>';
      cls = '';
    }
    if (u && !next.u) {
      out += '</u>';
      u = false;
    }
    if (!u && next.u) {
      out += '<u>';
      u = true;
    }
    if (!cls && nextCls) {
      out += `<span class="${nextCls}">`;
      cls = nextCls;
    }
    at[i] = out.length;
    out += plain[i];
  }
  if (cls) out += '</span>';
  if (u) out += '</u>';
  return { text: out, at };
}

const sameColor = (x, y) => x.c === y.c && x.bg === y.bg;

/**
 * Change the underline or colour of every piece of the selection with `change(attrs)`. One spec
 * for all of them; the selection stays on the same words.
 */
export function restyle(state, from, to, change) {
  if (state.readOnly) return null;
  const byLine = new Map();
  for (const s of segments(state, from, to)) byLine.set(s.n, [...(byLine.get(s.n) ?? []), s]);
  const changes = [];
  const picked = [];
  let shift = 0;
  for (const [n, segs] of byLine) {
    const line = state.doc.line(n);
    const { plain, attrs, at } = model(line.text);
    const held = atoms(plain);
    const touched = [];
    for (const s of segs) {
      let a = at[s.a];
      let b = at[s.b];
      for (let again = true; again;) {
        again = false;
        for (const [x, y] of held) {
          if (a < y && b > x && (a > x || b < y)) {
            a = Math.min(a, x);
            b = Math.max(b, y);
            again = true;
          }
        }
      }
      if (a >= b) continue;
      for (let i = a; i < b; i++) change(attrs[i]);
      touched.push([a, b]);
    }
    if (!touched.length) continue;
    // A mark keeps a tag only when all from its start to its end has the same one.
    const toPlain = (pos) => at[pos - line.from];
    for (const span of inlineSpans(state, line.from, line.to)) {
      if (span.type === 'Underline' || span.type === 'Color' || span.open.from < line.from || span.close.to > line.to) continue;
      const open = [toPlain(span.open.from), toPlain(span.open.to)];
      const close = [toPlain(span.close.from), toPlain(span.close.to)];
      const inside = attrs.slice(open[0], close[1]);
      const sameU = inside.every((x) => x.u === inside[0].u);
      const sameC = sameU && inside.every((x) => sameColor(x, inside[0]));
      for (const [a, b] of [open, close]) {
        for (let i = a; i < b; i++) {
          if (!sameU) attrs[i].u = false;
          if (!sameC) Object.assign(attrs[i], { c: null, bg: null });
        }
      }
    }
    const next = written(plain, attrs);
    const column = (i, end) => (end ? next.at[i - 1] + 1 : next.at[i]);
    const [first] = touched[0];
    const [, last] = touched[touched.length - 1];
    picked.push([line.from + shift + column(first, false), line.from + shift + column(last, true)]);
    shift += next.text.length - line.text.length;
    if (next.text !== line.text) changes.push({ from: line.from, to: line.to, insert: next.text });
  }
  if (!changes.length) return null;
  return {
    changes,
    selection: EditorSelection.range(picked[0][0], picked[picked.length - 1][1]),
    userEvent: 'input.format',
    annotations: isolateHistory.of('full'),
    scrollIntoView: true,
  };
}

/** What all of the selected text has: `{underline, c, bg}`. */
export function stylesAt(state, from, to) {
  let out = null;
  for (const s of segments(state, from, to)) {
    const { attrs, at } = model(state.doc.line(s.n).text);
    for (const x of attrs.slice(at[s.a], at[s.b])) {
      if (!out) out = { underline: x.u, c: x.c, bg: x.bg };
      else {
        out.underline &&= x.u;
        if (out.c !== x.c) out.c = null;
        if (out.bg !== x.bg) out.bg = null;
      }
    }
  }
  return out ?? { underline: false, c: null, bg: null };
}

const selectionOrWord = (state) => {
  const sel = state.selection.main;
  if (!sel.empty) return sel;
  return state.wordAt(sel.head) ?? sel;
};

export function toggleUnderline(state) {
  const { from, to } = selectionOrWord(state);
  const on = !stylesAt(state, from, to).underline;
  return restyle(state, from, to, (x) => { x.u = on; });
}

/** `kind` is 'c' (text) or 'bg' (background); a null `value` takes the colour off. */
export function setColor(state, kind, value) {
  const { from, to } = selectionOrWord(state);
  return restyle(state, from, to, (x) => {
    if (kind === null) Object.assign(x, { c: null, bg: null });
    else x[kind] = value;
  });
}

/** The marks of `type` around `from`..`to`, or null. */
function enclosing(state, type, from, to) {
  const line = state.doc.lineAt(from);
  if (type === 'Math') {
    for (const m of line.text.matchAll(/(?<!\\)\$[^$\n]+\$/g)) {
      const a = line.from + m.index;
      const b = a + m[0].length;
      if (a <= from && b >= to) return { open: { from: a, to: a + 1 }, close: { from: b - 1, to: b } };
    }
    return null;
  }
  return inlineSpans(state, from, to).find((s) => s.type === type
    && (s.open.to <= from || s.open.from === from) && (s.close.from >= to || s.close.to === to)) ?? null;
}

/** Whether bold, italic, strike, code, math, link or underline is on for the selection. */
export function isActive(state, name) {
  const { from, to } = state.selection.main;
  if (name === 'underline') return stylesAt(state, from, to).underline;
  const segs = segments(state, from, to);
  const type = name === 'link' ? 'Link' : MD_MARKS[name][0];
  return segs.length > 0 && segs.every((s) => {
    const line = state.doc.line(s.n);
    return Boolean(enclosing(state, type, line.from + s.a, line.from + s.b));
  });
}

/** Bold, italic, strikethrough, code or math: on for all of the selection, or off again. */
export function toggleMark(state, name) {
  if (state.readOnly) return null;
  const sel = selectionOrWord(state);
  const [type, mark] = MD_MARKS[name];
  const plain = (n) => toggleOfSummary(state.doc, n)?.level === 0;
  const segs = segments(state, sel.from, sel.to).filter((s) => !plain(s.n)).map((s) => {
    const line = state.doc.line(s.n);
    let { a, b } = s;
    const span = enclosing(state, type, line.from + a, line.from + b);
    // A mark goes around tags and code it would otherwise cut.
    const held = [...tagPairs(line.text).map((p) => [p.open[0], p.close[1], p.open[1], p.close[0]]), ...(span ? [] : atoms(line.text))];
    for (let again = true; again;) {
      again = false;
      for (const [x, y, inner, end] of held) {
        const within = inner !== undefined && a >= inner && b <= end;
        if (!within && a < y && b > x && (a > x || b < y)) {
          a = Math.min(a, x);
          b = Math.max(b, y);
          again = true;
        }
      }
    }
    return { from: line.from + a, to: line.from + b, span };
  });
  if (!segs.length) return null;
  const off = segs.every((s) => s.span);
  const changes = [];
  const seen = new Set();
  for (const s of segs) {
    if (off) {
      if (seen.has(s.span.open.from)) continue;
      seen.add(s.span.open.from);
      changes.push({ from: s.span.open.from, to: s.span.open.to }, { from: s.span.close.from, to: s.span.close.to });
    } else if (!s.span) {
      changes.push({ from: s.from, insert: mark }, { from: s.to, insert: mark });
    }
  }
  const set = state.changes(changes);
  return {
    changes: set,
    selection: EditorSelection.range(set.mapPos(segs[0].from, 1), set.mapPos(segs[segs.length - 1].to, -1)),
    userEvent: 'input.format',
    annotations: isolateHistory.of('full'),
    scrollIntoView: true,
  };
}

/** Put `change` into the colour classes of a coloured block; the tags go when none is left. */
function recolorWrapper(state, w, kind, value) {
  const { doc } = state;
  const cls = parseClasses(w.cls);
  if (kind === null) Object.assign(cls, { c: null, bg: null });
  else cls[kind] = value;
  const open = doc.line(w.open);
  const next = classOf(cls);
  if (next) return next === w.cls ? null : [{ from: open.from, to: open.to, insert: `<div class="${next}">` }];
  return unwrapChanges(state, w);
}

/** Take the tags of a coloured block away, with the blank lines inside them. */
export function unwrapChanges(state, w) {
  const { doc } = state;
  const body = w.first <= w.last ? doc.sliceString(doc.line(w.first).from, doc.line(w.last).to) : '';
  return [{ from: doc.line(w.open).from, to: doc.line(w.close).to, insert: body }];
}

/**
 * Colour the whole block that line `n` belongs to. A list item gets its text coloured with spans,
 * so that the list stays one list; anything else goes into a `<div>`.
 */
export function setBlockColor(state, n, kind, value) {
  if (state.readOnly) return null;
  const { doc } = state;
  const block = blockOfLine(state, n);
  if (!block || block.title) return null;
  let changes;
  let cursor;
  if (block.type === 'item') {
    const line = doc.line(block.first);
    const info = blockInfo(line.text);
    const from = line.from + info.contentFrom;
    if (from === line.to) return null;
    const spec = restyle(state, from, line.to, (x) => {
      if (kind === null) Object.assign(x, { c: null, bg: null });
      else x[kind] = value;
    });
    if (!spec) return null;
    spec.selection = EditorSelection.cursor(spec.selection.to);
    return spec;
  }
  const w = colorWrappers(doc).find((x) => x.open === block.first) ?? wrapperAt(doc, n);
  if (w) {
    changes = recolorWrapper(state, w, kind, value);
    if (!changes) return null;
  } else {
    if (kind === null || !value) return null;
    const cls = classOf({ c: kind === 'c' ? value : null, bg: kind === 'bg' ? value : null });
    const first = doc.line(block.first);
    const last = doc.line(block.last);
    const head = block.first > 1 && doc.line(block.first - 1).text.trim() ? '\n' : '';
    const tail = block.last < doc.lines && doc.line(block.last + 1).text.trim() ? '\n' : '';
    const open = `${head}<div class="${cls}">\n\n`;
    changes = [{ from: first.from, insert: open }, { from: last.to, insert: `\n\n</div>${tail}` }];
    cursor = last.to + open.length;
  }
  const set = state.changes(changes);
  return {
    changes: set,
    selection: EditorSelection.cursor(cursor ?? Math.min(set.mapPos(state.selection.main.head, 1), set.newLength)),
    userEvent: 'input.format',
    annotations: isolateHistory.of('full'),
    scrollIntoView: true,
  };
}
