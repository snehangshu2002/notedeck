// Offline SVG whiteboard / drawing engine for `.canvas` notes (canvas.rs).
// Zero external dependencies, zero innerHTML with user data.

const SVG_NS = "http://www.w3.org/2000/svg";
const MAX_HISTORY = 100;
const MIN_ZOOM = 0.1;
const MAX_ZOOM = 5.0;
const DEFAULT_LIGHT_INK = "#1f2328";
const DEFAULT_DARK_INK = "#e6e8eb";
const DEFAULT_STICKY_FILL = "#fef08a";
const STICKY_COLORS = new Set([
  "#fef08a",
  "#fed7aa",
  "#fbcfe8",
  "#bbf7d0",
  "#bfdbfe",
  "#ddd6fe",
  "#e2e8f0",
]);

function svgEl(tag, attrs = {}) {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v !== undefined && v !== null) el.setAttribute(k, String(v));
  }
  return el;
}

function r1(n) {
  return Math.round((Number(n) || 0) * 10) / 10;
}

function uid() {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return "i-" + crypto.randomUUID().slice(0, 8);
  }
  return "i-" + Math.random().toString(36).slice(2, 10);
}

function cloneDoc(doc) {
  return {
    version: 1,
    background: normalizeBg(doc.background),
    items: (doc.items || []).map(cloneItem),
  };
}

function cloneItem(it) {
  const out = {
    id: String(it.id || uid()),
    type: String(it.type || "rect"),
    x: r1(it.x),
    y: r1(it.y),
    w: r1(it.w),
    h: r1(it.h),
    color: String(it.color || DEFAULT_LIGHT_INK),
    fill: String(it.fill || "transparent"),
    strokeWidth: r1(it.strokeWidth || 2),
  };
  if (Array.isArray(it.points)) {
    out.points = it.points.map((p) => [r1(p[0]), r1(p[1])]);
  }
  if (typeof it.text === "string") {
    out.text = it.text;
  }
  if (typeof it.opacity === "number" && it.opacity < 1) {
    out.opacity = Math.round(it.opacity * 100) / 100;
  }
  return out;
}

function normalizeBg(bg) {
  return bg === "grid" || bg === "plain" || bg === "dots" ? bg : "dots";
}

function parseDoc(raw) {
  const text = String(raw ?? "").trim();
  if (!text) {
    return { doc: { version: 1, background: "dots", items: [] }, warning: "" };
  }
  try {
    const parsed = JSON.parse(text);
    if (!parsed || typeof parsed !== "object") {
      return { doc: { version: 1, background: "dots", items: [] }, warning: "Invalid canvas file format" };
    }
    const items = Array.isArray(parsed.items) ? parsed.items.filter((x) => x && typeof x === "object").map(cloneItem) : [];
    return {
      doc: {
        version: 1,
        background: normalizeBg(parsed.background),
        items,
      },
      warning: "",
    };
  } catch {
    return {
      doc: { version: 1, background: "dots", items: [] },
      warning: "Canvas JSON could not be parsed (saving will replace it)",
    };
  }
}

function serializeDoc(doc) {
  const clean = {
    version: 1,
    background: normalizeBg(doc.background),
    items: (doc.items || []).map(cloneItem),
  };
  return JSON.stringify(clean, null, 2) + "\n";
}

function wrapText(text, maxWidthPx, fontSize = 14) {
  const charsPerLine = Math.max(8, Math.floor(maxWidthPx / (fontSize * 0.56)));
  const lines = [];
  for (const para of String(text ?? "").split("\n")) {
    if (!para) {
      lines.push("");
      continue;
    }
    const words = para.split(" ");
    let line = "";
    for (const word of words) {
      if (!line) {
        if (word.length <= charsPerLine) {
          line = word;
        } else {
          for (let i = 0; i < word.length; i += charsPerLine) {
            lines.push(word.slice(i, i + charsPerLine));
          }
        }
      } else if (line.length + 1 + word.length <= charsPerLine) {
        line += " " + word;
      } else {
        lines.push(line);
        if (word.length <= charsPerLine) {
          line = word;
        } else {
          for (let i = 0; i < word.length; i += charsPerLine) {
            lines.push(word.slice(i, i + charsPerLine));
          }
          line = "";
        }
      }
    }
    if (line) lines.push(line);
  }
  return lines.length ? lines : [""];
}

function distPointToSegment(px, py, x1, y1, x2, y2) {
  const dx = x2 - x1;
  const dy = y2 - y1;
  const lenSq = dx * dx + dy * dy;
  if (lenSq === 0) return Math.hypot(px - x1, py - y1);
  const t = Math.max(0, Math.min(1, ((px - x1) * dx + (py - y1) * dy) / lenSq));
  return Math.hypot(px - (x1 + t * dx), py - (y1 + t * dy));
}

function itemBounds(it) {
  if (it.type === "stroke" && Array.isArray(it.points) && it.points.length) {
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (const [px, py] of it.points) {
      const x = it.x + px;
      const y = it.y + py;
      if (x < minX) minX = x;
      if (y < minY) minY = y;
      if (x > maxX) maxX = x;
      if (y > maxY) maxY = y;
    }
    const pad = Math.max(2, (it.strokeWidth || 2) / 2);
    return { x: minX - pad, y: minY - pad, w: maxX - minX + pad * 2, h: maxY - minY + pad * 2 };
  }
  if (it.type === "text") {
    const lines = String(it.text || " ").split("\n");
    const fontSize = Math.max(14, (it.strokeWidth || 2) * 3 + 10);
    const maxLen = lines.reduce((m, l) => Math.max(m, l.length), 1);
    const w = Math.max(it.w || 0, maxLen * fontSize * 0.58 + 8);
    const h = Math.max(it.h || 0, lines.length * fontSize * 1.32 + 6);
    return { x: it.x, y: it.y, w, h };
  }
  const x = it.w < 0 ? it.x + it.w : it.x;
  const y = it.h < 0 ? it.y + it.h : it.y;
  return { x, y, w: Math.abs(it.w || 0), h: Math.abs(it.h || 0) };
}

function stickyFillFor(color) {
  const c = String(color || "").toLowerCase();
  if (STICKY_COLORS.has(c)) return c;
  switch (c) {
    case "#ef4444":
    case "#dc2626":
    case "#e11d48":
    case "#ec4899":
      return "#fbcfe8";
    case "#f97316":
    case "#ea580c":
      return "#fed7aa";
    case "#eab308":
    case "#ca8a04":
      return "#fef08a";
    case "#22c55e":
    case "#16a34a":
      return "#bbf7d0";
    case "#3b82f6":
    case "#2563eb":
      return "#bfdbfe";
    case "#8b5cf6":
    case "#7c3aed":
      return "#ddd6fe";
    case "#64748b":
      return "#e2e8f0";
    default:
      return DEFAULT_STICKY_FILL;
  }
}

/** Where to look at `items` first in a window of `width` x `height`: as saved (the origin at 100%)
 * when something can be seen there, else on the drawing, made smaller if it does not fit. */
export function openingView(items, width, height) {
  const view = { panX: 0, panY: 0, zoom: 1 };
  if (!items.length || width <= 0 || height <= 0) return view;
  const all = items.map(itemBounds);
  // More than an edge of it has to show.
  const shows = (b) => b.x < width - 8 && b.y < height - 8 && b.x + b.w > 8 && b.y + b.h > 8;
  if (all.some(shows)) return view;
  const box = (list) => {
    const x = Math.min(...list.map((b) => b.x));
    const y = Math.min(...list.map((b) => b.y));
    return { x, y, w: Math.max(...list.map((b) => b.x + b.w)) - x, h: Math.max(...list.map((b) => b.y + b.h)) - y };
  };
  const pad = 40;
  const fit = (b) => Math.min(1, (width - pad * 2) / Math.max(b.w, 1), (height - pad * 2) / Math.max(b.h, 1));
  let target = box(all);
  // Too far apart for the smallest zoom: the middle could be empty, so show the first item.
  if (fit(target) < MIN_ZOOM) target = all[0];
  view.zoom = Math.max(MIN_ZOOM, Math.floor(fit(target) * 100) / 100);
  view.panX = width / 2 - (target.x + target.w / 2) * view.zoom;
  view.panY = height / 2 - (target.y + target.h / 2) * view.zoom;
  return view;
}

export class CanvasCore {
  constructor(host, cb) {
    this.host = host;
    this.cb = cb || {};
    this.theme = "light";
    this.readOnly = false;
    this.filename = "canvas";
    this.doc = { version: 1, background: "dots", items: [] };
    this.warning = "";

    this.tool = "select";
    this.color = DEFAULT_LIGHT_INK;
    this.fill = "transparent";
    this.strokeWidth = 2;

    this.panX = 0;
    this.panY = 0;
    this.zoom = 1;
    this.loaded = false;
    this.opened = false;

    this.selectedId = null;
    this.undoStack = [];
    this.redoStack = [];
    this.spaceDown = false;
    this.gesture = null;
    this.editorState = null;
    this.uidPrefix = "cv-" + Math.random().toString(36).slice(2, 7);

    this.buildDom();
    this.bindEvents();
    this.renderAll();
    this.emitState();
  }

  buildDom() {
    this.host.classList.add("nd-cv-stage");
    this.host.setAttribute("tabindex", "0");
    this.host.setAttribute("aria-label", "Drawing canvas");

    this.svg = svgEl("svg", {
      class: "nd-cv-svg",
      xmlns: SVG_NS,
    });

    this.defs = svgEl("defs");
    this.bgRect = svgEl("rect", {
      class: "nd-cv-bg-rect",
      x: 0,
      y: 0,
      width: "100%",
      height: "100%",
    });
    this.world = svgEl("g", { class: "nd-cv-world" });
    this.itemsLayer = svgEl("g", { class: "nd-cv-items" });
    this.overlayLayer = svgEl("g", { class: "nd-cv-overlay" });

    this.world.appendChild(this.itemsLayer);
    this.world.appendChild(this.overlayLayer);
    this.svg.appendChild(this.defs);
    this.svg.appendChild(this.bgRect);
    this.svg.appendChild(this.world);
    this.host.appendChild(this.svg);

    this.inlineEditor = document.createElement("textarea");
    this.inlineEditor.className = "nd-cv-inline-editor";
    this.inlineEditor.hidden = true;
    this.inlineEditor.setAttribute("spellcheck", "false");
    this.host.appendChild(this.inlineEditor);
  }

  bindEvents() {
    this._onPointerDown = (e) => this.handlePointerDown(e);
    this._onPointerMove = (e) => this.handlePointerMove(e);
    this._onPointerUp = (e) => this.handlePointerUp(e);
    this._onWheel = (e) => this.handleWheel(e);
    this._onDblClick = (e) => this.handleDblClick(e);
    this._onKeyDown = (e) => this.handleKeyDown(e);
    this._onKeyUp = (e) => this.handleKeyUp(e);
    this._onEditorKeyDown = (e) => this.handleEditorKeyDown(e);
    this._onEditorBlur = () => this.commitInlineEdit();
    this._onContextMenu = (e) => {
      if (this.gesture?.kind === "pan") e.preventDefault();
    };

    this.svg.addEventListener("pointerdown", this._onPointerDown);
    this.svg.addEventListener("pointermove", this._onPointerMove);
    this.svg.addEventListener("pointerup", this._onPointerUp);
    this.svg.addEventListener("pointercancel", this._onPointerUp);
    this.svg.addEventListener("wheel", this._onWheel, { passive: false });
    this.svg.addEventListener("dblclick", this._onDblClick);
    this.svg.addEventListener("contextmenu", this._onContextMenu);
    this.host.addEventListener("keydown", this._onKeyDown);
    this.host.addEventListener("keyup", this._onKeyUp);
    this.inlineEditor.addEventListener("keydown", this._onEditorKeyDown);
    this.inlineEditor.addEventListener("blur", this._onEditorBlur);

    this.resizeObserver = new ResizeObserver(() => {
      this.showOpening();
      this.updatePattern();
    });
    this.resizeObserver.observe(this.host);
  }

  surfaceBg() {
    return this.theme === "dark" ? "#18191c" : "#ffffff";
  }

  displayColor(c) {
    const val = String(c || "");
    if (this.theme === "dark" && val.toLowerCase() === DEFAULT_LIGHT_INK) return DEFAULT_DARK_INK;
    if (this.theme === "light" && val.toLowerCase() === DEFAULT_DARK_INK) return DEFAULT_LIGHT_INK;
    return val || (this.theme === "dark" ? DEFAULT_DARK_INK : DEFAULT_LIGHT_INK);
  }

  screenToWorld(clientX, clientY) {
    const rect = this.svg.getBoundingClientRect();
    return {
      x: (clientX - rect.left - this.panX) / this.zoom,
      y: (clientY - rect.top - this.panY) / this.zoom,
    };
  }

  worldToScreen(wx, wy) {
    return {
      x: wx * this.zoom + this.panX,
      y: wy * this.zoom + this.panY,
    };
  }

  pushHistory() {
    this.undoStack.push(cloneDoc(this.doc));
    if (this.undoStack.length > MAX_HISTORY) {
      this.undoStack.shift();
    }
    this.redoStack.length = 0;
  }

  emitChange() {
    this.cb.onChange?.(serializeDoc(this.doc));
    this.emitState();
  }

  emitState() {
    this.cb.onState?.(
      JSON.stringify({
        tool: this.tool,
        background: this.doc.background,
        zoom: this.zoom,
        canUndo: this.undoStack.length > 0,
        canRedo: this.redoStack.length > 0,
        hasSelection: this.selectedId !== null,
        itemCount: this.doc.items.length,
        color: this.color,
        strokeWidth: this.strokeWidth,
        warning: this.warning,
      })
    );
  }

  loadJson(raw) {
    this.cancelInlineEdit();
    const { doc, warning } = parseDoc(raw);
    this.doc = doc;
    this.warning = warning;
    this.selectedId = null;
    this.undoStack = [];
    this.redoStack = [];
    this.loaded = true;
    this.showOpening();
    this.renderAll();
    this.emitState();
  }

  /** Once, when the file is loaded and the window has a size. A file read again keeps the view. */
  showOpening() {
    const rect = this.svg.getBoundingClientRect();
    if (this.opened || !this.loaded || !rect.width || !rect.height) return;
    this.opened = true;
    Object.assign(this, openingView(this.doc.items, rect.width, rect.height));
    this.applyTransform();
    this.emitState();
  }

  getJson() {
    if (this.editorState) {
      this.commitInlineEdit();
    }
    return serializeDoc(this.doc);
  }

  setTheme(theme) {
    const next = theme === "dark" ? "dark" : "light";
    if (this.theme === next) return;
    if (this.color.toLowerCase() === DEFAULT_LIGHT_INK && next === "dark") {
      this.color = DEFAULT_DARK_INK;
    } else if (this.color.toLowerCase() === DEFAULT_DARK_INK && next === "light") {
      this.color = DEFAULT_LIGHT_INK;
    }
    this.theme = next;
    this.host.dataset.theme = next;
    this.renderAll();
    this.emitState();
  }

  setTool(tool) {
    if (this.editorState) this.commitInlineEdit();
    this.tool = String(tool || "select");
    this.updateCursor();
    this.emitState();
  }

  setColor(color) {
    this.color = String(color || (this.theme === "dark" ? DEFAULT_DARK_INK : DEFAULT_LIGHT_INK));
    this.emitState();
  }

  setFill(fill) {
    this.fill = String(fill || "transparent");
  }

  setStrokeWidth(w) {
    const num = Number(w);
    this.strokeWidth = Number.isFinite(num) && num > 0 ? num : 2;
    this.emitState();
  }

  setBackground(bg) {
    const next = normalizeBg(bg);
    if (this.doc.background === next) return;
    this.pushHistory();
    this.doc.background = next;
    this.updatePattern();
    this.emitChange();
  }

  setFilename(name) {
    const base = String(name || "canvas").split(/[\\/]/).pop() || "canvas";
    this.filename = base.replace(/\.canvas$/i, "") || "canvas";
  }

  setReadOnly(ro) {
    this.readOnly = !!ro;
    if (this.readOnly && this.editorState) this.cancelInlineEdit();
  }

  undo() {
    if (this.readOnly || !this.undoStack.length) return;
    this.cancelInlineEdit();
    this.redoStack.push(cloneDoc(this.doc));
    this.doc = this.undoStack.pop();
    if (this.selectedId && !this.doc.items.some((i) => i.id === this.selectedId)) {
      this.selectedId = null;
    }
    this.renderAll();
    this.emitChange();
  }

  redo() {
    if (this.readOnly || !this.redoStack.length) return;
    this.cancelInlineEdit();
    this.undoStack.push(cloneDoc(this.doc));
    this.doc = this.redoStack.pop();
    if (this.selectedId && !this.doc.items.some((i) => i.id === this.selectedId)) {
      this.selectedId = null;
    }
    this.renderAll();
    this.emitChange();
  }

  deleteSelected() {
    if (this.readOnly || !this.selectedId) return;
    const idx = this.doc.items.findIndex((i) => i.id === this.selectedId);
    if (idx < 0) return;
    this.pushHistory();
    this.doc.items.splice(idx, 1);
    this.selectedId = null;
    this.renderAll();
    this.emitChange();
  }

  clearCanvas() {
    if (this.readOnly || !this.doc.items.length) return;
    this.cancelInlineEdit();
    this.pushHistory();
    this.doc.items = [];
    this.selectedId = null;
    this.renderAll();
    this.emitChange();
  }

  zoomAt(factor, clientX, clientY) {
    const rect = this.svg.getBoundingClientRect();
    const sx = clientX !== undefined ? clientX - rect.left : rect.width / 2;
    const sy = clientY !== undefined ? clientY - rect.top : rect.height / 2;
    const next = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, Math.round(this.zoom * factor * 100) / 100));
    if (next === this.zoom) return;
    const wx = (sx - this.panX) / this.zoom;
    const wy = (sy - this.panY) / this.zoom;
    this.zoom = next;
    this.panX = sx - wx * this.zoom;
    this.panY = sy - wy * this.zoom;
    this.applyTransform();
    this.updatePattern();
    this.renderOverlay();
    this.emitState();
  }

  zoomIn() {
    this.zoomAt(1.2);
  }

  zoomOut() {
    this.zoomAt(1 / 1.2);
  }

  resetZoom() {
    const rect = this.svg.getBoundingClientRect();
    const cx = rect.width / 2;
    const cy = rect.height / 2;
    const wx = (cx - this.panX) / this.zoom;
    const wy = (cy - this.panY) / this.zoom;
    this.zoom = 1;
    this.panX = cx - wx;
    this.panY = cy - wy;
    this.applyTransform();
    this.updatePattern();
    this.renderOverlay();
    this.emitState();
  }

  updateCursor() {
    if (this.spaceDown || this.gesture?.kind === "pan") {
      this.host.dataset.cursor = this.gesture?.kind === "pan" ? "grabbing" : "grab";
      return;
    }
    const map = {
      select: "default",
      hand: "grab",
      pen: "crosshair",
      highlighter: "crosshair",
      rect: "crosshair",
      ellipse: "crosshair",
      line: "crosshair",
      arrow: "crosshair",
      text: "text",
      sticky: "cell",
      eraser: "not-allowed",
    };
    this.host.dataset.cursor = map[this.tool] || "default";
  }

  applyTransform() {
    this.world.setAttribute("transform", `translate(${r1(this.panX)}, ${r1(this.panY)}) scale(${this.zoom})`);
  }

  updatePattern() {
    const bg = this.doc.background;
    const surface = this.surfaceBg();
    const patId = `${this.uidPrefix}-bg-pat`;

    while (this.defs.firstChild) {
      this.defs.removeChild(this.defs.firstChild);
    }

    if (bg === "dots" || bg === "grid") {
      const step = 24 * this.zoom;
      if (step >= 6) {
        const ox = ((this.panX % step) + step) % step;
        const oy = ((this.panY % step) + step) % step;
        const pat = svgEl("pattern", {
          id: patId,
          width: step,
          height: step,
          patternUnits: "userSpaceOnUse",
          x: ox,
          y: oy,
        });
        pat.appendChild(svgEl("rect", { width: step, height: step, fill: surface }));
        if (bg === "dots") {
          pat.appendChild(
            svgEl("circle", {
              cx: step / 2,
              cy: step / 2,
              r: Math.max(0.8, Math.min(2.2, 1.3 * this.zoom)),
              fill: this.theme === "dark" ? "rgba(255,255,255,0.16)" : "rgba(31,35,40,0.16)",
            })
          );
        } else {
          pat.appendChild(
            svgEl("path", {
              d: `M ${step} 0 L 0 0 0 ${step}`,
              fill: "none",
              stroke: this.theme === "dark" ? "rgba(255,255,255,0.08)" : "rgba(31,35,40,0.09)",
              "stroke-width": 1,
            })
          );
        }
        this.defs.appendChild(pat);
        this.bgRect.setAttribute("fill", `url(#${patId})`);
      } else {
        this.bgRect.setAttribute("fill", surface);
      }
    } else {
      this.bgRect.setAttribute("fill", surface);
    }

    // Arrow markers for all colors in use (plus active color).
    this.arrowMarkerMap = new Map();
    const colors = new Set();
    for (const it of this.doc.items) {
      if (it.type === "arrow") colors.add(this.displayColor(it.color));
    }
    colors.add(this.displayColor(this.color));
    let idx = 0;
    for (const col of colors) {
      const id = `${this.uidPrefix}-arr-${idx++}`;
      const marker = svgEl("marker", {
        id,
        viewBox: "0 0 10 10",
        refX: 8.5,
        refY: 5,
        markerWidth: 6.5,
        markerHeight: 6.5,
        orient: "auto-start-reverse",
      });
      marker.appendChild(svgEl("path", { d: "M 0 1 L 10 5 L 0 9 z", fill: col }));
      this.defs.appendChild(marker);
      this.arrowMarkerMap.set(col, id);
    }

    // Soft drop shadow for sticky notes.
    const filter = svgEl("filter", {
      id: `${this.uidPrefix}-shadow`,
      x: "-10%",
      y: "-10%",
      width: "125%",
      height: "130%",
    });
    filter.appendChild(
      svgEl("feDropShadow", {
        dx: 0,
        dy: 2,
        stdDeviation: 3,
        "flood-color": "#000000",
        "flood-opacity": this.theme === "dark" ? 0.35 : 0.14,
      })
    );
    this.defs.appendChild(filter);
  }

  renderItemNode(it, markerMap, shadowId) {
    const col = this.displayColor(it.color);
    const fill = it.fill && it.fill !== "transparent" ? it.fill : "none";
    const sw = Math.max(1, Number(it.strokeWidth) || 2);
    const g = svgEl("g", { "data-id": it.id });

    if (typeof it.opacity === "number" && it.opacity < 1) {
      g.setAttribute("opacity", String(it.opacity));
    }

    switch (it.type) {
      case "stroke": {
        const pts = Array.isArray(it.points) ? it.points : [];
        if (pts.length === 1) {
          g.appendChild(
            svgEl("circle", {
              cx: r1(it.x + pts[0][0]),
              cy: r1(it.y + pts[0][1]),
              r: r1(sw / 2),
              fill: col,
            })
          );
        } else if (pts.length > 1) {
          let d = `M ${r1(it.x + pts[0][0])} ${r1(it.y + pts[0][1])}`;
          for (let i = 1; i < pts.length; i++) {
            d += ` L ${r1(it.x + pts[i][0])} ${r1(it.y + pts[i][1])}`;
          }
          g.appendChild(
            svgEl("path", {
              d,
              fill: "none",
              stroke: col,
              "stroke-width": sw,
              "stroke-linecap": "round",
              "stroke-linejoin": "round",
            })
          );
        }
        break;
      }
      case "rect": {
        const x = it.w < 0 ? it.x + it.w : it.x;
        const y = it.h < 0 ? it.y + it.h : it.y;
        g.appendChild(
          svgEl("rect", {
            x: r1(x),
            y: r1(y),
            width: r1(Math.abs(it.w)),
            height: r1(Math.abs(it.h)),
            rx: 6,
            ry: 6,
            fill,
            stroke: col,
            "stroke-width": sw,
          })
        );
        break;
      }
      case "ellipse": {
        const cx = it.x + it.w / 2;
        const cy = it.y + it.h / 2;
        g.appendChild(
          svgEl("ellipse", {
            cx: r1(cx),
            cy: r1(cy),
            rx: r1(Math.abs(it.w) / 2),
            ry: r1(Math.abs(it.h) / 2),
            fill,
            stroke: col,
            "stroke-width": sw,
          })
        );
        break;
      }
      case "line": {
        g.appendChild(
          svgEl("line", {
            x1: r1(it.x),
            y1: r1(it.y),
            x2: r1(it.x + it.w),
            y2: r1(it.y + it.h),
            stroke: col,
            "stroke-width": sw,
            "stroke-linecap": "round",
          })
        );
        break;
      }
      case "arrow": {
        const markerId = markerMap.get(col);
        const line = svgEl("line", {
          x1: r1(it.x),
          y1: r1(it.y),
          x2: r1(it.x + it.w),
          y2: r1(it.y + it.h),
          stroke: col,
          "stroke-width": sw,
          "stroke-linecap": "round",
        });
        if (markerId) {
          line.setAttribute("marker-end", `url(#${markerId})`);
        }
        g.appendChild(line);
        break;
      }
      case "text": {
        const fontSize = Math.max(14, sw * 3 + 10);
        const lines = String(it.text || "").split("\n");
        const t = svgEl("text", {
          x: r1(it.x),
          y: r1(it.y + fontSize),
          fill: col,
          "font-family": "system-ui, -apple-system, 'Segoe UI', sans-serif",
          "font-size": fontSize,
          "font-weight": 500,
        });
        lines.forEach((ln, idx) => {
          const tspan = svgEl("tspan", {
            x: r1(it.x),
            dy: idx === 0 ? 0 : Math.round(fontSize * 1.32),
          });
          // Strictly textContent — never innerHTML.
          tspan.textContent = ln || " ";
          t.appendChild(tspan);
        });
        g.appendChild(t);
        break;
      }
      case "sticky": {
        const w = Math.max(120, Math.abs(it.w || 180));
        const h = Math.max(80, Math.abs(it.h || 140));
        const bg = it.fill && it.fill !== "transparent" ? it.fill : DEFAULT_STICKY_FILL;
        const rect = svgEl("rect", {
          x: r1(it.x),
          y: r1(it.y),
          width: r1(w),
          height: r1(h),
          rx: 8,
          ry: 8,
          fill: bg,
          stroke: "rgba(0,0,0,0.12)",
          "stroke-width": 1,
        });
        if (shadowId) rect.setAttribute("filter", `url(#${shadowId})`);
        g.appendChild(rect);

        const fontSize = 14;
        const lines = wrapText(it.text || "", w - 24, fontSize);
        const maxLines = Math.max(1, Math.floor((h - 24) / (fontSize * 1.35)));
        const t = svgEl("text", {
          x: r1(it.x + 12),
          y: r1(it.y + 14 + fontSize * 0.85),
          fill: "#1f2328",
          "font-family": "system-ui, -apple-system, 'Segoe UI', sans-serif",
          "font-size": fontSize,
        });
        lines.slice(0, maxLines).forEach((ln, idx) => {
          const tspan = svgEl("tspan", {
            x: r1(it.x + 12),
            dy: idx === 0 ? 0 : Math.round(fontSize * 1.35),
          });
          tspan.textContent = ln || " ";
          t.appendChild(tspan);
        });
        g.appendChild(t);
        break;
      }
      default:
        break;
    }
    return g;
  }

  renderAll() {
    this.host.dataset.theme = this.theme;
    this.updatePattern();
    this.applyTransform();
    this.renderItems();
    this.renderOverlay();
    this.updateCursor();
  }

  renderItems() {
    while (this.itemsLayer.firstChild) {
      this.itemsLayer.removeChild(this.itemsLayer.firstChild);
    }
    const shadowId = `${this.uidPrefix}-shadow`;
    for (const it of this.doc.items) {
      if (this.editorState && this.editorState.itemId === it.id && this.editorState.hideOriginal) {
        continue;
      }
      this.itemsLayer.appendChild(this.renderItemNode(it, this.arrowMarkerMap, shadowId));
    }
  }

  renderOverlay() {
    while (this.overlayLayer.firstChild) {
      this.overlayLayer.removeChild(this.overlayLayer.firstChild);
    }
    if (!this.selectedId) return;
    const it = this.doc.items.find((x) => x.id === this.selectedId);
    if (!it) return;
    const b = itemBounds(it);
    const pad = 5 / this.zoom;
    const sw = 1.5 / this.zoom;
    this.overlayLayer.appendChild(
      svgEl("rect", {
        x: r1(b.x - pad),
        y: r1(b.y - pad),
        width: r1(Math.max(4, b.w + pad * 2)),
        height: r1(Math.max(4, b.h + pad * 2)),
        fill: "none",
        stroke: "#2563eb",
        "stroke-width": sw,
        "stroke-dasharray": `${4 / this.zoom} ${3 / this.zoom}`,
        rx: 3 / this.zoom,
      })
    );
    const hs = 6 / this.zoom;
    const corners = [
      [b.x - pad, b.y - pad],
      [b.x + b.w + pad, b.y - pad],
      [b.x - pad, b.y + b.h + pad],
      [b.x + b.w + pad, b.y + b.h + pad],
    ];
    for (const [cx, cy] of corners) {
      this.overlayLayer.appendChild(
        svgEl("rect", {
          x: r1(cx - hs / 2),
          y: r1(cy - hs / 2),
          width: r1(hs),
          height: r1(hs),
          fill: "#ffffff",
          stroke: "#2563eb",
          "stroke-width": sw,
          rx: 1 / this.zoom,
        })
      );
    }
  }

  hitTest(wx, wy) {
    const tol = 8 / this.zoom;
    for (let i = this.doc.items.length - 1; i >= 0; i--) {
      const it = this.doc.items[i];
      if (it.type === "line" || it.type === "arrow") {
        const hitDist = Math.max(tol, (it.strokeWidth || 2) / 2 + 4 / this.zoom);
        if (distPointToSegment(wx, wy, it.x, it.y, it.x + it.w, it.y + it.h) <= hitDist) {
          return it;
        }
        continue;
      }
      if (it.type === "stroke" && Array.isArray(it.points)) {
        const hitDist = Math.max(tol, (it.strokeWidth || 2) * 0.6 + 4 / this.zoom);
        const pts = it.points;
        if (pts.length === 1) {
          if (Math.hypot(wx - (it.x + pts[0][0]), wy - (it.y + pts[0][1])) <= hitDist) return it;
        } else {
          for (let j = 1; j < pts.length; j++) {
            const x1 = it.x + pts[j - 1][0];
            const y1 = it.y + pts[j - 1][1];
            const x2 = it.x + pts[j][0];
            const y2 = it.y + pts[j][1];
            if (distPointToSegment(wx, wy, x1, y1, x2, y2) <= hitDist) return it;
          }
        }
        continue;
      }
      const b = itemBounds(it);
      if (wx >= b.x - tol && wx <= b.x + b.w + tol && wy >= b.y - tol && wy <= b.y + b.h + tol) {
        return it;
      }
    }
    return null;
  }

  eraseAt(wx, wy) {
    const hit = this.hitTest(wx, wy);
    if (!hit) return false;
    if (!this.gesture.erasedAny) {
      this.pushHistory();
      this.gesture.erasedAny = true;
    }
    const idx = this.doc.items.findIndex((x) => x.id === hit.id);
    if (idx >= 0) {
      this.doc.items.splice(idx, 1);
      if (this.selectedId === hit.id) this.selectedId = null;
      this.renderItems();
      this.renderOverlay();
      return true;
    }
    return false;
  }

  openInlineEditor(item, isNew) {
    if (this.readOnly) return;
    if (this.editorState) this.commitInlineEdit();
    const isSticky = item.type === "sticky";
    const fontSize = isSticky ? 14 : Math.max(14, (item.strokeWidth || 2) * 3 + 10);
    const pos = this.worldToScreen(item.x + (isSticky ? 8 : 0), item.y + (isSticky ? 8 : 0));

    this.editorState = {
      itemId: item.id,
      isNew,
      item,
      hideOriginal: !isNew,
      committing: false,
    };

    const ed = this.inlineEditor;
    ed.value = item.text || "";
    ed.hidden = false;
    ed.style.left = `${r1(pos.x)}px`;
    ed.style.top = `${r1(pos.y)}px`;
    ed.style.fontSize = `${Math.max(11, Math.round(fontSize * this.zoom))}px`;
    if (isSticky) {
      ed.style.width = `${Math.max(100, Math.round(((item.w || 180) - 16) * this.zoom))}px`;
      ed.style.height = `${Math.max(60, Math.round(((item.h || 140) - 16) * this.zoom))}px`;
      ed.style.background = item.fill || DEFAULT_STICKY_FILL;
      ed.style.color = "#1f2328";
      ed.style.borderRadius = "6px";
      ed.style.padding = "6px";
      ed.placeholder = "Type a note...";
    } else {
      ed.style.width = `${Math.max(140, Math.round(220 * this.zoom))}px`;
      ed.style.height = `${Math.max(32, Math.round(fontSize * 2.2 * this.zoom))}px`;
      ed.style.background = this.theme === "dark" ? "rgba(24,25,28,0.92)" : "rgba(255,255,255,0.92)";
      ed.style.color = this.displayColor(item.color);
      ed.style.borderRadius = "4px";
      ed.style.padding = "2px 6px";
      ed.placeholder = "Type text...";
    }

    this.renderItems();
    this.renderOverlay();
    requestAnimationFrame(() => {
      ed.focus();
      ed.select();
    });
  }

  commitInlineEdit() {
    const st = this.editorState;
    if (!st || st.committing) return;
    st.committing = true;
    const text = this.inlineEditor.value.trimEnd();
    this.inlineEditor.hidden = true;
    this.editorState = null;

    if (st.isNew) {
      if (text.trim()) {
        this.pushHistory();
        const item = cloneItem({ ...st.item, text });
        this.doc.items.push(item);
        this.selectedId = item.id;
        this.renderAll();
        this.emitChange();
      } else {
        this.renderAll();
      }
    } else {
      const target = this.doc.items.find((x) => x.id === st.itemId);
      if (target) {
        if (!text.trim()) {
          this.pushHistory();
          this.doc.items = this.doc.items.filter((x) => x.id !== st.itemId);
          if (this.selectedId === st.itemId) this.selectedId = null;
          this.renderAll();
          this.emitChange();
        } else if (target.text !== text) {
          this.pushHistory();
          target.text = text;
          this.renderAll();
          this.emitChange();
        } else {
          this.renderAll();
        }
      } else {
        this.renderAll();
      }
    }
    this.host.focus();
  }

  cancelInlineEdit() {
    if (!this.editorState) return;
    this.editorState.committing = true;
    this.editorState = null;
    this.inlineEditor.hidden = true;
    this.renderAll();
    this.host.focus();
  }

  handleEditorKeyDown(e) {
    e.stopPropagation();
    if (e.key === "Escape") {
      e.preventDefault();
      this.cancelInlineEdit();
    } else if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      this.commitInlineEdit();
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
      e.preventDefault();
      this.commitInlineEdit();
      this.cb.onSave?.();
    }
  }

  handlePointerDown(e) {
    if (this.editorState) {
      this.commitInlineEdit();
      return;
    }
    this.host.focus();
    const isMiddle = e.button === 1;
    const isPanTool = this.tool === "hand" || this.spaceDown || isMiddle;

    if (isPanTool) {
      e.preventDefault();
      this.gesture = {
        kind: "pan",
        pointerId: e.pointerId,
        startX: e.clientX,
        startY: e.clientY,
        origPanX: this.panX,
        origPanY: this.panY,
      };
      this.svg.setPointerCapture?.(e.pointerId);
      this.updateCursor();
      return;
    }
    if (e.button !== 0 || this.readOnly) return;

    const pt = this.screenToWorld(e.clientX, e.clientY);

    if (this.tool === "select") {
      const hit = this.hitTest(pt.x, pt.y);
      if (hit) {
        this.selectedId = hit.id;
        this.gesture = {
          kind: "move",
          pointerId: e.pointerId,
          itemId: hit.id,
          startX: pt.x,
          startY: pt.y,
          origX: hit.x,
          origY: hit.y,
          moved: false,
        };
        this.svg.setPointerCapture?.(e.pointerId);
      } else {
        this.selectedId = null;
      }
      this.renderOverlay();
      this.emitState();
      return;
    }

    if (this.tool === "eraser") {
      this.gesture = {
        kind: "erase",
        pointerId: e.pointerId,
        erasedAny: false,
      };
      this.svg.setPointerCapture?.(e.pointerId);
      this.eraseAt(pt.x, pt.y);
      return;
    }

    if (this.tool === "text") {
      const item = {
        id: uid(),
        type: "text",
        x: r1(pt.x),
        y: r1(pt.y),
        w: 0,
        h: 0,
        color: this.color,
        fill: "transparent",
        strokeWidth: this.strokeWidth,
        text: "",
      };
      this.openInlineEditor(item, true);
      return;
    }

    if (this.tool === "sticky") {
      const item = {
        id: uid(),
        type: "sticky",
        x: r1(pt.x - 90),
        y: r1(pt.y - 70),
        w: 180,
        h: 140,
        color: "#1f2328",
        fill: stickyFillFor(this.color),
        strokeWidth: 1,
        text: "",
      };
      this.openInlineEditor(item, true);
      return;
    }

    if (this.tool === "pen" || this.tool === "highlighter") {
      const isHl = this.tool === "highlighter";
      const item = {
        id: uid(),
        type: "stroke",
        x: r1(pt.x),
        y: r1(pt.y),
        w: 0,
        h: 0,
        color: this.color,
        fill: "transparent",
        strokeWidth: isHl ? Math.max(14, this.strokeWidth * 4) : this.strokeWidth,
        points: [[0, 0]],
        ...(isHl ? { opacity: 0.35 } : {}),
      };
      this.pushHistory();
      this.doc.items.push(item);
      this.selectedId = null;
      this.gesture = {
        kind: "stroke",
        pointerId: e.pointerId,
        item,
        originX: pt.x,
        originY: pt.y,
      };
      this.svg.setPointerCapture?.(e.pointerId);
      this.renderAll();
      return;
    }

    if (["rect", "ellipse", "line", "arrow"].includes(this.tool)) {
      const item = {
        id: uid(),
        type: this.tool,
        x: r1(pt.x),
        y: r1(pt.y),
        w: 0,
        h: 0,
        color: this.color,
        fill: this.tool === "rect" || this.tool === "ellipse" ? this.fill : "transparent",
        strokeWidth: this.strokeWidth,
      };
      this.pushHistory();
      this.doc.items.push(item);
      this.selectedId = null;
      this.gesture = {
        kind: "shape",
        pointerId: e.pointerId,
        item,
        startX: pt.x,
        startY: pt.y,
      };
      this.svg.setPointerCapture?.(e.pointerId);
      this.renderAll();
    }
  }

  handlePointerMove(e) {
    const g = this.gesture;
    if (!g || g.pointerId !== e.pointerId) return;

    if (g.kind === "pan") {
      this.panX = g.origPanX + (e.clientX - g.startX);
      this.panY = g.origPanY + (e.clientY - g.startY);
      this.applyTransform();
      this.updatePattern();
      return;
    }

    const pt = this.screenToWorld(e.clientX, e.clientY);

    if (g.kind === "move") {
      const dx = pt.x - g.startX;
      const dy = pt.y - g.startY;
      if (!g.moved && Math.hypot(dx, dy) > 1.5 / this.zoom) {
        this.pushHistory();
        g.moved = true;
      }
      if (g.moved) {
        const it = this.doc.items.find((x) => x.id === g.itemId);
        if (it) {
          it.x = r1(g.origX + dx);
          it.y = r1(g.origY + dy);
          this.renderItems();
          this.renderOverlay();
        }
      }
      return;
    }

    if (g.kind === "erase") {
      this.eraseAt(pt.x, pt.y);
      return;
    }

    if (g.kind === "stroke") {
      const dx = r1(pt.x - g.originX);
      const dy = r1(pt.y - g.originY);
      const last = g.item.points[g.item.points.length - 1];
      if (!last || Math.hypot(dx - last[0], dy - last[1]) >= 1.5) {
        g.item.points.push([dx, dy]);
        this.renderItems();
      }
      return;
    }

    if (g.kind === "shape") {
      let dw = pt.x - g.startX;
      let dh = pt.y - g.startY;
      if (e.shiftKey && (g.item.type === "rect" || g.item.type === "ellipse")) {
        const s = Math.max(Math.abs(dw), Math.abs(dh));
        dw = dw < 0 ? -s : s;
        dh = dh < 0 ? -s : s;
      }
      g.item.w = r1(dw);
      g.item.h = r1(dh);
      this.renderItems();
    }
  }

  handlePointerUp(e) {
    const g = this.gesture;
    if (!g || g.pointerId !== e.pointerId) return;
    this.gesture = null;
    this.svg.releasePointerCapture?.(e.pointerId);
    this.updateCursor();

    if (g.kind === "move" && g.moved) {
      this.emitChange();
    } else if (g.kind === "erase" && g.erasedAny) {
      this.emitChange();
    } else if (g.kind === "stroke") {
      const b = itemBounds(g.item);
      g.item.w = r1(b.w);
      g.item.h = r1(b.h);
      this.renderAll();
      this.emitChange();
    } else if (g.kind === "shape") {
      if (Math.hypot(g.item.w, g.item.h) < 3) {
        // Tiny accidental click — drop shape and undo history entry.
        this.doc.items.pop();
        this.undoStack.pop();
        this.renderAll();
        this.emitState();
      } else {
        this.selectedId = g.item.id;
        this.renderAll();
        this.emitChange();
      }
    }
  }

  handleDblClick(e) {
    if (this.readOnly) return;
    const pt = this.screenToWorld(e.clientX, e.clientY);
    const hit = this.hitTest(pt.x, pt.y);
    if (hit && (hit.type === "text" || hit.type === "sticky")) {
      this.openInlineEditor(hit, false);
    }
  }

  handleWheel(e) {
    e.preventDefault();
    if (e.ctrlKey || e.metaKey) {
      const px = e.deltaMode ? e.deltaY * 40 : e.deltaY;
      const factor = Math.exp(Math.max(-0.25, Math.min(0.25, -px * 0.0025)));
      this.zoomAt(factor, e.clientX, e.clientY);
    } else {
      const dx = e.shiftKey ? e.deltaY : e.deltaX;
      const dy = e.shiftKey ? 0 : e.deltaY;
      this.panX -= dx;
      this.panY -= dy;
      this.applyTransform();
      this.updatePattern();
    }
  }

  handleKeyDown(e) {
    if (this.editorState) return;
    const key = e.key.toLowerCase();
    const mod = e.ctrlKey || e.metaKey;

    if (mod && key === "s") {
      e.preventDefault();
      e.stopPropagation();
      this.cb.onSave?.();
      return;
    }
    if (mod && key === "z" && !e.shiftKey) {
      e.preventDefault();
      e.stopPropagation();
      this.undo();
      return;
    }
    if (mod && ((key === "z" && e.shiftKey) || key === "y")) {
      e.preventDefault();
      e.stopPropagation();
      this.redo();
      return;
    }
    if (mod && (key === "=" || key === "+")) {
      e.preventDefault();
      this.zoomIn();
      return;
    }
    if (mod && key === "-") {
      e.preventDefault();
      this.zoomOut();
      return;
    }
    if (mod && key === "0") {
      e.preventDefault();
      this.resetZoom();
      return;
    }

    if (e.key === " " && !mod && !e.altKey) {
      e.preventDefault();
      if (!this.spaceDown) {
        this.spaceDown = true;
        this.updateCursor();
      }
      return;
    }

    if ((e.key === "Delete" || e.key === "Backspace") && this.selectedId && !mod) {
      e.preventDefault();
      this.deleteSelected();
      return;
    }

    if (e.key === "Escape") {
      if (this.selectedId) {
        this.selectedId = null;
        this.renderOverlay();
        this.emitState();
      } else if (this.tool !== "select") {
        this.setTool("select");
      }
      return;
    }

    if (!mod && !e.altKey) {
      const toolKeys = {
        v: "select",
        h: "hand",
        p: "pen",
        m: "highlighter",
        r: "rect",
        o: "ellipse",
        l: "line",
        a: "arrow",
        t: "text",
        n: "sticky",
        e: "eraser",
      };
      if (toolKeys[key]) {
        e.preventDefault();
        this.setTool(toolKeys[key]);
      }
    }
  }

  handleKeyUp(e) {
    if (e.key === " " && this.spaceDown) {
      this.spaceDown = false;
      this.updateCursor();
    }
  }

  buildStandaloneSvg() {
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (const it of this.doc.items) {
      const b = itemBounds(it);
      if (b.x < minX) minX = b.x;
      if (b.y < minY) minY = b.y;
      if (b.x + b.w > maxX) maxX = b.x + b.w;
      if (b.y + b.h > maxY) maxY = b.y + b.h;
    }
    const pad = 32;
    if (!Number.isFinite(minX)) {
      minX = 0;
      minY = 0;
      maxX = 800;
      maxY = 600;
    } else {
      minX -= pad;
      minY -= pad;
      maxX += pad;
      maxY += pad;
    }
    const w = Math.max(100, Math.ceil(maxX - minX));
    const h = Math.max(100, Math.ceil(maxY - minY));

    const out = svgEl("svg", {
      xmlns: SVG_NS,
      viewBox: `${r1(minX)} ${r1(minY)} ${w} ${h}`,
      width: w,
      height: h,
    });
    const defs = svgEl("defs");
    const markerMap = new Map();
    const colors = new Set();
    for (const it of this.doc.items) {
      if (it.type === "arrow") colors.add(this.displayColor(it.color));
    }
    let idx = 0;
    for (const col of colors) {
      const id = `nd-exp-arr-${idx++}`;
      const marker = svgEl("marker", {
        id,
        viewBox: "0 0 10 10",
        refX: 8.5,
        refY: 5,
        markerWidth: 6.5,
        markerHeight: 6.5,
        orient: "auto-start-reverse",
      });
      marker.appendChild(svgEl("path", { d: "M 0 1 L 10 5 L 0 9 z", fill: col }));
      defs.appendChild(marker);
      markerMap.set(col, id);
    }
    out.appendChild(defs);
    out.appendChild(
      svgEl("rect", {
        x: r1(minX),
        y: r1(minY),
        width: w,
        height: h,
        fill: this.surfaceBg(),
      })
    );
    for (const it of this.doc.items) {
      out.appendChild(this.renderItemNode(it, markerMap, null));
    }
    return {
      svg: new XMLSerializer().serializeToString(out),
      width: w,
      height: h,
    };
  }

  triggerDownload(blob, filename) {
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  exportSvg() {
    const { svg } = this.buildStandaloneSvg();
    const blob = new Blob([svg], { type: "image/svg+xml;charset=utf-8" });
    this.triggerDownload(blob, `${this.filename}.svg`);
    return svg;
  }

  async copySvg() {
    const { svg } = this.buildStandaloneSvg();
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      await navigator.clipboard.writeText(svg);
      return true;
    }
    return false;
  }

  exportPng() {
    const { svg, width, height } = this.buildStandaloneSvg();
    const scale = Math.min(2, 4096 / Math.max(width, height));
    const cw = Math.max(1, Math.round(width * scale));
    const ch = Math.max(1, Math.round(height * scale));
    const blob = new Blob([svg], { type: "image/svg+xml;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const img = new Image();
    img.onload = () => {
      try {
        const canvas = document.createElement("canvas");
        canvas.width = cw;
        canvas.height = ch;
        const ctx = canvas.getContext("2d");
        ctx.fillStyle = this.surfaceBg();
        ctx.fillRect(0, 0, cw, ch);
        ctx.drawImage(img, 0, 0, cw, ch);
        canvas.toBlob((png) => {
          if (png) this.triggerDownload(png, `${this.filename}.png`);
        }, "image/png");
      } finally {
        URL.revokeObjectURL(url);
      }
    };
    img.onerror = () => URL.revokeObjectURL(url);
    img.src = url;
  }

  destroy() {
    this.resizeObserver?.disconnect();
    this.svg.removeEventListener("pointerdown", this._onPointerDown);
    this.svg.removeEventListener("pointermove", this._onPointerMove);
    this.svg.removeEventListener("pointerup", this._onPointerUp);
    this.svg.removeEventListener("pointercancel", this._onPointerUp);
    this.svg.removeEventListener("wheel", this._onWheel);
    this.svg.removeEventListener("dblclick", this._onDblClick);
    this.svg.removeEventListener("contextmenu", this._onContextMenu);
    this.host.removeEventListener("keydown", this._onKeyDown);
    this.host.removeEventListener("keyup", this._onKeyUp);
    this.inlineEditor.removeEventListener("keydown", this._onEditorKeyDown);
    this.inlineEditor.removeEventListener("blur", this._onEditorBlur);
    this.svg.remove();
    this.inlineEditor.remove();
  }
}
