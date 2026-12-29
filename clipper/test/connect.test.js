const test = require('node:test');
const assert = require('node:assert');
const { proof, find, call } = require('../connect.js');

const CODE = 'ab'.repeat(32);

/** A fetch that answers on `port`, knowing `code`. */
function app(port, code, sent = []) {
  return async (url, request) => {
    const at = new URL(url);
    if (Number(at.port) !== port) throw new TypeError('refused');
    sent.push(request.headers);
    if (at.pathname === '/ping') {
      const nonce = request.headers['X-NoteDeck-Nonce'];
      return { ok: true, status: 200, json: async () => ({ app: 'NoteDeck', proof: await proof(code, port, nonce) }) };
    }
    return { ok: false, status: 423, json: async () => ({ error: 'NoteDeck is locked.' }) };
  };
}

test('the proof is the one the app makes', async () => {
  // The same numbers as in `src-tauri/src/clipper.rs`.
  assert.strictEqual(await proof(CODE, 47821, '00112233445566778899aabbccddeeff'),
    'd837304c35debe92eda09e844125ac20daf95e1686c5b62eeecbf428f7fe99e5');
});

test('finds NoteDeck on a later port', async () => {
  assert.strictEqual(await find(CODE, app(47823, CODE)), 'http://127.0.0.1:47823');
});

test('the code is not sent to a program that does not know it', async () => {
  const sent = [];
  await assert.rejects(call(CODE, '/folders', null, app(47821, 'cd'.repeat(32), sent)), { kind: 'code' });
  assert.ok(sent.length && sent.every((h) => !h.Authorization));
});

test('says when NoteDeck is not there, and passes on its errors', async () => {
  await assert.rejects(find(CODE, app(1, CODE)), { kind: 'off' });
  await assert.rejects(call(CODE, '/folders', null, app(47821, CODE)), { message: 'NoteDeck is locked.' });
});
