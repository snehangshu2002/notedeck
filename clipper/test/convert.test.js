const test = require('node:test');
const assert = require('node:assert');
const { toMarkdown, pickMain, capture, bookmark } = require('../convert.js');
const { parse } = require('./dom.js');

const md = (html, opts) => toMarkdown(parse(html), { baseUrl: 'https://example.com/a/b', ...opts });

test('headings, paragraphs and emphasis', () => {
  assert.strictEqual(md('<h2>A <em>title</em></h2><p>Some <strong>bold </strong>and <del>old</del>\n  <code>a`b</code> text.</p><hr>'),
    '## A *title*\n\nSome **bold** and ~~old~~ ``a`b`` text.\n\n---');
});

test('nested and numbered lists', () => {
  assert.strictEqual(md('<ul>\n<li>one<ul><li>inner</li></ul></li>\n<li><p>two</p><p>more</p></li>\n</ul><ol start="3"><li>c</li><li>d</li></ol>'),
    '- one\n  - inner\n- two\n\n  more\n\n3. c\n4. d');
});

test('links are absolute, images are links, scripts are not followed', () => {
  assert.strictEqual(md('<p><a href="../x (1)">x</a> <img src="/p.png" alt="A cat"> <a href="javascript:alert(1)">no</a></p>'),
    '[x](https://example.com/x%20%281%29) [A cat](https://example.com/p.png) no');
  assert.strictEqual(md('<a href="/big"><img src="/p.png"></a>'), '[Image](https://example.com/p.png)');
  assert.strictEqual(md('<img src="data:image/png;base64,AAAA" alt="inline">'), 'inline');
  assert.ok(!md('<p><img src="https://t.example/pixel.gif"></p>').includes('!['));
});

test('code blocks keep their text and language', () => {
  assert.strictEqual(md('<pre><code class="language-js">if (a &lt; b) {\n  *x* = "```";\n}\n</code></pre>'),
    '````js\nif (a < b) {\n  *x* = "```";\n}\n````');
});

test('quotes and tables', () => {
  assert.strictEqual(md('<blockquote><p>one</p><p>two</p></blockquote>'), '> one\n>\n> two');
  assert.strictEqual(md('<table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1|2</td></tr></tbody></table>'),
    '| A | B |\n| --- | --- |\n| 1\\|2 |  |');
  assert.strictEqual(md('<table><tr><td><p>layout</p></td></tr></table>'), 'layout');
});

test('text cannot become markup', () => {
  assert.strictEqual(md('<p># no heading</p><p>1. no list</p><p>- nor this</p>'), '\\# no heading\n\n1\\. no list\n\n\\- nor this');
  assert.strictEqual(md('<p>&lt;script&gt; [[x]] *y* $z$ #tag snake_case _u_</p>'),
    '\\<script> \\[\\[x\\]\\] \\*y\\* \\$z\\$ \\#tag snake_case \\_u\\_');
});

test('scripts, navigation, forms and hidden parts are dropped', () => {
  const html = '<script>bad()</script><style>p{}</style><nav>menu</nav><form><input><button>go</button></form>'
    + '<div hidden>h</div><div style="display: none">n</div><span aria-hidden="true">a</span><footer>f</footer><p>kept<br>line</p>';
  assert.strictEqual(md(html), 'kept\\\nline');
  assert.strictEqual(md('<p class="x">gone</p><p>here</p>', { isHidden: (el) => el.getAttribute('class') === 'x' }), 'here');
});

test('the article is picked out of the page', () => {
  const words = 'These are words of the article, long enough to count. '.repeat(5);
  const page = (inner) => parse(`<html><body><div class="top"><a href="/">Home</a></div>${inner}<div id="comments"><p>first!</p></div></body></html>`);
  for (const inner of [
    `<article><h1>T</h1><p>${words}</p></article>`,
    `<main><h1>T</h1><p>${words}</p></main>`,
    `<div class="post"><h1>T</h1><p>${words}</p><p>${words}</p></div>`,
  ]) {
    const out = toMarkdown(pickMain(page(inner)), {});
    assert.ok(out.startsWith('# T') && !out.includes('Home') && !out.includes('first'), out);
  }
});

test('captures a page, its selection and a bookmark', () => {
  const root = parse('<html><head><meta name="description" content="About *it*"></head><body class="has-sidebar">'
    + '<p>Hello <b>you</b></p><div class="share-bar">Share</div></body></html>');
  const range = { cloneContents: () => ({ nodeType: 11, childNodes: parse('<li>picked</li>').childNodes[0].childNodes }) };
  const win = {
    location: { href: 'https://example.com/(a)' },
    getSelection: () => ({ isCollapsed: false, rangeCount: 1, getRangeAt: () => range }),
  };
  const page = capture({ documentElement: root, title: ' The page ' }, win);
  assert.strictEqual(page.title, 'The page');
  assert.strictEqual(page.article, 'Hello **you**');
  assert.strictEqual(page.selection, '- picked');
  assert.strictEqual(bookmark(page), '[The page](https://example.com/%28a%29)\n\nAbout \\*it\\*');
});
