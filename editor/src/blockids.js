/**
 * Block ids, as Obsidian writes them: ` ^id` at the end of a paragraph, heading or list item, or
 * `^id` on its own line under a table, quote, code, columns and the like. A page hides them; the
 * filter here keeps them with their block while it is typed in. The backend's rules are
 * `src-tauri/src/blocks.rs`.
 */

import { Annotation, EditorSelection, EditorState, Transaction } from '@codemirror/state';

const END_RE = /(^|[ \t])\^([A-Za-z0-9-]{1,64})[ \t]*$/;
const LONE_RE = /^[ \t]*\^([A-Za-z0-9-]{1,64})[ \t]*$/;
/** `Note#^id`, as a link names a block. */
export const BLOCK_TARGET_RE = /#\^[A-Za-z0-9-]{1,64}[ \t]*$/;

const codeCache = new WeakMap();

/** The numbers of the lines of fenced code and `$$` maths, where `^x` is no id. */
export function codeLines(doc) {
  let found = codeCache.get(doc);
  if (found) return found;
  found = new Set();
  let fence = null;
  let math = false;
  let n = 0;
  for (const text of doc.iterLines()) {
    n++;
    const bare = text.replace(/^[ \t>]+/, '');
    const mark = /^(`{3,}|~{3,})/.exec(bare);
    if (fence) {
      found.add(n);
      if (mark && mark[1][0] === fence[0] && mark[1].length >= fence.length && !bare.slice(mark[1].length).trim()) fence = null;
      continue;
    }
    if (mark && !(mark[1][0] === '`' && bare.slice(mark[1].length).includes('`'))) {
      fence = mark[1];
      found.add(n);
      continue;
    }
    if (bare.trim() === '$$') {
      math = !math;
      found.add(n);
    } else if (math) found.add(n);
  }
  codeCache.set(doc, found);
  return found;
}

/** Whether line `n` is nothing but `^id`, apart from what is above it. */
export function isLoneId(doc, n) {
  return n >= 1 && n <= doc.lines && LONE_RE.test(doc.line(n).text)
    && (n === 1 || !doc.line(n - 1).text.trim()) && !codeLines(doc).has(n);
}

/** An id of the Google tasks sync. It may follow a block's own id: `^k3f9a2 ^gt-ab12cd`. */
export const isSyncId = (id) => /^gt-[a-z0-9]{6}$/.test(id ?? '');

/**
 * The ids at the end of a line: `{text, id, ids, whole}`, `text` being what is before them, `id`
 * the block's (its own where a sync id follows it) and `whole` the ids as written. Or null.
 */
export const splitId = (text) => {
  const m = END_RE.exec(text);
  if (!m) return null;
  let before = text.slice(0, m.index);
  const ids = [m[2]];
  const own = isSyncId(m[2]) && END_RE.exec(before);
  if (own && !isSyncId(own[2])) {
    before = before.slice(0, own.index);
    ids.unshift(own[2]);
  }
  return { text: before, id: ids[0], ids, whole: text.slice(text.indexOf('^', before.length)).trimEnd() };
};

/**
 * The id at the end of line `n`: `{from, to, id}`, `from` being where the visible text ends. Not
 * of a line that is only an id.
 */
export function idAt(doc, n) {
  const line = doc.line(n);
  if (!line.text.includes('^') || codeLines(doc).has(n) || isLoneId(doc, n)) return null;
  const found = splitId(line.text);
  if (!found) return null;
  let at = found.text.length;
  while (at > 0 && /[ \t]/.test(line.text[at - 1])) at--;
  // An empty item or heading keeps the space after its mark.
  const mark = /^[ \t]*(?:>[ \t]?)*(?:(?:[-*+]|\d{1,9}[.)]|#{1,6})[ \t]+(?:\[[ xX]\][ \t]+)?)?/.exec(line.text)[0].length;
  return { from: line.from + Math.max(at, Math.min(mark, found.text.length + 1)), to: line.to, id: found.id, whole: found.whole };
}

/** Every id the note uses, with the line it is on. */
export function noteIds(doc) {
  const found = new Map();
  const code = codeLines(doc);
  let n = 0;
  for (const text of doc.iterLines()) {
    n++;
    if (!text.includes('^') || code.has(n)) continue;
    for (const id of splitId(text)?.ids ?? []) found.set(id, n);
  }
  return found;
}

/** Six letters and digits that the note does not use. */
export function newId(doc) {
  const all = doc.toString();
  for (;;) {
    let id = '';
    while (id.length < 6) id += Math.floor(Math.random() * 36).toString(36);
    if (!all.includes(`^${id}`)) return id;
  }
}

/**
 * `lines` (texts) without their block ids: an id at the end of a line goes, a line that is only
 * an id goes with the blank line above it. Code stays as it is. `drop` says which ids.
 */
export function withoutIds(lines, drop = () => true) {
  const out = [];
  let fence = null;
  for (const text of lines) {
    const bare = text.replace(/^[ \t>]+/, '');
    const mark = /^(`{3,}|~{3,})/.exec(bare);
    if (fence) {
      if (mark && mark[1][0] === fence[0] && mark[1].length >= fence.length && !bare.slice(mark[1].length).trim()) fence = null;
      out.push(text);
      continue;
    }
    if (mark) {
      fence = mark[1];
      out.push(text);
      continue;
    }
    const found = splitId(text);
    const kept = found?.ids.filter((id) => !drop(id));
    if (!found || kept.length === found.ids.length) {
      out.push(text);
    } else if (kept.length) {
      out.push(`${found.text.replace(/[ \t]+$/, '')} ^${kept.join(' ^')}`);
    } else if (LONE_RE.test(text) && (!out.length || !out[out.length - 1].trim())) {
      out.pop();
    } else {
      out.push(found.text.replace(/[ \t]+$/, ''));
    }
  }
  return out;
}

// ---------------------------------------------------------------------------
// Typing beside an id
// ---------------------------------------------------------------------------

/** Marks an edit that has seen to the ids itself. */
const mended = Annotation.define();

/** `command` run as if the cursor's line had no id, when the cursor is where the id begins. */
export function besideId(state, command) {
  const sel = state.selection.main;
  const found = sel.empty && idAt(state.doc, state.doc.lineAt(sel.head).number);
  if (!found || sel.head !== found.from) return command(state);
  const removal = state.changes({ from: found.from, to: found.to });
  const bare = state.update({ changes: removal, selection: { anchor: sel.head }, filter: false }).state;
  const spec = command(bare);
  if (!spec) return spec;
  if (!spec.changes) {
    const at = spec.selection?.main?.head ?? spec.selection?.head ?? spec.selection?.anchor;
    if (at === undefined) return spec;
    return { ...spec, selection: EditorSelection.cursor(at > found.from ? at + found.to - found.from : at) };
  }
  const set = bare.changes(spec.changes);
  const after = set.apply(bare.doc);
  // The id stays behind the text it was behind.
  const line = after.lineAt(set.mapPos(found.from, -1));
  const space = !line.text || /[ \t]$/.test(line.text) ? '' : ' ';
  const add = bare.update({ changes: set, filter: false }).state.changes({ from: line.to, insert: `${space}${found.whole}` });
  const picked = spec.selection && (spec.selection.main ?? spec.selection);
  return {
    ...spec,
    annotations: [mended.of(true), ...[spec.annotations ?? []].flat()],
    changes: removal.compose(set).compose(add),
    selection: picked ? EditorSelection.range(add.mapPos(picked.anchor, -1), add.mapPos(picked.head ?? picked.anchor, -1)) : undefined,
  };
}

/** The changes that put ids back where a hand edit would damage them, or null. */
function repairs(tr) {
  const old = tr.startState.doc;
  const doc = tr.newDoc;
  const deleted = [];
  const touched = new Set();
  tr.changes.iterChanges((fromA, toA, _fromB, _toB, inserted) => {
    deleted.push([fromA, toA, inserted.length]);
    const last = old.lineAt(toA).number;
    for (let n = old.lineAt(fromA).number; n <= last; n++) touched.add(n);
    // The line break before a line of its own id is part of what keeps it apart.
    if (last + 1 <= old.lines && isLoneId(old, last + 1)) touched.add(last + 1);
    if (last + 2 <= old.lines && isLoneId(old, last + 2)) touched.add(last + 2);
  });
  const changes = [];
  const ends = new Map(); // line of the new text -> the ids that belong at its end
  for (const n of [...touched].sort((a, b) => a - b)) {
    const line = old.line(n);
    const lone = isLoneId(old, n);
    const found = lone ? { from: line.from + line.text.indexOf('^'), to: line.to, id: LONE_RE.exec(line.text)[1] } : idAt(old, n);
    if (!found) continue;
    const content = line.from + /^[ \t]*/.exec(line.text)[0].length;
    // Gone with its line, or deleted itself along with the text.
    const gone = deleted.some(([a, b, added]) => !added && a <= content && b >= found.from && (a < line.from || b >= found.to));
    const start = tr.changes.mapPos(found.from, 1);
    const end = Math.max(start, tr.changes.mapPos(found.to, -1));
    const left = doc.sliceString(start, end);
    const whole = found.whole ?? `^${found.id}`;
    if (gone) {
      if (left && whole.endsWith(left.trim())) changes.push({ from: start, to: end });
      continue;
    }
    if (lone) {
      const at = doc.lineAt(start);
      if (left.trim() !== whole) continue;
      if (at.text.trim() === whole && (at.number === 1 || !doc.line(at.number - 1).text.trim())) continue;
      const before = doc.sliceString(at.from, start).trimEnd();
      const after = doc.sliceString(end, at.to).trim();
      const above = before || at.number === 1 || !doc.line(at.number - 1).text.trim() ? '' : '\n';
      changes.push({ from: at.from, to: at.to, insert: `${before ? `${before}\n\n` : above}${whole}${after ? `\n\n${after}` : ''}` });
      continue;
    }
    let anchor = doc.lineAt(tr.changes.mapPos(found.from, -1));
    while (anchor.number > 1 && !anchor.text.trim()) anchor = doc.line(anchor.number - 1);
    if (!ends.has(anchor.number)) ends.set(anchor.number, []);
    // What is left of the id, if it still is one.
    const piece = left.trim() && (whole.startsWith(left.trim()) || whole.endsWith(left.trim()) || left.trim() === whole);
    ends.get(anchor.number).push({ whole, start, end, piece });
  }
  for (const [n, ids] of ends) {
    const anchor = doc.line(n);
    const [first] = ids;
    const at = doc.lineAt(first.start);
    if (ids.length === 1 && at.number === n && first.end === at.to && doc.sliceString(first.start, first.end).trim() === first.whole
      && (first.start === at.from || /[ \t]/.test(doc.sliceString(first.start, first.start + 1) + doc.sliceString(first.start - 1, first.start)))) continue;
    // Lines joined: the first id of the line wins.
    let rest = anchor.text;
    const out = [];
    for (const { start, end, piece } of ids) {
      if (!piece) continue;
      let from = start;
      while (from > doc.lineAt(start).from && /[ \t]/.test(doc.sliceString(from - 1, from))) from--;
      out.push({ from, to: end });
    }
    for (const { from, to } of [...out].reverse()) {
      if (from >= anchor.from && to <= anchor.to) rest = rest.slice(0, from - anchor.from) + rest.slice(to - anchor.from);
    }
    changes.push(...out, { from: anchor.to, insert: `${!rest || /[ \t]$/.test(rest) ? '' : ' '}${first.whole}` });
  }
  return changes.length ? changes : null;
}

/** Ids of pasted text that the note has already are dropped: an id names one block. */
function pastedTwice(tr) {
  const have = noteIds(tr.startState.doc);
  if (!have.size) return null;
  const still = new Set();
  const inserted = [];
  tr.changes.iterChanges((_a, _b, from, to, text) => {
    if (text.length) inserted.push([from, to, text.toString()]);
  });
  const code = codeLines(tr.newDoc);
  let n = 0;
  let pos = 0;
  for (const text of tr.newDoc.iterLines()) {
    n++;
    const end = pos + text.length;
    const found = !code.has(n) && splitId(text);
    if (found && !inserted.some(([a, b]) => end > a && end <= b)) {
      for (const id of found.ids) if (have.has(id)) still.add(id);
    }
    pos = end + 1;
  }
  const changes = [];
  for (const [from, to, text] of inserted) {
    const next = withoutIds(text.split('\n'), (id) => still.has(id)).join('\n');
    if (next !== text) changes.push({ from, to, insert: next });
  }
  return changes.length ? changes : null;
}

/** Where a cursor at `pos` may stand: not inside a hidden id. */
function outside(state, pos, from, keyed) {
  const { doc } = state;
  const line = doc.lineAt(pos);
  if (isLoneId(doc, line.number)) {
    let above = line.number - 1;
    while (above > 1 && !doc.line(above).text.trim()) above--;
    let below = line.number + 1;
    while (below < doc.lines && !doc.line(below).text.trim()) below++;
    const forward = keyed && from < pos && below <= doc.lines;
    if (forward) return doc.line(below).from;
    if (above < 1 || above === line.number) return pos;
    return idAt(doc, above)?.from ?? doc.line(above).to;
  }
  const found = idAt(doc, line.number);
  if (!found || pos <= found.from) return pos;
  // Right from the end of the text goes on to the next line.
  if (keyed && from === found.from && line.number < doc.lines) return line.to + 1;
  return found.from;
}

const IN_HAND = (tr) => tr.isUserEvent('input.type') || tr.isUserEvent('input.paste') || tr.isUserEvent('input.drop')
  || (tr.isUserEvent('delete') && !tr.isUserEvent('delete.block')) || tr.annotation(Transaction.userEvent) === 'input';

const caretCache = new WeakMap();

/** Whether the text could hold an id at all. */
function hasCaret(doc) {
  let found = caretCache.get(doc);
  if (found === undefined) {
    found = false;
    for (const part of doc.iter()) {
      if (part.includes('^')) {
        found = true;
        break;
      }
    }
    caretCache.set(doc, found);
  }
  return found;
}

/** `isCommand(tr)`: a command on blocks, which sees to the ids itself. */
export const idFilter = (isCommand) => EditorState.transactionFilter.of((tr) => {
  if (!tr.docChanged && !tr.selection) return tr;
  if (!hasCaret(tr.newDoc) && !hasCaret(tr.startState.doc)) return tr;
  const specs = [tr];
  let { state } = tr;
  if (tr.docChanged && IN_HAND(tr) && !isCommand(tr) && !tr.annotation(mended)) {
    const twice = tr.isUserEvent('input.paste') && pastedTwice(tr);
    const changes = twice || repairs(tr);
    if (changes) {
      const set = state.changes(changes);
      const head = state.selection.main;
      // The cursor stays before what is put back.
      specs.push({ changes: set, selection: { anchor: set.mapPos(head.anchor, -1), head: set.mapPos(head.head, -1) }, sequential: true });
      state = state.update({ changes: set, selection: specs[1].selection, filter: false }).state;
    }
  }
  const sel = state.selection.main;
  const old = tr.startState.selection.main;
  const keyed = tr.isUserEvent('select') && !tr.isUserEvent('select.pointer') && !tr.docChanged;
  let { anchor, head } = sel;
  if (sel.empty) {
    head = anchor = outside(state, head, tr.docChanged ? null : old.head, keyed);
  } else {
    // A selection up to the end of a line stops before its id, unless it takes the whole line.
    const clamp = (end, other) => {
      const line = state.doc.lineAt(end);
      const found = idAt(state.doc, line.number);
      return found && end > found.from && other < found.from && other > line.from ? found.from : end;
    };
    head = clamp(head, anchor);
    anchor = clamp(anchor, head);
  }
  if (head !== sel.head || anchor !== sel.anchor) specs.push({ selection: { anchor, head }, sequential: true });
  return specs.length > 1 ? specs : tr;
});
