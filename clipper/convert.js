// HTML to Markdown, and picking the main content of a page. Uses only nodeType, nodeName,
// childNodes, nodeValue and getAttribute, so it runs on a page and on the tests' small DOM.
(() => {
  const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'NAV', 'FORM', 'BUTTON', 'INPUT', 'SELECT',
    'TEXTAREA', 'IFRAME', 'OBJECT', 'EMBED', 'SVG', 'CANVAS', 'VIDEO', 'AUDIO', 'ASIDE', 'FOOTER', 'DIALOG', 'HEAD']);
  const SKIP_ROLES = new Set(['navigation', 'banner', 'contentinfo', 'search', 'dialog', 'menu', 'complementary']);
  const BLOCK = new Set(['ADDRESS', 'ARTICLE', 'BLOCKQUOTE', 'BODY', 'DD', 'DETAILS', 'DIV', 'DL', 'DT', 'FIELDSET',
    'FIGCAPTION', 'FIGURE', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'HEADER', 'HR', 'HTML', 'LI', 'MAIN', 'OL', 'P',
    'PRE', 'SECTION', 'SUMMARY', 'TABLE', 'TBODY', 'TD', 'TFOOT', 'TH', 'THEAD', 'TR', 'UL']);
  // Parts around an article that are told apart by their class or id only.
  const CLUTTER = /(^|\s)(comments?|sidebar|related|share|sharing|social|promo|newsletter|subscribe|cookie|advert|advertisement|breadcrumbs?)([-_]|\s|$)/i;

  const name = (n) => n.nodeName.toUpperCase();
  const attr = (el, a) => el.getAttribute(a) || '';
  const kids = (n) => Array.from(n.childNodes || []);
  const elements = (n) => kids(n).filter((c) => c.nodeType === 1);

  function skipped(el, opts) {
    const tag = name(el);
    if (SKIP.has(tag) || SKIP_ROLES.has(attr(el, 'role'))) return true;
    if (el.getAttribute('hidden') !== null || attr(el, 'aria-hidden') === 'true') return true;
    if (/display\s*:\s*none|visibility\s*:\s*hidden/i.test(attr(el, 'style'))) return true;
    if (opts.dropClutter && (tag === 'DIV' || tag === 'SECTION' || tag === 'UL')
      && CLUTTER.test(attr(el, 'class') + ' ' + attr(el, 'id'))) return true;
    return opts.isHidden ? opts.isHidden(el) : false;
  }

  /** The text as the page has it, for code. */
  function rawText(n, opts) {
    if (n.nodeType === 3) return n.nodeValue;
    if (n.nodeType === 1) {
      if (skipped(n, opts)) return '';
      if (name(n) === 'BR') return '\n';
    }
    return kids(n).map((c) => rawText(c, opts)).join('');
  }

  function escapeText(s) {
    return s.replace(/\s+/g, ' ')
      .replace(/[\\`*[\]<$]/g, '\\$&')
      .replace(/_/g, (m, i, all) => (/[\p{L}\p{N}]/u.test(all[i - 1] || '') && /[\p{L}\p{N}]/u.test(all[i + 1] || '') ? m : '\\_'))
      .replace(/~~/g, '\\~\\~')
      .replace(/&(?=#?\w+;)/g, '\\&')
      // NoteDeck reads "#word" as a tag.
      .replace(/(^|[\s(])#(?=[\p{L}\p{N}_])/gu, '$1\\#');
  }

  /** Keep a line of text from turning into a heading, list, quote or rule. */
  function escapeLine(line) {
    return line
      .replace(/^([#>]|[-+](?=\s|$)|=+\s*$|-{2,}\s*$)/, '\\$1')
      .replace(/^(\d+)([.)])(?=\s|$)/, '$1\\$2');
  }

  function safeUrl(href, opts) {
    if (!href) return '';
    let url;
    try {
      url = new URL(href, opts.baseUrl || undefined);
    } catch {
      return '';
    }
    if (!['http:', 'https:', 'mailto:'].includes(url.protocol)) return '';
    return url.href.replace(/\(/g, '%28').replace(/\)/g, '%29').replace(/ /g, '%20').replace(/</g, '%3C').replace(/>/g, '%3E');
  }

  /** Marks around the text, with the spaces outside them. */
  function wrap(mark, text) {
    const inner = text.trim();
    if (!inner) return text;
    return (/^\s/.test(text) ? ' ' : '') + mark + inner + mark + (/\s$/.test(text) ? ' ' : '');
  }

  function codeSpan(text) {
    const code = text.replace(/\s+/g, ' ').trim();
    if (!code) return '';
    let ticks = '`';
    while (code.includes(ticks)) ticks += '`';
    const pad = code.startsWith('`') || code.endsWith('`') ? ' ' : '';
    return ticks + pad + code + pad + ticks;
  }

  const inlineKids = (el, opts) => kids(el).map((c) => inline(c, opts)).join('');

  function inline(n, opts) {
    if (n.nodeType === 3) return escapeText(n.nodeValue);
    if (n.nodeType !== 1 || skipped(n, opts)) return '';
    switch (name(n)) {
      case 'BR': return '\n';
      case 'STRONG': case 'B': return wrap('**', inlineKids(n, opts));
      case 'EM': case 'I': return wrap('*', inlineKids(n, opts));
      case 'DEL': case 'S': case 'STRIKE': return wrap('~~', inlineKids(n, opts));
      case 'CODE': case 'KBD': case 'SAMP': case 'TT': return codeSpan(rawText(n, opts));
      case 'IMG': {
        // A link, never an embedded picture: opening the note must not load anything.
        const url = safeUrl(attr(n, 'data-src') || attr(n, 'src'), opts);
        const alt = escapeText(attr(n, 'alt')).trim();
        if (!url) return alt;
        return `[${alt || 'Image'}](${url})`;
      }
      case 'A': {
        const text = inlineKids(n, opts);
        const url = safeUrl(attr(n, 'href'), opts);
        const label = text.replace(/\s+/g, ' ').trim();
        if (!url || !label) return text;
        // A picture that links somewhere is one link already.
        if (/^\[[^\]]*\]\([^)]*\)$/.test(label)) return label;
        return (/^\s/.test(text) ? ' ' : '') + `[${label}](${url})` + (/\s$/.test(text) ? ' ' : '');
      }
      default: {
        const text = inlineKids(n, opts);
        return BLOCK.has(name(n)) ? ` ${text} ` : text;
      }
    }
  }

  const isBlock = (el) => BLOCK.has(name(el)) || (name(el) !== 'A' && elements(el).some(isBlock));

  /** A run of inline text as one paragraph. */
  function paragraph(run) {
    const lines = run.split('\n').map((l) => escapeLine(l.replace(/ {2,}/g, ' ').trim()));
    while (lines.length && !lines[0]) lines.shift();
    while (lines.length && !lines[lines.length - 1]) lines.pop();
    return lines.map((l, i) => (i < lines.length - 1 && l && lines[i + 1] ? `${l}\\` : l)).join('\n');
  }

  /** The children of `el` as a list of blocks. */
  function blocks(el, opts) {
    const out = [];
    let run = '';
    const flush = () => {
      const p = paragraph(run);
      if (p) out.push(p);
      run = '';
    };
    for (const c of kids(el)) {
      if (c.nodeType === 1 && isBlock(c)) {
        if (skipped(c, opts)) continue;
        flush();
        out.push(...block(c, opts));
      } else {
        run += inline(c, opts);
      }
    }
    flush();
    return out;
  }

  const oneLine = (el, opts) => inlineKids(el, opts).replace(/\s+/g, ' ').trim();
  const prefix = (text, first, rest) => text.split('\n').map((l, i) => (i === 0 ? first + l : l ? rest + l : rest.trimEnd())).join('\n');

  function fence(el, opts) {
    const code = rawText(el, opts).replace(/\r\n?/g, '\n').replace(/^\n+|\s+$/g, '');
    if (!code) return [];
    const classes = [el, ...elements(el)].map((e) => attr(e, 'class')).join(' ');
    const language = (/(?:^|\s)(?:language|lang)-([\w+#.-]+)/.exec(classes) || [])[1] || '';
    let ticks = '```';
    while (code.includes(ticks)) ticks += '`';
    return [`${ticks}${language}\n${code}\n${ticks}`];
  }

  function listItem(li, marker, opts) {
    const parts = blocks(li, opts);
    // A nested list stays tight under its item.
    const body = parts.reduce((all, part) => all + (/^([-+*]|\d+\.) /.test(part) ? '\n' : '\n\n') + part, '').replace(/^\n+/, '');
    return prefix(body, marker, ' '.repeat(marker.length));
  }

  function list(el, opts) {
    const ordered = name(el) === 'OL';
    let number = parseInt(attr(el, 'start'), 10);
    if (!Number.isFinite(number) || number < 0) number = 1;
    const items = [];
    for (const c of elements(el)) {
      if (skipped(c, opts)) continue;
      if (name(c) === 'LI') {
        items.push(listItem(c, ordered ? `${number++}. ` : '- ', opts));
      } else {
        // A list put directly into a list belongs to the item before it.
        const nested = block(c, opts).join('\n');
        if (nested) items.push(prefix(nested, '  ', '  '));
      }
    }
    return items.length ? [items.join('\n')] : [];
  }

  function table(el, opts) {
    const rows = [];
    let nested = false;
    let caption = '';
    const walk = (n) => {
      for (const c of elements(n)) {
        if (skipped(c, opts)) continue;
        if (name(c) === 'CAPTION') caption = oneLine(c, opts);
        else if (name(c) === 'TR') {
          const cells = elements(c).filter((x) => (name(x) === 'TD' || name(x) === 'TH') && !skipped(x, opts));
          const has = (x) => elements(x).some((y) => name(y) === 'TABLE' || has(y));
          nested = nested || cells.some(has);
          if (cells.length) rows.push(cells);
        } else walk(c);
      }
    };
    walk(el);
    const width = Math.max(0, ...rows.map((r) => r.length));
    // Tables used for layout read as ordinary text.
    if (nested || width < 2) return rows.flat().flatMap((cell) => blocks(cell, opts));
    const line = (cells) => `| ${Array.from({ length: width }, (_, i) => cells[i] || '').join(' | ')} |`;
    const text = rows.map((r) => r.map((cell) => oneLine(cell, opts).replace(/\|/g, '\\|')));
    const lines = [line(text[0]), line(Array(width).fill('---')), ...text.slice(1).map(line)];
    return [...(caption ? [caption] : []), lines.join('\n')];
  }

  /** One block element as a list of blocks. */
  function block(el, opts) {
    const tag = name(el);
    if (/^H[1-6]$/.test(tag)) {
      const text = oneLine(el, opts);
      return text ? [`${'#'.repeat(Number(tag[1]))} ${text}`] : [];
    }
    switch (tag) {
      case 'PRE': return fence(el, opts);
      case 'HR': return ['---'];
      case 'UL': case 'OL': return list(el, opts);
      case 'LI': return [listItem(el, '- ', opts)];
      case 'TABLE': return table(el, opts);
      case 'BLOCKQUOTE': {
        const text = blocks(el, opts).join('\n\n');
        return text ? [prefix(text, '> ', '> ')] : [];
      }
      case 'DT': case 'SUMMARY': {
        const text = oneLine(el, opts);
        return text ? [`**${text}**`] : [];
      }
      default: return blocks(el, opts);
    }
  }

  function toMarkdown(node, opts = {}) {
    let parts;
    if (node.nodeType === 1) parts = skipped(node, opts) ? [] : block(node, opts);
    else parts = blocks(node, opts);
    return parts.join('\n\n');
  }

  // ---------------------------------------------------------------- the main content

  /** Length of the visible text, without that of links when `plain`. */
  function textLength(n, opts, plain) {
    if (n.nodeType === 3) return n.nodeValue.trim().length;
    if (n.nodeType === 1 && (skipped(n, opts) || (plain && name(n) === 'A'))) return 0;
    return kids(n).reduce((sum, c) => sum + textLength(c, opts, plain), 0);
  }

  function pickMain(root, opts = {}) {
    const found = { body: [], article: [], main: [] };
    const scores = new Map();
    const visit = (el, parent) => {
      if (skipped(el, opts)) return;
      const tag = name(el);
      if (attr(el, 'itemprop') === 'articleBody') found.body.push(el);
      if (tag === 'ARTICLE') found.article.push(el);
      if (tag === 'MAIN' || attr(el, 'role') === 'main') found.main.push(el);
      if (parent && (tag === 'P' || tag === 'PRE' || tag === 'LI' || tag === 'BLOCKQUOTE')) {
        const length = textLength(el, opts, true);
        if (length >= 25) {
          scores.set(parent.el, (scores.get(parent.el) || 0) + length);
          if (parent.up) scores.set(parent.up.el, (scores.get(parent.up.el) || 0) + length / 2);
        }
      }
      for (const c of elements(el)) visit(c, { el, up: parent });
    };
    visit(root, null);
    const enough = (el) => textLength(el, opts, false) >= 200;
    if (found.body.length === 1 && enough(found.body[0])) return found.body[0];
    // Several articles are a list of teasers, or an article with its comments.
    if (found.article.length === 1 && enough(found.article[0])) return found.article[0];
    if (found.main.length && enough(found.main[0])) return found.main[0];
    let best = root;
    let top = 0;
    for (const [el, score] of scores) {
      if (score > top) [best, top] = [el, score];
    }
    return best;
  }

  // ---------------------------------------------------------------- a page

  function all(el, tag, out = []) {
    for (const c of elements(el)) {
      if (name(c) === tag) out.push(c);
      all(c, tag, out);
    }
    return out;
  }

  /** What the popup shows: read once, when the user opens it. */
  function capture(doc, win) {
    const root = doc.documentElement;
    const url = win.location.href;
    const meta = {};
    for (const m of all(root, 'META')) {
      const key = (attr(m, 'name') || attr(m, 'property')).toLowerCase();
      if (key && !meta[key]) meta[key] = attr(m, 'content').trim();
    }
    const isHidden = win.getComputedStyle && ((el) => {
      const style = win.getComputedStyle(el);
      return style.display === 'none' || style.visibility === 'hidden';
    });
    const opts = { baseUrl: doc.baseURI || url, isHidden };
    const body = all(root, 'BODY')[0] || root;
    const clean = { ...opts, dropClutter: true };
    const article = toMarkdown(pickMain(body, clean), clean);

    let selection = '';
    const chosen = win.getSelection && win.getSelection();
    if (chosen && !chosen.isCollapsed) {
      const parts = [];
      for (let i = 0; i < chosen.rangeCount; i++) {
        const range = chosen.getRangeAt(i);
        let code = false;
        for (let n = range.commonAncestorContainer; n; n = n.parentNode) code = code || (n.nodeType === 1 && name(n) === 'PRE');
        const piece = range.cloneContents();
        // Styles can't be read on a copy.
        const bare = { baseUrl: opts.baseUrl };
        if (code) {
          const raw = rawText(piece, bare).replace(/^\n+|\s+$/g, '');
          let ticks = '```';
          while (raw.includes(ticks)) ticks += '`';
          if (raw) parts.push(`${ticks}\n${raw}\n${ticks}`);
        } else {
          parts.push(toMarkdown(piece, bare));
        }
      }
      selection = parts.filter(Boolean).join('\n\n');
    }
    return {
      url,
      title: meta['og:title'] || (doc.title || '').trim(),
      description: meta.description || meta['og:description'] || '',
      article,
      selection,
    };
  }

  function bookmark(page) {
    const title = escapeText(page.title || page.url).trim();
    const link = `[${title}](${safeUrl(page.url, {})})`;
    const description = page.description ? `\n\n${paragraph(escapeText(page.description))}` : '';
    return link + description;
  }

  const api = { toMarkdown, pickMain, capture, bookmark };
  if (typeof module !== 'undefined') module.exports = api;
  else globalThis.NoteDeckClip = api;
})();
