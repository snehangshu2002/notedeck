// CodeMirror 6 glue for the Rust viewers (editor_bridge.rs).
// Wraps `window.NoteDeckEditor` from `vendor/editor-bundle.js`, which is loaded on the first
// editor open so the Home screen doesn't pay for it.

const pending = new Map(); // url -> Promise

function once(url, make) {
  let p = pending.get(url);
  if (!p) {
    p = new Promise((resolve, reject) => {
      const el = make();
      el.onload = () => resolve();
      el.onerror = () => {
        el.remove();
        pending.delete(url); // let the next open try again
        reject(new Error(`Cannot load ${url}`));
      };
    });
    pending.set(url, p);
  }
  return p;
}

/** Vendor sheets go before app.css, which overrides some of their rules. */
export function loadCss(url) {
  return once(url, () => {
    const el = document.createElement("link");
    el.rel = "stylesheet";
    el.href = url;
    document.head.insertBefore(el, document.head.querySelector('link[href="app.css"]'));
    return el;
  });
}

export function loadScript(url) {
  return once(url, () => {
    const el = document.createElement("script");
    el.src = url;
    document.head.appendChild(el);
    return el;
  });
}

/**
 * Resolves once `window.NoteDeckEditor` can be used. `math` also loads KaTeX, which the Markdown
 * live preview renders formulas with (it shows their source when KaTeX is missing).
 */
export async function ensureEditorLoaded(math) {
  const katex = math
    ? Promise.all([loadCss("vendor/katex/katex.inline.css"), loadScript("vendor/katex/katex.min.js")])
        .catch((e) => console.warn(e))
    : null;
  await Promise.all([loadCss("vendor/editor-bundle.css"), loadScript("vendor/editor-bundle.js"), katex]);
}

export class EditorCore {
  constructor(container, opts) {
    if (!window.NoteDeckEditor || typeof window.NoteDeckEditor.create !== "function") {
      throw new Error("NoteDeckEditor bundle is not loaded");
    }
    this.container = container;
    this.container.__ndPickCoverImage = typeof opts?.onPickCoverImage === "function" ? opts.onPickCoverImage : null;
    this.handle = window.NoteDeckEditor.create(container, opts || {});
  }

  getValue() {
    return this.handle ? this.handle.getValue() : "";
  }

  setValue(v, preserveCursor = true) {
    this.handle?.setValue(String(v ?? ""), !!preserveCursor);
  }

  setMode(mode) {
    this.handle?.setMode(mode);
  }

  setPage(page) {
    this.handle?.setPage(!!page);
  }

  setWrap(wrap) {
    this.handle?.setWrap(!!wrap);
  }

  setTheme(theme) {
    this.handle?.setTheme(theme);
  }

  focus() {
    this.handle?.focus();
  }

  comments(what, arg) {
    const known = ["setComments", "activateComment", "revealComment", "comment", "draftAnchor", "endDraft", "commentMoves"];
    return (known.includes(what) && this.handle?.[what]?.(arg)) || null;
  }

  revealLine(line) {
    this.placing = null; // being sent to a line wins over a restore that is still going on
    this.handle?.revealLine(line);
  }

  /** Like revealLine, with the cursor on the `len` characters at `col`, which are marked too. */
  revealPlace(line, col, len) {
    this.revealLine(line);
    const v = this.view;
    if (!v || !len) return;
    const l = v.state.doc.line(Math.max(1, Math.min(v.state.doc.lines, line)));
    const from = Math.min(l.to, l.from + col);
    const to = Math.min(l.to, from + len);
    v.dispatch({ selection: { anchor: from }, effects: v.constructor.scrollIntoView(from, { y: "center" }) });
    // Drawn once the scrolling is done.
    requestAnimationFrame(() => requestAnimationFrame(() => {
      if (!this.handle || to > v.state.doc.length) return;
      const a = v.coordsAtPos(from, 1);
      const b = v.coordsAtPos(to, -1);
      if (!a || !b) return;
      const el = v.scrollDOM;
      const r = el.getBoundingClientRect();
      const mark = document.createElement("div");
      mark.className = "synctex-mark";
      const width = Math.abs(a.top - b.top) < 2 ? b.right - a.left : 12; // the word may wrap
      Object.assign(mark.style, { left: `${a.left - r.left + el.scrollLeft - 2}px`, top: `${a.top - r.top + el.scrollTop - 1}px`, width: `${width + 4}px`, height: `${a.bottom - a.top + 2}px` });
      this.mark?.remove();
      this.mark = mark;
      el.appendChild(mark);
      setTimeout(() => mark.remove(), 1600);
    }));
  }

  getCursorLine() {
    return this.handle ? this.handle.getCursorLine() : 1;
  }

  getSelectionText() {
    return this.handle ? String(this.handle.getSelection()?.text ?? "") : "";
  }

  replaceSelection(text) {
    this.handle?.replaceSelection(String(text ?? ""));
  }

  getTopLine() {
    return this.handle ? this.handle.getTopLine() : 1;
  }

  scrollToLine(line) {
    this.handle?.scrollToLine(line);
  }

  setCursorLine(line) {
    this.handle?.setCursorLine(line);
  }

  format(name) {
    this.handle?.format(name);
  }

  replayKeys(keys) {
    this.handle?.replayKeys(Array.from(keys ?? []));
  }

  beginInsert(x, y) {
    return this.handle ? this.handle.beginInsert(x, y) : 0;
  }

  finishInsert(id, links) {
    return this.handle ? this.handle.finishInsert(id, links) : false;
  }

  setCrumbs(names) {
    this.handle?.setCrumbs(Array.from(names ?? []));
  }

  setNote(path) {
    this.handle?.setNote(path);
  }

  refreshSynced() {
    this.handle?.refreshSynced();
  }

  setBaseUrl(url) {
    this.handle?.setBaseUrl(url);
  }

  openSearch() {
    this.handle?.openSearch();
  }

  setDiagnostics(items) {
    this.handle?.setDiagnostics(Array.isArray(items) ? items : []);
  }

  /** CodeMirror's EditorView (as its `EditorView.findFromDOM` finds it), or null. */
  get view() {
    return this.container?.querySelector(".cm-content")?.cmTile?.root?.view ?? null;
  }

  /** Cursor and scroll position: the first visible line plus the offset into it. */
  viewState() {
    const v = this.view;
    if (!v) return null;
    const sel = v.state.selection.main;
    const el = v.scrollDOM;
    const max = el.scrollHeight - el.clientHeight;
    const block = v.lineBlockAtHeight(el.scrollTop - v.documentPadding.top);
    return {
      anchor: sel.anchor,
      head: sel.head,
      line: block.from,
      offset: el.scrollTop - block.top,
      left: el.scrollLeft,
      ratio: max > 0 ? Math.min(1, el.scrollTop / max) : 0,
      toggles: this.handle.openToggles(),
    };
  }

  /** `place`, if given, is where the other mode (view / edit) was, as a fraction of the text. */
  restoreView(s) {
    const v = this.view;
    if (!v || !s) return;
    const len = v.state.doc.length;
    const at = (n) => Math.max(0, Math.min(len, n || 0));
    this.handle.setOpenToggles(s.toggles);
    if (typeof s.anchor === "number") v.dispatch({ selection: { anchor: at(s.anchor), head: at(s.head) } });
    const moved = typeof s.place === "number" && Math.abs(s.place - (s.ratio ?? -1)) > 0.02;
    if (!moved && typeof s.line !== "number") return;
    const from = moved ? v.state.doc.line(Math.max(1, Math.round(s.place * v.state.doc.lines))).from : at(s.line);
    const top = () => (moved ? 0 : s.offset || 0) + v.lineBlockAt(from).top;
    v.dispatch({ effects: v.constructor.scrollIntoView(from, { y: "start" }) });
    // Heights of lines not drawn yet are estimates: set the exact position once they are.
    const turn = (this.placing = {});
    const exact = (n) => requestAnimationFrame(() => {
      if (!this.handle || this.placing !== turn) return;
      v.scrollDOM.scrollTop = top();
      v.scrollDOM.scrollLeft = moved ? 0 : s.left || 0;
      if (n) exact(n - 1);
    });
    exact(2);
  }

  destroy() {
    this.handle?.destroy();
    this.handle = null;
    if (this.container) {
      this.container.__ndPickCoverImage = null;
    }
  }
}
