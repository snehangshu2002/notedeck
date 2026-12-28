/**
 * The formatting of one line of words (a table cell, the title of a toggle heading): what to
 * style, what to hide and what to draw in place. The static cells and the editors of cells both
 * use it, so a cell looks the same whether or not it is being typed in.
 */

import { parser as markdownParser, GFM } from '@lezer/markdown';
import { tagPairs } from './formats.js';

/** A cell holds words only: `# x` or `- x` in it is that text. */
export const inlineMarkdown = [GFM, {
  remove: ['IndentedCode', 'FencedCode', 'Blockquote', 'HorizontalRule', 'BulletList', 'OrderedList',
    'ATXHeading', 'HTMLBlock', 'SetextHeading', 'LinkReference', 'Table', 'TaskList'],
}];
const parser = markdownParser.configure(inlineMarkdown);

const SPANS = {
  StrongEmphasis: ['EmphasisMark', 'strong', 'nd-strong'],
  Emphasis: ['EmphasisMark', 'em', 'nd-em'],
  Strikethrough: ['StrikethroughMark', 'del', 'nd-strike'],
  InlineCode: ['CodeMark', 'code', 'nd-inline-code'],
};

/**
 * `{wraps, atoms}`. A wrap `{from, to, a, b, tag, cls, attrs}` styles `a`..`b` and hides the marks
 * around it. An atom `{from, to, type, ...}` is drawn as one thing.
 */
export function analyze(text) {
  const wraps = [];
  const atoms = [];
  const code = [];
  parser.parse(text).iterate({
    enter(node) {
      const span = SPANS[node.name];
      if (span) {
        const marks = node.node.getChildren(span[0]);
        if (marks.length >= 2) {
          wraps.push({
            from: node.from, to: node.to, a: marks[0].to, b: marks[marks.length - 1].from,
            tag: span[1], cls: span[2],
          });
        }
        if (node.name === 'InlineCode') code.push([node.from, node.to]);
      } else if (node.name === 'Link' || node.name === 'Image') {
        const marks = node.node.getChildren('LinkMark');
        const url = node.node.getChild('URL');
        if (!url || marks.length < 2) return;
        const href = text.slice(url.from, url.to).replace(/^<|>$/g, '');
        if (node.name === 'Image') {
          atoms.push({ from: node.from, to: node.to, type: 'image', href, label: text.slice(marks[0].to, marks[1].from) });
        } else {
          wraps.push({ from: node.from, to: node.to, a: marks[0].to, b: marks[1].from, tag: 'span', cls: 'nd-wikilink nd-link', href });
        }
      } else if (node.name === 'Escape') {
        atoms.push({ from: node.from, to: node.from + 1, type: 'escape' });
      }
    },
  });
  const inCode = (i) => code.some(([x, y]) => i >= x && i < y);
  const inAtom = (a, b) => atoms.some((x) => a < x.to && b > x.from && x.type !== 'escape');
  for (const m of text.matchAll(/(!?)\[\[([^\]|\n]+)(?:\|([^\]\n]*))?\]\]/g)) {
    if (inCode(m.index)) continue;
    const target = m[2].trim();
    atoms.push({
      from: m.index, to: m.index + m[0].length, type: 'wikilink', target, embed: m[1] === '!',
      label: m[3]?.trim() || target.split('/').pop().replace(/\.md$/i, ''),
    });
  }
  for (const m of text.matchAll(/(?<!\\)\$(?!\s)((?:\\\$|[^$\n])+?)(?<!\s)(?<!\\)\$/g)) {
    if (!inCode(m.index) && !inAtom(m.index, m.index + m[0].length)) {
      atoms.push({ from: m.index, to: m.index + m[0].length, type: 'math', expr: m[1] });
    }
  }
  for (const m of text.matchAll(/==(?![\s=])([^=\n]*[^\s=])==/g)) {
    if (inCode(m.index)) continue;
    const to = m.index + m[0].length;
    wraps.push({ from: m.index, to, a: m.index + 2, b: to - 2, tag: 'mark', cls: 'nd-highlight' });
  }
  for (const pair of tagPairs(text)) {
    wraps.push({
      from: pair.open[0], to: pair.close[1], a: pair.open[1], b: pair.close[0],
      tag: pair.type === 'Underline' ? 'u' : 'span', cls: pair.cls,
    });
  }
  atoms.sort((x, y) => x.from - y.from);
  wraps.sort((x, y) => x.from - y.from || y.to - x.to);
  return { wraps, atoms };
}

const escape = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

/** `text` as safe HTML: only the tags made here, everything else escaped. */
export function renderInline(text) {
  const { wraps, atoms } = analyze(text);
  const hidden = new Array(text.length).fill(false);
  for (const w of wraps) {
    hidden.fill(true, w.from, w.a);
    hidden.fill(true, w.b, w.to);
  }
  const atomAt = new Map(atoms.map((a) => [a.from, a]));
  const open = [];
  let out = '';
  let next = 0;
  const start = (w) => {
    const link = w.href ? ` data-wikilink="${escape(w.href)}"` : '';
    out += `<${w.tag} class="${w.cls}"${link}>`;
  };
  for (let i = 0; i <= text.length;) {
    // Close what ends here; what was opened inside it and goes on is opened again.
    for (let k = open.length - 1; k >= 0; k--) {
      if (open[k].b > i) continue;
      const again = open.splice(k).map((w, n) => {
        out += `</${w.tag}>`;
        return n ? w : null;
      });
      for (const w of again.filter(Boolean)) {
        open.push(w);
        start(w);
      }
    }
    while (next < wraps.length && wraps[next].a <= i) {
      const w = wraps[next++];
      if (w.b > i) {
        open.push(w);
        start(w);
      }
    }
    if (i === text.length) break;
    const atom = atomAt.get(i);
    if (atom && atom.type !== 'escape') {
      if (atom.type === 'wikilink') {
        out += `<span class="${atom.embed ? 'nd-embed-pill' : 'nd-wikilink'}" data-wikilink="${escape(atom.target)}">${escape(atom.label)}</span>`;
      } else if (atom.type === 'math') {
        out += `<span class="nd-cell-math" data-math="${escape(atom.expr)}">${escape(text.slice(atom.from, atom.to))}</span>`;
      } else {
        out += `<span class="nd-cell-image" data-src="${escape(atom.href)}">${escape(atom.label || atom.href)}</span>`;
      }
      i = atom.to;
      continue;
    }
    if (atom) {
      i = atom.to;
      continue;
    }
    if (!hidden[i]) out += text[i] === '\n' ? '<br>' : escape(text[i]);
    i++;
  }
  while (open.length) out += `</${open.pop().tag}>`;
  return out;
}
