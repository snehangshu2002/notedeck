/**
 * Live co-editing for files in SSH libraries (Overleaf style).
 *
 * The text is a Yjs document bound to CodeMirror by y-codemirror.next, which also draws the
 * other people's cursors and selections with their names. Messages (Yjs sync and awareness,
 * base64) travel through the Tauri backend to a relay on the server (src-tauri/src/collab.rs),
 * which forwards them to everyone else who has the same file open.
 */
import * as Y from 'yjs';
import { yCollab, yUndoManagerKeymap } from 'y-codemirror.next';
import * as awarenessProtocol from 'y-protocols/awareness';
import * as syncProtocol from 'y-protocols/sync';
import * as encoding from 'lib0/encoding';
import * as decoding from 'lib0/decoding';
import { EditorState, Prec } from '@codemirror/state';
import { keymap } from '@codemirror/view';
import { undoBoundary } from './block-commands.js';
import { paneRefresh } from './panes.js';

const MSG_SYNC = 0;
const MSG_AWARENESS = 1;
const SYNC_WAIT_MS = 5000;

const COLORS = ['#e5484d', '#f76b15', '#ffc53d', '#46a758', '#12a594', '#0090ff', '#3e63dd', '#8e4ec6', '#d6409f', '#ad7f58'];

function hash(s) {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function toB64(u8) {
  let s = '';
  for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode.apply(null, u8.subarray(i, i + 0x8000));
  return btoa(s);
}

function fromB64(b64) {
  const s = atob(b64);
  const u8 = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) u8[i] = s.charCodeAt(i);
  return u8;
}

function tauri() {
  const t = window.__TAURI__;
  if (!t || !t.core || !t.event) throw new Error('Tauri API unavailable');
  return t;
}

function initials(name) {
  const parts = String(name || '?').trim().split(/\s+/).filter(Boolean);
  return ((parts[0] || '?')[0] + (parts.length > 1 ? parts[parts.length - 1][0] : '')).toUpperCase();
}

/**
 * Start collaborating on `root`/`path` in `view`.
 * `opts.compartment`/`opts.historyCompartment`/`opts.readOnlyCompartment` are reconfigured;
 * `opts.hostEl` gets the presence badges; `opts.onChange(text)` reports the merged text.
 * Returns `{ destroy() }`.
 */
export function startCollab(view, opts) {
  const { root, path, compartment, historyCompartment, readOnlyCompartment, hostEl } = opts;
  const t = tauri();
  const ydoc = new Y.Doc();
  const ytext = ydoc.getText('text');
  const awareness = new awarenessProtocol.Awareness(ydoc);
  const peerClients = new Map(); // relay client id -> Set of Yjs client ids
  let destroyed = false;
  let attached = false;
  let unlisten = null;
  let pending = []; // messages that arrived before the room was set up
  let ready = false;
  let syncTimer = null;
  let rejoinTimer = null;
  let drops = 0; // lets a join notice the connection dropped again while it waited

  const badge = document.createElement('div');
  badge.className = 'nd-collab-badge';
  badge.title = 'Live collaboration';
  hostEl.appendChild(badge);

  function status(text, cls) {
    badge.dataset.state = cls || '';
    badge.dataset.status = text || '';
  }

  function renderPresence() {
    const states = [...awareness.getStates().entries()].filter(([id]) => id !== ydoc.clientID);
    badge.innerHTML = '';
    const me = awareness.getLocalState()?.user;
    for (const [, st] of states) {
      const u = st && st.user;
      if (!u) continue;
      const dot = document.createElement('span');
      dot.className = 'nd-collab-peer';
      dot.style.background = u.color;
      dot.textContent = initials(u.name);
      dot.title = u.email ? `${u.name} <${u.email}>` : u.name;
      badge.appendChild(dot);
    }
    const label = document.createElement('span');
    label.className = 'nd-collab-label';
    const n = badge.childElementCount;
    label.textContent = badge.dataset.state === 'offline' ? 'offline' : n ? (n === 1 ? '1 other editing' : `${n} others editing`) : 'live';
    if (me) label.title = `You are ${me.name}`;
    badge.appendChild(label);
  }

  function send(u8) {
    if (destroyed) return;
    t.core.invoke('collab_send', { root, path, data: toB64(u8) }).catch(() => {});
  }

  function sendSyncStep1() {
    const enc = encoding.createEncoder();
    encoding.writeVarUint(enc, MSG_SYNC);
    syncProtocol.writeSyncStep1(enc, ydoc);
    send(encoding.toUint8Array(enc));
  }

  function sendFullUpdate() {
    const enc = encoding.createEncoder();
    encoding.writeVarUint(enc, MSG_SYNC);
    syncProtocol.writeUpdate(enc, Y.encodeStateAsUpdate(ydoc));
    send(encoding.toUint8Array(enc));
  }

  function sendAwareness(ids) {
    const enc = encoding.createEncoder();
    encoding.writeVarUint(enc, MSG_AWARENESS);
    encoding.writeVarUint8Array(enc, awarenessProtocol.encodeAwarenessUpdate(awareness, ids));
    send(encoding.toUint8Array(enc));
  }

  ydoc.on('update', (update, origin) => {
    if (origin === 'remote') return;
    const enc = encoding.createEncoder();
    encoding.writeVarUint(enc, MSG_SYNC);
    syncProtocol.writeUpdate(enc, update);
    send(encoding.toUint8Array(enc));
  });

  awareness.on('update', ({ added, updated, removed }, origin) => {
    const changed = added.concat(updated, removed);
    if (origin === 'local') {
      sendAwareness(changed);
    } else if (typeof origin === 'number') {
      let set = peerClients.get(origin);
      if (!set) peerClients.set(origin, (set = new Set()));
      for (const id of added.concat(updated)) set.add(id);
      for (const id of removed) set.delete(id);
    }
  });
  awareness.on('change', renderPresence);

  function handle(from, b64) {
    let dec;
    try {
      dec = decoding.createDecoder(fromB64(b64));
    } catch {
      return;
    }
    const type = decoding.readVarUint(dec);
    if (type === MSG_SYNC) {
      const enc = encoding.createEncoder();
      encoding.writeVarUint(enc, MSG_SYNC);
      const kind = syncProtocol.readSyncMessage(dec, enc, ydoc, 'remote');
      if (encoding.length(enc) > 1) send(encoding.toUint8Array(enc));
      if (!attached && (kind === syncProtocol.messageYjsSyncStep2 || kind === syncProtocol.messageYjsUpdate)) attach();
    } else if (type === MSG_AWARENESS) {
      awarenessProtocol.applyAwarenessUpdate(awareness, decoding.readVarUint8Array(dec), from);
    }
  }

  // Bind the Yjs text to the editor: the editor shows the shared text from now on.
  function attach() {
    if (attached || destroyed) return;
    attached = true;
    clearTimeout(syncTimer);
    const shared = ytext.toString();
    const current = view.state.doc.toString();
    const undoManager = new Y.UndoManager(ytext);
    const effects = [
      compartment.reconfigure([
        yCollab(ytext, awareness, { undoManager }),
        undoBoundary.of(() => undoManager.stopCapturing()),
        Prec.highest(keymap.of(yUndoManagerKeymap)),
      ]),
      historyCompartment.reconfigure([]),
      readOnlyCompartment.reconfigure([]),
    ];
    if (shared !== current) {
      view.dispatch({ changes: { from: 0, to: current.length, insert: shared }, effects });
    } else {
      view.dispatch({ effects });
    }
    status('live', 'live');
    renderPresence();
  }

  function onEvent(ev) {
    const p = ev.payload || {};
    if (p.root !== root) return;
    if (p.t === 'down') {
      drops++;
      status('offline', 'offline');
      // No 'left' will come for the old connection, and ids are new after a rejoin.
      const gone = [...peerClients.values()].flatMap((ids) => [...ids]);
      awarenessProtocol.removeAwarenessStates(awareness, gone, 'remote');
      peerClients.clear();
      renderPresence();
      scheduleRejoin();
      return;
    }
    if (p.path !== path) return;
    if (p.t === 'left') {
      const ids = peerClients.get(p.from);
      if (ids && ids.size) awarenessProtocol.removeAwarenessStates(awareness, [...ids], 'remote');
      peerClients.delete(p.from);
      return;
    }
    if (p.t === 'msg' && typeof p.data === 'string') {
      if (!ready) pending.push(p);
      else handle(p.from, p.data);
    }
  }

  async function join(rejoin) {
    const dropsBefore = drops;
    const res = await t.core.invoke('collab_join', { root, path });
    if (destroyed) return;
    const id = res.identity || {};
    const name = id.name || 'Someone';
    const color = COLORS[hash(id.email || name) % COLORS.length];
    awareness.setLocalStateField('user', { name, email: id.email || '', color, colorLight: color + '33' });
    if (!rejoin && res.peers === 0) {
      // First one in: the file's text starts the shared document.
      ytext.insert(0, view.state.doc.toString());
      ready = true;
      attach();
    } else {
      ready = true;
      // Wait for the others' text before typing, so nothing is typed into a stale copy.
      if (!attached) view.dispatch({ effects: readOnlyCompartment.reconfigure(EditorState.readOnly.of(true)) });
      if (rejoin) sendFullUpdate();
      sendSyncStep1();
      if (!attached) {
        syncTimer = setTimeout(() => {
          // Nobody answered: carry on alone with the file's text.
          if (!attached && !destroyed) {
            ytext.insert(0, view.state.doc.toString());
            attach();
          }
        }, SYNC_WAIT_MS);
      }
    }
    sendAwareness([ydoc.clientID]);
    const queued = pending;
    pending = [];
    for (const p of queued) handle(p.from, p.data);
    // attach() does this the first time only.
    if (rejoin && attached && drops === dropsBefore) {
      status('live', 'live');
      renderPresence();
    }
  }

  function scheduleRejoin() {
    if (destroyed || rejoinTimer) return;
    rejoinTimer = setTimeout(async () => {
      rejoinTimer = null;
      try {
        ready = false;
        await join(true);
      } catch {
        scheduleRejoin();
      }
    }, 3000);
  }

  (async () => {
    try {
      unlisten = await t.event.listen('collab', onEvent);
      if (destroyed) {
        unlisten();
        return;
      }
      status('connecting', 'connecting');
      await join(false);
    } catch (e) {
      status(String(e), 'offline');
      badge.title = `Live collaboration unavailable: ${e}`;
      badge.textContent = 'solo';
    }
  })();

  /** For the editors of columns and tabs, which are not the editor this binds. */
  const presence = {
    /** The others' cursors, as places of the text. */
    cursors() {
      const out = [];
      if (!attached || destroyed) return out;
      for (const [id, st] of awareness.getStates()) {
        if (id === ydoc.clientID || !st?.cursor?.anchor || !st.cursor.head) continue;
        const anchor = Y.createAbsolutePositionFromRelativePosition(st.cursor.anchor, ydoc);
        const head = Y.createAbsolutePositionFromRelativePosition(st.cursor.head, ydoc);
        if (!anchor || !head || anchor.type !== ytext || head.type !== ytext) continue;
        out.push({ anchor: anchor.index, head: head.index, color: st.user?.color ?? COLORS[0], name: st.user?.name ?? '' });
      }
      return out;
    },
    setCursor(anchor, head) {
      if (!attached || destroyed || anchor > ytext.length || head > ytext.length) return;
      awareness.setLocalStateField('cursor', {
        anchor: Y.createRelativePositionFromTypeIndex(ytext, anchor),
        head: Y.createRelativePositionFromTypeIndex(ytext, head),
      });
    },
  };
  // The panes draw the others' cursors again when they move.
  let queued = false;
  awareness.on('change', ({ added, updated, removed }) => {
    if (queued || !added.concat(updated, removed).some((id) => id !== ydoc.clientID)) return;
    queued = true;
    queueMicrotask(() => {
      queued = false;
      if (!destroyed) view.dispatch({ effects: paneRefresh.of(null) });
    });
  });

  return {
    presence,
    destroy() {
      if (destroyed) return;
      awarenessProtocol.removeAwarenessStates(awareness, [ydoc.clientID], 'local');
      destroyed = true;
      clearTimeout(syncTimer);
      clearTimeout(rejoinTimer);
      if (unlisten) unlisten();
      t.core.invoke('collab_leave', { root, path }).catch(() => {});
      awareness.destroy();
      ydoc.destroy();
      badge.remove();
    },
  };
}
