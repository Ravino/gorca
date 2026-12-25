/* gorca Web Bridge - isolated-world dispatcher (ADR-0040 W-2a/b).
 *
 * Injected on demand by background.js via scripting.executeScript into the
 * extension's isolated world of the top frame.  It never reads page text for
 * replies (aria-label/title are hashed locally for descriptor matching only),
 * never creates or mutates DOM, never installs page listeners, never
 * evaluates code or exposes a page message channel, and exposes no page-visible handle.
 *
 * Handles are opaque tokens held in an in-memory Map (never a DOM attribute).
 * Dispatch recipes are fixed, audited data keyed by a closed recipe id.
 */
(function () {
  "use strict";
  if (globalThis.__gorcaWebBridge) return;

  const HANDLES = new Map();
  const GENERATION = 1;
  const INTENTS = ["primary", "double_click", "context_menu", "toggle", "select", "expand"];
  const RECIPES = ["click", "double_click", "context_menu", "toggle", "select", "expand"];
  const TAG_RE = /^[a-z][a-z0-9-]{0,31}$/;
  const CLASS_RE = /^[A-Za-z0-9_:-]{1,64}$/;
  const ROLE_RE = /^[a-z-]{0,32}$/;
  const HEX64_RE = /^[0-9a-f]{64}$/;
  const DESC_KEYS = new Set(["tag", "id", "classes", "role", "ancestors", "sibling_index", "name_hash"]);
  const ANC_KEYS = new Set(["tag", "id", "classes"]);

  // ---------------------------------------------------------------- SHA-256 (sync, no WebCrypto dependency)
  const K = new Uint32Array([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
  ]);

  function sha256Hex(text) {
    const bytes = new TextEncoder().encode(text);
    const H = new Uint32Array([
      0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19
    ]);
    const l = bytes.length;
    const total = ((l + 9 + 63) >> 6) << 6;
    const m = new Uint8Array(total);
    m.set(bytes);
    m[l] = 0x80;
    const dv = new DataView(m.buffer);
    const bits = l * 8;
    dv.setUint32(total - 8, Math.floor(bits / 0x100000000), false);
    dv.setUint32(total - 4, bits >>> 0, false);
    const w = new Uint32Array(64);
    for (let off = 0; off < total; off += 64) {
      for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
      for (let i = 16; i < 64; i++) {
        const x = w[i - 15];
        const y = w[i - 2];
        const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
        const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
        w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
      }
      let a = H[0], b = H[1], c = H[2], d = H[3], e = H[4], f = H[5], g = H[6], h = H[7];
      for (let i = 0; i < 64; i++) {
        const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
        const ch = (e & f) ^ (~e & g);
        const t1 = (h + S1 + ch + K[i] + w[i]) >>> 0;
        const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
        const maj = (a & b) ^ (a & c) ^ (b & c);
        const t2 = (S0 + maj) >>> 0;
        h = g; g = f; f = e; e = (d + t1) >>> 0;
        d = c; c = b; b = a; a = (t1 + t2) >>> 0;
      }
      H[0] = (H[0] + a) >>> 0; H[1] = (H[1] + b) >>> 0; H[2] = (H[2] + c) >>> 0; H[3] = (H[3] + d) >>> 0;
      H[4] = (H[4] + e) >>> 0; H[5] = (H[5] + f) >>> 0; H[6] = (H[6] + g) >>> 0; H[7] = (H[7] + h) >>> 0;
    }
    let out = "";
    for (let i = 0; i < 8; i++) out += H[i].toString(16).padStart(8, "0");
    return out;
  }

  function normalizeName(s) {
    return String(s || "").split(/\s+/).filter(Boolean).join(" ");
  }

  function nameHash(salt, name) {
    return sha256Hex(String(salt || "") + "\u0000" + normalizeName(name));
  }

  // ---------------------------------------------------------------- descriptor validation / matching
  function validClassList(v, max) {
    if (!Array.isArray(v) || v.length > max) return false;
    for (const c of v) if (typeof c !== "string" || !CLASS_RE.test(c)) return false;
    return true;
  }

  function validateDescriptor(d) {
    if (!d || typeof d !== "object" || Array.isArray(d)) return false;
    for (const k of Object.keys(d)) if (!DESC_KEYS.has(k)) return false;
    if (typeof d.tag !== "string" || !TAG_RE.test(d.tag)) return false;
    if (d.id !== undefined && (typeof d.id !== "string" || d.id.length > 256 || d.id.includes("\u0000"))) return false;
    if (!validClassList(d.classes || [], 16)) return false;
    if (d.role !== undefined && (typeof d.role !== "string" || !ROLE_RE.test(d.role))) return false;
    if (!Array.isArray(d.ancestors || []) || (d.ancestors || []).length > 4) return false;
    for (const a of d.ancestors || []) {
      if (!a || typeof a !== "object" || Array.isArray(a)) return false;
      for (const k of Object.keys(a)) if (!ANC_KEYS.has(k)) return false;
      if (typeof a.tag !== "string" || !TAG_RE.test(a.tag)) return false;
      if (a.id !== undefined && (typeof a.id !== "string" || a.id.length > 256 || a.id.includes("\u0000"))) return false;
      if (!validClassList(a.classes || [], 16)) return false;
    }
    const sib = d.sibling_index === undefined ? 0 : d.sibling_index;
    if (!Number.isInteger(sib) || sib < 0 || sib > 100000) return false;
    if (d.name_hash !== undefined && (typeof d.name_hash !== "string" || (d.name_hash !== "" && !HEX64_RE.test(d.name_hash)))) return false;
    return true;
  }

  function sortedClasses(el) {
    return Array.from(el.classList).sort();
  }

  function sameArray(a, b) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
    return true;
  }

  function matchesDescriptor(el, desc, salt) {
    if (!el || el.nodeType !== 1) return false;
    if (el.tagName.toLowerCase() !== desc.tag) return false;
    if (desc.id && el.id !== desc.id) return false;
    if (!sameArray(sortedClasses(el), Array.from(new Set(desc.classes || [])).sort())) return false;
    if ((el.getAttribute("role") || "") !== (desc.role || "")) return false;
    const wantedAnc = desc.ancestors || [];
    let p = el.parentElement;
    for (const a of wantedAnc) {
      if (!p) return false;
      if (p.tagName.toLowerCase() !== a.tag) return false;
      if (a.id && p.id !== a.id) return false;
      if (!sameArray(sortedClasses(p), Array.from(new Set(a.classes || [])).sort())) return false;
      p = p.parentElement;
    }
    let sib = 0;
    const par = el.parentElement;
    if (par) {
      const kids = par.children;
      for (let i = 0; i < kids.length; i++) {
        if (kids[i] === el) { sib = i; break; }
        if (kids[i].nodeType === 1) sib++;
      }
    }
    if (sib !== (desc.sibling_index || 0)) return false;
    if (desc.name_hash) {
      const nm = el.getAttribute("aria-label") || el.getAttribute("title") || "";
      if (nameHash(salt, nm) !== desc.name_hash) return false;
    }
    return true;
  }

  function findMatches(desc, salt) {
    if (desc.id) {
      const el = document.getElementById(desc.id);
      return el && matchesDescriptor(el, desc, salt) ? [el] : [];
    }
    const all = document.getElementsByTagName(desc.tag);
    const out = [];
    for (let i = 0; i < all.length; i++) {
      if (matchesDescriptor(all[i], desc, salt)) {
        out.push(all[i]);
        if (out.length > 1) break;
      }
    }
    return out;
  }

  // ---------------------------------------------------------------- fail-closed target checks
  function secretTarget(el) {
    let n = el;
    while (n && n.nodeType === 1) {
      if (n.tagName === "INPUT" && (n.getAttribute("type") || "").toLowerCase() === "password") return true;
      if (n.hasAttribute("data-gorca-secret")) return true;
      const ac = (n.getAttribute("autocomplete") || "").toLowerCase();
      if (ac === "current-password" || ac === "new-password") return true;
      n = n.parentElement;
    }
    return false;
  }

  function disabledTarget(el) {
    if (el.disabled === true) return true;
    let n = el;
    while (n && n.nodeType === 1) {
      if (n.hasAttribute("disabled")) return true;
      n = n.parentElement;
    }
    return false;
  }

  function inertTarget(el) {
    if (el.inert === true) return true;
    let n = el;
    while (n && n.nodeType === 1) {
      if (n.hasAttribute("inert")) return true;
      n = n.parentElement;
    }
    return false;
  }

  function ariaHiddenTarget(el) {
    let n = el;
    while (n && n.nodeType === 1) {
      if ((n.getAttribute("aria-hidden") || "").toLowerCase() === "true") return true;
      n = n.parentElement;
    }
    return false;
  }

  function hiddenTarget(el) {
    let n = el;
    while (n && n.nodeType === 1) {
      if (n.hasAttribute("hidden")) return true;
      n = n.parentElement;
    }
    return false;
  }

  function isFocusable(el) {
    const tag = el.tagName;
    if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA" || tag === "BUTTON" || tag === "SUMMARY") return !el.disabled;
    if (tag === "A" && el.hasAttribute("href")) return true;
    if (el.isContentEditable) return true;
    if (el.hasAttribute("tabindex")) return el.tabIndex >= 0;
    return false;
  }

  function candidatePoints(rect, vw, vh) {
    const left = Math.max(0, rect.left);
    const top = Math.max(0, rect.top);
    const right = Math.min(vw, rect.right);
    const bottom = Math.min(vh, rect.bottom);
    if (right <= left || bottom <= top) return [];
    const w = right - left;
    const h = bottom - top;
    const pts = [];
    const xs = [0.5, 0.25, 0.75];
    const ys = [0.5, 0.25, 0.75];
    for (const fy of ys) for (const fx of xs) pts.push([left + w * fx, top + h * fy]);
    return pts;
  }

  function targetCheck(el) {
    const flags = {
      visible: false,
      onScreen: false,
      hitTest: false,
      disabled: disabledTarget(el),
      inert: inertTarget(el),
      ariaHidden: ariaHiddenTarget(el),
      password: secretTarget(el),
      secret: secretTarget(el) || document.documentElement.hasAttribute("data-gorca-secret"),
      focusable: isFocusable(el),
      covered: false
    };
    if (flags.password || flags.secret) return { error: "Secret", flags: flags };
    if (flags.disabled) return { error: "Disabled", flags: flags };
    if (flags.inert) return { error: "Inert", flags: flags };
    if (flags.ariaHidden) return { error: "AriaHidden", flags: flags };
    if (hiddenTarget(el)) return { error: "NotVisible", flags: flags };
    const rect = el.getBoundingClientRect();
    if (!(rect.width > 0 && rect.height > 0)) return { error: "NotVisible", flags: flags };
    flags.visible = true;
    const cs = getComputedStyle(el);
    if (cs.display === "none" || cs.visibility === "hidden" || cs.visibility === "collapse") return { error: "NotVisible", flags: flags };
    const vw = document.documentElement.clientWidth || window.innerWidth;
    const vh = document.documentElement.clientHeight || window.innerHeight;
    if (rect.right <= 0 || rect.bottom <= 0 || rect.left >= vw || rect.top >= vh) return { error: "NotVisible", flags: flags };
    flags.onScreen = true;
    const pts = candidatePoints(rect, vw, vh);
    let sawOther = false;
    for (const [x, y] of pts) {
      const hit = document.elementFromPoint(x, y);
      if (hit && (hit === el || el.contains(hit))) {
        flags.hitTest = true;
        return { error: null, flags: flags, point: { x: x, y: y }, rect: rect };
      }
      if (hit) sawOther = true;
    }
    flags.covered = sawOther;
    return { error: sawOther ? "Covered" : "NotVisible", flags: flags };
  }

  function rectOf(r) {
    return { x: r.x, y: r.y, width: r.width, height: r.height };
  }

  function stateOf(el) {
    let checked = null;
    if (el.tagName === "INPUT" && typeof el.checked === "boolean") checked = el.checked;
    const aria = (attr) => {
      const v = el.getAttribute(attr);
      return v === "true" || v === "false" || v === "mixed" ? v : null;
    };
    let activeElement = "other";
    const ae = document.activeElement;
    if (!ae || ae === document.body || ae === document.documentElement) activeElement = el === ae ? "self" : "none";
    else if (ae === el) activeElement = "self";
    else if (el.contains(ae)) activeElement = "descendant";
    return {
      checked: checked,
      ariaChecked: aria("aria-checked"),
      ariaExpanded: aria("aria-expanded"),
      ariaSelected: aria("aria-selected"),
      ariaPressed: aria("aria-pressed"),
      activeElement: activeElement
    };
  }

  // ---------------------------------------------------------------- fixed, audited recipes
  function pointerType() {
    return typeof PointerEvent === "function" ? PointerEvent : MouseEvent;
  }

  function makeMouse(type, point, opts) {
    const init = {
      bubbles: opts.bubbles !== false,
      cancelable: opts.cancelable !== false,
      composed: true,
      view: window,
      detail: opts.detail === undefined ? 1 : opts.detail,
      button: opts.button === undefined ? 0 : opts.button,
      buttons: opts.buttons === undefined ? 0 : opts.buttons,
      clientX: point.x,
      clientY: point.y,
      screenX: point.x + (window.screenX || 0),
      screenY: point.y + (window.screenY || 0)
    };
    if (type.startsWith("pointer")) {
      const Ctor = pointerType();
      init.pointerId = 1;
      init.pointerType = "mouse";
      init.isPrimary = true;
      init.width = 1;
      init.height = 1;
      init.pressure = opts.pressure === undefined ? 0 : opts.pressure;
      return new Ctor(type, init);
    }
    return new MouseEvent(type, init);
  }

  function hoverSequence(el, point) {
    const seq = [
      ["pointerover", true, 0.0], ["pointerenter", false, 0.0],
      ["mouseover", true, 0.0], ["mouseenter", false, 0.0],
      ["pointermove", true, 0.0], ["mousemove", true, 0.0]
    ];
    for (const [type, bubbles, pressure] of seq) {
      const ev = makeMouse(type, point, { buttons: 0, pressure: pressure, bubbles: bubbles });
      el.dispatchEvent(ev);
    }
  }

  function pressSequence(el, point, detail, doFocus) {
    let canceledDown = false;
    const downPointer = makeMouse("pointerdown", point, { button: 0, buttons: 1, detail: detail, pressure: 0.5 });
    if (!el.dispatchEvent(downPointer)) canceledDown = true;
    const downMouse = makeMouse("mousedown", point, { button: 0, buttons: 1, detail: detail });
    if (!el.dispatchEvent(downMouse)) canceledDown = true;
    let focused = false;
    if (doFocus && isFocusable(el)) {
      try {
        if (typeof el.focus === "function") el.focus({ preventScroll: true });
        focused = document.activeElement === el;
      } catch (_e) {
        focused = false;
      }
    }
    el.dispatchEvent(makeMouse("pointerup", point, { button: 0, buttons: 0, detail: detail, pressure: 0 }));
    el.dispatchEvent(makeMouse("mouseup", point, { button: 0, buttons: 0, detail: detail }));
    return { canceledDown: canceledDown, focused: focused };
  }

  function clickRecipe(el, point, detail) {
    let cancelled = false;
    let focused = false;
    if (detail === 1) hoverSequence(el, point);
    const press = pressSequence(el, point, detail, detail === 1);
    focused = press.focused;
    const clickEv = makeMouse("click", point, { button: 0, buttons: 0, detail: detail });
    const notCancelled = el.dispatchEvent(clickEv);
    if (!notCancelled || clickEv.defaultPrevented) cancelled = true;
    return { cancelled: cancelled, focused: focused };
  }

  function doubleClickRecipe(el, point) {
    hoverSequence(el, point);
    let cancelled = false;
    let focused = false;
    let press = pressSequence(el, point, 1, true);
    focused = press.focused;
    const c1 = makeMouse("click", point, { button: 0, buttons: 0, detail: 1 });
    if (!el.dispatchEvent(c1) || c1.defaultPrevented) cancelled = true;
    press = pressSequence(el, point, 2, false);
    const c2 = makeMouse("click", point, { button: 0, buttons: 0, detail: 2 });
    if (!el.dispatchEvent(c2) || c2.defaultPrevented) cancelled = true;
    const dc = makeMouse("dblclick", point, { button: 0, buttons: 0, detail: 2 });
    if (!el.dispatchEvent(dc) || dc.defaultPrevented) cancelled = true;
    return { cancelled: cancelled, focused: focused };
  }

  function contextMenuRecipe(el, point) {
    hoverSequence(el, point);
    let cancelled = false;
    el.dispatchEvent(makeMouse("pointerdown", point, { button: 2, buttons: 2, detail: 1, pressure: 0.5 }));
    el.dispatchEvent(makeMouse("mousedown", point, { button: 2, buttons: 2, detail: 1 }));
    const cm = makeMouse("contextmenu", point, { button: 2, buttons: 2, detail: 1 });
    if (!el.dispatchEvent(cm) || cm.defaultPrevented) cancelled = true;
    el.dispatchEvent(makeMouse("pointerup", point, { button: 2, buttons: 0, detail: 1, pressure: 0 }));
    el.dispatchEvent(makeMouse("mouseup", point, { button: 2, buttons: 0, detail: 1 }));
    return { cancelled: cancelled, focused: document.activeElement === el };
  }

  function runRecipe(recipe, el, point) {
    switch (recipe) {
      case "click":
      case "toggle":
      case "select":
      case "expand":
        return clickRecipe(el, point, 1);
      case "double_click":
        return doubleClickRecipe(el, point);
      case "context_menu":
        return contextMenuRecipe(el, point);
      default:
        return null;
    }
  }

  // ---------------------------------------------------------------- handle store
  function makeHandle() {
    const buf = new Uint8Array(16);
    if (globalThis.crypto && typeof globalThis.crypto.getRandomValues === "function") {
      globalThis.crypto.getRandomValues(buf);
    } else {
      for (let i = 0; i < buf.length; i++) buf[i] = Math.floor(Math.random() * 256);
    }
    let s = "h_";
    for (let i = 0; i < buf.length; i++) s += buf[i].toString(16).padStart(2, "0");
    return s;
  }

  // ---------------------------------------------------------------- request dispatch
  function handleResolve(msg) {
    if (typeof msg.origin !== "string" || msg.origin !== location.origin) return { ok: false, error: "OriginMismatch" };
    if (typeof msg.intent !== "string" || !INTENTS.includes(msg.intent)) return { ok: false, error: "BadIntent" };
    if (!validateDescriptor(msg.descriptor)) return { ok: false, error: "BadDescriptor" };
    if (document.documentElement.hasAttribute("data-gorca-secret")) return { ok: false, error: "Secret" };
    const salt = typeof msg.salt === "string" ? msg.salt : "";
    const matches = findMatches(msg.descriptor, salt);
    if (matches.length === 0) return { ok: false, error: "NotFound" };
    if (matches.length > 1) return { ok: false, error: "Ambiguous" };
    const el = matches[0];
    if (!el.isConnected) return { ok: false, error: "Stale" };
    const chk = targetCheck(el);
    if (chk.error) return { ok: false, error: chk.error, flags: chk.flags };
    const handle = makeHandle();
    HANDLES.set(handle, { el: el, desc: msg.descriptor, salt: salt, origin: location.origin, generation: GENERATION });
    return {
      ok: true,
      handle: handle,
      rect: rectOf(chk.rect),
      flags: chk.flags,
      state: stateOf(el)
    };
  }

  function handleDispatch(msg) {
    if (typeof msg.handle !== "string") return { ok: false, error: "BadHandle" };
    if (typeof msg.recipe !== "string" || !RECIPES.includes(msg.recipe)) return { ok: false, error: "BadRecipe" };
    const entry = HANDLES.get(msg.handle);
    if (!entry) return { ok: false, error: "Stale" };
    const el = entry.el;
    if (!el || !el.isConnected || entry.generation !== GENERATION || entry.origin !== location.origin) {
      HANDLES.delete(msg.handle);
      return { ok: false, error: "Stale" };
    }
    // Re-check target state and descriptor uniqueness before any dispatch.
    const matches = findMatches(entry.desc, entry.salt);
    if (matches.length !== 1 || matches[0] !== el) return { ok: false, error: "Changed" };
    const chk = targetCheck(el);
    if (chk.error) return { ok: false, error: chk.error, flags: chk.flags };
    const out = runRecipe(msg.recipe, el, chk.point);
    if (!out) return { ok: false, error: "BadRecipe" };
    return {
      ok: true,
      delivered: true,
      cancelled: !!out.cancelled,
      focused: !!out.focused,
      state: stateOf(el),
      rect: rectOf(chk.rect)
    };
  }

  function handleRequest(msg) {
    if (!msg || typeof msg !== "object") return { ok: false, error: "Malformed" };
    switch (msg.op) {
      case "ping":
        return { ok: true, origin: location.origin, generation: GENERATION, handles: HANDLES.size };
      case "status":
        return { ok: true, origin: location.origin, generation: GENERATION, handles: HANDLES.size, ready: true };
      case "resolve":
        return handleResolve(msg);
      case "dispatch":
        return handleDispatch(msg);
      case "release": {
        if (typeof msg.handle !== "string") return { ok: false, error: "BadHandle" };
        HANDLES.delete(msg.handle);
        return { ok: true };
      }
      case "invalidate":
        HANDLES.clear();
        return { ok: true, generation: GENERATION + 1 };
      default:
        return { ok: false, error: "Unsupported" };
    }
  }

  globalThis.__gorcaWebBridge = {
    version: "w2a-1",
    handle: handleRequest,
    sha256Hex: sha256Hex,
    nameHash: nameHash
  };
})();
