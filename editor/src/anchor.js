/**
 * Where a comment belongs, as text. Pure functions, no editor.
 *
 * A comment is anchored to the *visible* text of the note: without Markdown marks and tags, and
 * with every run of white space as one space. So bold, a colour, a link or a new line break in
 * the commented words changes nothing. An anchor is
 * `{kind, quote, before, after, pos, block, tail?, len?}`; `pos` is a place in the visible text.
 *
 * Finding it again, in this order: the quote inside the block with the anchor's block id, the
 * quote with the same text around it, the quote nearest the old place, and at last a text that is
 * close enough to the quote (`FUZZY`). Anything less is "text removed": a comment is never put on
 * a place that is only a guess.
 */

export const MAX_QUOTE = 600;
/** How much is kept before and after the quote. */
export const CONTEXT = 60;
/** How much of the text around a quote must be the same to vouch for it. */
export const CONTEXT_MIN = 8;
/** A quote this long is found wherever it went. */
export const LONG_QUOTE = 32;
/** The least likeness (1 - edits / length) of a changed quote, by what vouches for it. */
export const FUZZY = { both: 0.5, one: 0.7, long: 0.85, longLength: 20 };

// ---------------------------------------------------------------------------
// The visible text
// ---------------------------------------------------------------------------

const ID_TAIL = /(?:(?:^|[ \t]+)\^[A-Za-z0-9-]{1,64}){1,2}[ \t]*$/;

/** Which characters of the line from `a` to `b` are marks, set in `hide` (1: gone, 2: a space). */
function inline(line, a, b, hide) {
  const off = (from, to, how = 1) => hide.fill(how, from, to);
  const row = line[a] === '|';
  let i = a;
  while (i < b) {
    const ch = line[i];
    const rest = () => line.slice(i, b);
    if (ch === '\\' && i + 1 < b && /[!-/:-@[-`{-~]/.test(line[i + 1])) {
      off(i, i + 1);
      i += 2;
      continue;
    }
    if (ch === '`') {
      const run = /^`+/.exec(rest())[0];
      let end = -1;
      for (let j = i + run.length; j < b;) {
        if (line[j] !== '`') { j++; continue; }
        const other = /^`+/.exec(line.slice(j, b))[0];
        if (other.length === run.length) { end = j; break; }
        j += other.length;
      }
      if (end < 0) { i += run.length; continue; }
      off(i, i + run.length);
      off(end, end + run.length);
      i = end + run.length;
      continue;
    }
    if (ch === '<') {
      const tag = /^(?:<!--.*?(?:-->|$)|<\/?[A-Za-z][^<>]*>)/.exec(rest());
      if (tag) {
        off(i, i + tag[0].length);
        if (/^<br\b/i.test(tag[0])) hide[i] = 2;
        i += tag[0].length;
        continue;
      }
    }
    if (ch === '!' || ch === '[') {
      const embed = /^!\[\[[^\]\n]*\]\]/.exec(rest());
      if (embed) {
        off(i, i + embed[0].length);
        i += embed[0].length;
        continue;
      }
      const wiki = /^\[\[([^\]\n|]*\|)?([^\]\n]*)\]\]/.exec(rest());
      if (wiki) {
        off(i, i + 2 + (wiki[1]?.length ?? 0));
        off(i + wiki[0].length - 2, i + wiki[0].length);
        i += wiki[0].length;
        continue;
      }
      const link = /^!?\[((?:[^[\]\n]|\[[^[\]\n]*\])*)\](\((?:[^()\n]|\([^()\n]*\))*\)|\[[^\]\n]*\])/.exec(rest());
      if (link) {
        const open = link[0].indexOf('[') + 1;
        off(i, i + open);
        inline(line, i + open, i + open + link[1].length, hide);
        off(i + open + link[1].length, i + link[0].length);
        i += link[0].length;
        continue;
      }
    }
    if (ch === '*' || ch === '~' || ch === '=' || ch === '_') {
      let j = i;
      while (j < b && line[j] === ch) j++;
      const before = i > a ? line[i - 1] : ' ';
      const after = j < b ? line[j] : ' ';
      const spaced = /\s/.test(before) && /\s/.test(after);
      const inWord = ch === '_' && /[\p{L}\p{N}]/u.test(before) && /[\p{L}\p{N}]/u.test(after);
      if (!spaced && !inWord && (ch === '*' || ch === '_' || j - i >= 2)) off(i, j);
      i = j;
      continue;
    }
    if (ch === '|' && row) off(i, i + 1, 2);
    i++;
  }
}

/** The marks of one line that is not code. */
function marks(line, hide) {
  const off = (from, to) => hide.fill(1, from, to);
  let at = /^[ \t]*(?:>[ \t]?)*[ \t]*/.exec(line)[0].length;
  off(0, at);
  const rest = line.slice(at);
  // A rule, the underline of a heading or the row under a table's head.
  if (/^(?:[-=*_:|][ \t]*){3,}$/.test(rest) && /[-=*_]/.test(rest)) {
    off(at, line.length);
    return;
  }
  const mark = /^(?:(?:[-*+]|\d{1,9}[.)])(?:[ \t]+|$)(?:\[[ xX]\](?:[ \t]+|$))?)?(?:#{1,6}(?:[ \t]+|$))?(?:\[![A-Za-z0-9-]+\][-+]?[ \t]*)?/.exec(rest)[0];
  off(at, at + mark.length);
  at += mark.length;
  let end = line.length;
  const id = ID_TAIL.exec(line);
  if (id) {
    off(Math.max(at, id.index), end);
    end = Math.max(at, id.index);
  }
  inline(line, at, end, hide);
}

const cache = new Map();

/**
 * `{text, at}`: the visible text of the Markdown `source`, and for each of its characters the
 * place in `source` it comes from (`at[text.length]` is the end of the source).
 */
export function visibleText(source) {
  const found = cache.get(source);
  if (found) return found;
  const out = [];
  const at = [];
  let space = -1; // where the white space waiting to be written begins
  const put = (ch, pos) => {
    if (/\s/.test(ch)) {
      if (space < 0) space = pos;
      return;
    }
    if (space >= 0 && out.length) {
      out.push(' ');
      at.push(space);
    }
    space = -1;
    out.push(ch);
    at.push(pos);
  };
  const lines = source.split('\n');
  let pos = 0;
  let fence = null;
  let math = false;
  let front = /^---[ \t]*\r?$/.test(lines[0]) && lines.slice(1).some((l) => /^(?:---|\.\.\.)[ \t]*\r?$/.test(l));
  let n = 0;
  for (const line of lines) {
    const start = pos;
    pos += line.length + 1;
    if (front) {
      if (n++ && /^(?:---|\.\.\.)[ \t]*\r?$/.test(line)) front = false;
      continue;
    }
    n++;
    const bare = line.replace(/^[ \t>]+/, '').replace(/\r$/, '');
    const open = /^(`{3,}|~{3,})/.exec(bare);
    let verbatim = false;
    if (fence) {
      if (open && open[1][0] === fence[0] && open[1].length >= fence.length && !bare.slice(open[1].length).trim()) {
        fence = null;
        continue;
      }
      verbatim = true;
    } else if (open && !(open[1][0] === '`' && bare.slice(open[1].length).includes('`'))) {
      fence = open[1];
      continue;
    } else if (bare.trim() === '$$') {
      math = !math;
      continue;
    } else if (math) verbatim = true;
    if (verbatim) {
      for (let i = 0; i < line.length; i++) put(line[i], start + i);
    } else {
      const hide = new Uint8Array(line.length);
      marks(line, hide);
      for (let i = 0; i < line.length; i++) {
        if (hide[i] === 2) put(' ', start + i);
        else if (!hide[i]) put(line[i], start + i);
      }
    }
    put(' ', start + line.length);
  }
  at.push(source.length);
  const made = { text: out.join(''), at };
  cache.set(source, made);
  if (cache.size > 8) cache.delete(cache.keys().next().value);
  return made;
}

/** The first index of the visible text that comes from `pos` or later. */
export function indexAt(v, pos) {
  let low = 0;
  let high = v.text.length;
  while (low < high) {
    const mid = (low + high) >> 1;
    if (v.at[mid] < pos) low = mid + 1;
    else high = mid;
  }
  return low;
}

/** The part `{i, j}` of the visible text between two places of the source, or null if none. */
export function visibleRange(v, from, to) {
  let i = indexAt(v, from);
  let j = indexAt(v, to);
  while (i < j && v.text[i] === ' ') i++;
  while (j > i && v.text[j - 1] === ' ') j--;
  return i < j ? { i, j } : null;
}

/** The places of the source that the part `{i, j}` of the visible text comes from. */
export const sourceRange = (v, { i, j }) => ({ from: v.at[i], to: v.at[j - 1] + 1 });

// ---------------------------------------------------------------------------
// Making an anchor
// ---------------------------------------------------------------------------

/** `text.slice` that does not halve a character of two units. */
function cut(text, from, to) {
  let a = Math.max(0, from);
  let b = Math.min(text.length, to);
  if (a < b && /[\udc00-\udfff]/.test(text[a])) a++;
  if (a < b && /[\ud800-\udbff]/.test(text[b - 1])) b--;
  return text.slice(a, b);
}

/** The anchor of the text from `from` to `to` of the source, or null if there is no text. */
export function makeAnchor(v, from, to, block = '') {
  const range = visibleRange(v, from, to);
  if (!range) return null;
  const { i, j } = range;
  const anchor = {
    kind: 'text',
    quote: cut(v.text, i, Math.min(j, i + MAX_QUOTE)),
    before: cut(v.text, i - CONTEXT, i),
    after: cut(v.text, j, j + CONTEXT),
    pos: i,
    block: block || '',
  };
  if (j - i > MAX_QUOTE) {
    anchor.tail = cut(v.text, j - CONTEXT, j);
    anchor.len = j - i;
  }
  return anchor;
}

// ---------------------------------------------------------------------------
// Finding it again
// ---------------------------------------------------------------------------

function sameEnd(text, end, before) {
  let n = 0;
  while (n < before.length && n < end && text[end - 1 - n] === before[before.length - 1 - n]) n++;
  return n;
}

function sameStart(text, from, after) {
  let n = 0;
  while (n < after.length && from + n < text.length && text[from + n] === after[n]) n++;
  return n;
}

/** How much of the text around `i`..`j` is as the anchor remembers it, for each side. */
const around = (text, i, j, anchor) => [sameEnd(text, i, anchor.before), sameStart(text, j, anchor.after)];

/** Where the quote stands exactly: `[{i, j}]`. */
function exact(text, anchor) {
  const out = [];
  const { quote, tail, len } = anchor;
  for (let i = text.indexOf(quote); i >= 0 && out.length < 500; i = text.indexOf(quote, i + 1)) {
    if (!len) {
      out.push({ i, j: i + quote.length });
      continue;
    }
    const end = text.indexOf(tail, i + Math.max(0, len - tail.length - 200));
    if (end >= 0 && end + tail.length - i <= len * 1.5 + 100) out.push({ i, j: end + tail.length });
  }
  return out;
}

/**
 * The substring of `text` closest to `pattern`: `{end, edits}` (Sellers). Ties go to the end
 * that is nearest to where the pattern would end if it were unchanged.
 */
function closest(text, pattern) {
  const m = pattern.length;
  let column = Array.from({ length: m + 1 }, (_, k) => k);
  let next = new Array(m + 1);
  let best = { end: 0, edits: m };
  for (let j = 1; j <= text.length; j++) {
    next[0] = 0;
    for (let k = 1; k <= m; k++) {
      next[k] = Math.min(column[k - 1] + (pattern[k - 1] === text[j - 1] ? 0 : 1), column[k] + 1, next[k - 1] + 1);
    }
    if (next[m] < best.edits) best = { end: j, edits: next[m] };
    [column, next] = [next, column];
  }
  return best;
}

const reverse = (s) => [...s].reverse().join('');

function all(text, piece, most = 20) {
  const out = [];
  for (let i = text.indexOf(piece); i >= 0 && out.length < most; i = text.indexOf(piece, i + 1)) out.push(i);
  return out;
}

/** A place that holds nearly the quote, or null. */
function fuzzy(text, anchor) {
  const { quote, before, after, pos } = anchor;
  const m = quote.length;
  if (m < 6 || anchor.len) return null;
  // Where to look: next to the remembered surroundings, where pieces of the quote are, and
  // where it was.
  const starts = [];
  if (before.length >= CONTEXT_MIN) {
    const piece = before.slice(-20);
    starts.push(...all(text, piece).map((i) => i + piece.length));
  }
  if (after.length >= CONTEXT_MIN) starts.push(...all(text, after.slice(0, 20)).map((i) => i - m));
  if (m >= 16) {
    for (let k = 0; k + 8 <= m && k < 32; k += 8) starts.push(...all(text, quote.slice(k, k + 8), 5).map((i) => i - k));
  }
  starts.push(pos);
  const slack = Math.max(12, Math.ceil(m / 3));
  const seen = [];
  let best = null;
  for (const start of starts) {
    if (seen.length >= 40 || seen.some((s) => Math.abs(s - start) < slack / 2)) continue;
    seen.push(start);
    const from = Math.max(0, start - slack);
    const window = text.slice(from, Math.max(from, start + m + slack));
    const found = closest(window, quote);
    if (!found.end) continue;
    // The same read backwards, from that end, gives where it starts.
    const head = reverse(window.slice(0, found.end));
    const back = closest(head, reverse(quote));
    let i = from + found.end - back.end;
    let j = from + found.end;
    while (i < j && text[i] === ' ') i++;
    while (j > i && text[j - 1] === ' ') j--;
    if (i >= j) continue;
    let likeness = 1 - found.edits / m;
    let [b, a] = around(text, i, j, anchor);
    // Both sides are intact: what stands between them is the quote, as it was changed.
    if (before.length >= CONTEXT_MIN && after.length >= CONTEXT_MIN) {
      const left = text.indexOf(before.slice(-16), Math.max(0, from - 16));
      const right = left < 0 ? -1 : text.indexOf(after.slice(0, 16), left + 16);
      if (right >= 0 && right - (left + 16) <= m * 2 && right > left + 16) {
        const inner = { i: left + 16, j: right };
        while (inner.i < inner.j && text[inner.i] === ' ') inner.i++;
        while (inner.j > inner.i && text[inner.j - 1] === ' ') inner.j--;
        const [ib, ia] = around(text, inner.i, inner.j, anchor);
        if (ib >= CONTEXT_MIN && ia >= CONTEXT_MIN && inner.j > inner.i) {
          const whole = closest(text.slice(inner.i, inner.j), quote);
          const size = Math.max(m, inner.j - inner.i);
          const like = 1 - Math.max(whole.edits, Math.abs(inner.j - inner.i - m)) / size;
          if (like >= FUZZY.both) {
            likeness = like;
            [b, a] = [ib, ia];
            ({ i, j } = inner);
          }
        }
      }
    }
    const accepted = (b >= CONTEXT_MIN && a >= CONTEXT_MIN && likeness >= FUZZY.both)
      || (b + a >= CONTEXT_MIN && likeness >= FUZZY.one)
      || (m >= FUZZY.longLength && likeness >= FUZZY.long);
    if (!accepted) continue;
    const score = likeness * 100 + Math.min(b, 20) + Math.min(a, 20) - Math.min(10, Math.abs(i - pos) / 1000);
    if (!best || score > best.score) best = { i, j, score };
  }
  return best && { i: best.i, j: best.j };
}

/**
 * Where `anchor` is in the visible text `v`: `{i, j}`, or null for "text removed". `block` is the
 * part of the visible text of the block with the anchor's id, when there is one. `live`: while
 * the note is being typed in, only an exact quote counts.
 */
export function resolve(v, anchor, { block = null, live = false } = {}) {
  const { text } = v;
  const { quote, before, after, pos } = anchor;
  if (!quote) return null;
  const found = exact(text, anchor).map((c) => {
    const [b, a] = around(text, c.i, c.j, anchor);
    // The start and the end of the note vouch like text does.
    const edge = (!before && c.i === 0 ? 4 : 0) + (!after && c.j === text.length ? 4 : 0);
    return { ...c, score: b + a + edge, inside: Boolean(block) && c.i >= block.i && c.j <= block.j };
  });
  const needed = Math.min(CONTEXT_MIN, before.length + after.length);
  const sure = found.filter((c) => c.inside || c.score >= needed || quote.length >= LONG_QUOTE
    || (found.length === 1 && quote.length >= CONTEXT_MIN));
  if (sure.length) {
    sure.sort((x, y) => Number(y.inside) - Number(x.inside) || y.score - x.score || Math.abs(x.i - pos) - Math.abs(y.i - pos));
    return { i: sure[0].i, j: sure[0].j };
  }
  return live ? null : fuzzy(text, anchor);
}
