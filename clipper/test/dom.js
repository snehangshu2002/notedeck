// A small HTML parser giving the few DOM members the converter uses. For tests only:
// well formed HTML, no error recovery.
const VOID = new Set(['AREA', 'BR', 'COL', 'EMBED', 'HR', 'IMG', 'INPUT', 'LINK', 'META', 'SOURCE', 'WBR']);
const NAMED = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0' };

const decode = (s) => s.replace(/&(#x[\da-f]+|#\d+|\w+);/gi, (all, e) => {
  if (e[0] !== '#') return NAMED[e] ?? all;
  return String.fromCodePoint(e[1] === 'x' ? parseInt(e.slice(2), 16) : Number(e.slice(1)));
});

function element(tag, attrs) {
  return {
    nodeType: 1,
    nodeName: tag,
    childNodes: [],
    getAttribute: (a) => (Object.hasOwn(attrs, a) ? attrs[a] : null),
  };
}

/** The `<html>` element of a piece of HTML, with a `<body>` around loose content. */
function parse(html) {
  const top = element('#ROOT', {});
  const open = [top];
  const tokens = /<!--[\s\S]*?-->|<![^>]*>|<\/([\w-]+)\s*>|<([\w-]+)((?:\s+[^\s=/>]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?)*)\s*(\/?)>|([^<]+|<)/g;
  for (let m; (m = tokens.exec(html));) {
    const [, close, tag, rest, selfClosing, text] = m;
    const parent = open[open.length - 1];
    if (text !== undefined) {
      parent.childNodes.push({ nodeType: 3, nodeName: '#text', nodeValue: decode(text), childNodes: [] });
    } else if (close) {
      const at = open.map((e) => e.nodeName).lastIndexOf(close.toUpperCase());
      if (at > 0) open.length = at;
    } else if (tag) {
      const attrs = {};
      for (const a of rest.matchAll(/([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) {
        attrs[a[1].toLowerCase()] = decode(a[2] ?? a[3] ?? a[4] ?? '');
      }
      const node = element(tag.toUpperCase(), attrs);
      parent.childNodes.push(node);
      if (node.nodeName === 'SCRIPT' || node.nodeName === 'STYLE') {
        const end = html.toLowerCase().indexOf(`</${tag.toLowerCase()}`, tokens.lastIndex);
        const stop = end < 0 ? html.length : end;
        node.childNodes.push({ nodeType: 3, nodeName: '#text', nodeValue: html.slice(tokens.lastIndex, stop), childNodes: [] });
        tokens.lastIndex = stop;
      }
      if (!VOID.has(node.nodeName) && !selfClosing) open.push(node);
    }
  }
  const found = top.childNodes.find((c) => c.nodeName === 'HTML');
  if (found) return found;
  const body = element('BODY', {});
  body.childNodes = top.childNodes;
  const root = element('HTML', {});
  root.childNodes = [body];
  return root;
}

module.exports = { parse };
