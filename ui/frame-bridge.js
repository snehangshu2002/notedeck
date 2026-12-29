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

  // ---- Tabs: `div.nd-tabs` holds a <details> for each tab. Without a script they stay toggles;
  // here one is shown at a time, picked from a tab strip. Printing shows all of them (the sheet
  // does that), with their names as headings.
  var tabsSeq = 0;
  var shownTabs = [];
  function tabPanes(group) {
    return Array.prototype.filter.call(group.children, function(c) { return c.tagName === "DETAILS"; });
  }
  function selectTab(group, index) {
    var panes = tabPanes(group), list = group.querySelector(":scope > .nd-tablist");
    for (var i = 0; i < panes.length; i++) {
      panes[i].classList.toggle("nd-tab-on", i === index);
      var tab = list.children[i];
      tab.setAttribute("aria-selected", String(i === index));
      tab.tabIndex = i === index ? 0 : -1;
    }
    shownTabs[Number(group.getAttribute("data-nd-tabs"))] = index;
  }
  function wireTabs() {
    // Notes only: an HTML note may use the class for something of its own.
    if (TOKEN && !document.documentElement.hasAttribute("data-nd-md")) return;
    var groups = document.querySelectorAll("div.nd-tabs");
    for (var g = 0; g < groups.length; g++) (function(group, at) {
      var panes = tabPanes(group);
      if (!panes.length || group.classList.contains("nd-tabs-on")) return;
      var list = document.createElement("div");
      list.className = "nd-tablist";
      list.setAttribute("role", "tablist");
      panes.forEach(function(pane, i) {
        var summary = pane.querySelector(":scope > summary");
        var tab = document.createElement("button");
        tab.type = "button";
        tab.setAttribute("role", "tab");
        tab.id = "nd-tab-" + (++tabsSeq);
        tab.textContent = (summary && summary.textContent.trim()) || "Untitled";
        pane.id = pane.id || tab.id + "-panel";
        pane.setAttribute("role", "tabpanel");
        pane.setAttribute("aria-labelledby", tab.id);
        tab.setAttribute("aria-controls", pane.id);
        pane.open = true;
        tab.addEventListener("click", function() { selectTab(group, i); postSize(); });
        tab.addEventListener("keydown", function(e) {
          var to = { ArrowLeft: (i + panes.length - 1) % panes.length, ArrowRight: (i + 1) % panes.length, Home: 0, End: panes.length - 1 }[e.key];
          if (to === undefined) return;
          e.preventDefault();
          selectTab(group, to);
          list.children[to].focus();
          postSize();
        });
        list.appendChild(tab);
      });
      group.insertBefore(list, group.firstChild);
      group.setAttribute("data-nd-tabs", String(at));
      group.classList.add("nd-tabs-on");
      selectTab(group, Math.min(shownTabs[at] || 0, panes.length - 1));
    })(groups[g], g);
  }
  // Show the tabs that hold `el`, before it is scrolled to.
  function revealTabs(el) {
    for (var pane = el && el.closest && el.closest(".nd-tabs-on > details"); pane;
         pane = pane.parentElement.closest(".nd-tabs-on > details")) {
      selectTab(pane.parentElement, tabPanes(pane.parentElement).indexOf(pane));
    }
  }

  // ---- Diagrams: ```mermaid blocks arrive as div.nd-mermaid holding their source. Mermaid
  // (vendored next to this script) is loaded only when a page has one. The source is untrusted:
  // strict mode, and keys that a diagram's own %%{init}%% or front matter may not change.
  var MERMAID_URL = me && me.src ? new URL("vendor/mermaid/mermaid.min.js", me.src).href : null;
  var MMD_MAX_TEXT = 20000, MMD_MAX_EDGES = 300, MMD_MAX_BLOCKS = 60, MMD_MAX_SVG = 3 * 1024 * 1024;
  var MMD_SECURE = ["secure", "securityLevel", "startOnLoad", "maxTextSize", "maxEdges", "suppressErrorRendering",
    "htmlLabels", "dompurifyConfig", "themeCSS", "fontFamily", "altFontFamily"];
  var mermaidState = 0, mermaidWaiters = [];
  var mmdCache = new Map(), mmdSeq = 0, mmdTheme = "", mmdQueue = Promise.resolve();
  function loadMermaid() {
    return new Promise(function(done) {
      if (mermaidState === 2 || mermaidState === 3 || !MERMAID_URL) return done();
      mermaidWaiters.push(done);
      if (mermaidState === 1) return;
      mermaidState = 1;
      var sc = document.createElement("script");
      var end = function() {
        mermaidState = window.mermaid ? 2 : 3;
        var w = mermaidWaiters; mermaidWaiters = [];
        for (var i = 0; i < w.length; i++) w[i]();
      };
      sc.onload = end;
      sc.onerror = end;
      sc.src = MERMAID_URL;
      (document.head || document.documentElement).appendChild(sc);
    });
  }
  function drawSvg(source, theme) {
    if (mermaidState !== 2) return Promise.resolve({ error: "Mermaid could not be loaded." });
    if (source.length > MMD_MAX_TEXT) return Promise.resolve({ error: "The diagram is too large." });
    if (mmdTheme !== theme) {
      mmdTheme = theme;
      window.mermaid.initialize({ startOnLoad: false, securityLevel: "strict", theme: theme,
        htmlLabels: false, flowchart: { htmlLabels: false }, maxTextSize: MMD_MAX_TEXT,
        maxEdges: MMD_MAX_EDGES, suppressErrorRendering: true, secure: MMD_SECURE });
    }
    var id = "nd-mmd-" + (++mmdSeq);
    var cleanup = function() {
      var left = [document.getElementById(id), document.getElementById("d" + id), document.getElementById("i" + id)];
      for (var i = 0; i < left.length; i++) if (left[i] && !left[i].closest(".nd-mermaid-svg")) left[i].remove();
    };
    var timer;
    var slow = new Promise(function(done) { timer = setTimeout(function() { done({ error: "Drawing took too long." }); }, 10000); });
    var run = Promise.resolve().then(function() { return window.mermaid.render(id, source); }).then(function(r) {
      return r.svg.length > MMD_MAX_SVG ? { error: "The diagram is too large." } : { svg: r.svg };
    });
    return Promise.race([run, slow]).catch(function(e) {
      return { error: String((e && e.message) || e).split("\n")[0].slice(0, 200) };
    }).then(function(r) { clearTimeout(timer); cleanup(); return r; });
  }
  // The finished <svg> with a real size (Mermaid says width="100%").
  function sizedSvg(holder) {
    var svg = holder.querySelector("svg");
    if (!svg) return null;
    var box = (svg.getAttribute("viewBox") || "").split(/[\s,]+/).map(Number);
    var w = box.length === 4 && box[2] > 0 ? Math.ceil(box[2]) : Math.ceil(svg.getBoundingClientRect().width) || 600;
    var h = box.length === 4 && box[3] > 0 ? Math.ceil(box[3]) : Math.ceil(svg.getBoundingClientRect().height) || 400;
    var copy = svg.cloneNode(true);
    copy.setAttribute("width", w);
    copy.setAttribute("height", h);
    copy.style.maxWidth = "";
    copy.setAttribute("xmlns", "http://www.w3.org/2000/svg");
    return { text: new XMLSerializer().serializeToString(copy), width: w, height: h };
  }
  function blockSource(el) {
    if (el.ndSource == null) el.ndSource = el.textContent;
    return el.ndSource;
  }
  function showSource(el, source, message) {
    el.textContent = "";
    var note = document.createElement("p");
    note.className = "nd-mermaid-error";
    note.textContent = "Diagram not drawn: " + message;
    var pre = document.createElement("pre");
    pre.className = "nd-mermaid-src";
    var code = document.createElement("code");
    code.textContent = source;
    pre.appendChild(code);
    el.appendChild(note);
    el.appendChild(pre);
  }
  // `still`: the page is for export or printing, so diagrams become plain images.
  function paint(el, source, r, still) {
    if (r.error) return showSource(el, source, r.error);
    var holder = document.createElement("div");
    holder.className = "nd-mermaid-svg";
    holder.innerHTML = r.svg;
    el.textContent = "";
    el.appendChild(holder);
    if (still) {
      var s = sizedSvg(holder);
      if (!s) return showSource(el, source, "Mermaid gave no picture.");
      var img = document.createElement("img");
      img.className = "nd-diagram";
      img.alt = "Diagram";
      img.width = s.width;
      img.height = s.height;
      img.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(s.text);
      el.replaceChild(img, holder);
    } else if (TOKEN) {
      var btn = document.createElement("button");
      btn.type = "button";
      btn.className = "nd-mermaid-menu";
      btn.textContent = "Copy or save";
      btn.addEventListener("click", function(e) {
        e.preventDefault();
        e.stopPropagation();
        var s = sizedSvg(holder), at = btn.getBoundingClientRect();
        if (s) send({ type: "diagram", svg: s.text, x: at.left, y: at.bottom });
      });
      el.appendChild(btn);
    }
  }
  // Let the page breathe between diagrams. Not with setTimeout: WebKit slows the timers of a
  // frame that is off screen (export and print) to one a second.
  function pause() {
    return new Promise(function(done) {
      var c = new MessageChannel();
      c.port1.onmessage = function() { done(); };
      c.port2.postMessage(0);
    });
  }
  // Draw every diagram not yet drawn in the current theme, one after another. A failed one
  // shows its message and source; the others still come.
  function renderMermaid(after, still) {
    var run = function() {
      var all = document.querySelectorAll("div.nd-mermaid");
      if (!all.length) return;
      var theme = document.documentElement.getAttribute("data-theme") === "dark" ? "dark" : "default";
      return loadMermaid().then(function() {
        var seen = {}, chain = Promise.resolve();
        Array.prototype.forEach.call(all, function(el, i) {
          var source = blockSource(el);
          if (el.ndTheme === theme) return;
          // Equal diagrams get their own SVG: the ids inside must differ.
          var n = seen[source] = (seen[source] || 0) + 1;
          var key = theme + "\n" + n + "\n" + source;
          chain = chain.then(function() {
            if (!el.isConnected) return;
            if (i >= MMD_MAX_BLOCKS) { el.ndTheme = theme; return showSource(el, source, "Too many diagrams in one page."); }
            var hit = mmdCache.get(key);
            var got = hit ? Promise.resolve(hit) : pause()
              .then(function() { return drawSvg(source, theme); });
            return got.then(function(r) {
              if (mmdCache.size > 100) mmdCache.clear();
              mmdCache.set(key, r);
              el.ndTheme = theme;
              paint(el, source, r, still);
              postSize();
            });
          });
        });
        return chain.then(function() { if (after) after(); });
      });
    };
    mmdQueue = mmdQueue.then(run).catch(function() {});
    return mmdQueue;
  }
  // ---- Code blocks: wrap fenced code `<pre class="nd-hl">` with a floating top-right toolbar
  // (language label, Copy button, Wrap toggle). All wiring stays in this external script (no
  // inline handlers or inline scripts) so NOTE_CSP stays clean.
  var CODE_LANG_NAMES = {
    js: "JavaScript", mjs: "JavaScript", cjs: "JavaScript", javascript: "JavaScript", jsx: "JSX",
    ts: "TypeScript", mts: "TypeScript", cts: "TypeScript", typescript: "TypeScript", tsx: "TSX",
    py: "Python", python: "Python", pyw: "Python",
    rs: "Rust", rust: "Rust",
    json: "JSON", jsonc: "JSONC",
    yml: "YAML", yaml: "YAML",
    toml: "TOML",
    sh: "Bash", bash: "Bash", zsh: "Zsh", shell: "Shell", console: "Shell",
    ps1: "PowerShell", pwsh: "PowerShell", powershell: "PowerShell",
    sql: "SQL",
    html: "HTML", htm: "HTML", xhtml: "XHTML", xml: "XML", svg: "SVG",
    css: "CSS", scss: "SCSS", less: "Less",
    go: "Go", golang: "Go",
    c: "C", h: "C", cpp: "C++", cc: "C++", cxx: "C++", hpp: "C++", hh: "C++", hxx: "C++", "c++": "C++",
    java: "Java",
    cs: "C#", csharp: "C#", "c#": "C#",
    rb: "Ruby", ruby: "Ruby",
    php: "PHP",
    swift: "Swift",
    kt: "Kotlin", kotlin: "Kotlin",
    r: "R",
    lua: "Lua",
    md: "Markdown", markdown: "Markdown", mdown: "Markdown", mkd: "Markdown",
    diff: "Diff", patch: "Patch",
    dockerfile: "Dockerfile", docker: "Dockerfile",
    ini: "INI", cfg: "INI", conf: "Config",
    graphql: "GraphQL", gql: "GraphQL",
    tex: "LaTeX", latex: "LaTeX",
    plain: "Plain text", plaintext: "Plain text", text: "Plain text", txt: "Plain text"
  };
  var SVG_NS = "http://www.w3.org/2000/svg";
  function makeSvgIcon(paths) {
    var svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    for (var i = 0; i < paths.length; i++) {
      var p = document.createElementNS(SVG_NS, "path");
      p.setAttribute("d", paths[i]);
      svg.appendChild(p);
    }
    return svg;
  }
  function codeLangLabel(pre, code) {
    var raw = pre.getAttribute("data-lang") || pre.getAttribute("lang") || "";
    if (!raw && code && code.className) {
      var m = /(?:^|\s)language-([^\s]+)/.exec(code.className);
      if (m) raw = m[1];
    }
    raw = String(raw || "").trim();
    if (!raw) return "Plain text";
    var low = raw.toLowerCase();
    return Object.prototype.hasOwnProperty.call(CODE_LANG_NAMES, low) ? CODE_LANG_NAMES[low] : raw;
  }
  function copyText(text, done) {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      navigator.clipboard.writeText(text).then(function() { done(true); }, function() { fallbackCopy(text, done); });
    } else {
      fallbackCopy(text, done);
    }
  }
  function fallbackCopy(text, done) {
    var ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.top = "-9999px";
    ta.style.left = "-9999px";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    var sel = document.getSelection();
    var saved = sel && sel.rangeCount ? sel.getRangeAt(0) : null;
    ta.select();
    var ok = false;
    try { ok = document.execCommand("copy"); } catch (e) {}
    ta.remove();
    if (saved && sel) {
      try { sel.removeAllRanges(); sel.addRange(saved); } catch (e) {}
    }
    done(ok);
  }
  function wireCodeBlocks() {
    var pres = document.querySelectorAll("pre.nd-hl");
    for (var i = 0; i < pres.length; i++) (function(pre) {
      if (pre.parentElement && pre.parentElement.classList.contains("nd-code-block")) return;
      if (pre.closest && pre.closest(".nd-mermaid, .nd-html-live, .nd-embed-card")) return;
      var code = pre.querySelector(":scope > code");
      if (code && code.hasAttribute("data-math-style")) return;

      var wrap = document.createElement("div");
      wrap.className = "nd-code-block";

      var bar = document.createElement("div");
      bar.className = "nd-code-toolbar";
      bar.setAttribute("role", "toolbar");
      bar.setAttribute("aria-label", "Code block actions");

      var langEl = document.createElement("span");
      langEl.className = "nd-code-lang";
      langEl.textContent = codeLangLabel(pre, code);

      var wrapBtn = document.createElement("button");
      wrapBtn.type = "button";
      wrapBtn.className = "nd-code-btn nd-code-wrap";
      wrapBtn.setAttribute("aria-pressed", "false");
      wrapBtn.title = "Toggle line wrap";
      wrapBtn.appendChild(makeSvgIcon(["M3 6h18", "M3 12h15a3 3 0 1 1 0 6h-4", "M16 16l-2 2 2 2", "M3 18h7"]));
      var wrapLabel = document.createElement("span");
      wrapLabel.textContent = "Wrap";
      wrapBtn.appendChild(wrapLabel);
      wrapBtn.addEventListener("click", function(e) {
        e.preventDefault();
        e.stopPropagation();
        var on = wrap.classList.toggle("is-wrapped");
        wrapBtn.classList.toggle("is-active", on);
        wrapBtn.setAttribute("aria-pressed", String(on));
        if (TOKEN) postSize();
      });

      var copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "nd-code-btn nd-code-copy";
      copyBtn.title = "Copy code";
      var copyIcon = makeSvgIcon(["M9 9h10a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2Z", "M5 15H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v1"]);
      var checkIcon = makeSvgIcon(["M20 6L9 17l-5-5"]);
      var copyLabel = document.createElement("span");
      copyLabel.textContent = "Copy";
      copyBtn.appendChild(copyIcon);
      copyBtn.appendChild(copyLabel);
      var resetTimer = null;
      copyBtn.addEventListener("click", function(e) {
        e.preventDefault();
        e.stopPropagation();
        var text = (code || pre).textContent || "";
        copyText(text, function(ok) {
          if (!ok) return;
          copyBtn.classList.add("is-copied");
          copyBtn.replaceChild(checkIcon, copyBtn.firstChild);
          copyLabel.textContent = "Copied";
          clearTimeout(resetTimer);
          resetTimer = setTimeout(function() {
            copyBtn.classList.remove("is-copied");
            if (copyBtn.firstChild !== copyIcon) copyBtn.replaceChild(copyIcon, copyBtn.firstChild);
            copyLabel.textContent = "Copy";
          }, 1600);
        });
      });

      bar.appendChild(langEl);
      bar.appendChild(wrapBtn);
      bar.appendChild(copyBtn);

      pre.parentNode.insertBefore(wrap, pre);
      wrap.appendChild(bar);
      wrap.appendChild(pre);
    })(pres[i]);
  }

  // A page opened by `?render=md` has no token and no app to talk to: only draw.
  if (!TOKEN) { wireTabs(); wireCodeBlocks(); renderMermaid(); return; }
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
    if (doScroll) revealTabs(el);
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
        // A <mark> inside a drawing would break it, and toolbar buttons shouldn't match find.
        if (p.closest && p.closest("svg, .nd-mermaid-menu, .nd-code-toolbar")) return NodeFilter.FILTER_REJECT;
        // A tab's name is found on its tab, not in the heading that only paper shows.
        if (p.tagName === "SUMMARY" && p.parentElement && p.parentElement.parentElement && p.parentElement.parentElement.classList.contains("nd-tabs-on")) return NodeFilter.FILTER_REJECT;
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
    if (!el) return;
    var target = el.closest("h1, h2, h3, h4, h5, h6") || el;
    // A heading inside a folded toggle can't be scrolled to: open the toggles around it.
    for (var d = target.closest("details"); d; d = d.parentElement && d.parentElement.closest("details")) {
      var head = d.querySelector(":scope > summary");
      if (!head || !head.contains(target)) d.open = true;
    }
    revealTabs(target);
    target.scrollIntoView({ behavior: "smooth", block: "start" });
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
  // ---- Comments of a Markdown note: the app says which words were commented; they are looked
  // for in the text that is drawn and wrapped. Nothing is changed for the ones not found (the
  // editor is what says that a text is gone).
  var comments = [], activeComment = null;
  function unmarkComments() {
    var spans = document.querySelectorAll("span[data-nd-comment]");
    for (var i = 0; i < spans.length; i++) {
      var p = spans[i].parentNode;
      while (spans[i].firstChild) p.insertBefore(spans[i].firstChild, spans[i]);
      p.removeChild(spans[i]);
      p.normalize();
    }
    var blocks = document.querySelectorAll(".nd-comment-block");
    for (var b = 0; b < blocks.length; b++) {
      blocks[b].classList.remove("nd-comment-block", "is-active");
      blocks[b].removeAttribute("data-nd-comment-block");
    }
  }
  function shownText() {
    var walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, null);
    var text = "", at = [], node;
    while ((node = walker.nextNode())) {
      if (node.parentElement.closest("script, style, .nd-tablist, .nd-synced-bar, .nd-code-toolbar")) continue;
      for (var i = 0; i < node.data.length; i++) {
        var space = /\s/.test(node.data[i]);
        if (space && (!text || text[text.length - 1] === " ")) continue;
        text += space ? " " : node.data[i];
        at.push([node, i]);
      }
    }
    return { text: text, at: at };
  }
  // Of the places with the words, the one whose surroundings and place fit best.
  function findWords(text, a) {
    var best = -1, bestScore = 0, count = 0;
    for (var i = text.indexOf(a.quote); i >= 0 && count < 500; i = text.indexOf(a.quote, i + 1), count++) {
      var b = 0, after = 0, end = i + a.quote.length;
      while (b < a.before.length && b < i && text[i - 1 - b] === a.before[a.before.length - 1 - b]) b++;
      while (after < a.after.length && text[end + after] === a.after[after]) after++;
      var score = b + after - Math.min(1, Math.abs(i - a.pos) / 100000);
      if (best < 0 || score > bestScore) { best = i; bestScore = score; }
    }
    // A short word without anything around it that fits is not taken for the commented one.
    if (best >= 0 && count > 1 && bestScore < 6 && a.quote.length < 32) return -1;
    return best;
  }
  function markComments() {
    if (!MD) return;
    unmarkComments();
    var places = [];
    for (var c = 0; c < comments.length; c++) {
      var item = comments[c], a = item.anchor || {};
      if (a.kind === "page") { places.push({ id: item.id, pos: 0 }); continue; }
      if (!a.quote) continue;
      var shown = shownText();
      var i = findWords(shown.text, a);
      if (i < 0) continue;
      places.push({ id: item.id, pos: i });
      var active = item.id === activeComment;
      if (item.resolved && !active) continue;
      if (a.kind === "block") {
        // The whole table or quote, not the cell or line its first words are in.
        var at = shown.at[i][0].parentElement;
        var el = at.closest("table") || at.closest("blockquote, pre, .nd-callout") || at.closest("li, p, h1, h2, h3, h4, h5, h6, summary")
          || at.closest("[data-sourcepos]");
        if (el) {
          el.classList.add("nd-comment-block");
          el.classList.toggle("is-active", active);
          el.setAttribute("data-nd-comment-block", item.id);
        }
        continue;
      }
      var parts = new Map();
      shown.at.slice(i, i + a.quote.length).forEach(function(x) {
        var part = parts.get(x[0]);
        if (part) part[1] = x[1] + 1;
        else parts.set(x[0], [x[1], x[1] + 1]);
      });
      parts.forEach(function(part, node) {
        // Only words inside a block, not the line breaks between blocks.
        if (!node.data.slice(part[0], part[1]).trim()) return;
        var middle = node.splitText(part[0]);
        middle.splitText(part[1] - part[0]);
        var span = document.createElement("span");
        span.className = "nd-comment" + (active ? " is-active" : "");
        span.setAttribute("data-nd-comment", item.id);
        middle.parentNode.replaceChild(span, middle);
        span.appendChild(middle);
      });
    }
    send({ type: "comment-places", target: JSON.stringify(places) });
  }
  function showComment(id, scroll) {
    activeComment = id;
    markComments();
    if (!scroll || !id) return;
    var els = document.querySelectorAll("[data-nd-comment], [data-nd-comment-block]");
    for (var i = 0; i < els.length; i++) {
      if (els[i].getAttribute("data-nd-comment") !== id && els[i].getAttribute("data-nd-comment-block") !== id) continue;
      for (var d = els[i].closest("details"); d; d = d.parentElement && d.parentElement.closest("details")) d.open = true;
      revealTabs(els[i]);
      setSuppress();
      els[i].scrollIntoView({ block: "center" });
      return;
    }
  }
  if (MD) {
    document.addEventListener("click", function(e) {
      var t = e.target;
      if (!t || !t.closest || t.closest("a, button, input, summary") || String(window.getSelection())) return;
      var hit = t.closest("[data-nd-comment], [data-nd-comment-block]");
      if (!hit) return;
      send({ type: "comment-open", target: hit.getAttribute("data-nd-comment") || hit.getAttribute("data-nd-comment-block") });
    });
  }
  function fillEmbeds(items) {
    var els = document.querySelectorAll("a[data-embed]");
    for (var i = 0; i < els.length; i++) {
      var a = els[i], target = a.getAttribute("data-embed");
      if (!Object.prototype.hasOwnProperty.call(items, target)) continue;
      // A copy of a block stands as a block of its own when it was alone in its paragraph.
      var synced = target.indexOf("#^") !== -1, own = synced && a.parentNode.tagName === "P" && a.parentNode.textContent.trim() === a.textContent.trim();
      if (own) {
        var copy = document.createElement("div");
        copy.className = "nd-synced";
        copy.setAttribute("data-embed", target);
        copy.setAttribute("data-sourcepos", a.parentNode.getAttribute("data-sourcepos") || "");
        copy.innerHTML = items[target];
        a.parentNode.replaceWith(copy);
        continue;
      }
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
      if (synced) box.className = "nd-embed nd-synced";
      a.replaceWith(box);
    }
    // Copies drawn before, read again.
    var old = document.querySelectorAll(".nd-synced[data-embed]");
    for (var j = 0; j < old.length; j++) {
      var name = old[j].getAttribute("data-embed");
      if (Object.prototype.hasOwnProperty.call(items, name) && old[j].getAttribute("data-shown") !== items[name]) {
        old[j].innerHTML = items[name];
        old[j].setAttribute("data-shown", items[name]);
      }
    }
    renderMath();
    renderMermaid();
    postSize();
  }
  if (MD) {
    document.addEventListener("click", function(e) {
      var t = e.target;
      if (!t || !t.closest) return;
      var original = t.closest("a[data-edit-original]");
      if (original) {
        e.preventDefault();
        send({ type: "edit-original", target: original.getAttribute("data-edit-original") });
        return;
      }
      var a = t.closest("a[href], [data-embed]");
      if (!a) return;
      var wiki = a.getAttribute("data-wikilink") || a.getAttribute("data-embed");
      if (wiki) {
        if (a.hasAttribute("data-embed") && t.closest("a[href]") !== a && !t.closest("header, img, .nd-embed-missing, .nd-file-info")) return;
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
    revealTabs(hit);
    var r = hit.getBoundingClientRect();
    window.scrollTo(0, window.scrollY + r.top + r.height * Math.min(1, (line - span[0]) / (span[1] - span[0] + 1)));
  }

  // The block that starts on `line` is marked for a moment.
  function flashLine(line) {
    var els = document.querySelectorAll("[data-sourcepos]");
    for (var i = 0; i < els.length; i++) {
      var s = sourceSpan(els[i]);
      if (!s || s[0] < line) continue;
      var el = els[i];
      el.classList.add("nd-flash");
      setTimeout(function() { el.classList.remove("nd-flash"); }, 1500);
      return;
    }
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
      // A diagram's own frame follows its content both ways; the window's height would keep it
      // from ever getting smaller.
      var h = de && de.hasAttribute("data-nd-fit") && body ? Math.ceil(body.offsetHeight)
        : Math.ceil(Math.max(de ? de.scrollHeight : 0, body ? body.scrollHeight : 0));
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

  window.addEventListener("message", function(e) {
    if (e.source !== window.parent) return;
    var d = e.data;
    if (!d || d.nd !== true || d.token !== TOKEN) return;
    if (d.type === "html") {
      var prevY = window.scrollY;
      hits = [];
      document.body.innerHTML = d.html;
      wireTabs();
      wireCodeBlocks();
      wireNote();
      markComments();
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
      renderMermaid(restore);
    } else if (d.type === "render") {
      // Export and print: typeset everything, then give the page back. The app sends only
      // HTML it has sanitized.
      document.documentElement.dataset.theme = "light";
      document.body.innerHTML = d.html;
      renderMath(function() {
        renderMermaid(null, true).then(function() {
          send({ type: "rendered", html: document.body.innerHTML });
        });
      });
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
      renderMermaid();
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
    } else if (d.type === "comments") {
      comments = Array.isArray(d.list) ? d.list : [];
      markComments();
    } else if (d.type === "comment-show") {
      showComment(d.id || null, !!d.scroll);
    } else if (d.type === "links") {
      var as = document.querySelectorAll("a[data-wikilink]");
      for (var li = 0; li < as.length; li++) {
        var gone = (d.missing || []).indexOf(as[li].getAttribute("data-wikilink")) !== -1;
        as[li].classList.toggle("missing", gone);
        if (gone) as[li].title = "No such note yet. Click to create it.";
      }
    } else if (d.type === "embeds") {
      fillEmbeds(d.items || {});
    } else if (d.type === "refresh-synced") {
      var copies = document.querySelectorAll(".nd-synced[data-embed]"), names = {};
      for (var ci = 0; ci < copies.length; ci++) names[copies[ci].getAttribute("data-embed")] = 1;
      if (copies.length) send({ type: "embeds", list: Object.keys(names) });
    } else if (d.type === "wide") {
      document.documentElement.toggleAttribute("data-nd-wide", !!d.on);
    } else if (d.type === "scroll-line") {
      setSuppress();
      scrollToLine(d.line);
      if (d.flash) flashLine(d.line);
      // Images and formulas above can still change heights.
      renderMath(function() { setSuppress(); scrollToLine(d.line); });
      if (document.querySelector("div.nd-mermaid")) renderMermaid(function() { setSuppress(); scrollToLine(d.line); });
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
        revealTabs(target);
        setSuppress();
        target.scrollIntoView({ behavior: "smooth", block: "start" });
      }
    } else if (d.type === "print") {
      // HTML notes are printed from a frame of their own (see the app's export module).
      // print() returns when the dialog is closed, also after Cancel (afterprint does not
      // fire then in WebKitGTK). The app then removes this frame.
      renderMath(function() {
        try { window.print(); } finally { send({ type: "printed" }); }
      });
    } else if (d.type === "find") {
      runFind(d.query, d.forward !== false, !!d.again, false);
    } else if (d.type === "clear-find") {
      lastQuery = "";
      clearMarks();
      postCount();
    }
  });
  wireTabs();
  wireCodeBlocks();
  wireNote();
  renderMermaid();
})();
