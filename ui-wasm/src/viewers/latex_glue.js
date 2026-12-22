// DOM helpers of the LaTeX editor (latex.rs) that the CodeMirror bridge has no call for.

/** Calls `cb(width)` now and whenever `el` changes width. Returns the function that stops it. */
export function observeWidth(el, cb) {
  let last = -1;
  const tell = () => {
    const w = el.clientWidth;
    if (w && w !== last) cb((last = w));
  };
  const ro = new ResizeObserver(tell);
  ro.observe(el);
  tell();
  return () => ro.disconnect();
}

function lineAt(node, offset) {
  const el = node?.nodeType === 1 ? node : node?.parentElement;
  const line = el?.closest?.(".cm-line");
  if (!line) return null;
  const r = document.createRange();
  r.setStart(line, 0);
  r.setEnd(node, offset);
  return [line.textContent, r.toString().length];
}

/** [text of the editor line under the pointer, UTF-16 column], or null. */
export function lineAtPoint(x, y) {
  const r = document.caretRangeFromPoint?.(x, y);
  return r ? lineAt(r.startContainer, r.startOffset) : null;
}

/** The same for the text cursor. */
export function lineAtCaret() {
  const s = window.getSelection();
  return s?.focusNode ? lineAt(s.focusNode, s.focusOffset) : null;
}

export function copyText(text) {
  return navigator.clipboard.writeText(text);
}
