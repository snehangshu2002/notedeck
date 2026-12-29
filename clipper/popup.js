// The popup. Opening it is the click that lets the extension read the page.
const browserApi = globalThis.browser ?? globalThis.chrome;
const $ = (id) => document.getElementById(id);
const { bookmark } = globalThis.NoteDeckClip;
const { call } = globalThis.NoteDeckConnect;

let page = null;
let code = '';

function say(text, error = false) {
  $('message').textContent = text;
  $('message').classList.toggle('error', error);
  $('message').hidden = !text;
}

function show(view) {
  $('pair').hidden = view !== 'pair';
  $('clip').hidden = view !== 'clip';
  $('repair').hidden = view !== 'clip';
  $('again').hidden = true;
}

const mode = () => new FormData($('clip')).get('mode');

function content() {
  if (mode() === 'bookmark') return bookmark(page);
  return mode() === 'selection' ? page.selection : page.article;
}

function preview() {
  const text = content();
  $('preview').value = text.length > 3000 ? `${text.slice(0, 3000)}\n…` : text;
  if (!text) say(mode() === 'selection' ? 'Select text on the page first, then open this again.' : 'Nothing readable found. Select the text, or save a bookmark.', true);
  else say('');
  $('save').disabled = !text || !$('folder').value;
}

async function readPage() {
  const [tab] = await browserApi.tabs.query({ active: true, currentWindow: true });
  const target = { tabId: tab.id };
  await browserApi.scripting.executeScript({ target, files: ['convert.js'] });
  const [done] = await browserApi.scripting.executeScript({ target, func: () => globalThis.NoteDeckClip.capture(document, window) });
  if (!done?.result) throw new Error('no result');
  return done.result;
}

/** Firefox can have the access to 127.0.0.1 switched off; asking needs a click. */
async function allowed(ask) {
  const origins = { origins: ['http://127.0.0.1/*'] };
  if (await browserApi.permissions.contains(origins)) return true;
  return ask ? browserApi.permissions.request(origins) : false;
}

function failed(error) {
  if (error.kind === 'code') show('pair');
  say(error.message, true);
  $('again').hidden = false;
}

async function connect() {
  show('clip');
  $('save').disabled = true;
  try {
    if (!page) {
      try {
        page = await readPage();
      } catch {
        show('none');
        say('The browser does not let extensions read this page.', true);
        return;
      }
      $('title').value = page.title;
      if (page.selection) document.querySelector('[value="selection"]').checked = true;
    }
    say('Looking for NoteDeck…');
    const { libraries } = await call(code, '/folders');
    const { folder } = await browserApi.storage.local.get('folder');
    const options = libraries.flatMap((library) => library.folders.map((path) => {
      const option = new Option(path ? `${library.name} / ${path}` : library.name, JSON.stringify([library.id, path]));
      option.selected = option.value === folder;
      return option;
    }));
    $('folder').replaceChildren(...options);
    preview();
    if (!options.length) say('Open a folder in NoteDeck first.', true);
  } catch (error) {
    failed(error);
  }
}

$('pair').addEventListener('submit', async (event) => {
  event.preventDefault();
  if (!await allowed(true)) return say('Allow the extension to reach 127.0.0.1, then pair again.', true);
  code = $('code').value.trim().toLowerCase();
  await browserApi.storage.local.set({ code });
  $('code').value = '';
  say('');
  await connect();
});

$('clip').addEventListener('change', (event) => {
  if (event.target.name === 'mode') preview();
});

$('clip').addEventListener('submit', async (event) => {
  event.preventDefault();
  $('save').disabled = true;
  try {
    if (!await allowed(true)) throw new Error('Allow the extension to reach 127.0.0.1, then save again.');
    const [library, folder] = JSON.parse($('folder').value);
    say('Saving…');
    const saved = await call(code, '/clip', {
      library,
      folder,
      title: $('title').value,
      url: page.url,
      tags: $('tags').value.split(',').map((t) => t.trim()).filter(Boolean),
      markdown: content(),
    });
    await browserApi.storage.local.set({ folder: $('folder').value });
    say(`Saved to ${saved.library} / ${saved.path}`);
  } catch (error) {
    failed(error);
    $('again').hidden = true;
    $('save').disabled = false;
  }
});

$('again').addEventListener('click', () => connect());
$('repair').addEventListener('click', () => {
  show('pair');
  say('');
});

(async () => {
  ({ code = '' } = await browserApi.storage.local.get('code'));
  if (code) await connect();
  else show('pair');
})();
