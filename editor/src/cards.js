/**
 * Reading buttons and bookmarks from the text. A leaf module: `blocks.js` needs it, and the
 * modules that draw them need `blocks.js`.
 */

const OPEN_RE = /^(`{3,}|~{3,})[ \t]*nd-button(?:[ \t].*)?$/;
export const PLACES = [['below', 'Below the button'], ['above', 'Above the button'], ['end', 'At the end of the page']];

/** What is inside the fence, or null when it is no button and shows as source. */
export function parseButton(lines) {
  const found = { label: '', icon: '', insert: 'below', body: '' };
  const at = lines.findIndex((line) => line.trimEnd() === '---');
  if (at < 0) return null;
  for (const line of lines.slice(0, at)) {
    const colon = line.indexOf(':');
    if (colon < 0) return null;
    const key = line.slice(0, colon).trim();
    const value = line.slice(colon + 1).trim();
    if (key === 'label' || key === 'icon') found[key] = value;
    else if (key === 'insert' && PLACES.some(([p]) => p === value)) found.insert = value;
    else return null;
  }
  found.body = lines.slice(at + 1).join('\n').replace(/\s+$/, '');
  return found.label && found.body.trim() ? found : null;
}

/** The button whose fence starts on line `n`: `{first, last, button}` or null. */
export function buttonAt(doc, n) {
  const open = OPEN_RE.exec(doc.line(n).text);
  if (!open) return null;
  const close = new RegExp(`^${open[1][0]}{${open[1].length},}[ \\t]*$`);
  const lines = [];
  for (let m = n + 1; m <= doc.lines; m++) {
    const { text } = doc.line(m);
    if (close.test(text)) {
      const found = parseButton(lines);
      return found && { first: n, last: m, button: found };
    }
    lines.push(text);
  }
  return null;
}

export const BOOKMARK_OPEN = '<div class="nd-bookmark">';
export const LINK_RE = /^\[((?:\\.|[^\\\]])*)\]\((https?:\/\/[^\s()<>]+)\)$/i;
export const BARE_RE = /^https?:\/\/[^\s<>]+$/i;

export const unescapeText = (text) => text.replace(/\\([!-/:-@[-`{-~])/g, '$1');

/** The bookmark that starts on line `n`: `{first, last, url, title, description}` or null. */
export function bookmarkAt(doc, n) {
  if (doc.line(n).text !== BOOKMARK_OPEN) return null;
  const inside = [];
  for (let m = n + 1; m <= Math.min(doc.lines, n + 12); m++) {
    const { text } = doc.line(m);
    if (text === '</div>') {
      const link = inside.length && LINK_RE.exec(inside[0]);
      if (!link || inside.slice(1).some((t) => t.startsWith('<'))) return null;
      return { first: n, last: m, url: link[2], title: unescapeText(link[1]), description: unescapeText(inside.slice(1).join(' ')) };
    }
    if (text.trim()) inside.push(text.trim());
  }
  return null;
}
