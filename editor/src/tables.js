/**
 * GFM tables as lines of text. Pure functions: a table is its lines (header, alignment row, body),
 * and every operation returns new lines in which whatever did not have to change is byte for byte
 * the same. Rows are counted without the alignment row: row 0 is the header.
 */

const SEP_RE = /^ {0,3}\|?[ \t]*:?-+:?[ \t]*(?:\|[ \t]*:?-+:?[ \t]*)*\|?[ \t]*$/;
/** A line that starts another kind of block ends a table. */
const OTHER_BLOCK = /^ {0,3}(?:>|#{1,6}[ \t]|[-*+][ \t]|\d{1,9}[.)][ \t]|```|~~~|<)/;

/** The places of the pipes that separate cells: those with an even number of `\` before them. */
function pipes(text) {
  const out = [];
  let slashes = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '|' && slashes % 2 === 0) out.push(i);
    slashes = c === '\\' ? slashes + 1 : 0;
  }
  return out;
}

/** A row: `indent | seg | seg | tail`. `starts` are the columns where the segments begin. */
export function splitRow(line) {
  const indent = /^[ \t]*/.exec(line)[0];
  const at = pipes(line);
  const parts = [];
  const starts = [];
  let from = indent.length;
  for (const p of [...at, line.length]) {
    parts.push(line.slice(from, p));
    starts.push(from);
    from = p + 1;
  }
  let lead = false;
  let trail = false;
  let tail = '';
  if (at.length && parts[0] === '') {
    lead = true;
    parts.shift();
    starts.shift();
  }
  if (at.length && parts.length && !parts[parts.length - 1].trim()) {
    trail = true;
    tail = parts.pop();
    starts.pop();
  }
  return { indent, lead, trail, tail, segs: parts, starts };
}

export function joinRow({ indent, lead, trail, tail, segs }) {
  // Without its outer pipes a row with an empty end, or with one cell, would read differently.
  if (segs.length < 2 || !segs[0].trim()) lead = true;
  if (segs.length < 2 || !segs[segs.length - 1].trim()) trail = true;
  const safe = segs.map((s, i) => (/(^|[^\\])(\\\\)*\\$/.test(s) && (i < segs.length - 1 || trail) ? `${s} ` : s));
  return `${indent}${lead ? '|' : ''}${safe.join('|')}${trail ? `|${tail}` : ''}`;
}

/** Whether lines `head` and `sep` are the first two of a table. */
export function isTableStart(head, sep) {
  if (!head.includes('|') || !sep.includes('|') || !SEP_RE.test(sep) || OTHER_BLOCK.test(head) || /^( {4}|\t)/.test(head)) return false;
  return splitRow(head).segs.length === splitRow(sep).segs.length;
}

/** Whether a line can be a further row. */
export const isTableRow = (line) => Boolean(line.trim()) && line.includes('|') && !OTHER_BLOCK.test(line);

/** The last line of the table whose header is line `n` of `doc`, or null. */
export function pageTableEnd(doc, n) {
  if (n >= doc.lines || !isTableStart(doc.line(n).text, doc.line(n + 1).text)) return null;
  let end = n + 1;
  while (end < doc.lines && isTableRow(doc.line(end + 1).text)) end++;
  return end;
}

// ---------------------------------------------------------------------------
// The text of a cell
// ---------------------------------------------------------------------------

/** The columns of inline code, where `<br>` is text. */
function codeSpans(text) {
  const out = [];
  const runs = [...text.matchAll(/`+/g)];
  for (let i = 0; i < runs.length; i++) {
    const close = runs.findIndex((r, j) => j > i && r[0].length === runs[i][0].length);
    if (close < 0) continue;
    out.push([runs[i].index, runs[close].index + runs[close][0].length]);
    i = close;
  }
  return out;
}

/** What is saved between two pipes, as it is shown and typed: `\|` is `|`, `<br>` a new line. */
export function decodeCell(raw) {
  const code = codeSpans(raw);
  return raw
    .replace(/<br\s*\/?>/gi, (m, at) => (code.some(([a, b]) => at > a && at < b) ? m : '\n'))
    .replace(/(\\+)\|/g, (m, slashes) => (slashes.length % 2 ? `${'\\'.repeat((slashes.length - 1) / 2)}|` : m));
}

export const encodeCell = (text) => text
  .replace(/(\\*)\|/g, (_m, slashes) => `${slashes}${slashes}\\|`)
  .replace(/\r\n?|\n/g, '<br>');

/** Where cell `c` of a row line is: `{from, to}` of its text without the space around it. */
export function cellRange(line, c) {
  const row = splitRow(line);
  if (c >= row.segs.length) return null;
  const seg = row.segs[c];
  const lead = /^[ \t]*/.exec(seg)[0].length;
  const trimmed = seg.trim();
  const from = row.starts[c] + (trimmed ? lead : Math.min(1, seg.length));
  return { from, to: from + trimmed.length, segFrom: row.starts[c], segTo: row.starts[c] + seg.length };
}

/** The cell that column `col` of a row line is in. */
export function cellAt(line, col) {
  const row = splitRow(line);
  let c = 0;
  while (c + 1 < row.segs.length && col >= row.starts[c + 1]) c++;
  return c;
}

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

export const columnCount = (lines) => splitRow(lines[1]).segs.length;
export const rowCount = (lines) => lines.length - 1;
/** The index in `lines` of row `r`. */
export const rowLine = (r) => (r === 0 ? 0 : r + 1);
const rowsOf = (lines) => [lines[0], ...lines.slice(2)];

/** The cells of row `r` as they are shown, as many as the table has columns. */
export function rowCells(lines, r) {
  const { segs } = splitRow(lines[rowLine(r)]);
  return Array.from({ length: columnCount(lines) }, (_, c) => decodeCell((segs[c] ?? '').trim()));
}

export const alignments = (lines) => splitRow(lines[1]).segs.map((s) => {
  const t = s.trim();
  const left = t.startsWith(':');
  const right = t.endsWith(':');
  return left && right ? 'center' : right ? 'right' : left ? 'left' : '';
});

const padded = (segs, n, fill = '  ') => {
  while (segs.length < n) segs.push(fill);
  return segs;
};

/** An empty row in the manner of the table. */
export function emptyRow(lines) {
  const { indent } = splitRow(lines[0]);
  return `${indent}|${'  |'.repeat(columnCount(lines))}`;
}

/**
 * Put rows together again, `rows[0]` becoming the header. A row that becomes the header gets as
 * many cells as there are columns; when it has more, the table gets the columns.
 */
function assemble(lines, rows) {
  let [head, ...body] = rows;
  let sep = lines[1];
  if (head !== lines[0]) {
    const row = splitRow(head);
    const s = splitRow(sep);
    if (row.segs.length < s.segs.length) head = joinRow({ ...row, segs: padded(row.segs, s.segs.length) });
    else if (row.segs.length > s.segs.length) sep = joinRow({ ...s, segs: padded(s.segs, row.segs.length, ' --- ') });
  }
  return [head, sep, ...body];
}

/** An empty row that becomes row `at`. */
export function insertRow(lines, at) {
  const rows = rowsOf(lines);
  rows.splice(Math.max(0, Math.min(rows.length, at)), 0, emptyRow(lines));
  return assemble(lines, rows);
}

export function duplicateRow(lines, r) {
  const rows = rowsOf(lines);
  rows.splice(r + 1, 0, rows[r]);
  return assemble(lines, rows);
}

/** Null: nothing is left of the table. */
export function deleteRow(lines, r) {
  const rows = rowsOf(lines);
  rows.splice(r, 1);
  return rows.length ? assemble(lines, rows) : null;
}

export function moveRow(lines, from, to) {
  const rows = rowsOf(lines);
  if (from === to || from < 0 || to < 0 || from >= rows.length || to >= rows.length) return lines;
  rows.splice(to, 0, ...rows.splice(from, 1));
  return assemble(lines, rows);
}

/** `change(segs, isSep, index)` on every line; a line whose segments stay is not rewritten. */
function eachRow(lines, change) {
  return lines.map((line, i) => {
    const row = splitRow(line);
    const segs = [...row.segs];
    change(segs, i === 1, i);
    if (segs.length === row.segs.length && segs.every((s, k) => s === row.segs[k])) return line;
    return joinRow({ ...row, segs });
  });
}

export const insertColumn = (lines, c) => eachRow(lines, (segs, sep) => {
  if (c <= segs.length) segs.splice(c, 0, sep ? ' --- ' : '  ');
});

export const duplicateColumn = (lines, c) => eachRow(lines, (segs) => {
  if (c < segs.length) segs.splice(c + 1, 0, segs[c]);
});

/** Null: that was the last column. */
export function deleteColumn(lines, c) {
  if (columnCount(lines) < 2) return null;
  return eachRow(lines, (segs) => {
    if (c < segs.length) segs.splice(c, 1);
    if (!segs.length) segs.push('  ');
  });
}

export function moveColumn(lines, from, to) {
  const n = columnCount(lines);
  if (from === to || from < 0 || to < 0 || from >= n || to >= n) return lines;
  return eachRow(lines, (segs) => {
    // A short row without either of the two has nothing to move.
    if (segs.length <= Math.min(from, to)) return;
    padded(segs, Math.max(from, to) + 1);
    segs.splice(to, 0, ...segs.splice(from, 1));
  });
}

export function setAlign(lines, c, align) {
  return eachRow(lines, (segs, sep) => {
    if (!sep || c >= segs.length) return;
    const [, lead, core, trail] = /^([ \t]*)(.*?)([ \t]*)$/.exec(segs[c]);
    const dashes = '-'.repeat(Math.max(1, core.replace(/:/g, '').length));
    const left = align === 'left' || align === 'center' ? ':' : '';
    const right = align === 'right' || align === 'center' ? ':' : '';
    segs[c] = `${lead}${left}${dashes}${right}${trail}`;
  });
}

/**
 * Cell `c` of row `r` with the text `value`. `pad`: the space kept before and after it (else what
 * is there now). Only this row changes.
 */
export function setCell(lines, r, c, value, pad = null) {
  const i = rowLine(r);
  const row = splitRow(lines[i]);
  const segs = [...row.segs];
  let closed = row.trail;
  if (segs.length <= c) {
    // New cells of a short row are closed by a pipe of their own.
    if (!closed && segs.length && !/[ \t]$/.test(segs[segs.length - 1])) segs[segs.length - 1] += ' ';
    padded(segs, c + 1);
    closed = true;
  }
  const text = encodeCell(value);
  const [lead, trail] = pad ?? cellPadding(segs[c]);
  const next = text ? `${lead}${text}${trail}` : segs[c].trim() ? '  ' : segs[c];
  if (next === row.segs[c]) return lines;
  segs[c] = next;
  const out = [...lines];
  out[i] = joinRow({ ...row, trail: closed, segs });
  return out;
}

/** The space a segment keeps around its text. */
export function cellPadding(seg) {
  if (!seg.trim()) return [' ', ' '];
  return [/^[ \t]*/.exec(seg)[0], /[ \t]*$/.exec(seg)[0]];
}

export function clearRow(lines, r) {
  let out = lines;
  for (let c = 0; c < splitRow(lines[rowLine(r)]).segs.length; c++) out = setCell(out, r, c, '');
  return out;
}

export function clearColumn(lines, c) {
  let out = lines;
  for (let r = 0; r < rowCount(lines); r++) {
    if (c < splitRow(out[rowLine(r)]).segs.length) out = setCell(out, r, c, '');
  }
  return out;
}

/** Fill cells from row `r`, column `c` with `grid` (rows of texts); the table grows to fit. */
export function pasteGrid(lines, r, c, grid) {
  let out = lines;
  const width = c + Math.max(...grid.map((row) => row.length));
  while (columnCount(out) < width) out = insertColumn(out, columnCount(out));
  while (rowCount(out) < r + grid.length) out = [...out, emptyRow(out)];
  grid.forEach((row, i) => row.forEach((value, k) => {
    out = setCell(out, r + i, c + k, value.replace(/^[ \t]+|[ \t]+$/g, ''));
  }));
  return out;
}

/** Tab-separated text as spreadsheets write it: a field with a break or tab is in quotes. */
export function parseTsv(text) {
  const rows = [[]];
  let field = '';
  let i = 0;
  const source = text.replace(/\r\n?/g, '\n').replace(/\n$/, '');
  while (i <= source.length) {
    if (!field && source[i] === '"') {
      const quoted = /^"((?:[^"]|"")*)"(?=\t|\n|$)/.exec(source.slice(i));
      if (quoted) {
        field = quoted[1].replace(/""/g, '"');
        i += quoted[0].length;
        continue;
      }
    }
    if (i === source.length || source[i] === '\t' || source[i] === '\n') {
      rows[rows.length - 1].push(field);
      field = '';
      if (source[i] === '\n') rows.push([]);
    } else field += source[i];
    i++;
  }
  return rows;
}

/**
 * The changes that turn the lines `before`, starting at `from`, into `after`: each line that
 * differs, and only where it differs.
 */
export function tableChanges(from, before, after) {
  const changes = [];
  const narrow = (at, old, next) => {
    let a = 0;
    while (a < old.length && a < next.length && old[a] === next[a]) a++;
    let b = 0;
    while (b < old.length - a && b < next.length - a && old[old.length - 1 - b] === next[next.length - 1 - b]) b++;
    if (a + b < old.length || a + b < next.length) changes.push({ from: at + a, to: at + old.length - b, insert: next.slice(a, next.length - b) });
  };
  if (before.length === after.length) {
    let at = from;
    before.forEach((line, i) => {
      narrow(at, line, after[i]);
      at += line.length + 1;
    });
    return changes;
  }
  narrow(from, before.join('\n'), after.join('\n'));
  return changes;
}
