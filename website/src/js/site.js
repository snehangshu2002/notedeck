/* Shared by the home page and the documentation: theme, menu, progress bar, reveals. */
(function () {
  'use strict';
  const root = document.documentElement;
  const $ = (s, el) => (el || document).querySelector(s);
  const store = (k, v) => { try { localStorage.setItem(k, v); } catch (_) { /* private mode */ } };

  const themeBtn = $('#theme');
  if (themeBtn) {
    const label = () => themeBtn.setAttribute('aria-label',
      root.dataset.theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme');
    label();
    themeBtn.addEventListener('click', () => {
      root.dataset.theme = root.dataset.theme === 'dark' ? 'light' : 'dark';
      store('nd-theme', root.dataset.theme);
      label();
    });
  }

  /* Windows, Linux or Mac: theme.html has set it from the browser; the buttons change it on every page.
     Kept for this tab only: a look at another system must not hide the right download on the next visit. */
  const picks = document.querySelectorAll('[data-os-pick]');
  const showOs = () => picks.forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.osPick === root.dataset.os)));
  showOs();
  picks.forEach((b) => b.addEventListener('click', () => {
    const top = b.getBoundingClientRect().top;
    root.dataset.os = b.dataset.osPick;
    try { sessionStorage.setItem('nd-os', root.dataset.os); } catch (_) { /* private mode */ }
    showOs();
    // What is above may have become longer or shorter: keep the button where it was clicked.
    scrollBy({ top: b.getBoundingClientRect().top - top, behavior: 'instant' });
  }));

  const menuBtn = $('#menu'), menu = $('#nav-links');
  if (menuBtn && menu) {
    const open = (on) => { menu.classList.toggle('open', on); menuBtn.setAttribute('aria-expanded', String(on)); };
    menuBtn.addEventListener('click', () => open(!menu.classList.contains('open')));
    menu.addEventListener('click', (e) => { if (e.target.closest('a')) open(false); });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && menu.classList.contains('open')) { open(false); menuBtn.focus(); }
    });
    document.addEventListener('click', (e) => { if (!e.target.closest('.nav')) open(false); });
  }

  const nav = $('.nav'), bar = $('.progress');
  let queued = false;
  const onScroll = () => {
    queued = false;
    const max = root.scrollHeight - innerHeight;
    if (nav) nav.classList.toggle('scrolled', scrollY > 20);
    if (bar) bar.style.transform = `scaleX(${max > 0 ? Math.min(scrollY / max, 1) : 0})`;
  };
  addEventListener('scroll', () => { if (!queued) { queued = true; requestAnimationFrame(onScroll); } }, { passive: true });
  onScroll();

  const reveals = document.querySelectorAll('.reveal');
  if ('IntersectionObserver' in window) {
    const io = new IntersectionObserver((es) => es.forEach((e) => {
      if (e.isIntersecting) { e.target.classList.add('in'); io.unobserve(e.target); }
    }), { threshold: 0.08, rootMargin: '0px 0px -40px 0px' });
    reveals.forEach((el) => io.observe(el));
  } else reveals.forEach((el) => el.classList.add('in'));

  /* Copies text; answers whether it worked, so that a button never claims a copy that failed. */
  window.ndCopy = async (text) => {
    try { await navigator.clipboard.writeText(text); return true; } catch (_) { /* file:// or refused */ }
    const ta = document.createElement('textarea');
    ta.value = text; ta.style.cssText = 'position:fixed;opacity:0';
    document.body.append(ta); ta.select();
    let ok = false;
    try { ok = document.execCommand('copy'); } catch (_) { /* reported below */ }
    ta.remove();
    return ok;
  };

  /* Command boxes: the button names the element whose text it copies. */
  document.querySelectorAll('button[data-copy]').forEach((b) => {
    let timer;
    b.addEventListener('click', async () => {
      b.textContent = await window.ndCopy(document.getElementById(b.dataset.copy).textContent) ? 'Copied' : 'Copy failed';
      clearTimeout(timer);
      timer = setTimeout(() => { b.textContent = 'Copy'; }, 1600);
    });
  });
})();
