/**
 * Floating top-right toolbar pill for fenced code blocks in Live / Page mode.
 * Rendered as a scrollDOM overlay so normal editing, selection, cursor movement,
 * and `mermaid` / `html-live` widgets remain completely untouched.
 */

import { EditorView, ViewPlugin } from '@codemirror/view';
import {
  codeBlockBody,
  codeBlockPrefsField,
  deleteBlockSpec,
  duplicateBlockSpec,
  findFencedCodeBlocks,
  getBlockPref,
  isWidgetFenceLang,
  setCodeBlockPrefEffect,
  setLanguageSpec,
} from './code-blocks.js';
import { filterCodeLanguages, isCurrentLanguage, languageLabel } from './code-langs.js';

const ICON_CHEVRON =
  '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m4 6 4 4 4-4"/></svg>';
const ICON_COPY =
  '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5"/><path d="M10.5 5.5V3.8A1.3 1.3 0 0 0 9.2 2.5H3.8a1.3 1.3 0 0 0-1.3 1.3v5.4a1.3 1.3 0 0 0 1.3 1.3h1.7"/></svg>';
const ICON_CHECK =
  '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m3.5 8.5 3 3 6-6.5"/></svg>';
const ICON_WRAP =
  '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 4h11"/><path d="M2.5 8h8a2 2 0 1 1 0 4H8"/><path d="m9.5 10.5-1.7 1.5 1.7 1.5"/><path d="M2.5 12h2.5"/></svg>';
const ICON_MORE =
  '<svg viewBox="0 0 16 16" width="13" height="13" fill="currentColor" aria-hidden="true"><circle cx="3.2" cy="8" r="1.25"/><circle cx="8" cy="8" r="1.25"/><circle cx="12.8" cy="8" r="1.25"/></svg>';

function copyText(text) {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    return navigator.clipboard.writeText(text).catch(() => fallbackCopy(text));
  }
  return Promise.resolve(fallbackCopy(text));
}

function fallbackCopy(text) {
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', '');
  ta.style.position = 'fixed';
  ta.style.left = '-9999px';
  ta.style.top = '0';
  ta.style.opacity = '0';
  document.body.appendChild(ta);
  ta.select();
  try {
    document.execCommand('copy');
  } catch (_err) {
    // ignore
  }
  ta.remove();
}

function positionPopup(popup, anchor) {
  const rect = anchor.getBoundingClientRect();
  popup.style.visibility = 'hidden';
  popup.style.left = '0px';
  popup.style.top = '0px';
  const popRect = popup.getBoundingClientRect();
  const margin = 8;
  const maxW = Math.max(160, window.innerWidth - margin * 2);
  const w = Math.min(popRect.width || 220, maxW);
  const h = popRect.height || 240;

  let left = rect.right - w;
  left = Math.max(margin, Math.min(window.innerWidth - w - margin, left));

  let top = rect.bottom + 4;
  if (top + h > window.innerHeight - margin && rect.top - h - 4 >= margin) {
    top = rect.top - h - 4;
  } else {
    top = Math.max(margin, Math.min(window.innerHeight - h - margin, top));
  }

  popup.style.left = `${Math.round(left)}px`;
  popup.style.top = `${Math.round(top)}px`;
  popup.style.visibility = 'visible';
}

function makeButton(cls, html, title, onClick) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = cls;
  btn.title = title;
  btn.setAttribute('aria-label', title);
  btn.innerHTML = html;
  // Keep focus & selection in the editor unless a dropdown explicitly takes focus.
  btn.addEventListener('mousedown', (e) => {
    e.preventDefault();
    e.stopPropagation();
  });
  btn.addEventListener('click', (e) => {
    e.preventDefault();
    e.stopPropagation();
    onClick(btn, e);
  });
  return btn;
}

/**
 * Create the ViewPlugin that renders floating top-right pills for visible fenced code blocks.
 * `isEnabled(state)` should return true only in Live preview mode.
 */
export function createCodeToolbarExtension(isEnabled) {
  return ViewPlugin.fromClass(
    class CodeToolbarPlugin {
      constructor(view) {
        this.view = view;
        this.layer = document.createElement('div');
        this.layer.className = 'nd-code-toolbar-layer';
        view.scrollDOM.appendChild(this.layer);

        this.items = new Map(); // openFrom -> { anchor, pill, langBtn, copyBtn, wrapBtn, moreBtn, block, rect }
        this.openMenu = null; // { type, from, anchorEl, popup, close }
        this.copiedTimers = new Map(); // openFrom -> timeoutId
        this.hoveredFrom = null;
        this.pointerX = -1;
        this.pointerY = -1;
        this.raf = null;

        this.onScroll = () => {
          if (this.openMenu) this.closeMenu();
          this.schedule();
        };
        this.onResize = () => {
          if (this.openMenu) this.closeMenu();
          this.schedule();
        };
        this.onMouseMove = (e) => {
          this.pointerX = e.clientX;
          this.pointerY = e.clientY;
          this.updateHover();
        };
        this.onMouseLeave = () => {
          this.pointerX = -1;
          this.pointerY = -1;
          this.updateHover();
        };

        view.scrollDOM.addEventListener('scroll', this.onScroll, { passive: true });
        view.scrollDOM.addEventListener('mousemove', this.onMouseMove, { passive: true });
        view.scrollDOM.addEventListener('mouseleave', this.onMouseLeave, { passive: true });
        window.addEventListener('resize', this.onResize, { passive: true });
        this.schedule();
      }

      update(update) {
        if (
          update.docChanged ||
          update.viewportChanged ||
          update.geometryChanged ||
          update.selectionSet ||
          update.focusChanged ||
          update.state.field(codeBlockPrefsField, false) !== update.startState.field(codeBlockPrefsField, false) ||
          isEnabled(update.state) !== isEnabled(update.startState)
        ) {
          if (update.docChanged && this.openMenu) {
            this.openMenu.from = update.changes.mapPos(this.openMenu.from, -1);
          }
          if (update.docChanged && this.copiedTimers.size) {
            const next = new Map();
            for (const [pos, id] of this.copiedTimers) next.set(update.changes.mapPos(pos, -1), id);
            this.copiedTimers = next;
          }
          this.schedule();
        }
      }

      schedule() {
        if (this.raf != null) return;
        this.raf = requestAnimationFrame(() => {
          this.raf = null;
          this.render();
        });
      }

      closeMenu(restoreFocus = false) {
        if (!this.openMenu) return;
        const m = this.openMenu;
        this.openMenu = null;
        if (m.cleanup) m.cleanup();
        if (m.popup.parentNode) m.popup.remove();
        const item = this.items.get(m.from);
        if (item) {
          item.pill.classList.remove('is-menu-open');
          item.langBtn.setAttribute('aria-expanded', 'false');
          item.moreBtn.setAttribute('aria-expanded', 'false');
        }
        if (restoreFocus) this.view.focus();
      }

      popupHost() {
        return this.view.dom.closest('.nd-editor-host') || document.body;
      }

      getLiveBlock(fromPos) {
        const blocks = findFencedCodeBlocks(this.view.state.doc);
        return blocks.find((b) => b.from === fromPos && !isWidgetFenceLang(b.lang)) || null;
      }

      toggleWrap(fromPos) {
        const pref = getBlockPref(this.view.state, fromPos);
        this.view.dispatch({
          effects: setCodeBlockPrefEffect.of({ from: fromPos, patch: { wrap: !pref.wrap } }),
        });
      }

      toggleLineNumbers(fromPos) {
        const pref = getBlockPref(this.view.state, fromPos);
        this.view.dispatch({
          effects: setCodeBlockPrefEffect.of({ from: fromPos, patch: { lineNumbers: !pref.lineNumbers } }),
        });
      }

      copyBlock(fromPos) {
        const block = this.getLiveBlock(fromPos);
        if (!block) return;
        const body = codeBlockBody(this.view.state.doc, block);
        copyText(body).then(() => {
          const prev = this.copiedTimers.get(fromPos);
          if (prev) clearTimeout(prev);
          const item = this.items.get(fromPos);
          if (item) {
            item.copyBtn.innerHTML = ICON_CHECK;
            item.copyBtn.classList.add('is-copied');
            item.copyBtn.title = 'Copied';
            item.copyBtn.setAttribute('aria-label', 'Copied');
          }
          const timer = setTimeout(() => {
            this.copiedTimers.delete(fromPos);
            const cur = this.items.get(fromPos);
            if (cur) {
              cur.copyBtn.innerHTML = ICON_COPY;
              cur.copyBtn.classList.remove('is-copied');
              cur.copyBtn.title = 'Copy code';
              cur.copyBtn.setAttribute('aria-label', 'Copy code');
            }
          }, 1500);
          this.copiedTimers.set(fromPos, timer);
        });
      }

      openLanguageMenu(fromPos, anchorBtn) {
        if (this.openMenu && this.openMenu.type === 'lang' && this.openMenu.from === fromPos) {
          this.closeMenu(false);
          return;
        }
        this.closeMenu(false);
        const block = this.getLiveBlock(fromPos);
        if (!block || this.view.state.readOnly) return;

        const popup = document.createElement('div');
        popup.className = 'nd-code-popup nd-code-lang-menu';
        popup.setAttribute('role', 'dialog');
        popup.setAttribute('aria-label', 'Select code language');

        const input = document.createElement('input');
        input.type = 'text';
        input.className = 'nd-code-lang-search';
        input.placeholder = 'Search language…';
        input.setAttribute('aria-label', 'Search language');
        popup.appendChild(input);

        const list = document.createElement('div');
        list.className = 'nd-code-lang-list';
        list.setAttribute('role', 'listbox');
        popup.appendChild(list);

        let filtered = [];
        let activeIdx = 0;

        const applyChoice = (entry) => {
          const curBlock = this.getLiveBlock(this.openMenu?.from ?? fromPos);
          this.closeMenu(false);
          if (!curBlock || this.view.state.readOnly) return;
          const spec = setLanguageSpec(this.view.state, curBlock, entry.id);
          if (spec) this.view.dispatch(spec);
          this.view.focus();
        };

        const renderList = () => {
          filtered = filterCodeLanguages(input.value);
          list.innerHTML = '';
          if (!filtered.length) {
            const empty = document.createElement('div');
            empty.className = 'nd-code-lang-empty';
            empty.textContent = 'No matching language';
            list.appendChild(empty);
            return;
          }
          if (activeIdx >= filtered.length) activeIdx = 0;
          if (activeIdx < 0) activeIdx = 0;
          filtered.forEach((entry, idx) => {
            const opt = document.createElement('button');
            opt.type = 'button';
            opt.className = 'nd-code-lang-option';
            opt.setAttribute('role', 'option');
            const selected = isCurrentLanguage(block.lang, entry.id);
            if (selected) opt.classList.add('is-current');
            if (idx === activeIdx) opt.classList.add('is-active');
            opt.setAttribute('aria-selected', String(selected));

            const name = document.createElement('span');
            name.textContent = entry.label;
            opt.appendChild(name);

            if (selected) {
              const check = document.createElement('span');
              check.className = 'nd-code-check';
              check.innerHTML = ICON_CHECK;
              opt.appendChild(check);
            }

            opt.addEventListener('mouseenter', () => {
              activeIdx = idx;
              for (const el of list.children) el.classList.remove('is-active');
              opt.classList.add('is-active');
            });
            opt.addEventListener('mousedown', (e) => {
              e.preventDefault();
              e.stopPropagation();
            });
            opt.addEventListener('click', (e) => {
              e.preventDefault();
              e.stopPropagation();
              applyChoice(entry);
            });
            list.appendChild(opt);
          });
          const activeEl = list.children[activeIdx];
          if (activeEl) activeEl.scrollIntoView({ block: 'nearest' });
        };

        input.addEventListener('input', () => {
          activeIdx = 0;
          renderList();
        });
        input.addEventListener('keydown', (e) => {
          if (e.key === 'ArrowDown') {
            e.preventDefault();
            e.stopPropagation();
            if (filtered.length) {
              activeIdx = (activeIdx + 1) % filtered.length;
              renderList();
            }
          } else if (e.key === 'ArrowUp') {
            e.preventDefault();
            e.stopPropagation();
            if (filtered.length) {
              activeIdx = (activeIdx - 1 + filtered.length) % filtered.length;
              renderList();
            }
          } else if (e.key === 'Enter') {
            e.preventDefault();
            e.stopPropagation();
            if (filtered[activeIdx]) applyChoice(filtered[activeIdx]);
          } else if (e.key === 'Escape') {
            e.preventDefault();
            e.stopPropagation();
            this.closeMenu(true);
          }
        });

        // Pick initial active index at the current language if present.
        const initial = filterCodeLanguages('');
        const curIdx = initial.findIndex((entry) => isCurrentLanguage(block.lang, entry.id));
        activeIdx = curIdx >= 0 ? curIdx : 0;

        this.popupHost().appendChild(popup);
        renderList();
        positionPopup(popup, anchorBtn);

        const onOutside = (e) => {
          if (popup.contains(e.target) || anchorBtn.contains(e.target)) return;
          this.closeMenu(false);
        };
        document.addEventListener('mousedown', onOutside, true);

        const item = this.items.get(fromPos);
        if (item) {
          item.pill.classList.add('is-menu-open');
          item.langBtn.setAttribute('aria-expanded', 'true');
        }
        this.openMenu = {
          type: 'lang',
          from: fromPos,
          anchorEl: anchorBtn,
          popup,
          cleanup: () => document.removeEventListener('mousedown', onOutside, true),
        };
        requestAnimationFrame(() => input.focus({ preventScroll: true }));
      }

      openMoreMenu(fromPos, anchorBtn) {
        if (this.openMenu && this.openMenu.type === 'more' && this.openMenu.from === fromPos) {
          this.closeMenu(false);
          return;
        }
        this.closeMenu(false);
        const block = this.getLiveBlock(fromPos);
        if (!block) return;
        const pref = getBlockPref(this.view.state, fromPos);
        const readOnly = this.view.state.readOnly;

        const popup = document.createElement('div');
        popup.className = 'nd-code-popup nd-code-more-menu';
        popup.setAttribute('role', 'menu');

        const addItem = (label, { checked = false, disabled = false, danger = false, onSelect }) => {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = `nd-code-menu-item${danger ? ' is-danger' : ''}`;
          btn.setAttribute('role', 'menuitem');
          btn.disabled = disabled;

          const text = document.createElement('span');
          text.textContent = label;
          btn.appendChild(text);

          if (checked) {
            const check = document.createElement('span');
            check.className = 'nd-code-check';
            check.innerHTML = ICON_CHECK;
            btn.appendChild(check);
          }

          btn.addEventListener('mousedown', (e) => {
            e.preventDefault();
            e.stopPropagation();
          });
          btn.addEventListener('click', (e) => {
            e.preventDefault();
            e.stopPropagation();
            if (disabled) return;
            const liveFrom = this.openMenu?.from ?? fromPos;
            this.closeMenu(false);
            onSelect(liveFrom);
          });
          popup.appendChild(btn);
        };

        addItem(pref.lineNumbers ? 'Hide line numbers' : 'Show line numbers', {
          checked: pref.lineNumbers,
          onSelect: (pos) => this.toggleLineNumbers(pos),
        });
        addItem('Wrap lines', {
          checked: pref.wrap,
          onSelect: (pos) => this.toggleWrap(pos),
        });
        addItem('Copy code', {
          onSelect: (pos) => this.copyBlock(pos),
        });

        const sep = document.createElement('div');
        sep.className = 'nd-code-menu-sep';
        popup.appendChild(sep);

        addItem('Duplicate block', {
          disabled: readOnly,
          onSelect: (pos) => {
            const cur = this.getLiveBlock(pos);
            if (!cur || this.view.state.readOnly) return;
            this.view.dispatch(duplicateBlockSpec(this.view.state, cur));
          },
        });
        addItem('Delete block', {
          disabled: readOnly,
          danger: true,
          onSelect: (pos) => {
            const cur = this.getLiveBlock(pos);
            if (!cur || this.view.state.readOnly) return;
            this.view.dispatch(deleteBlockSpec(this.view.state, cur));
          },
        });

        this.popupHost().appendChild(popup);
        positionPopup(popup, anchorBtn);

        const onOutside = (e) => {
          if (popup.contains(e.target) || anchorBtn.contains(e.target)) return;
          this.closeMenu(false);
        };
        const onKey = (e) => {
          if (e.key === 'Escape') {
            e.preventDefault();
            e.stopPropagation();
            this.closeMenu(true);
          }
        };
        document.addEventListener('mousedown', onOutside, true);
        document.addEventListener('keydown', onKey, true);

        const item = this.items.get(fromPos);
        if (item) {
          item.pill.classList.add('is-menu-open');
          item.moreBtn.setAttribute('aria-expanded', 'true');
        }
        this.openMenu = {
          type: 'more',
          from: fromPos,
          anchorEl: anchorBtn,
          popup,
          cleanup: () => {
            document.removeEventListener('mousedown', onOutside, true);
            document.removeEventListener('keydown', onKey, true);
          },
        };
      }

      updateHover() {
        let nextHover = null;
        if (this.pointerX >= 0 && this.pointerY >= 0) {
          for (const [from, item] of this.items) {
            const r = item.rect;
            if (!r) continue;
            if (
              this.pointerX >= r.left - 8 &&
              this.pointerX <= r.right + 8 &&
              this.pointerY >= r.top - 4 &&
              this.pointerY <= r.bottom + 4
            ) {
              nextHover = from;
              break;
            }
          }
        }
        if (nextHover === this.hoveredFrom) return;
        const prev = this.hoveredFrom !== null ? this.items.get(this.hoveredFrom) : null;
        if (prev) prev.pill.classList.remove('is-hovered');
        this.hoveredFrom = nextHover;
        const cur = nextHover !== null ? this.items.get(nextHover) : null;
        if (cur) cur.pill.classList.add('is-hovered');
      }

      buildItem(block) {
        const anchor = document.createElement('div');
        anchor.className = 'nd-code-tb-anchor';

        const pill = document.createElement('div');
        pill.className = 'nd-code-tb-pill';
        pill.setAttribute('role', 'toolbar');
        pill.setAttribute('aria-label', 'Code block actions');

        const langBtn = document.createElement('button');
        langBtn.type = 'button';
        langBtn.className = 'nd-code-tb-btn nd-code-tb-lang';
        langBtn.setAttribute('aria-haspopup', 'listbox');
        langBtn.setAttribute('aria-expanded', 'false');
        const langText = document.createElement('span');
        langText.className = 'nd-code-tb-lang-label';
        const langChevron = document.createElement('span');
        langChevron.className = 'nd-code-tb-chevron';
        langChevron.innerHTML = ICON_CHEVRON;
        langBtn.appendChild(langText);
        langBtn.appendChild(langChevron);
        langBtn.addEventListener('mousedown', (e) => {
          e.preventDefault();
          e.stopPropagation();
        });
        langBtn.addEventListener('click', (e) => {
          e.preventDefault();
          e.stopPropagation();
          this.openLanguageMenu(item.from, langBtn);
        });

        const copyBtn = makeButton('nd-code-tb-btn nd-code-tb-icon', ICON_COPY, 'Copy code', () => {
          this.copyBlock(item.from);
        });
        const wrapBtn = makeButton('nd-code-tb-btn nd-code-tb-icon', ICON_WRAP, 'Toggle line wrap', () => {
          this.toggleWrap(item.from);
        });
        const moreBtn = makeButton('nd-code-tb-btn nd-code-tb-icon', ICON_MORE, 'More actions', () => {
          this.openMoreMenu(item.from, moreBtn);
        });
        moreBtn.setAttribute('aria-haspopup', 'menu');
        moreBtn.setAttribute('aria-expanded', 'false');

        pill.appendChild(langBtn);
        pill.appendChild(copyBtn);
        pill.appendChild(wrapBtn);
        pill.appendChild(moreBtn);
        anchor.appendChild(pill);

        pill.addEventListener('mouseenter', () => {
          pill.classList.add('is-hovered');
        });

        const item = {
          from: block.from,
          anchor,
          pill,
          langBtn,
          langText,
          copyBtn,
          wrapBtn,
          moreBtn,
          rect: null,
        };
        return item;
      }

      render() {
        const view = this.view;
        if (!isEnabled(view.state)) {
          this.closeMenu(false);
          for (const item of this.items.values()) item.anchor.remove();
          this.items.clear();
          this.hoveredFrom = null;
          return;
        }

        const scroller = view.scrollDOM;
        const scrollerRect = scroller.getBoundingClientRect();
        const blocks = findFencedCodeBlocks(view.state.doc);
        const vpFrom = view.viewport.from;
        const vpTo = view.viewport.to;
        const sel = view.state.selection.main;
        const readOnly = view.state.readOnly;
        const nextItems = new Map();

        for (const block of blocks) {
          if (isWidgetFenceLang(block.lang)) continue;
          if (block.to < vpFrom || block.from > vpTo) continue;

          // Locate rendered opening line element (skip if outside DOM viewport).
          let openEl = null;
          try {
            const dom = view.domAtPos(Math.min(block.from, view.state.doc.length));
            openEl = (dom.node.nodeType === 1 ? dom.node : dom.node.parentElement)?.closest('.cm-line');
          } catch (_err) {
            continue;
          }
          if (!openEl) continue;

          const openRect = openEl.getBoundingClientRect();
          if (openRect.width <= 0) continue;

          // Compute hover bounds across the full block height.
          let blockBottom = openRect.bottom;
          try {
            const closeDom = view.domAtPos(Math.min(block.to, view.state.doc.length));
            const closeEl = (closeDom.node.nodeType === 1 ? closeDom.node : closeDom.node.parentElement)?.closest('.cm-line');
            if (closeEl) blockBottom = closeEl.getBoundingClientRect().bottom;
          } catch (_err) {
            blockBottom = Math.max(blockBottom, scrollerRect.bottom);
          }

          let item = this.items.get(block.from);
          if (!item) {
            item = this.buildItem(block);
            this.layer.appendChild(item.anchor);
          } else {
            this.items.delete(block.from);
          }
          item.from = block.from;

          const top = openRect.top - scrollerRect.top + scroller.scrollTop + 4;
          const left = openRect.left - scrollerRect.left + scroller.scrollLeft;
          item.anchor.style.top = `${Math.round(top)}px`;
          item.anchor.style.left = `${Math.round(left)}px`;
          item.anchor.style.width = `${Math.round(openRect.width)}px`;

          item.rect = {
            left: openRect.left,
            right: openRect.right,
            top: openRect.top,
            bottom: blockBottom,
          };

          const label = languageLabel(block.lang);
          if (item.langText.textContent !== label) item.langText.textContent = label;
          item.langBtn.title = readOnly ? label : `Language: ${label} (click to change)`;
          item.langBtn.disabled = readOnly;

          const pref = getBlockPref(view.state, block.from);
          item.wrapBtn.classList.toggle('is-active', pref.wrap);
          item.wrapBtn.setAttribute('aria-pressed', String(pref.wrap));
          item.wrapBtn.title = pref.wrap ? 'Disable line wrap' : 'Enable line wrap';

          const cursorInBlock = sel.from <= block.to && sel.to >= block.from && view.hasFocus;
          item.pill.classList.toggle('is-active', cursorInBlock);
          item.pill.classList.toggle('is-menu-open', Boolean(this.openMenu && this.openMenu.from === block.from));

          const isCopied = this.copiedTimers.has(block.from);
          item.copyBtn.classList.toggle('is-copied', isCopied);

          nextItems.set(block.from, item);
        }

        // Remove stale items no longer in viewport.
        for (const [oldFrom, item] of this.items) {
          if (this.openMenu && this.openMenu.from === oldFrom) this.closeMenu(false);
          item.anchor.remove();
        }
        this.items = nextItems;
        this.updateHover();
      }

      destroy() {
        this.closeMenu(false);
        if (this.raf != null) cancelAnimationFrame(this.raf);
        for (const t of this.copiedTimers.values()) clearTimeout(t);
        this.copiedTimers.clear();
        this.view.scrollDOM.removeEventListener('scroll', this.onScroll);
        this.view.scrollDOM.removeEventListener('mousemove', this.onMouseMove);
        this.view.scrollDOM.removeEventListener('mouseleave', this.onMouseLeave);
        window.removeEventListener('resize', this.onResize);
        this.layer.remove();
      }
    }
  );
}
