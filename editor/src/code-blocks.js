/**
 * Pure helpers and CodeMirror state for fenced code blocks (backticks & tildes).
 */

import { StateEffect, StateField } from '@codemirror/state';

const FENCE_OPEN_RE = /^(\s*)(`{3,}|~{3,})(.*)$/;

/** Parse a potential opening fence line. */
export function parseFenceOpen(lineText) {
  const m = FENCE_OPEN_RE.exec(lineText);
  if (!m) return null;
  const indent = m[1];
  const marker = m[2];
  const after = m[3] || '';
  const trimmed = after.trimStart();
  // Per CommonMark, backtick info strings cannot contain backticks.
  if (marker[0] === '`' && after.includes('`')) return null;
  const langMatch = /^([^\s{]+)([\s\S]*)$/.exec(trimmed);
  return {
    indent,
    marker,
    char: marker[0],
    len: marker.length,
    rawInfo: after.trim(),
    lang: langMatch ? langMatch[1] : '',
    rest: langMatch ? langMatch[2] : (trimmed.startsWith('{') ? trimmed : ''),
  };
}

/** True if `lineText` closes a fence opened with `(char, len)`. */
export function isFenceClose(lineText, char, len) {
  const m = /^\s*(`{3,}|~{3,})\s*$/.exec(lineText);
  return Boolean(m && m[1][0] === char && m[1].length >= len);
}

/** Languages rendered as dedicated interactive widgets rather than normal code blocks. */
export function isWidgetFenceLang(lang) {
  const key = String(lang || '').trim().toLowerCase();
  return key === 'mermaid' || key === 'html-live';
}

/**
 * Replace only the language token on an opening fence line while preserving
 * indentation, fence marker (backticks or tildes + count), and trailing info args.
 */
export function replaceFenceLang(lineText, newLang) {
  const parsed = parseFenceOpen(lineText);
  if (!parsed) return lineText;
  const next = String(newLang || '').trim();
  const rest = parsed.rest || '';
  if (!next) {
    return `${parsed.indent}${parsed.marker}${rest ? ` ${rest.trimStart()}` : ''}`;
  }
  if (!rest) {
    return `${parsed.indent}${parsed.marker}${next}`;
  }
  const sep = /^[\s{]/.test(rest) ? '' : ' ';
  return `${parsed.indent}${parsed.marker}${next}${sep}${rest}`;
}

/**
 * Scan `doc` for closed fenced code blocks (outside front matter).
 * Each returned object has 1-based line numbers and 0-based document positions.
 */
export function findFencedCodeBlocks(doc) {
  const blocks = [];
  let lineNo = 1;

  // Skip YAML front matter at line 1 so `---` isn't mistaken for anything else.
  if (doc.lines >= 2 && /^---\s*$/.test(doc.line(1).text)) {
    for (let n = 2; n <= Math.min(doc.lines, 200); n++) {
      if (/^(---|\.\.\.)\s*$/.test(doc.line(n).text)) {
        lineNo = n + 1;
        break;
      }
    }
  }

  while (lineNo <= doc.lines) {
    const openLine = doc.line(lineNo);
    const parsed = parseFenceOpen(openLine.text);
    if (!parsed) {
      lineNo++;
      continue;
    }

    let closeNo = -1;
    for (let n = lineNo + 1; n <= doc.lines; n++) {
      if (isFenceClose(doc.line(n).text, parsed.char, parsed.len)) {
        closeNo = n;
        break;
      }
    }
    if (closeNo === -1) break;

    const closeLine = doc.line(closeNo);
    const bodyFrom = openLine.to + 1 <= closeLine.from ? openLine.to + 1 : closeLine.from;
    const bodyTo = closeLine.from > bodyFrom ? closeLine.from - 1 : bodyFrom;

    blocks.push({
      openLine: lineNo,
      closeLine: closeNo,
      from: openLine.from,
      to: closeLine.to,
      openTo: openLine.to,
      closeFrom: closeLine.from,
      bodyFrom,
      bodyTo,
      indent: parsed.indent,
      marker: parsed.marker,
      lang: parsed.lang,
      rawInfo: parsed.rawInfo,
    });
    lineNo = closeNo + 1;
  }

  return blocks;
}

/** Extract only the code body text (excluding opening and closing fence lines). */
export function codeBlockBody(doc, block) {
  if (block.closeLine <= block.openLine + 1) return '';
  return doc.sliceString(block.bodyFrom, block.bodyTo);
}

/** One undoable transaction spec that updates only the opening fence language token. */
export function setLanguageSpec(state, block, newLang) {
  const line = state.doc.line(block.openLine);
  const updated = replaceFenceLang(line.text, newLang);
  if (updated === line.text) return null;
  const sel = state.selection.main;
  const delta = updated.length - line.text.length;
  const mapSel = (pos) => {
    if (pos <= line.from) return pos;
    if (pos > line.to) return pos + delta;
    return Math.min(line.from + updated.length, pos);
  };
  return {
    changes: { from: line.from, to: line.to, insert: updated },
    selection: { anchor: mapSel(sel.anchor), head: mapSel(sel.head) },
    scrollIntoView: false,
    userEvent: 'input',
  };
}

/** One undoable transaction spec that duplicates a fenced code block right below itself. */
export function duplicateBlockSpec(state, block) {
  const raw = state.doc.sliceString(block.from, block.to);
  const insert = `\n\n${raw}`;
  return {
    changes: { from: block.to, to: block.to, insert },
    selection: { anchor: block.to + 2 },
    scrollIntoView: true,
    userEvent: 'input.paste',
  };
}

/** One undoable transaction spec that deletes an entire fenced code block cleanly. */
export function deleteBlockSpec(state, block) {
  const doc = state.doc;
  let from = block.from;
  let to = block.to;
  if (to < doc.length) {
    to += 1; // remove trailing newline
    if (to < doc.length && doc.lineAt(to).text === '' && from > 0) {
      to += 1; // also collapse one blank separator line
    }
  } else if (from > 0) {
    from -= 1; // remove preceding newline when deleting last block
  }
  return {
    changes: { from, to, insert: '' },
    selection: { anchor: Math.min(from, doc.length - (to - from)) },
    scrollIntoView: false,
    userEvent: 'delete',
  };
}

// ---------------------------------------------------------------------------
// Per-block UI preferences (wrap lines, line numbers) — kept cleanly by pos
// ---------------------------------------------------------------------------

export const setCodeBlockPrefEffect = StateEffect.define();

/**
 * StateField mapping opening-fence `from` positions -> `{ wrap: boolean, lineNumbers: boolean }`.
 * Positions are remapped across edits so toggling state survives typing elsewhere in the doc.
 */
export const codeBlockPrefsField = StateField.define({
  create: () => new Map(),
  update(value, tr) {
    let next = value;
    if (tr.docChanged && value.size > 0) {
      next = new Map();
      for (const [pos, pref] of value) {
        const mapped = tr.changes.mapPos(pos, -1);
        next.set(mapped, pref);
      }
    }
    for (const e of tr.effects) {
      if (e.is(setCodeBlockPrefEffect)) {
        const { from, patch } = e.value;
        if (next === value) next = new Map(value);
        const cur = next.get(from) || { wrap: false, lineNumbers: false };
        const updated = { ...cur, ...patch };
        if (!updated.wrap && !updated.lineNumbers) next.delete(from);
        else next.set(from, updated);
      }
    }
    return next;
  },
});

export function getBlockPref(state, blockFrom) {
  const map = state.field(codeBlockPrefsField, false);
  return map?.get(blockFrom) || { wrap: false, lineNumbers: false };
}
