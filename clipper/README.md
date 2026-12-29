# NoteDeck Web Clipper

A browser extension that saves the page you are reading to NoteDeck as a Markdown note: the whole
article, the selected text, or a bookmark (title, address and description). It talks only to
NoteDeck on this computer, and reads a page only when you click its button.

## Set up

1. In NoteDeck, open **Settings, Web clipper**, switch it on and copy the pairing code.
2. Add the extension to your browser (below). There is no build step: the browser loads this folder.
3. Click the extension's button, paste the code and choose **Pair**.

### Chrome

1. Open `chrome://extensions`.
2. Switch on **Developer mode** (top right).
3. Choose **Load unpacked** and pick this `clipper` folder.

### Edge

1. Open `edge://extensions`.
2. Switch on **Developer mode** (left side).
3. Choose **Load unpacked** and pick this `clipper` folder.

### Firefox (121 or newer)

1. Open `about:debugging#/runtime/this-firefox`.
2. Choose **Load Temporary Add-on** and pick `manifest.json` in this folder.

Firefox removes a temporary add-on when it closes, so load it again next time. Installing it for good
needs an add-on signed by Mozilla.

## Good to know

- NoteDeck has to be running. While it is locked, nothing can be listed or saved.
- Notes are only saved to folders on this computer, not to folders opened over SSH.
- Pictures are saved as links. Nothing is downloaded.
- **New pairing code** in NoteDeck, or switching the clipper off, stops the old code from working.
- Permissions: `activeTab` and `scripting` to read the page you clicked on, `storage` for the pairing
  code and the last folder, and access to `http://127.0.0.1` to reach NoteDeck.

## Tests

    node --test clipper/test/*.test.js
