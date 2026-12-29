/**
 * Notion-style Page Header controls for Page Mode (`editor: page`).
 *
 * Renders a full-width cover banner, prominent page icon, and subtle hover-revealed action row
 * (`Add icon`, `Add cover`, `Add comment`, `Page settings`) above the page title. All metadata
 * is stored in YAML front matter (`icon`, `cover`, `cover_pos`, `font`, `small_text`, `full_width`,
 * `locked`) via single undoable CodeMirror transactions.
 */

import { Annotation } from '@codemirror/state';
import { EditorView, ViewPlugin } from '@codemirror/view';
import { isolateHistory } from '@codemirror/commands';
import { fragmentFacet } from './fragment.js';
import { appOf } from './app.js';
import { EMOJI, findEmoji } from './emoji.js';
import { store, stored } from './pickers.js';
import { commentField, commentPage } from './comments.js';

/** Marks front-matter transactions originated by the page header UI. */
export const pageHeaderAnnotation = Annotation.define();

/** Curated offline cover presets — matched 1:1 with `crates/notedeck-types/src/page.rs`. */
export const COVER_PRESETS = [
  { id: 'gradient:ocean', group: 'gradient', label: 'Ocean', css: 'linear-gradient(135deg, #0ea5e9 0%, #2563eb 50%, #1e3a8a 100%)' },
  { id: 'gradient:sunset', group: 'gradient', label: 'Sunset', css: 'linear-gradient(135deg, #f97316 0%, #ec4899 55%, #7e22ce 100%)' },
  { id: 'gradient:aurora', group: 'gradient', label: 'Aurora', css: 'linear-gradient(135deg, #10b981 0%, #06b6d4 50%, #6366f1 100%)' },
  { id: 'gradient:forest', group: 'gradient', label: 'Forest', css: 'linear-gradient(135deg, #064e3b 0%, #047857 55%, #34d399 100%)' },
  { id: 'gradient:rose', group: 'gradient', label: 'Rose', css: 'linear-gradient(135deg, #fda4af 0%, #fb7185 50%, #be123c 100%)' },
  { id: 'gradient:slate', group: 'gradient', label: 'Slate', css: 'linear-gradient(135deg, #475569 0%, #334155 55%, #0f172a 100%)' },
  { id: 'color:sand', group: 'color', label: 'Sand', css: '#e8dcc8' },
  { id: 'color:sky', group: 'color', label: 'Sky', css: '#bae6fd' },
  { id: 'color:lavender', group: 'color', label: 'Lavender', css: '#ddd6fe' },
  { id: 'color:sage', group: 'color', label: 'Sage', css: '#bbf7d0' },
  { id: 'color:charcoal', group: 'color', label: 'Charcoal', css: '#334155' },
  { id: 'color:terracotta', group: 'color', label: 'Terracotta', css: '#c26a4a' },
];

const PRESET_MAP = new Map(COVER_PRESETS.map((p) => [p.id, p]));
const ALLOWED_IMAGE_EXTS = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'avif', 'bmp']);
const RECENT_EMOJI_KEY = 'nd.emoji.recent';
const DEFAULT_COVER_POS = 50;

const ICONS = {
  smile: '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="8" cy="8" r="6"/><path d="M5.6 9.5a3 3 0 0 0 4.8 0"/><circle cx="6" cy="6.6" r=".6" fill="currentColor" stroke="none"/><circle cx="10" cy="6.6" r=".6" fill="currentColor" stroke="none"/></svg>',
  image: '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="3" width="12" height="10" rx="1.5"/><circle cx="5.7" cy="6.3" r="1"/><path d="m14 10.5-2.6-2.6a1 1 0 0 0-1.4 0L5.5 13"/></svg>',
  comment: '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 3.5h11v7.5H7l-3 2.5V11H2.5z"/></svg>',
  upload: '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 10V3M5 6l3-3 3 3"/><path d="M2.5 11v1.5a1 1 0 0 0 1 1h9a1 1 0 0 0 1-1V11"/></svg>',
  more: '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><circle cx="3.2" cy="8" r=".9" fill="currentColor" stroke="none"/><circle cx="8" cy="8" r=".9" fill="currentColor" stroke="none"/><circle cx="12.8" cy="8" r=".9" fill="currentColor" stroke="none"/></svg>',
  lock: '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3.5" y="7" width="9" height="6.5" rx="1.5"/><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2"/></svg>',
  unlock: '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3.5" y="7" width="9" height="6.5" rx="1.5"/><path d="M5.5 7V5a2.5 2.5 0 0 1 4.6-1.4"/></svg>',
};

/** CSS classes applied to the editor container/view for per-page settings. */
export const PAGE_SETTINGS_CLASSES = [
  'nd-font-serif',
  'nd-font-mono',
  'nd-small-text',
  'nd-full-width',
  'nd-locked',
];

const FONT_OPTIONS = [
  { id: 'sans', label: 'Sans', sample: 'Ag' },
  { id: 'serif', label: 'Serif', sample: 'Ag' },
  { id: 'mono', label: 'Mono', sample: 'Ag' },
];

// ---------------------------------------------------------------------------
// Front-matter parsing, validation & atomic single-transaction updates
// ---------------------------------------------------------------------------

/** Locate YAML front matter block: `{ last, to, bodyFrom, open, eol }` or null. */
function findFrontMatter(state) {
  const { doc } = state;
  if (state.facet(fragmentFacet) || doc.lines < 2) return null;
  const first = doc.line(1).text;
  if (!/^\uFEFF?---\s*$/.test(first)) return null;
  for (let n = 2; n <= Math.min(doc.lines, 200); n++) {
    const line = doc.line(n);
    if (!/^(---|\.\.\.)\s*$/.test(line.text)) continue;
    const open = n === doc.lines;
    const eol = doc.sliceString(doc.line(1).to, Math.min(doc.length, doc.line(1).to + 2)).startsWith('\r\n') ? '\r\n' : '\n';
    return { last: n, to: line.to, bodyFrom: open ? line.to : line.to + 1, open, eol };
  }
  return null;
}

/** Decode a single YAML scalar value (unquoted, single-quoted, or double-quoted). */
function parseYamlScalar(raw) {
  let s = raw.trim();
  if (!s) return '';
  if (s[0] === '"') {
    let out = '';
    for (let i = 1; i < s.length; i++) {
      const ch = s[i];
      if (ch === '\\' && i + 1 < s.length) {
        const next = s[++i];
        out += next === 'n' ? '\n' : next === 'r' ? '\r' : next === 't' ? '\t' : next;
      } else if (ch === '"') {
        return out;
      } else {
        out += ch;
      }
    }
    return out;
  }
  if (s[0] === "'") {
    let out = '';
    for (let i = 1; i < s.length; i++) {
      if (s[i] === "'" && s[i + 1] === "'") {
        out += "'";
        i++;
      } else if (s[i] === "'") {
        return out;
      } else {
        out += s[i];
      }
    }
    return out;
  }
  const commentAt = s.indexOf(' #');
  if (commentAt >= 0) s = s.slice(0, commentAt).trim();
  return s;
}

/** Format a scalar value safely for a single YAML front-matter line. */
function formatYamlScalar(value) {
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  if (typeof value === 'number') return String(Math.round(value));
  const str = String(value);
  const needsQuote =
    !str
    || /^\s|\s$/.test(str)
    || /^['"[{>|!&*?,\-#@`%]/.test(str)
    || /: | #|[\r\n\t]/.test(str)
    || /^(true|false|null|~)$/i.test(str);
  if (!needsQuote) return str;
  return `"${str.replace(/\\/g, '\\\\').replace(/"/g, '\\"').replace(/\r/g, '\\r').replace(/\n/g, '\\n').replace(/\t/g, '\\t')}"`;
}

/** Clamp a vertical crop percentage into an integer in [0, 100]. */
export function clampCoverPos(value) {
  const num = Number(value);
  if (!Number.isFinite(num)) return DEFAULT_COVER_POS;
  return Math.max(0, Math.min(100, Math.round(num)));
}

/**
 * Validate a cover image path: relative library paths only.
 * Blocks `..` traversal, leading `/` or `\`, backslashes, URL schemes, control chars,
 * query/fragment suffixes, percent-encoded separators/traversal, and non-image extensions.
 * Allows `%20` and normal percent-encoded filenames from `mdlinks::encode_path`.
 */
export function isSafeCoverImagePath(raw) {
  if (typeof raw !== 'string') return false;
  const s = raw.trim();
  if (!s || s.length > 1024) return false;
  // Control characters, backslashes, query/fragment markers.
  if (/[\x00-\x1f\x7f\\?#]/.test(s)) return false;
  // Leading slash or URL scheme (`http:`, `https:`, `javascript:`, `data:`, `file:`, `notefile:`, etc.).
  if (s.startsWith('/') || /^[a-z][a-z0-9+.-]*:/i.test(s)) return false;
  // Reject Windows drive letters or encoded separators/NUL/dots.
  if (/%2f|%5c|%00/i.test(s)) return false;
  let decoded = s;
  try {
    decoded = decodeURIComponent(s);
  } catch (_err) {
    return false;
  }
  if (/[\x00-\x1f\x7f\\?#]/.test(decoded)) return false;
  if (decoded.startsWith('/') || /^[a-z][a-z0-9+.-]*:/i.test(decoded)) return false;
  const rawSegs = s.split('/');
  const decSegs = decoded.split('/');
  if (rawSegs.some((seg) => !seg || seg === '.' || seg === '..')) return false;
  if (decSegs.some((seg) => !seg || seg === '.' || seg === '..')) return false;
  const last = decSegs[decSegs.length - 1];
  const dot = last.lastIndexOf('.');
  if (dot <= 0) return false;
  const ext = last.slice(dot + 1).toLowerCase();
  return ALLOWED_IMAGE_EXTS.has(ext);
}

/** Resolve a cover value into `{ kind: 'preset', id, css }`, `{ kind: 'image', path }`, or null. */
export function parseCoverValue(raw) {
  if (typeof raw !== 'string') return null;
  const value = raw.trim();
  if (!value) return null;
  const preset = PRESET_MAP.get(value);
  if (preset) return { kind: 'preset', id: preset.id, css: preset.css, label: preset.label };
  if (isSafeCoverImagePath(value)) return { kind: 'image', path: value };
  return null;
}

/** Resolve a validated relative cover image path against `baseUrl`, verifying same origin. */
export function resolveCoverImageUrl(path, baseUrl) {
  if (!baseUrl || !isSafeCoverImagePath(path)) return null;
  try {
    const base = new URL(baseUrl);
    const resolved = new URL(path, base);
    if (resolved.origin !== base.origin || resolved.protocol !== base.protocol) return null;
    return resolved.href;
  } catch (_err) {
    return null;
  }
}

/** Read `{ icon, cover, coverPos }` from the note's YAML front matter. */
export function readPageHeaderMeta(state) {
  const fm = findFrontMatter(state);
  const meta = { icon: '', cover: null, coverRaw: '', coverPos: DEFAULT_COVER_POS };
  if (!fm) return meta;
  const { doc } = state;
  for (let n = 2; n < fm.last; n++) {
    const text = doc.line(n).text;
    const match = /^(icon|cover|cover_pos)[ \t]*:(.*)$/.exec(text);
    if (!match) continue;
    const key = match[1];
    const val = parseYamlScalar(match[2]);
    if (key === 'icon') {
      meta.icon = val;
    } else if (key === 'cover') {
      meta.coverRaw = val;
      meta.cover = parseCoverValue(val);
    } else if (key === 'cover_pos') {
      meta.coverPos = clampCoverPos(val);
    }
  }
  return meta;
}

/** Read validated per-page settings `{ font, smallText, fullWidth, locked }` from front matter. */
export function readPageSettings(state) {
  const fm = findFrontMatter(state);
  const settings = { font: 'sans', smallText: false, fullWidth: false, locked: false };
  if (!fm) return settings;
  const { doc } = state;
  for (let n = 2; n < fm.last; n++) {
    const text = doc.line(n).text;
    const match = /^(font|small_text|full_width|locked)[ \t]*:(.*)$/.exec(text);
    if (!match) continue;
    const key = match[1];
    const val = parseYamlScalar(match[2]).trim().toLowerCase();
    if (key === 'font') {
      settings.font = val === 'serif' || val === 'mono' ? val : 'sans';
    } else if (key === 'small_text') {
      settings.smallText = val === 'true';
    } else if (key === 'full_width') {
      settings.fullWidth = val === 'true';
    } else if (key === 'locked') {
      settings.locked = val === 'true';
    }
  }
  return settings;
}

export function samePageSettings(a, b) {
  return Boolean(a && b)
    && a.font === b.font
    && a.smallText === b.smallText
    && a.fullWidth === b.fullWidth
    && a.locked === b.locked;
}

/** Active CSS classes for the given validated page settings object. */
export function pageSettingsClasses(settings) {
  const out = [];
  if (!settings) return out;
  if (settings.font === 'serif') out.push('nd-font-serif');
  else if (settings.font === 'mono') out.push('nd-font-mono');
  if (settings.smallText) out.push('nd-small-text');
  if (settings.fullWidth) out.push('nd-full-width');
  if (settings.locked) out.push('nd-locked');
  return out;
}

/** Normalize a settings patch so default values (`sans`, `false`) omit their front-matter keys. */
export function pageSettingsPatch(patch) {
  const out = {};
  if (!patch || typeof patch !== 'object') return out;
  if ('font' in patch) {
    const f = String(patch.font || 'sans').trim().toLowerCase();
    out.font = f === 'serif' || f === 'mono' ? f : null;
  }
  if ('smallText' in patch || 'small_text' in patch) {
    const v = 'smallText' in patch ? patch.smallText : patch.small_text;
    out.small_text = v ? true : null;
  }
  if ('fullWidth' in patch || 'full_width' in patch) {
    const v = 'fullWidth' in patch ? patch.fullWidth : patch.full_width;
    out.full_width = v ? true : null;
  }
  if ('locked' in patch) {
    out.locked = patch.locked ? true : null;
  }
  return out;
}

/**
 * Build a single undoable CodeMirror transaction spec updating YAML front-matter keys.
 * Pass `null`, `undefined`, or `''` for a key to remove it. Preserves all other front-matter
 * keys (including `editor: page`, `tags`, `title`, `google_event`), line endings, and body text.
 */
export function updateFrontMatter(state, patch) {
  const entries = Object.entries(patch || {});
  if (!entries.length) return null;
  const fm = findFrontMatter(state);
  const { doc } = state;

  if (!fm) {
    const lines = [];
    for (const [key, val] of entries) {
      if (val === null || val === undefined || val === '') continue;
      lines.push(`${key}: ${formatYamlScalar(val)}`);
    }
    if (!lines.length) return null;
    const eol = doc.toString().includes('\r\n') ? '\r\n' : '\n';
    const insert = `---${eol}${lines.join(eol)}${eol}---${eol}`;
    return {
      changes: { from: 0, to: 0, insert },
      annotations: [isolateHistory.of('full'), pageHeaderAnnotation.of(true)],
    };
  }

  const patchMap = new Map(entries);
  const seen = new Set();
  const lines = [];
  for (let n = 1; n <= fm.last; n++) {
    let text = doc.line(n).text;
    if (n > 1 && n < fm.last) {
      const m = /^([A-Za-z0-9_-]+)[ \t]*:/.exec(text);
      if (m && patchMap.has(m[1])) {
        const key = m[1];
        const nextVal = patchMap.get(key);
        if (!seen.has(key)) {
          seen.add(key);
          if (nextVal !== null && nextVal !== undefined && nextVal !== '') {
            lines.push(`${key}: ${formatYamlScalar(nextVal)}`);
          }
        }
        continue;
      }
    }
    if (n === fm.last) {
      for (const [key, val] of entries) {
        if (seen.has(key) || val === null || val === undefined || val === '') continue;
        lines.push(`${key}: ${formatYamlScalar(val)}`);
      }
    }
    lines.push(text);
  }

  const nextFm = lines.join(fm.eol);
  const prevFm = doc.sliceString(0, fm.to);
  if (nextFm === prevFm) return null;
  return {
    changes: { from: 0, to: fm.to, insert: nextFm },
    annotations: [isolateHistory.of('full'), pageHeaderAnnotation.of(true)],
  };
}

function applyMetaPatch(view, patch) {
  if (view.state.readOnly) return false;
  const spec = updateFrontMatter(view.state, patch);
  if (!spec) return false;
  view.dispatch(spec);
  return true;
}

function applySettingsPatch(view, patch) {
  const normalized = pageSettingsPatch(patch);
  const current = readPageSettings(view.state);
  const onlyLock = Object.keys(normalized).every((k) => k === 'locked');
  // Allow toggling `locked` off even while `EditorState.readOnly` is active from front matter.
  if (view.state.readOnly && !(current.locked && onlyLock)) return false;
  const spec = updateFrontMatter(view.state, normalized);
  if (!spec) return false;
  view.dispatch(spec);
  return true;
}

// ---------------------------------------------------------------------------
// DOM helpers & popovers
// ---------------------------------------------------------------------------

function el(tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
}

function iconBtn(cls, label, svg, text, onClick) {
  const btn = el('button', cls);
  btn.type = 'button';
  btn.title = label;
  btn.setAttribute('aria-label', label);
  if (svg) {
    const ic = el('span', 'nd-ph-ic');
    ic.innerHTML = svg;
    btn.appendChild(ic);
  }
  if (text) btn.appendChild(el('span', '', text));
  btn.addEventListener('mousedown', (e) => {
    e.preventDefault();
    e.stopPropagation();
  });
  btn.addEventListener('click', (e) => {
    e.preventDefault();
    e.stopPropagation();
    onClick(btn);
  });
  return btn;
}

let activePopoverClose = null;

function openAnchoredPopover(anchorEl, contentEl, label, extraCls = '', onClose = null) {
  if (activePopoverClose) activePopoverClose();
  const box = el('div', `ctx-menu nd-ph-popover ${extraCls}`.trim());
  box.setAttribute('role', 'dialog');
  box.setAttribute('aria-label', label);
  box.appendChild(contentEl);
  document.body.appendChild(box);

  const rect = anchorEl.getBoundingClientRect();
  const size = box.getBoundingClientRect();
  let top = rect.bottom + 6;
  if (top + size.height > window.innerHeight - 8) {
    top = Math.max(8, rect.top - size.height - 6);
  }
  const left = Math.max(8, Math.min(window.innerWidth - size.width - 8, rect.left));
  box.style.left = `${Math.round(left)}px`;
  box.style.top = `${Math.round(top)}px`;

  const outside = (e) => {
    if (!box.contains(e.target) && !anchorEl.contains(e.target)) close();
  };
  const onKey = (e) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  };
  const onResize = () => close();

  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    document.removeEventListener('mousedown', outside, true);
    document.removeEventListener('keydown', onKey, true);
    window.removeEventListener('resize', onResize);
    box.remove();
    if (activePopoverClose === close) activePopoverClose = null;
    onClose?.();
  };

  activePopoverClose = close;
  document.addEventListener('mousedown', outside, true);
  document.addEventListener('keydown', onKey, true);
  window.addEventListener('resize', onResize);
  return close;
}

function openHeaderEmojiPicker(anchorEl, currentIcon, onPick, onRemove) {
  const root = el('div', 'nd-emojipick nd-ph-emojipick');
  const head = root.appendChild(el('div', 'nd-ph-pop-head'));
  head.appendChild(el('span', 'nd-ph-pop-title', 'Page icon'));
  let close = null;
  if (currentIcon) {
    const rm = head.appendChild(el('button', 'nd-ph-pop-link', 'Remove'));
    rm.type = 'button';
    rm.addEventListener('click', () => {
      close?.();
      onRemove();
    });
  }

  const search = root.appendChild(el('input', 'nd-emojipick-search'));
  search.type = 'text';
  search.placeholder = 'Search emoji';
  search.setAttribute('aria-label', 'Search emoji');
  const list = root.appendChild(el('div', 'nd-emojipick-list'));

  const pick = (char) => {
    store(RECENT_EMOJI_KEY, [char, ...stored(RECENT_EMOJI_KEY, []).filter((c) => c !== char)].slice(0, 16));
    close?.();
    onPick(char);
  };

  const renderGroup = (title, entries) => {
    if (!entries.length) return;
    list.appendChild(el('div', 'nd-emojipick-title', title));
    const grid = list.appendChild(el('div', 'nd-emojipick-grid'));
    for (const entry of entries) {
      const btn = grid.appendChild(el('button', 'nd-emojipick-item', entry.char));
      btn.type = 'button';
      btn.title = `:${entry.name}:`;
      btn.setAttribute('aria-label', entry.name.replaceAll('_', ' '));
      btn.addEventListener('click', () => pick(entry.char));
    }
  };

  const draw = () => {
    list.textContent = '';
    const q = search.value.trim();
    if (q) {
      const found = findEmoji(q);
      renderGroup('Found', found);
      if (!found.length) list.appendChild(el('div', 'nd-emojipick-title', 'No results'));
      return;
    }
    const recent = stored(RECENT_EMOJI_KEY, []).map((c) => EMOJI.find((e) => e.char === c)).filter(Boolean);
    renderGroup('Recently used', recent);
    for (const group of new Set(EMOJI.map((e) => e.group))) {
      renderGroup(group, EMOJI.filter((e) => e.group === group));
    }
  };

  search.addEventListener('input', draw);
  root.addEventListener('keydown', (e) => {
    const items = [...list.querySelectorAll('.nd-emojipick-item')];
    const at = items.indexOf(document.activeElement);
    if (e.key === 'Enter' && e.target === search) {
      e.preventDefault();
      items[0]?.click();
      return;
    }
    const step = { ArrowRight: 1, ArrowLeft: -1, ArrowDown: at < 0 ? 1 : 8, ArrowUp: -8 }[e.key];
    if (step === undefined || (at < 0 && e.key !== 'ArrowDown')) return;
    e.preventDefault();
    if (at + step < 0) search.focus();
    else items[at < 0 ? 0 : Math.min(items.length - 1, at + step)]?.focus();
  });

  draw();
  close = openAnchoredPopover(anchorEl, root, 'Pick page icon');
  search.focus();
}

function getCoverImagePicker(view) {
  const container = view.dom.closest('.nd-editor-host')?.parentElement;
  const fn = container?.__ndPickCoverImage;
  return typeof fn === 'function' ? fn : null;
}

function openCoverPicker(anchorEl, view, meta) {
  const root = el('div', 'nd-ph-coverpick');
  const head = root.appendChild(el('div', 'nd-ph-pop-head'));
  head.appendChild(el('span', 'nd-ph-pop-title', 'Page cover'));
  let close = null;
  if (meta.cover) {
    const rm = head.appendChild(el('button', 'nd-ph-pop-link', 'Remove'));
    rm.type = 'button';
    rm.addEventListener('click', () => {
      close?.();
      applyMetaPatch(view, { cover: null, cover_pos: null });
    });
  }

  const pickPreset = (id) => {
    close?.();
    applyMetaPatch(view, { cover: id, cover_pos: null });
  };

  root.appendChild(el('div', 'nd-ph-pop-section', 'Gradients'));
  const gradGrid = root.appendChild(el('div', 'nd-ph-swatch-grid'));
  for (const preset of COVER_PRESETS.filter((p) => p.group === 'gradient')) {
    const btn = gradGrid.appendChild(el('button', 'nd-ph-swatch'));
    btn.type = 'button';
    btn.style.background = preset.css;
    btn.title = preset.label;
    btn.setAttribute('aria-label', preset.label);
    if (meta.cover?.kind === 'preset' && meta.cover.id === preset.id) btn.classList.add('is-active');
    btn.addEventListener('click', () => pickPreset(preset.id));
  }

  root.appendChild(el('div', 'nd-ph-pop-section', 'Solid colors'));
  const colorGrid = root.appendChild(el('div', 'nd-ph-swatch-grid'));
  for (const preset of COVER_PRESETS.filter((p) => p.group === 'color')) {
    const btn = colorGrid.appendChild(el('button', 'nd-ph-swatch'));
    btn.type = 'button';
    btn.style.background = preset.css;
    btn.title = preset.label;
    btn.setAttribute('aria-label', preset.label);
    if (meta.cover?.kind === 'preset' && meta.cover.id === preset.id) btn.classList.add('is-active');
    btn.addEventListener('click', () => pickPreset(preset.id));
  }

  const picker = getCoverImagePicker(view);
  const uploadRow = root.appendChild(el('div', 'nd-ph-upload-row'));
  const uploadBtn = uploadRow.appendChild(el('button', 'nd-ph-upload-btn'));
  uploadBtn.type = 'button';
  const ic = el('span', 'nd-ph-ic');
  ic.innerHTML = ICONS.upload;
  uploadBtn.appendChild(ic);
  uploadBtn.appendChild(el('span', '', 'Upload local image'));
  uploadBtn.disabled = !picker;
  if (!picker) uploadBtn.title = 'Local image picker is unavailable here';
  uploadBtn.addEventListener('click', async () => {
    if (!picker) return;
    uploadBtn.disabled = true;
    try {
      const relPath = await picker();
      if (!view.dom.isConnected) return;
      if (relPath && isSafeCoverImagePath(relPath)) {
        close?.();
        applyMetaPatch(view, { cover: relPath, cover_pos: 50 });
      }
    } catch (err) {
      appOf(view.state).onNotice?.(`Cannot set cover image: ${err?.message || err}`);
    } finally {
      uploadBtn.disabled = !picker;
    }
  });

  const hint = el('div', 'nd-ph-pop-hint', 'Images are copied into your library (offline only).');
  root.appendChild(hint);

  close = openAnchoredPopover(anchorEl, root, 'Choose page cover');
}

function createSwitchRow(label, description, onToggle) {
  const row = el('div', 'nd-ph-set-row');
  const textWrap = row.appendChild(el('div', 'nd-ph-set-text'));
  textWrap.appendChild(el('span', 'nd-ph-set-label', label));
  if (description) textWrap.appendChild(el('span', 'nd-ph-set-desc', description));
  const btn = row.appendChild(el('button', 'nd-ph-switch'));
  btn.type = 'button';
  btn.setAttribute('role', 'switch');
  btn.setAttribute('aria-checked', 'false');
  btn.setAttribute('aria-label', label);
  btn.appendChild(el('span', 'nd-ph-switch-thumb'));
  btn.addEventListener('click', (e) => {
    e.preventDefault();
    e.stopPropagation();
    if (!btn.disabled) onToggle();
  });
  return { row, btn };
}

function openPageSettingsPopover(anchorEl, view, onClose) {
  const root = el('div', 'nd-ph-settings');
  const head = root.appendChild(el('div', 'nd-ph-pop-head'));
  head.appendChild(el('span', 'nd-ph-pop-title', 'Page settings'));

  root.appendChild(el('div', 'nd-ph-pop-section', 'Font'));
  const fontRow = root.appendChild(el('div', 'nd-ph-font-grid'));
  fontRow.setAttribute('role', 'group');
  fontRow.setAttribute('aria-label', 'Page font');
  const fontBtns = new Map();
  for (const opt of FONT_OPTIONS) {
    const btn = fontRow.appendChild(el('button', `nd-ph-font-btn is-${opt.id}`));
    btn.type = 'button';
    btn.setAttribute('aria-label', `${opt.label} font`);
    btn.setAttribute('aria-pressed', 'false');
    btn.appendChild(el('span', 'nd-ph-font-sample', opt.sample));
    btn.appendChild(el('span', 'nd-ph-font-name', opt.label));
    btn.addEventListener('click', (e) => {
      e.preventDefault();
      e.stopPropagation();
      if (btn.disabled) return;
      applySettingsPatch(view, { font: opt.id });
      sync();
    });
    fontBtns.set(opt.id, btn);
  }

  root.appendChild(el('div', 'nd-ph-set-sep'));

  const smallToggle = createSwitchRow('Small text', '', () => {
    const cur = readPageSettings(view.state);
    applySettingsPatch(view, { smallText: !cur.smallText });
    sync();
  });
  const widthToggle = createSwitchRow('Full width', '', () => {
    const cur = readPageSettings(view.state);
    applySettingsPatch(view, { fullWidth: !cur.fullWidth });
    sync();
  });
  root.append(smallToggle.row, widthToggle.row);

  root.appendChild(el('div', 'nd-ph-set-sep'));

  const lockToggle = createSwitchRow('Lock page', 'Prevent edits while keeping text selectable', () => {
    const cur = readPageSettings(view.state);
    applySettingsPatch(view, { locked: !cur.locked });
    sync();
  });
  root.appendChild(lockToggle.row);

  const lockHint = root.appendChild(el('div', 'nd-ph-pop-hint nd-ph-lock-hint', 'Page is locked. Toggle off to resume editing.'));

  const sync = () => {
    const s = readPageSettings(view.state);
    const hostReadOnly = view.state.readOnly && !s.locked;
    const disableStyle = s.locked || hostReadOnly;
    for (const [id, btn] of fontBtns) {
      const active = s.font === id;
      btn.classList.toggle('is-active', active);
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      btn.disabled = disableStyle;
    }
    smallToggle.btn.classList.toggle('is-on', s.smallText);
    smallToggle.btn.setAttribute('aria-checked', s.smallText ? 'true' : 'false');
    smallToggle.btn.disabled = disableStyle;
    widthToggle.btn.classList.toggle('is-on', s.fullWidth);
    widthToggle.btn.setAttribute('aria-checked', s.fullWidth ? 'true' : 'false');
    widthToggle.btn.disabled = disableStyle;
    lockToggle.btn.classList.toggle('is-on', s.locked);
    lockToggle.btn.setAttribute('aria-checked', s.locked ? 'true' : 'false');
    lockToggle.btn.disabled = hostReadOnly;
    lockHint.hidden = !s.locked;
  };

  sync();
  const close = openAnchoredPopover(anchorEl, root, 'Page settings', 'nd-ph-settings-popover', onClose);
  return { sync, close };
}

// ---------------------------------------------------------------------------
// ViewPlugin mounting the header above the page title
// ---------------------------------------------------------------------------

function createHeaderPlugin() {
  return ViewPlugin.fromClass(class PageHeaderPlugin {
    constructor(view) {
      this.view = view;
      this.active = !view.state.facet(fragmentFacet);
      if (!this.active) return;

      this.repositioning = false;
      this.dragPos = null;
      this.startY = 0;
      this.startPos = DEFAULT_COVER_POS;
      this.lastKey = '';
      this.lastHeight = -1;
      this.destroyed = false;

      this.root = el('div', 'nd-page-header');
      this.coverEl = el('div', 'nd-ph-cover');
      this.coverEl.hidden = true;
      this.coverImg = el('img', 'nd-ph-cover-img');
      this.coverImg.alt = '';
      this.coverImg.draggable = false;
      this.coverEl.appendChild(this.coverImg);

      this.coverControls = el('div', 'nd-ph-cover-controls');
      this.changeCoverBtn = iconBtn('nd-ph-ctrl-btn', 'Change cover', '', 'Change cover', (btn) => {
        openCoverPicker(btn, this.view, readPageHeaderMeta(this.view.state));
      });
      this.repositionBtn = iconBtn('nd-ph-ctrl-btn', 'Reposition cover', '', 'Reposition', () => {
        this.startReposition();
      });
      this.removeCoverBtn = iconBtn('nd-ph-ctrl-btn', 'Remove cover', '', 'Remove', () => {
        applyMetaPatch(this.view, { cover: null, cover_pos: null });
      });
      this.coverControls.append(this.changeCoverBtn, this.repositionBtn, this.removeCoverBtn);
      this.coverEl.appendChild(this.coverControls);

      this.repositionHint = el('div', 'nd-ph-reposition-hint');
      this.repositionHint.hidden = true;
      this.repositionHint.appendChild(el('span', 'nd-ph-reposition-label', 'Drag image to reposition'));
      this.savePosBtn = iconBtn('nd-ph-ctrl-btn is-primary', 'Save position', '', 'Save position', () => {
        this.commitReposition();
      });
      this.cancelPosBtn = iconBtn('nd-ph-ctrl-btn', 'Cancel reposition', '', 'Cancel', () => {
        this.cancelReposition();
      });
      this.repositionHint.append(this.savePosBtn, this.cancelPosBtn);
      this.coverEl.appendChild(this.repositionHint);

      this.inner = el('div', 'nd-ph-inner');

      this.iconWrap = el('div', 'nd-ph-icon-wrap');
      this.iconWrap.hidden = true;
      this.iconBtn = el('button', 'nd-ph-icon-btn');
      this.iconBtn.type = 'button';
      this.iconBtn.title = 'Change icon';
      this.iconBtn.setAttribute('aria-label', 'Change page icon');
      this.iconBtn.addEventListener('mousedown', (e) => {
        e.preventDefault();
        e.stopPropagation();
      });
      this.iconBtn.addEventListener('click', (e) => {
        e.preventDefault();
        e.stopPropagation();
        if (this.view.state.readOnly) return;
        const meta = readPageHeaderMeta(this.view.state);
        openHeaderEmojiPicker(
          this.iconBtn,
          meta.icon,
          (char) => applyMetaPatch(this.view, { icon: char }),
          () => applyMetaPatch(this.view, { icon: null }),
        );
      });
      this.iconControls = el('div', 'nd-ph-icon-controls');
      this.iconControls.append(
        iconBtn('nd-ph-ctrl-btn', 'Change icon', '', 'Change', () => {
          const meta = readPageHeaderMeta(this.view.state);
          openHeaderEmojiPicker(
            this.iconBtn,
            meta.icon,
            (char) => applyMetaPatch(this.view, { icon: char }),
            () => applyMetaPatch(this.view, { icon: null }),
          );
        }),
        iconBtn('nd-ph-ctrl-btn', 'Remove icon', '', 'Remove', () => {
          applyMetaPatch(this.view, { icon: null });
        }),
      );
      this.iconWrap.append(this.iconBtn, this.iconControls);

      this.actions = el('div', 'nd-ph-actions');
      this.addIconBtn = iconBtn('nd-ph-action', 'Add icon', ICONS.smile, 'Add icon', (btn) => {
        openHeaderEmojiPicker(
          btn,
          '',
          (char) => applyMetaPatch(this.view, { icon: char }),
          () => applyMetaPatch(this.view, { icon: null }),
        );
      });
      this.addCoverBtn = iconBtn('nd-ph-action', 'Add cover', ICONS.image, 'Add cover', (btn) => {
        openCoverPicker(btn, this.view, readPageHeaderMeta(this.view.state));
      });
      this.addCommentBtn = iconBtn('nd-ph-action', 'Add comment', ICONS.comment, 'Add comment', () => {
        commentPage(this.view);
      });
      this.settingsPopover = null;
      this.settingsBtn = iconBtn('nd-ph-action nd-ph-settings-btn', 'Page settings', ICONS.more, '', (btn) => {
        if (this.settingsPopover) {
          this.settingsPopover.close();
          this.settingsPopover = null;
          this.settingsBtn.setAttribute('aria-expanded', 'false');
          return;
        }
        this.settingsBtn.setAttribute('aria-expanded', 'true');
        this.settingsPopover = openPageSettingsPopover(btn, this.view, () => {
          this.settingsPopover = null;
          this.settingsBtn.setAttribute('aria-expanded', 'false');
        });
      });
      this.settingsBtn.setAttribute('aria-haspopup', 'dialog');
      this.settingsBtn.setAttribute('aria-expanded', 'false');

      this.lockBadge = el('div', 'nd-ph-lock-badge');
      this.lockBadge.hidden = true;
      const lockIc = el('span', 'nd-ph-ic');
      lockIc.innerHTML = ICONS.lock;
      this.lockBadge.append(lockIc, el('span', 'nd-ph-lock-label', 'Locked'));
      this.unlockBtn = iconBtn('nd-ph-unlock-btn', 'Unlock page', ICONS.unlock, 'Unlock', () => {
        applySettingsPatch(this.view, { locked: false });
      });
      this.lockBadge.appendChild(this.unlockBtn);

      this.actions.append(this.lockBadge, this.addIconBtn, this.addCoverBtn, this.addCommentBtn, this.settingsBtn);

      this.inner.append(this.iconWrap, this.actions);
      this.root.append(this.coverEl, this.inner);

      // Cover image vertical drag handlers (single undoable transaction on mouseup/pointerup).
      this.onPointerDown = (e) => {
        if (!this.repositioning || e.button !== 0) return;
        e.preventDefault();
        e.stopPropagation();
        this.dragPointerId = e.pointerId;
        this.startY = e.clientY;
        this.startPos = this.dragPos ?? readPageHeaderMeta(this.view.state).coverPos;
        try { this.coverEl.setPointerCapture(e.pointerId); } catch (_err) { /* ignore */ }
      };
      this.onPointerMove = (e) => {
        if (!this.repositioning || this.dragPointerId !== e.pointerId) return;
        e.preventDefault();
        const rect = this.coverEl.getBoundingClientRect();
        const height = Math.max(80, rect.height || 220);
        // Dragging down reveals higher part of image (lower object-position %).
        const deltaPct = ((this.startY - e.clientY) / height) * 100;
        const next = clampCoverPos(this.startPos + deltaPct);
        this.dragPos = next;
        this.coverImg.style.objectPosition = `center ${next}%`;
      };
      this.onPointerUp = (e) => {
        if (!this.repositioning || this.dragPointerId !== e.pointerId) return;
        try {
          if (this.coverEl.hasPointerCapture(e.pointerId)) {
            this.coverEl.releasePointerCapture(e.pointerId);
          }
        } catch (_err) { /* ignore */ }
        this.dragPointerId = null;
        this.commitReposition();
      };
      this.onKeyDown = (e) => {
        if (this.repositioning && e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          this.cancelReposition();
        }
      };

      this.coverEl.addEventListener('pointerdown', this.onPointerDown);
      this.coverEl.addEventListener('pointermove', this.onPointerMove);
      this.coverEl.addEventListener('pointerup', this.onPointerUp);
      this.coverEl.addEventListener('pointercancel', this.onPointerUp);
      document.addEventListener('keydown', this.onKeyDown, true);

      this.onImgError = () => {
        this.coverImg.hidden = true;
        this.coverEl.classList.add('is-broken');
      };
      this.onImgLoad = () => {
        this.coverImg.hidden = false;
        this.coverEl.classList.remove('is-broken');
      };
      this.coverImg.addEventListener('error', this.onImgError);
      this.coverImg.addEventListener('load', this.onImgLoad);

      this.view.scrollDOM.appendChild(this.root);

      this.ro = typeof ResizeObserver !== 'undefined'
        ? new ResizeObserver(() => this.syncHeight())
        : null;
      this.ro?.observe(this.root);

      this.render();
      this.syncHeight();
    }

    startReposition() {
      const meta = readPageHeaderMeta(this.view.state);
      if (meta.cover?.kind !== 'image' || this.view.state.readOnly) return;
      this.repositioning = true;
      this.dragPos = meta.coverPos;
      this.coverEl.classList.add('is-repositioning');
      this.coverControls.hidden = true;
      this.repositionHint.hidden = false;
    }

    commitReposition() {
      const finalPos = this.dragPos;
      const meta = readPageHeaderMeta(this.view.state);
      this.exitReposition();
      if (finalPos !== null && finalPos !== meta.coverPos) {
        applyMetaPatch(this.view, { cover_pos: clampCoverPos(finalPos) });
      }
    }

    cancelReposition() {
      const meta = readPageHeaderMeta(this.view.state);
      this.exitReposition();
      this.coverImg.style.objectPosition = `center ${meta.coverPos}%`;
    }

    exitReposition() {
      this.repositioning = false;
      this.dragPointerId = null;
      this.dragPos = null;
      this.coverEl.classList.remove('is-repositioning');
      this.coverControls.hidden = this.view.state.readOnly;
      this.repositionHint.hidden = true;
    }

    render() {
      if (!this.active || this.destroyed) return;
      const { state } = this.view;
      const meta = readPageHeaderMeta(state);
      const settings = readPageSettings(state);
      const locked = settings.locked;
      const readOnly = state.readOnly;
      const hostReadOnly = readOnly && !locked;
      const hasComments = Boolean(state.field(commentField, false));
      const baseUrl = appOf(state).baseUrl || '';
      const imageUrl = meta.cover?.kind === 'image' ? resolveCoverImageUrl(meta.cover.path, baseUrl) : null;
      const key = JSON.stringify([meta.icon, meta.cover, meta.coverPos, settings, readOnly, hasComments, imageUrl]);
      if (key === this.lastKey) return;
      this.lastKey = key;

      const hasCover = Boolean(meta.cover);
      const hasIcon = Boolean(meta.icon);
      this.root.classList.toggle('has-cover', hasCover);
      this.root.classList.toggle('has-icon', hasIcon);
      this.root.classList.toggle('is-readonly', readOnly);
      this.root.classList.toggle('is-locked', locked);

      if (hasCover) {
        this.coverEl.hidden = false;
        this.coverEl.classList.remove('is-broken');
        if (meta.cover.kind === 'preset') {
          this.coverEl.style.background = meta.cover.css;
          this.coverImg.hidden = true;
          this.coverImg.removeAttribute('src');
          this.repositionBtn.hidden = true;
          if (this.repositioning) this.exitReposition();
        } else {
          this.coverEl.style.background = '';
          this.repositionBtn.hidden = false;
          if (imageUrl) {
            if (this.coverImg.getAttribute('src') !== imageUrl) {
              this.coverImg.src = imageUrl;
            }
            this.coverImg.hidden = false;
            this.coverImg.style.objectPosition = `center ${meta.coverPos}%`;
          } else {
            this.coverImg.hidden = true;
            this.coverImg.removeAttribute('src');
            this.coverEl.classList.add('is-broken');
          }
        }
        this.coverControls.hidden = readOnly || this.repositioning;
      } else {
        if (this.repositioning) this.exitReposition();
        this.coverEl.hidden = true;
        this.coverEl.style.background = '';
        this.coverImg.removeAttribute('src');
      }

      if (hasIcon) {
        this.iconWrap.hidden = false;
        this.iconBtn.textContent = meta.icon;
        this.iconBtn.disabled = readOnly;
        this.iconControls.hidden = readOnly;
      } else {
        this.iconWrap.hidden = true;
        this.iconBtn.textContent = '';
      }

      this.lockBadge.hidden = !locked;
      this.addIconBtn.hidden = readOnly || hasIcon;
      this.addCoverBtn.hidden = readOnly || hasCover;
      this.addCommentBtn.hidden = !hasComments || locked;
      this.settingsBtn.hidden = hostReadOnly;
      this.actions.hidden = this.lockBadge.hidden
        && this.addIconBtn.hidden
        && this.addCoverBtn.hidden
        && this.addCommentBtn.hidden
        && this.settingsBtn.hidden;
      this.settingsPopover?.sync();

      requestAnimationFrame(() => this.syncHeight());
    }

    syncHeight() {
      if (!this.active || this.destroyed) return;
      const h = Math.ceil(this.root.getBoundingClientRect().height);
      if (h === this.lastHeight) return;
      this.lastHeight = h;
      this.view.dom.style.setProperty('--nd-page-header-h', `${h}px`);
      this.view.requestMeasure();
    }

    update(update) {
      if (!this.active) return;
      if (update.docChanged || update.transactions.some((tr) => tr.startState.readOnly !== tr.state.readOnly)) {
        this.render();
      }
      // Refresh if baseUrl or comment availability changed after mount/rename.
      const baseUrl = appOf(update.state).baseUrl || '';
      const hasComments = Boolean(update.state.field(commentField, false));
      if (baseUrl !== this.lastBase || hasComments !== this.lastHasComments) {
        this.lastBase = baseUrl;
        this.lastHasComments = hasComments;
        this.lastKey = '';
        this.render();
      }
    }

    destroy() {
      if (!this.active) return;
      this.destroyed = true;
      if (this.settingsPopover) {
        this.settingsPopover.close();
        this.settingsPopover = null;
      }
      if (activePopoverClose) activePopoverClose();
      this.ro?.disconnect();
      document.removeEventListener('keydown', this.onKeyDown, true);
      this.coverEl.removeEventListener('pointerdown', this.onPointerDown);
      this.coverEl.removeEventListener('pointermove', this.onPointerMove);
      this.coverEl.removeEventListener('pointerup', this.onPointerUp);
      this.coverEl.removeEventListener('pointercancel', this.onPointerUp);
      this.coverImg.removeEventListener('error', this.onImgError);
      this.coverImg.removeEventListener('load', this.onImgLoad);
      this.view.dom.style.removeProperty('--nd-page-header-h');
      this.root.remove();
    }
  });
}

export function pageHeaderExtension() {
  return [
    createHeaderPlugin(),
    // The class that keeps room for the header. Not put on the element by hand: CodeMirror writes
    // the whole class attribute again when the editor gets the focus.
    EditorView.editorAttributes.compute([fragmentFacet], (state) => (state.facet(fragmentFacet) ? {} : { class: 'nd-has-page-header' })),
  ];
}
