/* gorca Web Bridge - background (ADR-0040 W-2a/b).
 *
 * Holds the native-messaging port to gorca-webbridge, checks per-origin host
 * permission (two-key consent with gorca's [webbridge] enabled flag), injects
 * the audited isolated-world dispatcher on demand (top frame only) and relays
 * closed protocol commands.  It never reads page content and installs no page
 * listeners; the content dispatcher adds none either.
 */
"use strict";

const api = globalThis.browser || globalThis.chrome;
const PROTO = 1;
const HOST_NAME = "com.gorca.webbridge";
const INTENTS = ["primary", "double_click", "context_menu", "toggle", "select", "expand"];
const RECIPES = ["click", "double_click", "context_menu", "toggle", "select", "expand"];

const state = {
  port: null,
  connected: false,
  handshakeDone: false,
  nameSalt: "",
  enabled: false,
  grantedOrigins: [],
  reconnectTimer: null,
  backoff: 500,
  chain: Promise.resolve(),
  stopping: false
};

function isPrivate() {
  try {
    return !!(api.extension && api.extension.inIncognitoContext);
  } catch (_e) {
    return true;
  }
}

function version() {
  try {
    return api.runtime.getManifest().version || "0.0.0";
  } catch (_e) {
    return "0.0.0";
  }
}

async function browserName() {
  try {
    if (api.runtime && typeof api.runtime.getBrowserInfo === "function") {
      const info = await api.runtime.getBrowserInfo();
      const name = String(info && info.name || "").toLowerCase();
      if (name.includes("firefox")) return "firefox";
      return "chromium";
    }
  } catch (_e) {
    /* fall through */
  }
  const ua = (typeof navigator !== "undefined" && navigator.userAgent) || "";
  return ua.includes("Firefox") ? "firefox" : "chromium";
}

async function refreshPermissions() {
  try {
    const perms = await api.permissions.getAll();
    const origins = Array.isArray(perms && perms.origins) ? perms.origins.slice(0, 64) : [];
    state.grantedOrigins = origins.map(String);
  } catch (_e) {
    state.grantedOrigins = [];
  }
  if (state.port && state.connected) {
    try {
      state.port.postMessage({ v: PROTO, type: "permissions", origins: state.grantedOrigins });
    } catch (_e) {
      /* disconnect handler will clean up */
    }
  }
  if (state.grantedOrigins.length === 0) {
    if (state.reconnectTimer) {
      clearTimeout(state.reconnectTimer);
      state.reconnectTimer = null;
    }
    if (state.port) {
      try { state.port.disconnect(); } catch (_e) { /* ignore */ }
      state.port = null;
      state.connected = false;
      state.handshakeDone = false;
    }
  } else if (!state.port && !state.reconnectTimer && !isPrivate()) {
    connectPort();
  }
}

function scheduleReconnect() {
  if (state.reconnectTimer || isPrivate() || state.grantedOrigins.length === 0) return;
  const delay = state.backoff;
  state.backoff = Math.min(1000, state.backoff * 2);
  state.reconnectTimer = setTimeout(async () => {
    state.reconnectTimer = null;
    await refreshPermissions();
    if (!state.port && state.grantedOrigins.length > 0 && !isPrivate()) connectPort();
  }, delay);
}

async function connectPort() {
  if (state.port || isPrivate() || state.grantedOrigins.length === 0) return;
  let port;
  try {
    port = api.runtime.connectNative(HOST_NAME);
  } catch (_e) {
    scheduleReconnect();
    return;
  }
  state.port = port;
  state.connected = false;
  state.handshakeDone = false;
  port.onMessage.addListener((msg) => {
    if (msg && msg.type === "hello_ack") {
      onHelloAck(msg);
      return;
    }
    if (!state.connected) return;
    state.chain = state.chain.then(() => onNativeCommand(msg)).catch(() => {});
  });
  port.onDisconnect.addListener(() => {
    const wasCurrent = state.port === port;
    if (!wasCurrent) return;
    state.port = null;
    state.connected = false;
    state.handshakeDone = false;
    state.nameSalt = "";
    scheduleReconnect();
  });
  const bn = await browserName();
  try {
    port.postMessage({
      v: PROTO,
      type: "hello",
      proto: PROTO,
      extension_id: api.runtime.id,
      browser: bn,
      version: version(),
      private: isPrivate(),
      origins: state.grantedOrigins.slice()
    });
  } catch (_e) {
    try { port.disconnect(); } catch (_e2) { /* ignore */ }
  }
}

function onHelloAck(msg) {
  if (msg.ok === true) {
    state.connected = true;
    state.handshakeDone = true;
    state.nameSalt = typeof msg.name_salt === "string" ? msg.name_salt : "";
    state.enabled = msg.enabled === true;
    state.backoff = 500;
    return;
  }
  // VersionMismatch / Forbidden / Private / Malformed: fail closed, close port.
  state.connected = false;
  state.handshakeDone = false;
  const port = state.port;
  state.port = null;
  if (port) {
    try { port.disconnect(); } catch (_e) { /* ignore */ }
  }
  if (msg.error !== "Private") scheduleReconnect();
}

function originPattern(origin) {
  if (typeof origin !== "string") return null;
  try {
    const u = new URL(origin);
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    if (u.origin !== origin) return null;
    return u.protocol + "//" + u.hostname + "/*";
  } catch (_e) {
    return null;
  }
}

async function originAllowed(origin) {
  const pattern = originPattern(origin);
  if (!pattern) return false;
  try {
    return await api.permissions.contains({ origins: [pattern] });
  } catch (_e) {
    return false;
  }
}

async function activeTab() {
  const tabs = await api.tabs.query({ active: true, currentWindow: true });
  if (!tabs || !tabs.length || tabs[0].id === undefined) return null;
  return tabs[0];
}

// Runs in the extension's isolated world of the top frame.  The isolated world
// global is installed by content.js (injected first); it is never shared with
// the page's main world.
function invokeDispatcher(payload) {
  const wb = globalThis.__gorcaWebBridge;
  if (!wb || typeof wb.handle !== "function") return { ok: false, error: "NotInjected" };
  return wb.handle(payload);
}

async function callTab(payload) {
  let tab;
  try {
    tab = await activeTab();
  } catch (_e) {
    return { ok: false, error: "Denied" };
  }
  if (!tab) return { ok: false, error: "Denied" };
  try {
    await api.scripting.executeScript({ target: { tabId: tab.id }, files: ["content.js"] });
    const results = await api.scripting.executeScript({
      target: { tabId: tab.id },
      func: invokeDispatcher,
      args: [payload]
    });
    const first = Array.isArray(results) ? results.find((r) => r && r.frameId === 0) || results[0] : results;
    const res = first && first.result;
    if (!res || typeof res !== "object") return { ok: false, error: "Internal" };
    return res;
  } catch (_e) {
    return { ok: false, error: "Internal" };
  }
}

function pickResolve(res) {
  if (res.ok === true) {
    return {
      ok: true,
      handle: res.handle,
      rect: res.rect,
      flags: res.flags,
      state: res.state
    };
  }
  return { ok: false, error: res.error || "Internal" };
}

function pickDispatch(res) {
  if (res.ok === true) {
    return {
      ok: true,
      delivered: !!res.delivered,
      cancelled: !!res.cancelled,
      focused: !!res.focused,
      state: res.state || {},
      rect: res.rect
    };
  }
  return { ok: false, error: res.error || "Internal" };
}

function post(msg) {
  if (!state.port) return;
  try {
    state.port.postMessage(msg);
  } catch (_e) {
    /* onDisconnect handles teardown */
  }
}

async function onNativeCommand(msg) {
  if (!msg || typeof msg !== "object") return;
  const id = Number.isInteger(msg.id) ? msg.id : 0;
  const type = msg.type;
  if (type === "ping") {
    post({ v: PROTO, type: "pong", id: id, ok: true });
    return;
  }
  if (type === "status") {
    post({
      v: PROTO,
      type: "status_reply",
      id: id,
      ok: true,
      proto: PROTO,
      extension_id: api.runtime.id,
      browser: await browserName(),
      version: version(),
      private: isPrivate(),
      origins: state.grantedOrigins.slice(),
      ready: state.connected,
      enabled: state.enabled
    });
    return;
  }
  if (type === "resolve") {
    if (typeof msg.origin !== "string" || !INTENTS.includes(msg.intent)) {
      post({ v: PROTO, type: "resolved", id: id, ok: false, error: "BadIntent" });
      return;
    }
    if (isPrivate()) {
      post({ v: PROTO, type: "resolved", id: id, ok: false, error: "Private" });
      return;
    }
    if (!(await originAllowed(msg.origin))) {
      post({ v: PROTO, type: "resolved", id: id, ok: false, error: "NotPermitted" });
      return;
    }
    const res = await callTab({
      op: "resolve",
      origin: msg.origin,
      descriptor: msg.descriptor,
      intent: msg.intent,
      salt: state.nameSalt
    });
    post(Object.assign({ v: PROTO, type: "resolved", id: id }, pickResolve(res)));
    return;
  }
  if (type === "dispatch") {
    if (typeof msg.handle !== "string" || !RECIPES.includes(msg.recipe)) {
      post({ v: PROTO, type: "dispatched", id: id, ok: false, error: "BadRecipe" });
      return;
    }
    if (isPrivate()) {
      post({ v: PROTO, type: "dispatched", id: id, ok: false, error: "Private" });
      return;
    }
    const res = await callTab({ op: "dispatch", handle: msg.handle, recipe: msg.recipe });
    post(Object.assign({ v: PROTO, type: "dispatched", id: id }, pickDispatch(res)));
    return;
  }
  if (type === "release") {
    if (typeof msg.handle !== "string") {
      post({ v: PROTO, type: "released", id: id, ok: false, error: "BadHandle" });
      return;
    }
    const res = await callTab({ op: "release", handle: msg.handle });
    post({ v: PROTO, type: "released", id: id, ok: res.ok === true, error: res.ok === true ? undefined : (res.error || "Internal") });
    return;
  }
  if (type === "invalidate") {
    const res = await callTab({ op: "invalidate" });
    post({ v: PROTO, type: "invalidated", id: id, ok: res.ok === true });
    return;
  }
  post({ v: PROTO, type: "error", id: id, error: "Unsupported" });
}

if (api.permissions && api.permissions.onAdded) {
  api.permissions.onAdded.addListener(() => { refreshPermissions(); });
  api.permissions.onRemoved.addListener(() => { refreshPermissions(); });
}

if (api.action && api.action.onClicked) {
  api.action.onClicked.addListener(async () => {
    let tab;
    try {
      tab = await activeTab();
    } catch (_e) {
      return;
    }
    if (!tab || !tab.url) return;
    let origin;
    try {
      origin = new URL(tab.url).origin;
    } catch (_e) {
      return;
    }
    const pattern = originPattern(origin);
    if (!pattern) return;
    try {
      const granted = await api.permissions.request({ origins: [pattern] });
      if (granted) await refreshPermissions();
    } catch (_e) {
      /* user denied or prompt unavailable: fail closed, no connection */
    }
  });
}

refreshPermissions();
