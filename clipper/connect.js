// Talking to NoteDeck on this computer (`src-tauri/src/clipper.rs`).
(() => {
  const PORTS = [47821, 47822, 47823, 47824, 47825];
  const MAX_BODY = 5 * 1024 * 1024;
  const NOT_RUNNING = 'NoteDeck is not running, or the web clipper is switched off (NoteDeck, Settings, Web clipper).';
  const NOT_PAIRED = 'The pairing code does not match. Copy the code from NoteDeck, Settings, Web clipper.';

  const bytes = (text) => new TextEncoder().encode(text);
  const hex = (buffer) => Array.from(new Uint8Array(buffer), (b) => b.toString(16).padStart(2, '0')).join('');

  class ClipError extends Error {
    constructor(kind, message) {
      super(message);
      this.kind = kind;
    }
  }

  /** What NoteDeck answers when it knows the code: proof that the code may be sent to it. */
  async function proof(code, port, nonce) {
    const key = await crypto.subtle.importKey('raw', bytes(code), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
    return hex(await crypto.subtle.sign('HMAC', key, bytes(`notedeck-clipper:${port}:${nonce}`)));
  }

  /** The address of the NoteDeck this code belongs to. The code itself is not sent. */
  async function find(code, get = fetch) {
    let seen = false;
    for (const port of PORTS) {
      const base = `http://127.0.0.1:${port}`;
      const nonce = hex(crypto.getRandomValues(new Uint8Array(16)));
      try {
        const answer = await get(`${base}/ping`, {
          headers: { 'X-NoteDeck-Nonce': nonce },
          redirect: 'error',
          signal: AbortSignal.timeout(1500),
        });
        const body = await answer.json();
        if (body.app !== 'NoteDeck') continue;
        seen = true;
        if (body.proof === await proof(code, port, nonce)) return base;
      } catch {
        // Nothing there, or something else.
      }
    }
    throw seen ? new ClipError('code', NOT_PAIRED) : new ClipError('off', NOT_RUNNING);
  }

  /** Ask NoteDeck for `path`; `clip` makes it a POST. */
  async function call(code, path, clip, get = fetch) {
    const base = await find(code, get);
    const headers = { Authorization: `Bearer ${code}` };
    const request = { headers, redirect: 'error', signal: AbortSignal.timeout(15000) };
    if (clip) {
      headers['Content-Type'] = 'application/json';
      request.method = 'POST';
      request.body = JSON.stringify(clip);
      if (bytes(request.body).length > MAX_BODY) throw new ClipError('size', 'This page is too large to clip (more than 5 MB).');
    }
    let answer;
    let body;
    try {
      answer = await get(base + path, request);
      body = await answer.json();
    } catch {
      throw new ClipError('off', clip ? 'NoteDeck stopped answering. Look in the folder before you save again.' : NOT_RUNNING);
    }
    if (answer.ok) return body;
    throw new ClipError(answer.status === 401 ? 'code' : 'refused', body.error || 'NoteDeck refused the request.');
  }

  const api = { PORTS, proof, find, call };
  if (typeof module !== 'undefined') module.exports = api;
  else globalThis.NoteDeckConnect = api;
})();
