// Bridge loaded inside sandboxed preview frames (Markdown/HTML notes).
// Kept as a static file, not inline: srcdoc frames inherit the app CSP
// (script-src 'self'), which blocks inline scripts. The per-frame token
// comes from the data-nd-token attribute on this script tag.
(function(){
  var me = document.currentScript;
  var TOKEN = me ? me.getAttribute("data-nd-token") : null;

  // ---- Math: comrak marks $…$, $$…$$ and ```math as [data-math-style]; KaTeX
  // (vendored next to this script) is loaded only when a page contains math.
  var KATEX_BASE = me && me.src ? new URL("vendor/katex/", me.src).href : null;
  var katexState = 0; // 0 idle, 1 loading, 2 ready, 3 failed
  var katexWaiters = [];
  var mathCache = new Map();
  function loadKatex(cb) {
    if (katexState === 2) return cb();
    if (katexState === 3 || !KATEX_BASE) return;
    katexWaiters.push(cb);
    if (katexState === 1) return;
    katexState = 1;
    var link = document.createElement("link");
    link.rel = "stylesheet";
    link.href = KATEX_BASE + "katex.inline.css";
    (document.head || document.documentElement).appendChild(link);
    var sc = document.createElement("script");
    sc.src = KATEX_BASE + "katex.min.js";
    sc.onload = function() {
      katexState = window.katex ? 2 : 3;
      var w = katexWaiters; katexWaiters = [];
      if (katexState === 2) for (var i = 0; i < w.length; i++) w[i]();
    };
    sc.onerror = function() { katexState = 3; katexWaiters = []; mathDone(); };
    (document.head || document.documentElement).appendChild(sc);
  }
  // The page hides formulas until they are typeset, so their source doesn't flash first.
  function mathDone() { document.documentElement.setAttribute("data-nd-math-done", ""); }
  setTimeout(mathDone, 2500);
  function renderMath(after) {
    var els = document.querySelectorAll("[data-math-style]:not([data-nd-math])");
    if (!els.length) { if (after) after(); return; }
    if (katexState === 3 || !KATEX_BASE) mathDone();
    loadKatex(function() {
      for (var i = 0; i < els.length; i++) {
        var el = els[i];
        var tex = el.textContent;
        var display = el.getAttribute("data-math-style") === "display";
        var key = (display ? "D" : "I") + tex;
        var html = mathCache.get(key);
        if (html == null) {
          try { html = window.katex.renderToString(tex, { displayMode: display, throwOnError: false, output: "htmlAndMathml" }); }
          catch (e) { continue; }
          if (mathCache.size > 800) mathCache.clear();
          mathCache.set(key, html);
        }
        var host = el;
        // ```math blocks arrive as <pre><code data-math-style>: render them as a plain block.
        if (el.tagName === "CODE" && el.parentElement && el.parentElement.tagName === "PRE") {
          host = document.createElement("div");
          host.className = "nd-math-block";
          el.parentElement.replaceWith(host);
        }
        host.innerHTML = html;
        host.setAttribute("data-nd-math", "1");
      }
      mathDone();
      if (after) after();
    });
  }
  renderMath();

  if (!TOKEN) return;
  var suppressScroll = false;
  var suppressTimer = null;
  var scrollRaf = null;
  var lastQuery = "";
  var hits = [];
  var activeIdx = -1;

  function maxScroll() {
    return Math.max(0, document.documentElement.scrollHeight - window.innerHeight);
  }
  function clearMarks() {
    if (!hits.length) {
      var stray = document.querySelectorAll("mark.nd-find-hit");
      for (var s = 0; s < stray.length; s++) {
        var st = stray[s];
        st.replaceWith(document.createTextNode(st.textContent));
      }
      hits = [];
      activeIdx = -1;
      document.body && document.body.normalize();
      return;
    }
    for (var i = 0; i < hits.length; i++) {
      var m = hits[i];
      if (m.parentNode) m.replaceWith(document.createTextNode(m.textContent));
    }
    hits = [];
    activeIdx = -1;
    document.body && document.body.normalize();
  }
  function postCount() {
    try {
      window.parent.postMessage({ nd: true, type: "find-count", token: TOKEN, current: hits.length ? activeIdx + 1 : 0, total: hits.length }, "*");
    } catch (e) {}
  }
  function setActive(idx, doScroll) {
    if (!hits.length) { activeIdx = -1; return; }
    if (activeIdx >= 0 && hits[activeIdx]) hits[activeIdx].classList.remove("nd-find-active");
    activeIdx = ((idx % hits.length) + hits.length) % hits.length;
    var el = hits[activeIdx];
    el.classList.add("nd-find-active");
    if (doScroll) {
      try { el.scrollIntoView({ behavior: "smooth", block: "center" }); } catch (e) {}
    }
  }
  function runFind(query, forward, again, preserveActive) {
    var q = String(query || "");
    if (!q) {
      lastQuery = "";
      clearMarks();
      postCount();
      return;
    }
    if (again && q === lastQuery && hits.length) {
      setActive(activeIdx + (forward ? 1 : -1), true);
      postCount();
      return;
    }
    var prevIdx = activeIdx;
    clearMarks();
    lastQuery = q;
    var ql = q.toLowerCase();
    var body = document.body;
    if (!body) { postCount(); return; }
    var walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT, {
      acceptNode: function(node) {
        var p = node.parentElement;
        if (!p) return NodeFilter.FILTER_REJECT;
        var tag = p.tagName;
        if (tag === "SCRIPT" || tag === "STYLE" || tag === "NOSCRIPT" || tag === "TEXTAREA" || tag === "INPUT") return NodeFilter.FILTER_REJECT;
        // KaTeX keeps a hidden MathML copy of each formula; search only the visible one.
        if (p.closest && p.closest(".katex-mathml")) return NodeFilter.FILTER_REJECT;
        return node.nodeValue && node.nodeValue.toLowerCase().indexOf(ql) !== -1 ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP;
      }
    });
    var nodes = [];
    var n;
    while ((n = walker.nextNode())) nodes.push(n);
    var qlLen = q.length;
    for (var i = 0; i < nodes.length; i++) {
      var tn = nodes[i];
      var txt = tn.nodeValue;
      var low = txt.toLowerCase();
      var pos = low.indexOf(ql);
      if (pos === -1) continue;
      var frag = document.createDocumentFragment();
      var last = 0;
      while (pos !== -1) {
        if (pos > last) frag.appendChild(document.createTextNode(txt.slice(last, pos)));
        var mk = document.createElement("mark");
        mk.className = "nd-find-hit";
        mk.textContent = txt.slice(pos, pos + qlLen);
        frag.appendChild(mk);
        hits.push(mk);
        last = pos + qlLen;
        pos = low.indexOf(ql, last);
      }
      if (last < txt.length) frag.appendChild(document.createTextNode(txt.slice(last)));
      tn.parentNode.replaceChild(frag, tn);
    }
    if (hits.length) {
      var nextIdx = preserveActive && prevIdx >= 0 ? Math.min(prevIdx, hits.length - 1) : (forward ? 0 : hits.length - 1);
      setActive(nextIdx, !preserveActive);
    }
    postCount();
  }
  function send(msg) {
    msg.nd = true;
    msg.token = TOKEN;
    try { window.parent.postMessage(msg, "*"); } catch (e) {}
  }

  // ---- Markdown notes only: links, task checkboxes, embeds and source lines. The frame can't
  // open anything itself; it tells the app what was clicked.
  var MD = document.documentElement.hasAttribute("data-nd-md");
  function headingFor(name) {
    var want = String(name).trim().toLowerCase();
    var byId = document.getElementById(name) || document.getElementById("fn-" + name);
    if (byId) return byId;
    var hs = document.querySelectorAll("h1, h2, h3, h4, h5, h6");
    for (var i = 0; i < hs.length; i++) if (hs[i].textContent.trim().toLowerCase() === want) return hs[i];
    return null;
  }
  function scrollToName(name) {
    var el = headingFor(name);
    if (el) (el.closest("h1, h2, h3, h4, h5, h6") || el).scrollIntoView({ behavior: "smooth", block: "start" });
  }
  function wireNote() {
    if (!MD) return;
    if (document.documentElement.hasAttribute("data-nd-tasks")) {
      var boxes = document.querySelectorAll("input.nd-task");
      for (var i = 0; i < boxes.length; i++) boxes[i].disabled = false;
    }
    var links = {}, embeds = {}, k;
    var els = document.querySelectorAll("a[data-wikilink], a[data-embed]");
    for (k = 0; k < els.length; k++) {
      var w = els[k].getAttribute("data-wikilink"), em = els[k].getAttribute("data-embed");
      if (w && w[0] !== "#") links[w] = 1;
      if (em) embeds[em] = 1;
    }
    links = Object.keys(links);
    embeds = Object.keys(embeds);
    if (links.length) send({ type: "links", list: links });
    if (embeds.length) send({ type: "embeds", list: embeds });
  }
  function fillEmbeds(items) {
    var els = document.querySelectorAll("a[data-embed]");
    for (var i = 0; i < els.length; i++) {
      var a = els[i], target = a.getAttribute("data-embed");
      if (!Object.prototype.hasOwnProperty.call(items, target)) continue;
      var box = document.createElement("span");
      box.className = "nd-embed";
      box.setAttribute("data-embed", target);
      box.innerHTML = items[target];
      // ![[image.png|300]] sets the width, ![[image.png|text]] the description.
      var img = box.querySelector("img.nd-embed-img"), label = a.textContent.trim();
      if (img && label !== target) {
        if (/^\d{1,4}(x\d{1,4})?$/.test(label)) img.style.width = parseInt(label, 10) + "px";
        else img.alt = label;
      }
      a.replaceWith(box);
    }
    renderMath();
    postSize();
  }
  if (MD) {
    document.addEventListener("click", function(e) {
      var t = e.target;
      if (!t || !t.closest) return;
      var a = t.closest("a[href], [data-embed]");
      if (!a) return;
      var wiki = a.getAttribute("data-wikilink") || a.getAttribute("data-embed");
      if (wiki) {
        if (a.hasAttribute("data-embed") && t.closest("a[href]") !== a && !t.closest("header, img, .nd-embed-missing")) return;
        e.preventDefault();
        if (wiki[0] === "#") scrollToName(wiki.slice(1));
        else send({ type: "open-wiki", target: wiki });
        return;
      }
      var href = a.getAttribute("href") || "";
      e.preventDefault();
      if (href[0] === "#") {
        var id = href.slice(1);
        try { id = decodeURIComponent(id); } catch (err) {}
        scrollToName(id);
      } else if (/^(https?|mailto|tel):/i.test(href)) {
        send({ type: "open-url", target: a.href });
      } else if (href && !/^[a-z][a-z0-9+.-]*:/i.test(href)) {
        send({ type: "open-path", target: href });
      }
    });
    document.addEventListener("change", function(e) {
      var b = e.target;
      if (!b || !b.classList || !b.classList.contains("nd-task")) return;
      send({ type: "toggle-task", line: Number(b.getAttribute("data-line")) || 0, checked: b.checked });
    });
  }
  function sourceSpan(el) {
    var m = /^(\d+):\d+-(\d+):/.exec(el.getAttribute("data-sourcepos") || "");
    return m ? [Number(m[1]), Number(m[2])] : null;
  }
  // Source line (with a fraction) at the top of the window; 0 when the page has no line marks.
  function topLine() {
    var els = document.querySelectorAll("[data-sourcepos]"), best = 0;
    for (var i = 0; i < els.length; i++) {
      var r = els[i].getBoundingClientRect(), s = sourceSpan(els[i]);
      if (!s || r.height <= 0) continue;
      if (r.top > 0) { if (!best) best = s[0]; break; }
      if (r.bottom > 0) best = s[0] + (-r.top / r.height) * (s[1] - s[0] + 1);
    }
    return best;
  }
  function scrollToLine(line) {
    var els = document.querySelectorAll("[data-sourcepos]"), hit = null, span = null;
    for (var i = 0; i < els.length; i++) {
      var s = sourceSpan(els[i]);
      if (!s) continue;
      if (s[0] > line) break;
      if (!hit || s[1] >= line || s[0] >= span[0]) { hit = els[i]; span = s; }
    }
    if (!hit || line <= 1) { window.scrollTo(0, 0); return; }
    var r = hit.getBoundingClientRect();
    window.scrollTo(0, window.scrollY + r.top + r.height * Math.min(1, (line - span[0]) / (span[1] - span[0] + 1)));
  }

  function setSuppress() {
    suppressScroll = true;
    clearTimeout(suppressTimer);
    suppressTimer = setTimeout(function(){ suppressScroll = false; }, 100);
  }
  var lastPostedHeight = -1;
  var sizeRaf = null;
  function postSize() {
    if (sizeRaf) return;
    sizeRaf = requestAnimationFrame(function() {
      sizeRaf = null;
      var de = document.documentElement;
      var body = document.body;
      var h = Math.ceil(Math.max(de ? de.scrollHeight : 0, body ? body.scrollHeight : 0));
      if (h === lastPostedHeight || h <= 0) return;
      lastPostedHeight = h;
      try {
        window.parent.postMessage({ nd: true, type: "size", token: TOKEN, height: h }, "*");
      } catch (e) {}
    });
  }
  if (typeof ResizeObserver !== "undefined" && document.documentElement) {
    try {
      var ro = new ResizeObserver(function() { postSize(); });
      ro.observe(document.documentElement);
    } catch (e) {}
  }
  window.addEventListener("load", postSize);
  postSize();

  window.addEventListener("scroll", function() {
    if (suppressScroll || scrollRaf) return;
    scrollRaf = requestAnimationFrame(function() {
      scrollRaf = null;
      var ms = maxScroll();
      var ratio = ms > 0 ? window.scrollY / ms : 0;
      send({ type: "scroll", ratio: ratio, line: MD ? topLine() : 0 });
    });
  }, { passive: true });

  // App shortcuts pressed while this page has the focus: the app decides what they do.
  window.addEventListener("keydown", function(e) {
    if (e.defaultPrevented || e.repeat && e.key === "Escape") return;
    if (!(e.ctrlKey || e.metaKey || e.altKey || /^(Escape|F\d+)$/.test(e.key))) return;
    if (/^(Control|Shift|Alt|Meta)$/.test(e.key)) return;
    try {
      window.parent.postMessage({ nd: true, type: "key", token: TOKEN, key: e.key, code: e.code, ctrl: e.ctrlKey || e.metaKey, shift: e.shiftKey, alt: e.altKey }, "*");
    } catch (err) {}
  });

  window.addEventListener("message", function(e) {
    if (e.source !== window.parent) return;
    var d = e.data;
    if (!d || d.nd !== true || d.token !== TOKEN) return;
    if (d.type === "html") {
      var prevY = window.scrollY;
      hits = [];
      document.body.innerHTML = d.html;
      wireNote();
      var restore = function() {
        if (d.scrollRatio != null) {
          setSuppress();
          window.scrollTo(0, d.scrollRatio * maxScroll());
        } else {
          setSuppress();
          window.scrollTo(0, prevY);
        }
        if (lastQuery) runFind(lastQuery, true, false, true);
        postSize();
      };
      restore();
      // Math changes heights, so restore the scroll position again once it is typeset.
      renderMath(restore);
    } else if (d.type === "theme") {
      document.documentElement.dataset.theme = d.theme;
      // Custom theme colours for the Markdown page (validated by the app; checked again here).
      var keys = ["bg", "fg", "muted", "border", "code", "link", "accent"];
      var rs = document.documentElement.style;
      for (var ki = 0; ki < keys.length; ki++) {
        var v = d.vars && d.vars[keys[ki]];
        if (typeof v === "string" && v.length <= 64 && /^(#[0-9a-f]{3,8}|(rgb|hsl)a?\([0-9a-z.,%\/ -]+\)|[a-z]+)$/i.test(v) && !/url|var|calc|expression/i.test(v)) rs.setProperty("--" + keys[ki], v);
        else rs.removeProperty("--" + keys[ki]);
      }
    } else if (d.type === "css") {
      var st = document.getElementById("nd-md-css");
      if (st) st.textContent = d.css;
    } else if (d.type === "base") {
      var b = document.querySelector("base");
      if (b) b.setAttribute("href", d.href);
      else if (document.head) {
        b = document.createElement("base");
        b.setAttribute("href", d.href);
        document.head.insertBefore(b, document.head.firstChild);
      }
    } else if (d.type === "links") {
      var as = document.querySelectorAll("a[data-wikilink]");
      for (var li = 0; li < as.length; li++) {
        var gone = (d.missing || []).indexOf(as[li].getAttribute("data-wikilink")) !== -1;
        as[li].classList.toggle("missing", gone);
        if (gone) as[li].title = "No such note yet. Click to create it.";
      }
    } else if (d.type === "embeds") {
      fillEmbeds(d.items || {});
    } else if (d.type === "wide") {
      document.documentElement.toggleAttribute("data-nd-wide", !!d.on);
    } else if (d.type === "scroll-line") {
      setSuppress();
      scrollToLine(d.line);
      // Images and formulas above can still change heights.
      renderMath(function() { setSuppress(); scrollToLine(d.line); });
    } else if (d.type === "scroll-ratio") {
      setSuppress();
      window.scrollTo(0, d.ratio * maxScroll());
    } else if (d.type === "scroll-heading") {
      var hs = document.querySelectorAll("h1, h2, h3, h4");
      var target = null;
      if (typeof d.target === "number") target = hs[d.target];
      else if (d.target) target = document.getElementById(String(d.target)) || hs[d.index];
      if (!target && d.index != null) target = hs[d.index];
      // comrak puts the id on an empty <a class="anchor"> inside the heading.
      if (target && target.closest) target = target.closest("h1, h2, h3, h4, h5, h6") || target;
      if (target) {
        setSuppress();
        target.scrollIntoView({ behavior: "smooth", block: "start" });
      }
    } else if (d.type === "find") {
      runFind(d.query, d.forward !== false, !!d.again, false);
    } else if (d.type === "clear-find") {
      lastQuery = "";
      clearMarks();
      postCount();
    }
  });
  wireNote();
})();
