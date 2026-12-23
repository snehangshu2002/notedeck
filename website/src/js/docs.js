/* Documentation: current section, search, copy buttons, picture zoom. */
(function () {
  'use strict';
  const $ = (s) => document.querySelector(s), $$ = (s) => [...document.querySelectorAll(s)];
  const side = $('#side'), toc = $('#toc'), tocBtn = $('#toc-btn');
  const openSide = (on) => { side.classList.toggle('open', on); tocBtn.setAttribute('aria-expanded', String(on)); };
  tocBtn.addEventListener('click', () => openSide(!side.classList.contains('open')));
  side.addEventListener('click', (e) => { if (e.target.closest('a')) openSide(false); });

  /* Highlight the part and heading being read. */
  const heads = $$('.doc h2, .doc h3');
  const linkOf = new Map($$('#toc a').map((a) => [a.hash.slice(1), a]));
  let current = null;
  function track() {
    let now = heads[0];
    for (const h of heads) { if (h.getBoundingClientRect().top < 150) now = h; else break; }
    if (innerHeight + scrollY >= document.documentElement.scrollHeight - 4) now = heads[heads.length - 1];
    if (now === current) return;
    current = now;
    $$('#toc .on').forEach((li) => li.classList.remove('on'));
    $$('#toc [aria-current]').forEach((a) => a.removeAttribute('aria-current'));
    const a = linkOf.get(now.id);
    if (!a) return;
    a.setAttribute('aria-current', 'true');
    const part = a.closest('ol > li');
    part.classList.add('on');
    const box = toc.getBoundingClientRect(), r = a.getBoundingClientRect();
    if (r.top < box.top + 20 || r.bottom > box.bottom - 40) toc.scrollTop += r.top - box.top - box.height / 3;
  }
  let queued = false;
  addEventListener('scroll', () => { if (!queued) { queued = true; requestAnimationFrame(() => { queued = false; track(); }); } }, { passive: true });
  track();

  /* Search: one entry per heading, with the text up to the next heading. */
  const index = heads.map((h) => {
    let text = '';
    for (let n = h.nextElementSibling; n && !/^H[23]$/.test(n.tagName); n = n.nextElementSibling) {
      if (!n.matches('.turn,.shot')) text += ' ' + n.textContent;
    }
    return { id: h.id, title: h.dataset.title, text: text.replace(/\s+/g, ' ').trim() };
  });
  const input = $('#ds'), list = $('#ds-results'), found = $('#ds-found');
  const esc = (s) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  input.addEventListener('input', () => {
    const terms = input.value.toLowerCase().split(/\s+/).filter(Boolean);
    toc.hidden = terms.length > 0;
    list.hidden = !terms.length;
    if (!terms.length) { found.textContent = ''; return; }
    const re = new RegExp('(' + terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|') + ')', 'gi');
    const paint = (s) => s.split(re).map((p, i) => (i % 2 ? `<mark>${esc(p)}</mark>` : esc(p))).join('');
    const hits = index.map((s) => {
      const title = s.title.toLowerCase(), all = title + ' ' + s.text.toLowerCase();
      if (!terms.every((t) => all.includes(t))) return null;
      return { s, score: terms.filter((t) => title.includes(t)).length };
    }).filter(Boolean).sort((a, b) => b.score - a.score);
    list.innerHTML = hits.slice(0, 30).map(({ s }) => {
      const at = Math.max(0, s.text.toLowerCase().indexOf(terms[0]) - 36);
      return `<li><a href="#${s.id}">${paint(s.title)}<small>${at ? '…' : ''}${paint(s.text.slice(at, at + 110))}…</small></a></li>`;
    }).join('') || '<li><p>Nothing found. Try a shorter word.</p></li>';
    found.textContent = `${hits.length} sections found`;
  });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') { input.value = ''; input.dispatchEvent(new Event('input')); }
    if (e.key === 'Enter') { const a = list.querySelector('a'); if (a && !list.hidden) a.click(); }
  });
  document.addEventListener('keydown', (e) => {
    if (e.key === '/' && !e.ctrlKey && !e.metaKey && !e.altKey && !e.target.closest('input,textarea') && !$('#zoom').open) {
      e.preventDefault(); openSide(true); input.focus();
    }
  });

  $$('.doc pre').forEach((pre) => {
    const b = document.createElement('button');
    b.type = 'button'; b.className = 'copy'; b.textContent = 'Copy';
    let timer;
    b.addEventListener('click', async () => {
      b.textContent = await window.ndCopy(pre.querySelector('code').textContent.replace(/\n$/, '')) ? 'Copied' : 'Copy failed';
      clearTimeout(timer); timer = setTimeout(() => { b.textContent = 'Copy'; }, 1600);
    });
    pre.append(b);
  });

  const zoom = $('#zoom'), big = zoom.querySelector('img');
  $$('.shot').forEach((s) => s.addEventListener('click', () => {
    const i = s.querySelector('img');
    big.src = i.src; big.alt = i.alt; zoom.showModal();
  }));
  zoom.addEventListener('click', () => zoom.close());
})();
