// Minimal offline Web Audio / MediaRecorder glue for `audio_recorder.rs`.
// Zero external dependencies; guarantees all MediaStreamTracks, AudioContext, RAF loops,
// and preview ObjectURLs are cleaned up on Stop, Cancel, or modal close.

const MIME_CANDIDATES = [
  { mime: "audio/webm;codecs=opus", ext: "webm" },
  { mime: "audio/webm", ext: "webm" },
  { mime: "audio/ogg;codecs=opus", ext: "ogg" },
  { mime: "audio/mp4", ext: "m4a" },
];

let stream = null;
let recorder = null;
let chunks = [];
let audioCtx = null;
let analyser = null;
let meterData = null;
let rafId = 0;
let levelCb = null;
let endedCb = null;
let stopPromise = null;
let stopResolve = null;
let cancelled = false;

let activeMime = "audio/webm";
let activeExt = "webm";

let previewBlob = null;
let previewUrl = null;
let previewExt = "webm";

function pickMime() {
  if (typeof MediaRecorder === "undefined" || typeof MediaRecorder.isTypeSupported !== "function") {
    return { mime: "", ext: "webm" };
  }
  for (const c of MIME_CANDIDATES) {
    try {
      if (MediaRecorder.isTypeSupported(c.mime)) {
        return c;
      }
    } catch {
      // Ignore probe error and keep checking.
    }
  }
  return { mime: "", ext: "webm" };
}

function mimeToExt(mime) {
  const m = String(mime || "").toLowerCase();
  if (m.includes("ogg")) return "ogg";
  if (m.includes("mp4") || m.includes("m4a") || m.includes("aac")) return "m4a";
  if (m.includes("wav")) return "wav";
  if (m.includes("mpeg") || m.includes("mp3")) return "mp3";
  return "webm";
}

function friendlyMicError(err) {
  const name = err?.name || "";
  if (name === "NotAllowedError" || name === "PermissionDeniedError") {
    return "Microphone access was denied. Allow microphone access in your system or browser settings and try again.";
  }
  if (name === "NotFoundError" || name === "DevicesNotFoundError") {
    return "No microphone was found. Connect a microphone and try again.";
  }
  if (name === "NotReadableError" || name === "TrackStartError") {
    return "Your microphone is busy or cannot be started. Close other apps using it and try again.";
  }
  if (name === "SecurityError") {
    return "Microphone access is blocked by security settings.";
  }
  if (name === "AbortError") {
    return "Microphone access was interrupted. Please try again.";
  }
  return err?.message ? `Could not start recording: ${err.message}` : "Could not access the microphone.";
}

function stopMeter() {
  if (rafId) {
    cancelAnimationFrame(rafId);
    rafId = 0;
  }
  if (audioCtx) {
    const ctx = audioCtx;
    audioCtx = null;
    try {
      ctx.close().catch(() => {});
    } catch {
      // Ignore close errors.
    }
  }
  analyser = null;
  meterData = null;
  if (typeof levelCb === "function") {
    try {
      levelCb(0);
    } catch {
      // Ignore callback error after unmount.
    }
  }
}

function stopTracks() {
  if (!stream) return;
  const s = stream;
  stream = null;
  for (const track of s.getTracks()) {
    try {
      track.onended = null;
      track.stop();
    } catch {
      // Ignore track stop errors.
    }
  }
}

function releaseActive() {
  stopMeter();
  stopTracks();
  if (recorder) {
    recorder.ondataavailable = null;
    recorder.onstop = null;
    recorder.onerror = null;
    recorder = null;
  }
  levelCb = null;
  endedCb = null;
}

function revokePreview() {
  if (previewUrl) {
    try {
      URL.revokeObjectURL(previewUrl);
    } catch {
      // Ignore revoke errors.
    }
    previewUrl = null;
  }
  previewBlob = null;
}

function startMeter(mediaStream, onLevel) {
  levelCb = typeof onLevel === "function" ? onLevel : null;
  if (!levelCb) return;
  const Ctx = window.AudioContext || window.webkitAudioContext;
  if (!Ctx) return;
  try {
    audioCtx = new Ctx();
    if (audioCtx.state === "suspended") {
      audioCtx.resume().catch(() => {});
    }
    const source = audioCtx.createMediaStreamSource(mediaStream);
    analyser = audioCtx.createAnalyser();
    analyser.fftSize = 256;
    analyser.smoothingTimeConstant = 0.7;
    source.connect(analyser);
    meterData = new Uint8Array(analyser.fftSize);

    const tick = () => {
      if (!analyser || !meterData) return;
      if (recorder && recorder.state === "paused") {
        levelCb?.(0);
      } else {
        analyser.getByteTimeDomainData(meterData);
        let sum = 0;
        for (let i = 0; i < meterData.length; i++) {
          const v = (meterData[i] - 128) / 128;
          sum += v * v;
        }
        const rms = Math.sqrt(sum / meterData.length);
        // Scale gently so normal speech spans ~20%–90% of the meter.
        const level = Math.min(1, Math.max(0, rms * 3.2));
        levelCb?.(level);
      }
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);
  } catch {
    stopMeter();
  }
}

export function isRecordingSupported() {
  return Boolean(
    typeof navigator !== "undefined" &&
      navigator.mediaDevices &&
      typeof navigator.mediaDevices.getUserMedia === "function" &&
      typeof MediaRecorder !== "undefined",
  );
}

export async function startRecording(onLevel, onEnded) {
  cancelRecording();
  if (!isRecordingSupported()) {
    throw new Error("Audio recording is not supported in this webview.");
  }

  cancelled = false;
  chunks = [];
  stopPromise = null;
  stopResolve = null;

  let mediaStream;
  try {
    mediaStream = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch (err) {
    throw new Error(friendlyMicError(err));
  }

  // If the modal was closed while awaiting permission, release immediately.
  if (cancelled) {
    for (const t of mediaStream.getTracks()) {
      try {
        t.stop();
      } catch {}
    }
    throw new Error("Recording cancelled.");
  }

  stream = mediaStream;
  endedCb = typeof onEnded === "function" ? onEnded : null;
  for (const track of stream.getTracks()) {
    track.onended = () => {
      if (recorder && recorder.state !== "inactive") {
        try {
          endedCb?.();
        } catch {}
      }
    };
  }

  const chosen = pickMime();
  activeMime = chosen.mime || "";
  activeExt = chosen.ext;

  let mr;
  try {
    mr = activeMime ? new MediaRecorder(stream, { mimeType: activeMime }) : new MediaRecorder(stream);
  } catch {
    try {
      mr = new MediaRecorder(stream);
      activeMime = mr.mimeType || "";
      activeExt = mimeToExt(activeMime);
    } catch (err) {
      releaseActive();
      throw new Error(friendlyMicError(err));
    }
  }

  if (mr.mimeType) {
    activeMime = mr.mimeType;
    activeExt = mimeToExt(activeMime);
  }

  recorder = mr;
  mr.ondataavailable = (ev) => {
    if (!cancelled && ev.data && ev.data.size > 0) {
      chunks.push(ev.data);
    }
  };
  mr.onerror = () => {
    // Allow stopRecording() to finalize gracefully.
  };

  stopPromise = new Promise((resolve) => {
    stopResolve = resolve;
  });

  mr.onstop = () => {
    const resolve = stopResolve;
    stopResolve = null;
    if (cancelled) {
      chunks = [];
      releaseActive();
      resolve?.(null);
      return;
    }
    const finalMime = mr.mimeType || activeMime || "audio/webm";
    const finalExt = mimeToExt(finalMime);
    const blob = new Blob(chunks, { type: finalMime });
    chunks = [];
    revokePreview();
    previewBlob = blob;
    previewExt = finalExt;
    previewUrl = URL.createObjectURL(blob);
    releaseActive();
    resolve?.({
      url: previewUrl,
      mimeType: finalMime,
      ext: finalExt,
      size: blob.size,
    });
  };

  startMeter(stream, onLevel);
  mr.start(250);
  return { mimeType: activeMime || "audio/webm", ext: activeExt };
}

export function pauseRecording() {
  if (!recorder || recorder.state !== "recording" || typeof recorder.pause !== "function") {
    return false;
  }
  try {
    recorder.pause();
    levelCb?.(0);
    return true;
  } catch {
    return false;
  }
}

export function resumeRecording() {
  if (!recorder || recorder.state !== "paused" || typeof recorder.resume !== "function") {
    return false;
  }
  try {
    recorder.resume();
    return true;
  } catch {
    return false;
  }
}

export async function stopRecording() {
  if (!recorder) {
    releaseActive();
    if (previewUrl && previewBlob) {
      return {
        url: previewUrl,
        mimeType: previewBlob.type || activeMime || "audio/webm",
        ext: previewExt,
        size: previewBlob.size,
      };
    }
    return null;
  }

  const mr = recorder;
  const pending = stopPromise;
  if (mr.state === "inactive") {
    releaseActive();
    return null;
  }

  let timer = 0;
  const fallback = new Promise((resolve) => {
    timer = setTimeout(() => {
      if (stopResolve) {
        const res = stopResolve;
        stopResolve = null;
        releaseActive();
        res(null);
      }
      resolve(null);
    }, 3000);
  });

  try {
    mr.stop();
  } catch {
    clearTimeout(timer);
    releaseActive();
    return null;
  }

  const result = pending ? await Promise.race([pending, fallback]) : null;
  clearTimeout(timer);
  stopTracks();
  stopMeter();
  return result;
}

export function cancelRecording() {
  cancelled = true;
  const mr = recorder;
  const pendingResolve = stopResolve;
  stopResolve = null;
  stopPromise = null;
  chunks = [];
  if (mr && mr.state !== "inactive") {
    try {
      mr.ondataavailable = null;
      mr.onstop = null;
      mr.stop();
    } catch {
      // Ignore stop errors during cancel.
    }
  }
  releaseActive();
  revokePreview();
  pendingResolve?.(null);
}

export function discardPreview() {
  revokePreview();
}

function bytesToBase64(bytes) {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    const slice = bytes.subarray(i, i + chunk);
    binary += String.fromCharCode.apply(null, slice);
  }
  return btoa(binary);
}

export async function getPreviewBase64() {
  if (!previewBlob || previewBlob.size === 0) {
    throw new Error("No recorded audio to save.");
  }
  const buf = await previewBlob.arrayBuffer();
  const base64 = bytesToBase64(new Uint8Array(buf));
  return {
    ext: previewExt || "webm",
    base64,
    size: previewBlob.size,
  };
}

export function attachPreviewAudio(hostEl, url) {
  if (!hostEl) return;
  clearPreviewAudio(hostEl);
  if (!url) return;
  try {
    const audio = document.createElement("audio");
    audio.className = "nd-audio-player";
    audio.controls = true;
    audio.preload = "metadata";
    audio.src = url;
    hostEl.appendChild(audio);
  } catch {
    // Ignore DOM media errors.
  }
}

export function clearPreviewAudio(hostEl) {
  if (!hostEl) return;
  try {
    const audios = hostEl.querySelectorAll("audio");
    for (const el of audios) {
      if (typeof el.pause === "function") {
        el.pause();
      }
      el.removeAttribute("src");
      if (typeof el.load === "function") {
        el.load();
      }
    }
    hostEl.replaceChildren();
  } catch {
    // Ignore DOM media errors.
  }
}

/** Insert `text` into the currently active writable CodeMirror editor if present. */
export function insertIntoActiveNote(text) {
  try {
    const view = document.querySelector(".cm-content")?.cmTile?.root?.view ?? null;
    if (!view || !view.state || view.state.readOnly) {
      return false;
    }
    view.dispatch(view.state.replaceSelection(String(text ?? "")));
    if (typeof view.focus === "function") {
      view.focus();
    }
    return true;
  } catch {
    return false;
  }
}

/** Copy text to clipboard, returning true on success. */
export async function copyText(text) {
  const s = String(text ?? "");
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      await navigator.clipboard.writeText(s);
      return true;
    }
  } catch {
    // Fall through to execCommand fallback.
  }
  try {
    const ta = document.createElement("textarea");
    ta.value = s;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.left = "-9999px";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    ta.remove();
    return Boolean(ok);
  } catch {
    return false;
  }
}
