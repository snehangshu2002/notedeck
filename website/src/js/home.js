/* Home page: hero drawing, editor demo, sample search, link graph, feature tour. */
(function () {
  'use strict';
  const $ = (s, el) => (el || document).querySelector(s);
  const $$ = (s, el) => [...(el || document).querySelectorAll(s)];
  const calm = matchMedia('(prefers-reduced-motion: reduce)');
  const esc = (s) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  const onceSeen = (el, fn, threshold) => {
    const io = new IntersectionObserver((es) => { if (es[0].isIntersecting) { io.disconnect(); fn(); } }, { threshold: threshold || 0.35 });
    io.observe(el);
  };

  /* Pause: stops everything that moves on its own. */
  let paused = false;
  const pause = $('#pause');
  pause.addEventListener('click', () => {
    paused = !paused;
    document.documentElement.classList.toggle('still', paused);
    pause.setAttribute('aria-pressed', String(paused));
    heroAnims.forEach((a) => { if (a.playState !== 'finished') paused ? a.pause() : a.play(); });
  });

  /* Hero: loose sheets dive into the notebook, are listed, and come back out in order. */
  const scene = $('#scene'), replayHero = $('#replay-hero');
  let heroAnims = [];
  function playHero() {
    heroAnims.forEach((a) => a.cancel());
    heroAnims = [];
    replayHero.classList.remove('on');
    if (calm.matches) return;
    const T = 5400, at = (ms) => Math.min(ms / T, 1);
    const run = (el, frames) => heroAnims.push(el.animate(frames, { duration: T, fill: 'backwards' }));
    const messy = [[70, 40, -32], [90, 70, 24], [-30, 90, -18], [-120, 50, 30], [-60, 20, -28]];
    const home = [[80, 150], [192, 88], [316, 62], [440, 88], [552, 152]];
    $$('.sheet', scene).forEach((el, i) => {
      const [x, y, r] = messy[i], loose = `translate(${x}px,${y}px) rotate(${r}deg)`;
      const book = `translate(${320 - home[i][0]}px,${370 - home[i][1]}px) rotate(${-r}deg) scale(.12)`;
      const go = 1000 + i * 260, back = 3500 + i * 90;
      run(el, [
        { offset: 0, opacity: 0, transform: `translate(${x * 1.6}px,${y - 90}px) rotate(${r * 2}deg)` },
        { offset: at(120 + i * 90), opacity: 0, transform: `translate(${x * 1.6}px,${y - 90}px) rotate(${r * 2}deg)`, easing: 'cubic-bezier(.16,1,.3,1)' },
        { offset: at(640 + i * 60), opacity: 1, transform: loose },
        { offset: at(go), opacity: 1, transform: loose, easing: 'cubic-bezier(.6,0,.9,.5)' },
        { offset: at(go + 420), opacity: 1, transform: book },
        { offset: at(go + 450), opacity: 0, transform: book },
        { offset: at(back), opacity: 0, transform: `translate(${320 - home[i][0]}px,${330 - home[i][1]}px) scale(.12)` },
        { offset: at(back + 30), opacity: 1, transform: `translate(${320 - home[i][0]}px,${330 - home[i][1]}px) scale(.12)`, easing: 'cubic-bezier(.2,1.35,.4,1)' },
        { offset: at(back + 850), opacity: 1, transform: 'none' },
        { offset: 1, opacity: 1, transform: 'none' }]);
    });
    $$('.entry', scene).forEach((el, i) => {
      const t = 1440 + i * 260;
      run(el, [
        { offset: 0, opacity: 0, clipPath: 'inset(-20% 100% -20% 0)' },
        { offset: at(t), opacity: 1, clipPath: 'inset(-20% 100% -20% 0)', easing: 'ease-out' },
        { offset: at(t + 380), opacity: 1, clipPath: 'inset(-20% 0 -20% 0)' },
        { offset: 1, opacity: 1, clipPath: 'inset(-20% 0 -20% 0)' }]);
    });
    run($('.ribbon', scene), [
      { offset: 0, transform: 'translateY(-170px)', opacity: 0 },
      { offset: at(2850), transform: 'translateY(-170px)', opacity: 0 },
      { offset: at(2900), transform: 'translateY(-170px)', opacity: 1, easing: 'cubic-bezier(.5,0,.9,.6)' },
      { offset: at(3200), transform: 'none', opacity: 1 },
      { offset: at(3290), transform: 'scaleY(.86)', opacity: 1 },
      { offset: at(3450), transform: 'none', opacity: 1 },
      { offset: 1, transform: 'none', opacity: 1 }]);
    $$('.flow,.spark', scene).forEach((el) => run(el, [
      { offset: 0, opacity: 0 }, { offset: at(4500), opacity: 0 }, { offset: 1, opacity: 1 }]));
    heroAnims[0].finished.then(() => replayHero.classList.add('on'), () => { /* replayed */ });
  }
  replayHero.addEventListener('click', playHero);
  playHero();

  /* Editor: a line is typed as Markdown and turns into the finished text, like Live mode. */
  const ed = $('#ed-body'), replayEd = $('#replay-ed');
  const LINES = [
    ['# Garden experiment', '<h4>Garden experiment</h4>'],
    ['Which place makes **basil** grow *fastest*?', '<div>Which place makes <b>basil</b> grow <i>fastest</i>?</div>'],
    ['Background: [[Photosynthesis.pdf]]', '<div>Background: <span class="wl">Photosynthesis.pdf</span></div>'],
    ['## Steps', '<h5>Steps</h5>'],
    ['- [x] Plant the seeds', '<div class="task done"><span class="box">✓</span><span>Plant the seeds</span></div>'],
    ['- [ ] Measure on Friday', '<div class="task"><span class="box"></span><span>Measure on Friday</span></div>'],
    ['> [!TIP] Turn the pots every day', '<div class="tip"><b>Tip</b>Turn the pots every day</div>'],
  ];
  let edRun = 0;
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const done = (html) => { const d = document.createElement('div'); d.className = 'fmt'; d.innerHTML = html; return d; };
  function fillEditor() { ed.replaceChildren(...LINES.map((l) => done(l[1]))); }
  async function playEditor() {
    const run = ++edRun;
    replayEd.classList.remove('on');
    if (calm.matches) { fillEditor(); return; }
    ed.replaceChildren();
    for (const [raw, html] of LINES) {
      const line = document.createElement('div');
      line.className = 'raw';
      ed.append(line);
      for (let i = 1; i <= raw.length; i++) {
        while (paused && run === edRun) await sleep(200);
        if (run !== edRun) return;
        line.textContent = raw.slice(0, i);
        await sleep(26 + Math.random() * 30);
      }
      await sleep(240);
      if (run !== edRun) return;
      line.replaceWith(done(html));
    }
    replayEd.classList.add('on');
  }
  replayEd.addEventListener('click', playEditor);
  if (calm.matches) fillEditor(); else onceSeen(ed, playEditor);

  /* Sample search. Same ideas as the app: all words must match, and ext: filters by type. */
  const DOCS = [
    ['pdf', 'Photosynthesis.pdf', 'Study', 'Plants turn light, water and carbon dioxide into sugar. The efficiency of this process rarely passes six percent.'],
    ['md', 'Garden experiment.md', 'Study', 'Give each pot 200 ml of water. The plants near the window get the most light in the morning.'],
    ['docx', 'Quarterly report.docx', 'Reports', 'Water use fell by a fifth after the new pumps, and the project stayed within its budget.'],
    ['xlsx', 'Budget.xlsx', 'Projects', 'Budget 2026: seeds 40, lamps 310, water meter 85, total 435.'],
    ['pptx', 'Kickoff.pptx', 'Slides', 'Slide 3: improve efficiency, agree on the budget and share the results.'],
    ['ipynb', 'Growth analysis.ipynb', 'Notebooks', 'The model compares growth with hours of light and water per day.'],
    ['tex', 'thesis.tex', 'Paper', 'We measure the efficiency of desert plants, which store water in thick stems.'],
  ];
  const q = $('#q'), results = $('#results'), found = $('#found'), chips = $('#chips');
  function search() {
    const words = q.value.toLowerCase().split(/\s+/).filter(Boolean);
    const ext = words.filter((w) => /^ext:./.test(w)).map((w) => w.slice(4));
    const terms = words.filter((w) => !w.startsWith('ext:'));
    const hits = DOCS.filter((d) => (!ext.length || ext.includes(d[0]))
      && terms.every((t) => (d[1] + ' ' + d[3]).toLowerCase().includes(t)));
    const paint = (s) => {
      if (!terms.length) return esc(s);
      const re = new RegExp('(' + terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|') + ')', 'gi');
      return s.split(re).map((p, i) => (i % 2 ? `<mark>${esc(p)}</mark>` : esc(p))).join('');
    };
    results.innerHTML = hits.map((d, i) => `<li style="--i:${i}"><span class="badge">${d[0].toUpperCase()}</span><div><b>${paint(d[1])}</b><small>${d[2]}</small><p>${paint(d[3])}</p></div></li>`).join('')
      || '<li class="none">Nothing in this sample has all of those words. Try “water”.</li>';
    found.textContent = words.length ? `${hits.length} of ${DOCS.length} files found` : '';
  }
  let typing = 0;
  async function typeQuery(text) {
    const run = ++typing;
    if (calm.matches) { q.value = text; search(); return; }
    for (let i = 1; i <= text.length; i++) {
      if (run !== typing) return;
      q.value = text.slice(0, i);
      await sleep(70);
    }
    if (run === typing) search();
  }
  q.addEventListener('input', () => { typing++; search(); });
  q.addEventListener('focus', () => { typing++; });
  chips.addEventListener('click', (e) => { const b = e.target.closest('button'); if (b) typeQuery(b.textContent); });
  search();
  onceSeen($('#finder'), () => { if (!q.value) typeQuery('water'); });

  /* Link graph: a small spring layout. It rests when settled and wakes when a node is dragged. */
  const NS = 'http://www.w3.org/2000/svg', svg = $('#graph-svg');
  const mk = (n, a, p) => { const e = document.createElementNS(NS, n); for (const k in a) e.setAttribute(k, a[k]); p.append(e); return e; };
  const nodes = [['Photosynthesis', 'md', 22], ['Garden experiment', 'md', 17], ['Lecture 4.pdf', 'pdf', 15], ['Budget.xlsx', 'xlsx', 13],
    ['Growth.ipynb', 'ipynb', 14], ['Light', 'md', 12], ['Water', 'md', 13], ['thesis.tex', 'ipynb', 16], ['Desert plants.pdf', 'pdf', 14],
    ['Reading plan', 'md', 13], ['Kickoff', 'md', 11], ['Lamp costs', 'xlsx', 11]]
    .map(([name, k, r], i) => ({ name, k, r, x: 320 + 30 * Math.cos(i * 2.4), y: 250 + 30 * Math.sin(i * 2.4), vx: 0, vy: 0 }));
  const links = [[0, 1], [0, 2], [0, 5], [0, 6], [0, 7], [1, 4], [1, 6], [1, 3], [3, 11], [3, 10], [7, 8], [7, 4], [9, 2], [9, 8], [5, 11], [10, 9]];
  const lineEls = links.map(() => mk('line', {}, svg));
  nodes.forEach((n) => {
    n.el = mk('g', { class: 'node' }, svg);
    mk('circle', { class: 'hit', r: n.r + 12 }, n.el);
    mk('circle', { class: 'k-' + n.k, r: n.r }, n.el);
    mk('text', { y: n.r + 19 }, n.el).textContent = n.name;
  });
  let heat = 1, held = null, ticking = false;
  function step() {
    for (let i = 0; i < nodes.length; i++) for (let j = i + 1; j < nodes.length; j++) {
      const a = nodes[i], b = nodes[j];
      const dx = a.x - b.x || 0.1, dy = a.y - b.y || 0.1, d2 = Math.max(dx * dx + dy * dy, 120), f = 5200 / d2 / Math.sqrt(d2);
      a.vx += dx * f; a.vy += dy * f; b.vx -= dx * f; b.vy -= dy * f;
    }
    links.forEach(([i, j]) => {
      const a = nodes[i], b = nodes[j], dx = b.x - a.x, dy = b.y - a.y, d = Math.hypot(dx, dy) || 1, f = (d - 118) * 0.018 / d;
      a.vx += dx * f; a.vy += dy * f; b.vx -= dx * f; b.vy -= dy * f;
    });
    nodes.forEach((n) => {
      n.vx = (n.vx + (320 - n.x) * 0.0032) * 0.84; n.vy = (n.vy + (250 - n.y) * 0.0045) * 0.84;
      if (n !== held) { n.x += n.vx * heat; n.y += n.vy * heat; }
      n.x = Math.min(Math.max(n.x, 62), 578); n.y = Math.min(Math.max(n.y, 30), 474);
    });
    heat *= 0.992;
  }
  function draw() {
    links.forEach(([i, j], k) => {
      const a = nodes[i], b = nodes[j], l = lineEls[k];
      l.setAttribute('x1', a.x); l.setAttribute('y1', a.y); l.setAttribute('x2', b.x); l.setAttribute('y2', b.y);
    });
    nodes.forEach((n) => n.el.setAttribute('transform', `translate(${n.x} ${n.y})`));
  }
  function frame() {
    if (!paused || held) { step(); draw(); }
    if (heat > 0.04 || held) requestAnimationFrame(frame); else ticking = false;
  }
  const wake = (h) => { heat = Math.max(heat, h); if (!ticking) { ticking = true; requestAnimationFrame(frame); } };
  const settle = () => { heat = 1; for (let i = 0; i < 400; i++) step(); draw(); };
  if (calm.matches) settle(); else { draw(); onceSeen(svg, () => wake(1), 0.25); }
  const focus = (n) => {
    svg.classList.toggle('focus', !!n);
    const near = new Set([n]);
    links.forEach(([i, j], k) => {
      const on = nodes[i] === n || nodes[j] === n;
      lineEls[k].classList.toggle('near', on);
      if (on) { near.add(nodes[i]); near.add(nodes[j]); }
    });
    nodes.forEach((m) => m.el.classList.toggle('near', near.has(m)));
  };
  nodes.forEach((n) => {
    n.el.addEventListener('pointerenter', () => { if (!held) focus(n); });
    n.el.addEventListener('pointerleave', () => { if (!held) focus(null); });
    n.el.addEventListener('pointerdown', (e) => { held = n; n.el.setPointerCapture(e.pointerId); focus(n); wake(0.7); e.preventDefault(); });
    n.el.addEventListener('pointermove', (e) => {
      if (held !== n) return;
      const p = new DOMPoint(e.clientX, e.clientY).matrixTransform(svg.getScreenCTM().inverse());
      n.x = p.x; n.y = p.y; n.vx = n.vy = 0; heat = Math.max(heat, 0.7);
    });
    const drop = () => { if (held === n) { held = null; focus(null); } };
    n.el.addEventListener('pointerup', drop);
    n.el.addEventListener('pointercancel', drop);
  });

  /* Feature tour: standard tabs, arrow keys included. */
  const tabs = $$('#tour [role=tab]'), panels = $$('#tour [role=tabpanel]');
  const pick = (i, focusIt) => {
    tabs.forEach((t, k) => { t.setAttribute('aria-selected', String(k === i)); t.tabIndex = k === i ? 0 : -1; });
    panels.forEach((p, k) => { p.hidden = k !== i; p.classList.toggle('show', k === i); });
    if (focusIt) tabs[i].focus();
  };
  tabs.forEach((t, i) => {
    t.addEventListener('click', () => pick(i));
    t.addEventListener('keydown', (e) => {
      const n = tabs.length, to = { ArrowRight: (i + 1) % n, ArrowLeft: (i + n - 1) % n, Home: 0, End: n - 1 }[e.key];
      if (to !== undefined) { e.preventDefault(); pick(to, true); }
    });
  });

  /* Copy the apt commands. */
  const copyApt = $('#copy-apt');
  let copyTimer;
  copyApt.addEventListener('click', async () => {
    copyApt.textContent = await window.ndCopy($('#apt-cmd').textContent) ? 'Copied' : 'Copy failed';
    clearTimeout(copyTimer);
    copyTimer = setTimeout(() => { copyApt.textContent = 'Copy'; }, 1600);
  });

  /* FAQ: one answer open at a time. */
  const faqs = $$('.faq details');
  faqs.forEach((d) => d.addEventListener('toggle', () => { if (d.open) faqs.forEach((o) => { if (o !== d) o.open = false; }); }));
})();
