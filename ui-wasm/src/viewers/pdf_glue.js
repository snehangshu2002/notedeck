// pdf.js glue for the Rust PDF viewer (pdf.rs). Port of viewers.js `loadPdfJs` and the
// document handling inside `pdfView`: the toolbar lives in Rust, everything that talks to
// pdf.js classes (EventBus, PDFViewer, PDFFindController, ...) lives here.
//
// The app CSP forbids eval, so pdf.js is loaded as plain ES modules from vendor/pdfjs/.

import { loadCss } from "./editor_glue.js";

let mods = null;

function assetBase() {
  return new URL("vendor/pdfjs/", document.baseURI).href;
}

export function loadPdfJs() {
  if (!mods) {
    mods = (async () => {
      const base = assetBase();
      const [lib] = await Promise.all([import(base + "pdf.min.mjs"), loadCss("vendor/pdfjs/pdf_viewer.css")]);
      lib.GlobalWorkerOptions.workerSrc = base + "pdf.worker.min.mjs";
      globalThis.pdfjsLib = lib; // required by pdf_viewer.mjs
      const viewer = await import(base + "pdf_viewer.mjs");
      return { lib, viewer };
    })();
    mods.catch(() => { mods = null; });
  }
  return mods;
}

const mk = (html) => {
  const t = document.createElement("template");
  t.innerHTML = html.trim();
  return t.content.firstElementChild;
};

/** Bytes per request when a PDF is read by URL. */
const RANGE_CHUNK = 65536;
/** Largest page canvas (64 MB of pixels); pdf.js scales the bitmap of bigger pages up with CSS. */
const MAX_CANVAS_PIXELS = 16_777_216;

async function fetchRange(url, begin, end) {
  const r = await fetch(url, { headers: { Range: `bytes=${begin}-${end - 1}` }, cache: "no-store" });
  if (!r.ok) throw new Error((await r.text().catch(() => "")) || `HTTP ${r.status}`);
  const data = new Uint8Array(await r.arrayBuffer());
  const total = r.status === 206 ? Number(/\/(\d+)$/.exec(r.headers.get("Content-Range") || "")?.[1]) : data.length;
  if (!total) throw new Error("the file is empty or cannot be read in parts");
  return { data, total, etag: r.headers.get("ETag") };
}

/**
 * getDocument source reading `url` in ranges, on demand. pdf.js can't do this from the URL alone:
 * it sends `Range` only to http(s) (not `notefile:`), and even there starts with a request for the
 * whole file, which the protocol handler would have to read into memory.
 * `onChanged` is called once when the file on disk is no longer the one that was opened.
 */
async function rangeSource(lib, url, onChanged) {
  const first = await fetchRange(url, 0, RANGE_CHUNK);
  if (first.data.length >= first.total) return { data: first.data };
  const range = new lib.PDFDataRangeTransport(first.total, first.data);
  let stopped = false;
  range.abort = () => { stopped = true; };
  range.requestDataRange = async (begin, end) => {
    for (let tries = 0; !stopped; tries++) {
      try {
        const part = await fetchRange(url, begin, Math.min(end, first.total));
        if (stopped) return;
        if (part.etag === first.etag) {
          range.onDataRange(begin, part.data);
        } else {
          stopped = true;
          onChanged();
        }
        return;
      } catch (e) {
        if (tries >= 3) {
          console.warn("PDF range request failed", e);
          return;
        }
        await new Promise((r) => setTimeout(r, 300));
      }
    }
  };
  // Streaming must be off for disableAutoFetch to work; there is no stream here anyway.
  return { range, rangeChunkSize: RANGE_CHUNK, disableAutoFetch: true, disableStream: true };
}

// RenderingStates.FINISHED in pdf.js
const RENDERED = 3;
const NO_CALLBACKS = { onDoc() {}, onPage() {}, onScale() {}, onFind() {} };

// FindState.PENDING in pdf.js
const FIND_PENDING = 3;

/** Page pictures for text recognition: about 200 dpi, with limits that every engine takes. */
const OCR_DPI = 200;
const OCR_MAX_SIDE = 2500;
const OCR_MAX_PIXELS = 8_000_000;
const CJK = /[\u3040-\u30ff\u3400-\u9fff\uf900-\ufaff]/;

/** Recognized words (boxes in fractions of the page) as pdf.js text content. */
function ocrContent(page, lines) {
  const vp = page.getViewport({ scale: 1 });
  const items = [];
  const item = (str, left, right, top, h, hasEOL) => {
    const [x, y] = vp.convertToPdfPoint(left, top + h * 0.8);
    const [x2, y2] = vp.convertToPdfPoint(right, top + h * 0.8);
    const a = Math.atan2(y2 - y, x2 - x); // a page may be turned
    const c = Math.cos(a) * h, s = Math.sin(a) * h;
    items.push({ str, dir: "ltr", width: Math.hypot(x2 - x, y2 - y), height: h, transform: [c, s, -s, c, x, y], fontName: "ocr", hasEOL });
  };
  for (const words of lines) {
    const top = Math.min(...words.map((w) => w.y)) * vp.height;
    const h = Math.max(...words.map((w) => w.y + w.h)) * vp.height - top;
    words.forEach((w, i) => {
      const right = (w.x + w.w) * vp.width;
      const next = words[i + 1];
      item(w.t, w.x * vp.width, right, top, h, !next);
      if (next && !(CJK.test(w.t.at(-1)) && CJK.test(next.t[0]))) item(" ", right, Math.max(right, next.x * vp.width), top, h, false);
    });
  }
  return { items, styles: { ocr: { fontFamily: "sans-serif", ascent: 0.8, descent: -0.2, vertical: false } }, lang: null };
}

/**
 * One viewer inside `area` (a position:relative element). `cb` holds Rust callbacks:
 *   onDoc(numPages), onPage(n), onScale(presetValue, scale), onFind(current, total)
 * `reload(bytes)` renders the new document behind the current one and swaps when it is
 * drawn, keeping zoom and scroll position (used by the LaTeX preview). `reloadUrl(url)` reads
 * the file in ranges and frees the current document first, so two are never in memory.
 * `park()` takes the viewer off the page with its document drawn, `adopt()` puts it into another
 * element: the LaTeX preview outlives the editor of one file that way. `cb.onView(json)`
 * (optional) reports where the reader is; `setView(json)` opens the next document there.
 */
/** [key, place] of the PDFs read last, oldest first. */
function readPlaces() {
  try {
    const v = JSON.parse(localStorage.getItem("ndPdfPlaces"));
    return Array.isArray(v) ? v.filter((e) => Array.isArray(e) && e[1]?.page > 0) : [];
  } catch {
    return [];
  }
}

export class PdfCore {
  constructor(area, cb) {
    this.area = area;
    this.cb = cb;
    this.cur = null; // { container, eventBus, linkService, findController, pdfViewer, doc }
    this.reloadSeq = 0;
    this.destroyed = false;
    this.highlights = [];
    this.width = area.clientWidth;
    this.resized = new ResizeObserver(() => this.onResize());
    this.resized.observe(area);
  }

  /** "Fit width" and "Fit page" follow the pane when it changes size. */
  onResize() {
    const w = this.area?.clientWidth;
    if (!w || w === this.width) return;
    this.width = w;
    clearTimeout(this.fitTimer);
    this.fitTimer = setTimeout(() => this.refit(), 60);
  }

  refit(view = this.captureView()) {
    const v = this.cur?.pdfViewer.currentScaleValue;
    if (!v || Number(v) > 0) return;
    this.cur.pdfViewer.currentScaleValue = v;
    this.restoreView(this.cur, view);
  }

  /** Where the reader is, in terms that survive another pane width: page and place on it. */
  captureView(b = this.cur) {
    if (!b?.doc) return null;
    const c = b.container;
    const view = { scale: String(b.pdfViewer.currentScaleValue || "page-width"), top: c.scrollTop, left: c.scrollLeft, width: c.clientWidth, page: 1, y: 0 };
    for (const el of b.pdfViewer.viewer.children) {
      if (el.offsetTop + el.offsetHeight > c.scrollTop) {
        view.page = +el.dataset.pageNumber || 1;
        view.y = (c.scrollTop - el.offsetTop) / (el.offsetHeight || 1);
        break;
      }
    }
    return view;
  }

  restoreView(b, view) {
    if (!view) return;
    const c = b.container;
    if (view.width === c.clientWidth) {
      c.scrollTop = view.top;
      c.scrollLeft = view.left;
      return;
    }
    const el = b.pdfViewer.viewer.children[Math.min(view.page, b.pdfViewer.viewer.children.length) - 1];
    if (el) c.scrollTop = el.offsetTop + view.y * el.offsetHeight;
  }

  /** The next document opens at this place (from `cb.onView`) instead of where the current one is. */
  setView(json) {
    try { this.nextView = JSON.parse(json); } catch { this.nextView = null; }
  }

  viewChanged() {
    if (!this.cb.onView) return;
    clearTimeout(this.viewTimer);
    this.viewTimer = setTimeout(() => {
      const v = this.area && this.captureView();
      if (v?.width) this.cb.onView?.(JSON.stringify(v));
    }, 300);
  }

  /** Off the page, but with its document and drawn pages. A reload under way is dropped. */
  park() {
    this.reloadSeq++;
    clearTimeout(this.fitTimer);
    clearTimeout(this.viewTimer);
    this.resized.disconnect();
    this.view = this.captureView();
    this.cur?.container.remove();
    this.cb = NO_CALLBACKS;
    this.area = null;
  }

  adopt(area, cb) {
    this.area = area;
    this.cb = cb;
    this.width = area.clientWidth;
    this.resized.observe(area);
    const b = this.cur;
    if (!b) return;
    area.appendChild(b.container);
    if (this.view?.width !== b.container.clientWidth) this.refit(this.view);
    this.restoreView(b, this.view);
    cb.onDoc(b.doc.numPages);
    cb.onPage(b.pdfViewer.currentPageNumber || 1);
    this.tellScale(b);
  }

  tellScale(b) {
    const v = String(b.pdfViewer.currentScaleValue);
    this.cb.onScale(Number(v) > 0 ? "" : v, b.pdfViewer.currentScale);
  }

  /** Close the document and leave the pane empty. */
  clear() {
    this.reloadSeq++;
    if (this.cur) this.disposeBundle(this.cur);
    this.cur = null;
    this.view = null;
  }

  /** Resolves when the pages on screen are drawn (or after `ms`). */
  async visibleDrawn(b, ms) {
    const end = performance.now() + ms;
    const done = () => {
      const c = b.container;
      const seen = [...b.pdfViewer.viewer.children].filter((el) => el.offsetTop < c.scrollTop + c.clientHeight && el.offsetTop + el.offsetHeight > c.scrollTop);
      return seen.length && seen.every((el) => b.pdfViewer.getPageView(el.dataset.pageNumber - 1)?.renderingState === RENDERED);
    };
    while (!done() && performance.now() < end) await new Promise((r) => setTimeout(r, 15));
  }

  makeBundle(V) {
    const container = mk(`<div class="pdf-container"><div class="pdfViewer"></div></div>`);
    this.area.appendChild(container);
    const eventBus = new V.EventBus();
    const linkService = new V.PDFLinkService({ eventBus, externalLinkTarget: V.LinkTarget.BLANK });
    const findController = new V.PDFFindController({ eventBus, linkService });
    const pdfViewer = new V.PDFViewer({ container, eventBus, linkService, findController, removePageBorders: false, imageResourcesPath: assetBase() + "images/", maxCanvasPixels: MAX_CANVAS_PIXELS });
    linkService.setViewer(pdfViewer);
    const b = { container, eventBus, linkService, findController, pdfViewer, task: null, doc: null, view: null, ready: null };
    container.addEventListener("scroll", () => { if (this.cur === b) this.viewChanged(); }, { passive: true });
    container.addEventListener("wheel", (e) => {
      if (!(e.ctrlKey || e.metaKey) || e.altKey) return;
      e.preventDefault();
      if (this.cur === b) this.wheelZoom(b, e);
    }, { passive: false });
    eventBus.on("pagesinit", () => {
      pdfViewer.currentScaleValue = b.view?.scale || b.place?.scale || "page-width";
      if (b.view || !b.place) {
        this.restoreView(b, b.view);
      } else {
        const { page, left, top } = b.place;
        const n = Math.min(pdfViewer.pagesCount, page);
        pdfViewer.scrollPageIntoView({ pageNumber: n, destArray: [null, { name: "XYZ" }, left, n === page ? top : null, null], allowNegativeOffset: true });
      }
      this.paintHighlights();
      b.ready?.();
    });
    eventBus.on("pagerendered", () => { if (this.cur === b) this.paintHighlights(); });
    eventBus.on("pagechanging", (e) => { if (this.cur === b) this.cb.onPage(e.pageNumber); });
    eventBus.on("scalechanging", (e) => { if (this.cur === b) { this.cb.onScale(e.presetValue || "", e.scale); this.viewChanged(); } });
    eventBus.on("updateviewarea", ({ location }) => {
      if (this.cur !== b || !this.placeKey || !location) return;
      this.place = { page: location.pageNumber, left: location.left, top: location.top, scale: pdfViewer.currentScaleValue };
      clearTimeout(this.placeTimer);
      this.placeTimer = setTimeout(() => this.savePlace(), 400);
    });
    eventBus.on("updatefindmatchescount", ({ matchesCount }) => {
      if (this.cur !== b) return;
      this.cb.onFind(matchesCount.current || 0, matchesCount.total || 0);
    });
    // Going to the next match only reports it here.
    eventBus.on("updatefindcontrolstate", ({ state, matchesCount }) => {
      if (this.cur !== b || state === FIND_PENDING || !matchesCount?.total) return;
      this.cb.onFind(matchesCount.current || 0, matchesCount.total);
    });
    return b;
  }

  async openDoc(lib, b, source) {
    const base = assetBase();
    b.task = lib.getDocument({ ...source, cMapUrl: base + "cmaps/", cMapPacked: true, standardFontDataUrl: base + "standard_fonts/", isEvalSupported: false });
    b.doc = await b.task.promise;
    this.addOcr(b);
    b.pdfViewer.setDocument(b.doc);
    b.linkService.setDocument(b.doc, null);
  }

  /** Let recognized words stand in for the text of scanned pages: pdf.js then selects and finds them. */
  addOcr(b) {
    b.ocr = new Map(); // page number -> lines of words
    const get = b.doc.getPage.bind(b.doc);
    const patched = new WeakSet();
    b.doc.getPage = (n) => get(n).then((page) => {
      if (!patched.has(page)) {
        patched.add(page);
        const own = page.streamTextContent.bind(page);
        // `getTextContent` reads through this too.
        page.streamTextContent = (params) => {
          const lines = b.ocr.get(page.pageNumber);
          if (!lines) return own(params);
          return new ReadableStream({ start(c) { c.enqueue(ocrContent(page, lines)); c.close(); } });
        };
      }
      return page;
    });
  }

  /** Recognized pages (`{page, lines}`) of the open document. */
  ocrSet(pages) {
    const b = this.cur;
    if (!b) return;
    let redraw = false;
    for (const { page, lines } of pages || []) {
      if (!lines.length || b.ocr.has(page) || page > b.doc.numPages) continue;
      b.ocr.set(page, lines);
      b.ocrStale = true;
      const view = b.pdfViewer.getPageView(page - 1);
      if (view && view.renderingState !== 0) {
        view.reset();
        redraw = true;
      }
    }
    if (redraw) {
      b.pdfViewer.update();
      this.paintHighlights();
    }
  }

  /** Whether page `n` has text, its own or recognized. */
  async ocrHasText(n) {
    const b = this.cur;
    if (!b) throw new Error("The PDF is closed");
    const page = await b.doc.getPage(n);
    if (b.ocr.has(n)) return true;
    const content = await page.getTextContent();
    return content.items.some((i) => /[\p{L}\p{N}]/u.test(i.str || ""));
  }

  /** Page `n` as the bytes of a PNG. */
  async ocrRender(n) {
    const b = this.cur;
    if (!b) throw new Error("The PDF is closed");
    const page = await b.doc.getPage(n);
    const size = page.getViewport({ scale: 1 });
    const scale = Math.min(OCR_DPI / 72, OCR_MAX_SIDE / Math.max(size.width, size.height), Math.sqrt(OCR_MAX_PIXELS / (size.width * size.height)));
    const viewport = page.getViewport({ scale });
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.floor(viewport.width));
    canvas.height = Math.max(1, Math.floor(viewport.height));
    try {
      // "print" doesn't wait for animation frames, which stop while the window is hidden.
      await page.render({ canvasContext: canvas.getContext("2d", { alpha: false }), viewport, intent: "print" }).promise;
      const blob = await new Promise((r) => canvas.toBlob(r, "image/png"));
      if (!blob) throw new Error("The page could not be drawn");
      return new Uint8Array(await blob.arrayBuffer());
    } finally {
      canvas.width = canvas.height = 0;
      page.cleanup();
    }
  }

  disposeBundle(b) {
    const canvases = [...b.container.querySelectorAll("canvas")];
    try {
      // A find still reading page texts trips over a controller that was reset under it. Left
      // alone, it stops by itself once the document is destroyed.
      b.pdfViewer.findController = null;
      b.pdfViewer.setDocument(null); // cancels rendering
      b.linkService.setDocument(null, null);
      b.pdfViewer.cleanup();
    } catch { /* ignore */ }
    b.task?.destroy().catch(() => {});
    // WebKit keeps a removed canvas's bitmap until the next GC; an empty canvas has none.
    for (const c of canvases) c.width = c.height = 0;
    b.container.remove();
  }

  /** Open documents where `key` was left last time (page, position, zoom), and keep that up to date. */
  rememberPlace(key) { this.placeKey = key; }

  savePlace() {
    clearTimeout(this.placeTimer);
    if (!this.placeKey || !this.place) return;
    const all = readPlaces().filter(([k]) => k !== this.placeKey);
    all.push([this.placeKey, this.place]);
    try { localStorage.setItem("ndPdfPlaces", JSON.stringify(all.slice(-200))); } catch { /* full */ }
  }

  /** Resolves with the page count, or 0 when a newer reload (or destroy) superseded this one. */
  reload(bytes) {
    return this.open(async () => ({ data: bytes }), false);
  }

  /** `reload` for a library file, read in ranges from its notefile URL. */
  reloadUrl(url) {
    return this.open((lib, b) => rangeSource(lib, url, () => { if (this.cur === b) this.fileChanged(url, b); }), true);
  }

  /** The open file was replaced on disk: open the new one, waiting for a slow writer. */
  async fileChanged(url, b) {
    for (let tries = 0; tries < 5; tries++) {
      await new Promise((r) => setTimeout(r, 500));
      if (this.destroyed || (this.cur && this.cur !== b)) return;
      try {
        await this.reloadUrl(url);
        return;
      } catch (e) {
        console.warn("PDF reload failed", e);
      }
    }
  }

  async open(getSource, disposeFirst) {
    const { lib, viewer: V } = await loadPdfJs();
    if (this.destroyed) return 0;
    const seq = ++this.reloadSeq;
    const b = this.makeBundle(V);
    b.container.style.visibility = "hidden";
    const goTo = this.nextView;
    this.nextView = null;
    if (this.cur) this.view = this.captureView();
    b.view = goTo || this.view; // without a current document: a reload that failed left its view
    if (this.cur && disposeFirst) {
      const old = this.cur;
      this.cur = null;
      this.disposeBundle(old);
    }
    if (!b.view && this.placeKey) b.place = readPlaces().find(([k]) => k === this.placeKey)?.[1];
    const ready = new Promise((r) => { b.ready = r; });
    try {
      await this.openDoc(lib, b, await getSource(lib, b));
      await ready;
      await this.visibleDrawn(b, 900);
    } catch (e) {
      this.disposeBundle(b);
      throw e;
    }
    if (this.destroyed || seq !== this.reloadSeq) { this.disposeBundle(b); return 0; }
    const old = this.cur;
    if (old && !goTo) {
      // The reader may have scrolled or zoomed while the new document was drawn.
      const now = this.captureView(old);
      if (now.scale !== b.pdfViewer.currentScaleValue) b.pdfViewer.currentScaleValue = now.scale;
      this.restoreView(b, now);
    }
    this.cur = b;
    b.container.style.visibility = "";
    this.viewChanged();
    this.cb.onDoc(b.doc.numPages);
    this.cb.onPage(b.pdfViewer.currentPageNumber || 1);
    this.tellScale(b);
    if (old) this.disposeBundle(old);
    return b.doc.numPages;
  }

  numPages() { return this.cur ? this.cur.doc.numPages : 0; }
  setPage(n) { if (this.cur) this.cur.pdfViewer.currentPageNumber = Math.min(this.cur.doc.numPages, Math.max(1, n | 0 || 1)); }
  prev() { this.cur?.pdfViewer.previousPage(); }
  next() { this.cur?.pdfViewer.nextPage(); }

  /** Ctrl+wheel (or a touchpad pinch): zoom by what was scrolled, once per frame. */
  wheelZoom(b, e) {
    const px = e.deltaMode ? e.deltaY * 40 : e.deltaY;
    b.wheel = (b.wheel || 1) * Math.exp(Math.max(-0.22, Math.min(0.22, -px * 0.002)));
    b.wheelAt = [e.clientX, e.clientY];
    b.wheelFrame ||= requestAnimationFrame(() => {
      b.wheelFrame = 0;
      if (this.cur !== b) return;
      const from = b.pdfViewer.currentScale;
      const to = Math.max(0.1, Math.min(10, Math.round(from * b.wheel * 100) / 100));
      // pdf.js keeps two decimals of the scale: small movements add up until one changes.
      if (to === from) {
        if (to <= 0.1 || to >= 10) b.wheel = 1;
        return;
      }
      b.wheel = 1;
      this.zoomAt(b, to / from, ...b.wheelAt);
    });
  }

  /** Zoom keeping the place under a point of the window where it is. */
  zoomAt(b, scaleFactor, x, y) {
    const c = b.container;
    const pages = [...b.pdfViewer.viewer.children];
    const top = c.getBoundingClientRect().top;
    const page = pages.find((el) => el.getBoundingClientRect().bottom > Math.max(y, top)) || pages.at(-1);
    if (!page) return;
    const r = page.getBoundingClientRect();
    const fx = (x - r.left) / r.width;
    const fy = (y - r.top) / r.height;
    // The drawn pages are stretched at once and drawn sharply when the wheel stops.
    b.pdfViewer.updateScale({ scaleFactor, drawingDelay: 250 });
    const n = page.getBoundingClientRect();
    c.scrollLeft += n.left + fx * n.width - x;
    c.scrollTop += n.top + fy * n.height - y;
  }

  zoomIn() { this.cur?.pdfViewer.increaseScale(); }
  zoomOut() { this.cur?.pdfViewer.decreaseScale(); }
  setScale(v) { if (this.cur) this.cur.pdfViewer.currentScaleValue = v; }

  /** pdf.js find; resolves with [current, total] once the counts settle. */
  find(query, again, prev) {
    const b = this.cur;
    const q = String(query || "");
    if (!b) return Promise.resolve([0, 0]);
    if (b.ocrStale) {
      // The find controller keeps the text it has read: start it over with the recognized pages.
      b.ocrStale = false;
      b.findController.setDocument(null);
      b.findController.setDocument(b.doc);
      again = false;
    }
    const base = { source: null, caseSensitive: false, entireWord: false, findPrevious: false, matchDiacritics: false };
    if (!q) {
      this.cb.onFind(0, 0);
      b.eventBus.dispatch("find", { ...base, type: "", query: "", highlightAll: false });
      return Promise.resolve([0, 0]);
    }
    return new Promise((resolve) => {
      let last = [0, 0];
      let timer = null;
      let started = false;
      let finished = false;
      const settle = () => {
        clearTimeout(timer);
        timer = setTimeout(done, 250);
      };
      const onCount = ({ matchesCount }) => {
        last = [matchesCount.current || 0, matchesCount.total || 0];
        if (started) settle();
      };
      const onState = ({ state, matchesCount }) => {
        if (state === FIND_PENDING) return;
        started = true;
        if (matchesCount) last = [matchesCount.current || 0, matchesCount.total || 0];
        settle();
      };
      const hard = setTimeout(done, 4000);
      function done() {
        if (finished) return;
        finished = true;
        clearTimeout(timer);
        clearTimeout(hard);
        b.eventBus.off("updatefindmatchescount", onCount);
        b.eventBus.off("updatefindcontrolstate", onState);
        resolve(last);
      }
      b.eventBus.on("updatefindmatchescount", onCount);
      b.eventBus.on("updatefindcontrolstate", onState);
      b.eventBus.dispatch("find", { ...base, type: again ? "again" : "", query: q, highlightAll: true, findPrevious: !!prev });
    });
  }

  clearFind() {
    this.cb.onFind(0, 0);
    this.cur?.eventBus.dispatch("find", {
      source: null, type: "", query: "",
      caseSensitive: false, entireWord: false, highlightAll: false, findPrevious: false, matchDiacritics: false,
    });
  }

  /** SyncTeX inverse search: a click -> [page, x, y] (bp from the page's top-left), or null. */
  inverseAt(clientX, clientY, target) {
    const viewer = this.cur?.pdfViewer;
    const pageEl = target?.closest?.(".page[data-page-number]");
    if (!viewer || !pageEl) return null;
    const page = +pageEl.dataset.pageNumber;
    const pv = viewer.getPageView(page - 1);
    if (!pv?.pdfPage) return null;
    const r = pageEl.getBoundingClientRect();
    const [x, y] = pv.viewport.convertToPdfPoint(clientX - r.left - pageEl.clientLeft, clientY - r.top - pageEl.clientTop);
    const pageH = pv.pdfPage.view[3];
    return [page, x, pageH - y];
  }

  /**
   * The page text around a click: [text before it, text after it] with "\n" between lines, or
   * null when the click is not on text.
   */
  textAt(x, y, target) {
    const layer = target?.closest?.(".page[data-page-number]")?.querySelector(".textLayer");
    if (!layer) return null;
    const walker = document.createTreeWalker(layer, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
    const nodes = [];
    while (walker.nextNode()) {
      const n = walker.currentNode;
      if (n.nodeType === 3 || n.nodeName === "BR") nodes.push(n);
    }
    // The text under the pointer; a click just beside a line counts too.
    let hit = null;
    let best = Infinity;
    for (const n of nodes) {
      if (n.nodeType !== 3 || !n.data.trim()) continue;
      const r = n.parentElement.getBoundingClientRect();
      const dx = Math.max(r.left - x, x - r.right, 0);
      const dy = Math.max(r.top - y, y - r.bottom, 0);
      if (dx <= 6 && dy <= 3 && dx + dy < best) {
        best = dx + dy;
        hit = n;
      }
    }
    if (!hit) return null;
    const caret = document.caretRangeFromPoint?.(x, y);
    let at;
    if (caret?.startContainer === hit) {
      at = caret.startOffset;
    } else {
      const r = hit.parentElement.getBoundingClientRect();
      at = Math.round(hit.data.length * Math.max(0, Math.min(1, (x - r.left) / (r.width || 1))));
    }
    const text = (list) => list.map((n) => (n.nodeType === 3 ? n.data : "\n")).join("");
    const i = nodes.indexOf(hit);
    return [
      (text(nodes.slice(Math.max(0, i - 200), i)) + hit.data.slice(0, at)).slice(-400),
      (hit.data.slice(at) + text(nodes.slice(i + 1, i + 200))).slice(0, 400),
    ];
  }

  /** SyncTeX forward search: scroll to the place (bp from the page's top) and flash a marker. */
  showLocation(page, x, y, width, height) {
    const viewer = this.cur?.pdfViewer;
    if (!viewer) return false;
    const pv = viewer.getPageView(page - 1);
    if (!pv?.pdfPage) return false;
    const pageH = pv.pdfPage.view[3];
    const top = pageH - y; // PDF user space has its origin at the bottom-left
    viewer.scrollPageIntoView({ pageNumber: page, destArray: [null, { name: "XYZ" }, null, Math.min(pageH, top + 60), null], allowNegativeOffset: true });
    const [ax, ay] = pv.viewport.convertToViewportPoint(x, top);
    const [bx, by] = pv.viewport.convertToViewportPoint(x + Math.max(width, 20), top - height);
    const mark = mk(`<div class="synctex-mark"></div>`);
    Object.assign(mark.style, { left: `${Math.min(ax, bx) - 3}px`, top: `${Math.min(ay, by) - 3}px`, width: `${Math.abs(bx - ax) + 6}px`, height: `${Math.abs(by - ay) + 6}px` });
    pv.div.appendChild(mark);
    setTimeout(() => mark.remove(), 1600);
    return true;
  }

  setHighlights(annots) {
    this.highlights = Array.isArray(annots) ? annots : [];
    this.paintHighlights();
  }

  paintHighlights() {
    const container = this.cur?.container;
    if (!container) return;
    container.querySelectorAll(".nd-pdf-hl-layer").forEach((el) => el.remove());
    if (!this.highlights.length) return;
    const byPage = new Map();
    for (const a of this.highlights) {
      const p = Number(a.page) || 0;
      if (!p) continue;
      if (!byPage.has(p)) byPage.set(p, []);
      byPage.get(p).push(a);
    }
    // Solid colours: the layer is multiplied with the page, which leaves the text as dark as it was.
    const colorMap = { yellow: "#ffe02e", green: "#7dea9b", blue: "#8cc3ff", pink: "#ff9fd0" };
    for (const [page, list] of byPage.entries()) {
      const pageEl = container.querySelector(`.page[data-page-number="${page}"]`);
      if (!pageEl) continue;
      const layer = document.createElement("div");
      layer.className = "nd-pdf-hl-layer";
      const marks = [];
      for (const a of list) {
        let rects = [];
        try { rects = JSON.parse(a.rect_json || "[]"); } catch { rects = []; }
        if (!Array.isArray(rects)) continue;
        const bg = colorMap[String(a.color || "yellow").toLowerCase()] || a.color || colorMap.yellow;
        for (const r of rects) {
          if (!r || typeof r.x !== "number" || typeof r.y !== "number") continue;
          const div = document.createElement("div");
          div.className = "nd-pdf-hl";
          div.style.left = `${(r.x * 100).toFixed(3)}%`;
          div.style.top = `${(r.y * 100).toFixed(3)}%`;
          div.style.width = `${(Math.max(r.w || 0, 0.005) * 100).toFixed(3)}%`;
          div.style.height = `${(Math.max(r.h || 0, 0.01) * 100).toFixed(3)}%`;
          div.style.background = bg;
          layer.appendChild(div);
        }
        const end = rects.filter((r) => typeof r?.x === "number" && typeof r?.y === "number").at(-1);
        if (a.comment && end) marks.push([a, end]);
      }
      pageEl.appendChild(layer);
      if (!marks.length) continue;
      // The highlights let the mouse through to the text, so a note has a mark of its own to hover.
      const notes = document.createElement("div");
      notes.className = "nd-pdf-hl-layer notes";
      for (const [a, r] of marks) {
        const mark = document.createElement("span");
        mark.className = `nd-pdf-hl-mark${r.x + (r.w || 0) > 0.6 ? " left" : ""}${r.y > 0.8 ? " up" : ""}`;
        mark.style.left = `${(Math.min(r.x + (r.w || 0), 0.985) * 100).toFixed(3)}%`;
        mark.style.top = `${(r.y * 100).toFixed(3)}%`;
        mark.dataset.note = a.comment;
        mark.setAttribute("role", "note");
        mark.setAttribute("aria-label", a.comment);
        notes.appendChild(mark);
      }
      pageEl.appendChild(notes);
    }
  }

  /** Normalized page rects for the current text selection inside the PDF viewer. */
  selectionRect() {
    const container = this.cur?.container;
    const sel = window.getSelection();
    if (!container || !sel || sel.isCollapsed || !sel.rangeCount) return null;
    const range = sel.getRangeAt(0);
    const quote = sel.toString().trim();
    if (!quote) return null;
    const anchor = range.commonAncestorContainer.nodeType === 1
      ? range.commonAncestorContainer
      : range.commonAncestorContainer.parentElement;
    const pageEl = anchor?.closest?.(".page[data-page-number]");
    if (!pageEl || !container.contains(pageEl)) return null;
    const pr = pageEl.getBoundingClientRect();
    if (pr.width <= 0 || pr.height <= 0) return null;
    const rects = [];
    for (const r of Array.from(range.getClientRects())) {
      if (r.width < 1 || r.height < 1) continue;
      const x = Math.max(0, Math.min(1, (r.left - pr.left) / pr.width));
      const y = Math.max(0, Math.min(1, (r.top - pr.top) / pr.height));
      const w = Math.max(0, Math.min(1 - x, r.width / pr.width));
      const h = Math.max(0, Math.min(1 - y, r.height / pr.height));
      rects.push({ x, y, w, h });
    }
    if (!rects.length) return null;
    return {
      page: Number(pageEl.dataset.pageNumber) || 1,
      rect_json: JSON.stringify(rects),
      quote,
    };
  }

  destroy() {
    this.savePlace();
    this.destroyed = true;
    this.resized.disconnect();
    clearTimeout(this.fitTimer);
    clearTimeout(this.viewTimer);
    if (this.cur) this.disposeBundle(this.cur);
    this.cur = null;
  }
}
