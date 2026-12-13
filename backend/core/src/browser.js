// Persistent per-bot CDP daemon for a Bot's browser screen: tabs, navigation, screenshots,
// pointer/keyboard input, live screencast streaming, protected-site shielding, and secure form filling.
//
// Spawned once per Bot by screen.rs (`OB_MODE=daemon`, `OB_BOT=<id>`). Reads NDJSON on stdin:
//   Bot RPC (replied on stdout with matching `id`):
//     {id, mode: "inspect"|"fill"|"navigate"|"open_tab"|"screenshot"|"click"|"move"|"drag"|"scroll"|
//                "type"|"key"|"dialog"|"images"|"shield"|"tabs"|"switch"|"close"|"close_others"|
//                "trim"|"stream_start"|"stream_stop", ...}
//   Live viewer input (fire-and-forget, same wire format as the app WebSocket):
//     {type: "mouse"|"key"|"text"|"nav"|"tab"|"dialog", ...}
// Emits NDJSON on stdout: `{id, ...}` for RPC replies, and `{type: "ready"|"frame"|"meta"|"dialog"|"closed"}`.
// Also supports `OB_MODE=prep` to update Default/Preferences in WSL before launching Chromium.
// Values typed by `fill` are never logged or echoed back.
'use strict';
const fs = require('fs');
const os = require('os');
const path = require('path');
const readline = require('readline');

const VIEW_W = 1280;
const VIEW_H = 800;
const NOT_OPEN = "The browser on your screen isn't open. Open the page with computer_open first.";
const BLANK = /^(about:blank|chrome:\/\/newtab|chrome:\/\/new-tab-page)/;
const short = (id) => String(id || '').slice(0, 6).toLowerCase();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, Math.round(Number(v) || 0)));

// Minimal CDP WebSocket client supporting browser-level calls and flattened target sessions.
function connect(url, onEvent) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const waiting = new Map();
    let next = 0, closeCb = null;
    const timer = setTimeout(() => { try { ws.close(); } catch {} reject(new Error('timed out')); }, 5000);
    ws.onerror = () => { clearTimeout(timer); reject(new Error('no connection')); };
    ws.onclose = () => {
      for (const w of waiting.values()) w.reject(new Error('the browser closed'));
      waiting.clear();
      if (closeCb) closeCb();
    };
    ws.onmessage = (e) => {
      let m;
      try { m = JSON.parse(e.data); } catch { return; }
      if (m.id) {
        const w = waiting.get(m.id);
        if (!w) return;
        waiting.delete(m.id);
        m.error ? w.reject(new Error(m.error.message)) : w.resolve(m.result);
      } else if (m.method && onEvent) {
        onEvent(m.method, m.params || {}, m.sessionId);
      }
    };
    ws.onopen = () => {
      clearTimeout(timer);
      resolve({
        send(method, params = {}, sessionId) {
          return new Promise((res, rej) => {
            if (ws.readyState !== WebSocket.OPEN) return rej(new Error('the page is gone'));
            const id = ++next;
            waiting.set(id, { resolve: res, reject: rej });
            ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
            setTimeout(() => waiting.delete(id) && rej(new Error('timed out')), 10000);
          });
        },
        close() { try { ws.close(); } catch {} },
        onClose(fn) { closeCb = fn; },
      });
    };
  });
}

async function evaluate(c, expression, sessionId) {
  const r = await c.send('Runtime.evaluate', { expression, returnByValue: true }, sessionId);
  if (r.exceptionDetails) throw new Error('the page script failed');
  return r.result.value;
}

// Finds, focuses and selects the box for `target`. When `passwordOnly` is true (or target is
// "password"/"new_password"), strictly requires a visible `<input type="password">` before and
// after focus so a prompt-injected Bot can never steer a password into a visible box.
const FIND = function (target, passwordOnly) {
  const shown = (e) => {
    if (!e || e.disabled || e.readOnly) return false;
    const r = e.getBoundingClientRect(), s = getComputedStyle(e);
    return r.width > 2 && r.height > 2 && s.visibility !== 'hidden' && s.display !== 'none' && s.opacity !== '0';
  };
  const isPasswordInput = (e) => !!e && e.tagName === 'INPUT' && String(e.type || '').toLowerCase() === 'password';
  const mustBePassword = Boolean(passwordOnly || target === 'password' || target === 'new_password');
  const words = (e) => [e.name, e.id, e.placeholder, e.getAttribute('aria-label'), e.autocomplete].join(' ').toLowerCase();
  const inputs = [...document.querySelectorAll('input')].filter(shown);
  const texty = inputs.filter((e) => ['text', 'email', 'tel', 'number', 'url'].includes(e.type));
  const passwords = inputs.filter(isPasswordInput);
  let el = null;
  if (target === 'password') el = passwords.find((e) => e.autocomplete !== 'new-password') || passwords[0];
  else if (target === 'new_password') el = passwords.find((e) => e.autocomplete === 'new-password') || passwords[passwords.length - 1];
  else if (target === 'username') {
    const pw = passwords[0];
    const before = pw ? texty.filter((e) => e.compareDocumentPosition(pw) & Node.DOCUMENT_POSITION_FOLLOWING) : [];
    el = texty.find((e) => /\b(username|email)\b/.test(e.autocomplete)) || before[before.length - 1]
      || texty.find((e) => /user|email|e-mail|login|account|ident/.test(words(e))) || (texty.length === 1 ? texty[0] : null);
  } else if (target === 'one_time_code') {
    el = inputs.find((e) => e.autocomplete === 'one-time-code')
      || texty.find((e) => /otp|code|token|passcode|2fa|mfa|verif|\bpin\b/.test(words(e))) || (texty.length === 1 ? texty[0] : null);
  } else if (target === 'focused') {
    const a = document.activeElement;
    el = a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA') && shown(a) ? a : null;
  } else {
    try { el = document.querySelector(target); } catch {}
    if (!shown(el)) el = null;
  }
  if (!el || (mustBePassword && !isPasswordInput(el))) return false;
  el.scrollIntoView({ block: 'center' });
  el.focus();
  if (mustBePassword && !isPasswordInput(document.activeElement)) return false;
  try { el.select(); } catch {}
  if (el.value && el.selectionStart === el.selectionEnd) {
    el.value = '';
    el.dispatchEvent(new Event('input', { bubbles: true }));
  }
  return document.activeElement === el && (!mustBePassword || isPasswordInput(el));
};

// Preview picture, then pictures >= 100x100 px, top to bottom.
const IMAGES = function () {
  const out = [], seen = new Set();
  const add = (src, alt, w, h, link) => {
    if (!/^https?:/.test(src || '') || seen.has(src) || out.length >= 40) return;
    seen.add(src);
    out.push({ src, alt: (alt || '').replace(/\s+/g, ' ').trim().slice(0, 140), w, h, link: /^https?:/.test(link || '') ? link : '' });
  };
  const og = document.querySelector('meta[property="og:image"], meta[name="twitter:image"]');
  if (og) add(new URL(og.content, location.href).href, 'Preview picture of this page', 0, 0, '');
  for (const img of document.images) {
    const r = img.getBoundingClientRect();
    if (r.width < 100 || r.height < 100) continue;
    const a = img.closest('a');
    add(img.currentSrc || img.src, img.alt || img.title || (a && a.textContent), Math.round(r.width), Math.round(r.height), a && a.href);
  }
  return out;
};

const protectedHost = (url, sites) => {
  let host = '';
  try { host = new URL(url).hostname.toLowerCase(); } catch {}
  return !!host && (sites || []).some((s) => host === s || host.endsWith('.' + s));
};

const looksLikeCode = function (text) {
  const SIGNS = [
    /[;{}]\s*$/, /^\s*[{}[\]]/, /=>|===?|!==?|&&|\|\||::|->|<\/?[a-z][\w-]*(\s[^>]*)?\/?>/i,
    /^\s*(def|func|fn|function|class|interface|struct|enum|impl|module)\s+[\w$]+\s*[(<:{]/,
    /^\s*(const|let|var|val|local|my)\s+[\w$[\]{},\s]+=/,
    /^\s*(import\s+(\{|\*|[\w.]+\s*(;|,|$|\s+as\s|\s+from\s))|from\s+[\w.]+\s+import\s|#include\s*[<"]|package\s+[\w.]+;?\s*$|using\s+[\w.]+;)/,
    /^\s*(if|for|while|switch|catch|elif|else\s+if)\s*\(.*\)/, /^\s*[\w$.[\]'"]+\s*(=|\+=|-=|\*=|\/=|:=)\s*\S/,
    /^\s*[\w$.]+\(.*\)\s*;?\s*$/, /\b[\w$]+\.[\w$]+\(/,
    /^\s*(SELECT|INSERT\s+INTO|UPDATE\s+\w+\s+SET|DELETE\s+FROM|CREATE\s+(TABLE|INDEX|VIEW|DATABASE)|ALTER\s+TABLE|DROP\s+(TABLE|INDEX))\b/,
    /^\s*(\$|>>>|PS [A-Z]:\\[^>]*>|[\w.-]+@[\w.-]+:[~/][^$]*\$)\s/,
    /^\s*(sudo|npm|npx|pnpm|yarn|pip3?|git|curl|wget|docker|kubectl|ssh|scp|chmod|chown|cargo|mvn|gradle|brew|apt(-get)?)\s+-{0,2}[\w./~$-]/,
    /^\s*at\s+[\w$.<>]+\s*\(.*:\d+(:\d+)?\)\s*$/, /Traceback \(most recent call last\)|^\s*File ".+", line \d+/,
    /\b\w+(Error|Exception):\s/, /^\s*["'][\w-]+["']\s*:/,
  ];
  const lines = String(text || '').split('\n').filter((l) => l.trim());
  for (const line of lines) {
    if (SIGNS.some((r) => r.test(line))) return true;
    const t = line.replace(/\s/g, ''), n = (t.match(/[{}[\]();=<>]/g) || []).length;
    if (n >= 6 && n / t.length >= 0.12) return true;
  }
  const indented = lines.filter((l) => /^( {2,}|\t)\S/.test(l)).length;
  return indented >= 2 && indented / lines.length >= 0.5;
};

// Covers code, pictures and files on protected sites, now and on future DOM mutations.
const SHIELD = function (looksLikeCode) {
  const KEY = '__obotShield';
  if (window[KEY]) { window[KEY](); return { fresh: false, shown: document.visibilityState === 'visible' }; }
  const MARK = 'data-obot-hidden', NOBG = 'data-obot-nobg', GREY = '#6b7280';
  const style = document.createElement('style');
  style.textContent = `
pre, code, kbd, samp, [${MARK}] { color: transparent !important; -webkit-text-fill-color: transparent !important; text-shadow: none !important; background: ${GREY} !important; border-radius: 4px !important; }
pre *, code *, kbd *, samp *, [${MARK}] * { visibility: hidden !important; }
pre::after, [${MARK}]::after { content: 'Hidden from Bots'; visibility: visible !important; color: #fff !important; -webkit-text-fill-color: #fff !important; font: 12px/1.6 system-ui, sans-serif !important; padding: 0 6px; }
img, input[type=image] { object-position: -99999px -99999px !important; background: ${GREY} !important; }
video, canvas, iframe, frame, embed, object, svg image { visibility: hidden !important; }
[style*="url(" i], [${NOBG}] { background-image: none !important; }`;
  const CODE_CLASS = /(^|[\s_-])(code|codeblock|snippet|hljs|prism|codemirror|cm-editor|monaco-editor|(language|lang)-[\w+#-]+)($|[\s_-])/i;
  const FILE_LINK = /\.(pdf|docx?|xlsx?|pptx?|csv|tsv|txt|rtf|zip|gz|tar|7z|rar|log|json|xml|ya?ml|sql|py|ipynb|js|ts|java|cs|cpp|c|h|go|rb|rs|php|sh|ps1|bat)$/i;
  const SKIP = 'script, style, noscript, template, textarea, input, select';
  const mark = (el) => el.hasAttribute(MARK) || el.setAttribute(MARK, '');
  const checkEl = (el) => {
    if (CODE_CLASS.test(el.getAttribute('class') || '') || el.hasAttribute('data-language')) mark(el);
    if (el.tagName === 'A' && (el.hasAttribute('download') || FILE_LINK.test(el.pathname || ''))) mark(el);
    const bg = getComputedStyle(el).backgroundImage;
    if (bg && bg.includes('url(') && !el.hasAttribute(NOBG)) el.setAttribute(NOBG, '');
  };
  const display = new WeakMap();
  const isBlock = (el) => {
    if (!display.has(el)) { const d = getComputedStyle(el).display; display.set(el, d !== 'contents' && !d.startsWith('inline')); }
    return display.get(el);
  };
  const checkText = (root) => {
    const blocks = new Set(), walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    for (let n = walk.nextNode(); n; n = walk.nextNode()) {
      const p = n.parentElement;
      if (!p || !n.nodeValue.trim() || p.closest(SKIP)) continue;
      let b = p;
      while (b.parentElement && b !== document.body && !isBlock(b)) b = b.parentElement;
      blocks.add(b);
    }
    for (const b of blocks) if (!b.hasAttribute(MARK) && looksLikeCode(b.innerText)) mark(b);
  };
  const scan = (root) => {
    if (!root || root.nodeType !== 1 || !root.isConnected) return;
    checkEl(root);
    for (const el of root.querySelectorAll('*')) checkEl(el);
    checkText(root);
  };
  const place = () => style.isConnected || document.documentElement.appendChild(style);
  const all = () => { place(); scan(document.documentElement); };
  new MutationObserver((list) => {
    place();
    const roots = new Set();
    for (const m of list) {
      if (m.type === 'childList') m.addedNodes.forEach((n) => roots.add(n.nodeType === 1 ? n : n.parentElement));
      else roots.add(m.type === 'characterData' ? m.target.parentElement : m.target);
    }
    roots.forEach(scan);
  }).observe(document.documentElement, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ['class', 'style', 'href', 'download'] });
  Object.defineProperty(window, KEY, { value: all });
  all();
  return { fresh: true, shown: document.visibilityState === 'visible' };
};

const SPECIAL_KEYS = {
  return: ['Enter', 'Enter', 13, '\r'], enter: ['Enter', 'Enter', 13, '\r'], kp_enter: ['Enter', 'NumpadEnter', 13, '\r'],
  tab: ['Tab', 'Tab', 9, ''], escape: ['Escape', 'Escape', 27, ''], esc: ['Escape', 'Escape', 27, ''],
  backspace: ['Backspace', 'Backspace', 8, ''], delete: ['Delete', 'Delete', 46, ''], space: [' ', 'Space', 32, ' '],
  home: ['Home', 'Home', 36, ''], end: ['End', 'End', 35, ''], page_up: ['PageUp', 'PageUp', 33, ''],
  prior: ['PageUp', 'PageUp', 33, ''], page_down: ['PageDown', 'PageDown', 34, ''], next: ['PageDown', 'PageDown', 34, ''],
  up: ['ArrowUp', 'ArrowUp', 38, ''], down: ['ArrowDown', 'ArrowDown', 40, ''],
  left: ['ArrowLeft', 'ArrowLeft', 37, ''], right: ['ArrowRight', 'ArrowRight', 39, ''], insert: ['Insert', 'Insert', 45, ''],
};
const EDIT_COMMANDS = { a: 'selectAll', c: 'copy', x: 'cut', v: 'paste', z: 'undo', y: 'redo' };

function parseKeySpec(combo, platform = process.platform) {
  const parts = String(combo || '').split('+').filter(Boolean);
  let modifiers = 0;
  const main = parts[parts.length - 1] || '';
  for (let i = 0; i < parts.length - 1; i++) {
    const m = parts[i].toLowerCase();
    if (m === 'alt' || m === 'option') modifiers |= 1;
    else if (m === 'ctrl' || m === 'control') modifiers |= 2;
    else if (m === 'super' || m === 'meta' || m === 'cmd' || m === 'command') modifiers |= 4;
    else if (m === 'shift') modifiers |= 8;
  }
  const low = main.toLowerCase(), isMac = platform === 'darwin', hasPrimary = (modifiers & (isMac ? 6 : 2)) !== 0;
  if (hasPrimary && !(modifiers & 1) && !(modifiers & 8)) {
    if (low === 't') return { browserAction: 'new_tab' };
    if (low === 'w') return { browserAction: 'close_tab' };
    if (low === 'r') return { browserAction: 'reload' };
    if (low === 'l') return { browserAction: 'address' };
  }
  if (((modifiers & 1) && low === 'left') || (isMac && (modifiers & 4) && low === 'left')) return { browserAction: 'back' };
  if (((modifiers & 1) && low === 'right') || (isMac && (modifiers & 4) && low === 'right')) return { browserAction: 'forward' };
  if (low === 'f5' && modifiers === 0) return { browserAction: 'reload' };
  let key = main, code = '', windowsVirtualKeyCode = 0, text = '';
  if (SPECIAL_KEYS[low]) [key, code, windowsVirtualKeyCode, text] = SPECIAL_KEYS[low];
  else if (/^f([1-9]|1[0-9]|2[0-4])$/.test(low)) { const n = Number(low.slice(1)); key = code = 'F' + n; windowsVirtualKeyCode = 111 + n; }
  else if (main.length === 1) {
    key = (modifiers & 8) ? main.toUpperCase() : main;
    const upper = main.toUpperCase();
    if (/^[A-Z]$/.test(upper)) { code = 'Key' + upper; windowsVirtualKeyCode = upper.charCodeAt(0); }
    else if (/^[0-9]$/.test(main)) { code = 'Digit' + main; windowsVirtualKeyCode = main.charCodeAt(0); }
    if ((modifiers & 7) === 0) text = key;
  }
  const commands = [];
  if (hasPrimary && !(modifiers & 1)) {
    if ((modifiers & 8) && low === 'z') commands.push('redo');
    else if (!(modifiers & 8) && EDIT_COMMANDS[low]) commands.push(EDIT_COMMANDS[low]);
  }
  if (isMac && (modifiers & 2) && !(modifiers & 4) && commands.length) modifiers = (modifiers & ~2) | 4;
  return { key, code, windowsVirtualKeyCode, modifiers, text, commands };
}

function scrollDelta(direction, amount) {
  const px = Math.max(1, Math.min(30, Number(amount) || 5)) * 100;
  if (direction === 'up') return { deltaX: 0, deltaY: -px };
  if (direction === 'left') return { deltaX: -px, deltaY: 0 };
  if (direction === 'right') return { deltaX: px, deltaY: 0 };
  return { deltaX: 0, deltaY: px };
}

// Passes a screencast frame on and acks only after stdout drains (backpressure for slow viewers).
function passFrame(out, data, ack) {
  if (out.write(JSON.stringify({ type: 'frame', data }) + '\n')) ack();
  else out.once('drain', ack);
}

// Attached once per target via Page.addScriptToEvaluateOnNewDocument: draws <select> dropdowns
// inside the page so headless Chrome doesn't open an invisible OS popup window.
const INIT_PAGE = function () {
  const add = () => {
    if (!document.documentElement || document.getElementById('__obot_select')) return;
    const s = document.createElement('style');
    s.id = '__obot_select';
    s.textContent = 'select, ::picker(select) { appearance: base-select; }';
    document.documentElement.appendChild(s);
  };
  if (document.documentElement) add();
  else document.addEventListener('DOMContentLoaded', add, { once: true });
};

// Updates Chrome Preferences so session cookies survive restarts and the password bubble stays off.
function prepProfile(profileDir) {
  const def = path.join(profileDir, 'Default');
  fs.mkdirSync(def, { recursive: true });
  const pf = path.join(def, 'Preferences');
  let d = {};
  try { d = JSON.parse(fs.readFileSync(pf, 'utf8')); } catch {}
  if (!d || typeof d !== 'object' || Array.isArray(d)) d = {};
  d.session = Object.assign({}, d.session, { restore_on_startup: 1 });
  d.credentials_enable_service = false;
  d.profile = Object.assign({}, d.profile, { password_manager_enabled: false, exit_type: 'Normal', exited_cleanly: true });
  fs.writeFileSync(pf, JSON.stringify(d));
}

async function runDaemon() {
  const emit = (o) => process.stdout.write(JSON.stringify(o) + '\n');
  if (typeof WebSocket !== 'function') { emit({ type: 'closed', error: 'Controlling the browser needs Node.js 22 or newer.' }); process.exit(1); }
  const portFile = path.join(os.homedir(), '.obot', 'screens', process.env.OB_BOT || '', 'profile', 'DevToolsActivePort');

  const resolveWsUrl = async () => {
    const lines = fs.readFileSync(portFile, 'utf8').split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    if (!lines[0]) throw new Error('missing port');
    if (lines[1] && lines[1].startsWith('/')) return `ws://127.0.0.1:${lines[0]}${lines[1]}`;
    const v = await (await fetch(`http://127.0.0.1:${lines[0]}/json/version`, { signal: AbortSignal.timeout(3000) })).json();
    if (!v.webSocketDebuggerUrl) throw new Error('no debugger url');
    return v.webSocketDebuggerUrl;
  };

  let c = null, stopped = false, initialized = false, windowFitted = false;
  let streaming = false, streamingSession = null, lastMeta = '', lastFrame = '';
  let activeId = null, pendingDialog = null, tabOrder = [];
  const dialogWaiters = [], targets = new Map(), sessionToTarget = new Map();

  const dialogInfo = () => pendingDialog && { type: pendingDialog.type, message: pendingDialog.message, defaultPrompt: pendingDialog.defaultPrompt, url: pendingDialog.url };
  const moveFront = (tid) => { if (tid && targets.has(tid)) { tabOrder = [tid, ...tabOrder.filter((id) => id !== tid)]; activeId = tid; } };
  const tabList = () => tabOrder.map((id) => targets.get(id)).filter(Boolean).map((t) => ({ id: short(t.targetId), title: t.title || '', url: t.url || '', front: t.targetId === activeId }));
  const byShort = (id) => { const n = String(id || '').toLowerCase(); return [...targets.values()].find((t) => short(t.targetId) === n) || null; };

  const sendMeta = (force = false) => {
    if (!streaming) return;
    const tabs = tabList(), cur = targets.get(activeId) || targets.get(tabOrder[0]);
    const payload = { type: 'meta', url: (cur && cur.url) || '', title: (cur && cur.title) || '', tabs };
    const s = JSON.stringify(payload);
    if (force || s !== lastMeta) { lastMeta = s; emit(payload); }
  };

  const fitWindowOnce = async (entry) => {
    if (windowFitted || process.platform !== 'darwin' || pendingDialog) return;
    try {
      const [w, h] = await evaluate(c, '[innerWidth, innerHeight]', entry.sessionId);
      if (!w || !h) return;
      if (w === VIEW_W && h === VIEW_H) { windowFitted = true; return; }
      const { windowId, bounds } = await c.send('Browser.getWindowForTarget', { targetId: entry.targetId });
      await c.send('Browser.setWindowBounds', { windowId, bounds: { windowState: 'normal' } }).catch(() => {});
      await c.send('Browser.setWindowBounds', { windowId, bounds: { width: bounds.width + VIEW_W - w, height: bounds.height + VIEW_H - h } });
      windowFitted = true;
    } catch {}
  };

  const initTarget = (entry) => {
    entry.init = (async () => {
      await c.send('Page.enable', {}, entry.sessionId).catch(() => {});
      await c.send('Page.addScriptToEvaluateOnNewDocument', { source: `(${INIT_PAGE})()` }, entry.sessionId).catch(() => {});
      await evaluate(c, `(${INIT_PAGE})()`, entry.sessionId).catch(() => {});
      await fitWindowOnce(entry);
    })();
    return entry.init;
  };

  const attachScreencast = async (forceFrame = false) => {
    if (!streaming || stopped) return;
    const entry = targets.get(activeId);
    if (!entry) return;
    await entry.init.catch(() => {});
    if (streamingSession && streamingSession !== entry.sessionId) {
      await c.send('Page.stopScreencast', {}, streamingSession).catch(() => {});
      streamingSession = null;
    }
    if (streamingSession !== entry.sessionId) {
      streamingSession = entry.sessionId;
      await c.send('Page.bringToFront', {}, entry.sessionId).catch(() => {});
      await c.send('Page.startScreencast', { format: 'jpeg', quality: 70, maxWidth: VIEW_W, maxHeight: VIEW_H, everyNthFrame: 1 }, entry.sessionId).catch(() => {});
      forceFrame = true;
    }
    sendMeta(true);
    if (pendingDialog) emit({ type: 'dialog', open: true, dialogType: pendingDialog.type, message: pendingDialog.message, defaultPrompt: pendingDialog.defaultPrompt, url: pendingDialog.url });
    else if (forceFrame) {
      try {
        const shot = await c.send('Page.captureScreenshot', { format: 'jpeg', quality: 70 }, entry.sessionId);
        if (shot && shot.data) { lastFrame = shot.data; emit({ type: 'frame', data: shot.data }); }
      } catch {}
    }
  };

  const finish = async (reason) => {
    if (stopped) return;
    stopped = true;
    if (c) {
      if (streamingSession) await c.send('Page.stopScreencast', {}, streamingSession).catch(() => {});
      c.close();
    }
    emit(reason ? { type: 'closed', error: reason } : { type: 'closed' });
    process.exit(0);
  };

  const onEvent = (method, params, sessionId) => {
    if (method === 'Target.attachedToTarget' && params.targetInfo && params.targetInfo.type === 'page') {
      const ti = params.targetInfo;
      const entry = { targetId: ti.targetId, sessionId: params.sessionId, title: ti.title || '', url: ti.url || '', init: Promise.resolve() };
      targets.set(ti.targetId, entry);
      sessionToTarget.set(params.sessionId, ti.targetId);
      if (!tabOrder.includes(ti.targetId)) {
        if (initialized && ti.openerId) { tabOrder.unshift(ti.targetId); activeId = ti.targetId; }
        else { tabOrder.push(ti.targetId); if (!activeId) activeId = ti.targetId; }
      }
      initTarget(entry).then(() => (streaming && activeId === ti.targetId ? attachScreencast(false).catch(() => {}) : sendMeta()));
    } else if (method === 'Target.targetInfoChanged' && params.targetInfo) {
      const entry = targets.get(params.targetInfo.targetId);
      if (entry) { entry.title = params.targetInfo.title || ''; entry.url = params.targetInfo.url || ''; sendMeta(); }
    } else if (method === 'Target.targetDestroyed' && params.targetId) {
      const entry = targets.get(params.targetId);
      if (!entry) return;
      targets.delete(params.targetId);
      sessionToTarget.delete(entry.sessionId);
      tabOrder = tabOrder.filter((id) => id !== params.targetId);
      if (streamingSession === entry.sessionId) streamingSession = null;
      if (pendingDialog && pendingDialog.targetId === params.targetId) { pendingDialog = null; emit({ type: 'dialog', open: false }); }
      if (activeId === params.targetId) { activeId = tabOrder[0] || null; if (streaming) attachScreencast(true).catch(() => {}); }
      else sendMeta();
    } else if (method === 'Page.javascriptDialogOpening') {
      pendingDialog = { sessionId, targetId: sessionToTarget.get(sessionId) || activeId, type: params.type || 'alert', message: params.message || '', defaultPrompt: params.defaultPrompt || '', url: params.url || '', promptText: params.defaultPrompt || '' };
      while (dialogWaiters.length) dialogWaiters.shift()(pendingDialog);
      emit({ type: 'dialog', open: true, dialogType: pendingDialog.type, message: pendingDialog.message, defaultPrompt: pendingDialog.defaultPrompt, url: pendingDialog.url });
    } else if (method === 'Page.javascriptDialogClosed') {
      pendingDialog = null;
      emit({ type: 'dialog', open: false });
    } else if (method === 'Page.screencastFrame' && params.data) {
      lastFrame = params.data;
      const ack = () => c && c.send('Page.screencastFrameAck', { sessionId: params.sessionId }, sessionId).catch(() => {});
      if (streaming && sessionId === streamingSession) passFrame(process.stdout, params.data, ack);
      else ack();
    }
  };

  for (let i = 0; i < 15; i++) {
    try { c = await connect(await resolveWsUrl(), onEvent); break; } catch { await sleep(250); }
  }
  if (!c) return finish(NOT_OPEN);
  c.onClose(() => finish());

  await c.send('Target.setDiscoverTargets', { discover: true });
  await c.send('Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true });
  await sleep(150);
  initialized = true;
  emit({ type: 'ready' });

  const raceDialog = (promise) => {
    promise.catch(() => {});
    if (pendingDialog) return Promise.resolve({ dialog: dialogInfo() });
    let waiter;
    const dlg = new Promise((res) => { waiter = () => res({ dialog: dialogInfo() }); dialogWaiters.push(waiter); });
    return Promise.race([promise.then((r) => { const i = dialogWaiters.indexOf(waiter); if (i >= 0) dialogWaiters.splice(i, 1); return r; }), dlg]);
  };

  const handleDialog = async (accept, promptText) => {
    if (!pendingDialog) return { ok: true, handled: false };
    const d = pendingDialog, p = { accept: Boolean(accept) };
    if (d.type === 'prompt') p.promptText = promptText !== undefined ? String(promptText) : d.promptText;
    await c.send('Page.handleJavaScriptDialog', p, d.sessionId);
    pendingDialog = null;
    await sleep(80);
    return { ok: true, handled: true, accepted: Boolean(accept) };
  };

  const openTab = async (url) => {
    const { targetId } = await c.send('Target.createTarget', { url: url || 'about:blank' });
    for (let i = 0; i < 40 && !targets.has(targetId); i++) await sleep(25);
    await c.send('Target.activateTarget', { targetId }).catch(() => {});
    moveFront(targetId);
    if (streaming) await attachScreencast(true).catch(() => {});
    return targets.get(targetId);
  };

  const ensureActive = async () => {
    if (process.platform !== 'darwin' && targets.size > 1 && !pendingDialog) {
      for (const id of tabOrder) {
        const t = targets.get(id);
        if (!t) continue;
        try { if ((await evaluate(c, 'document.visibilityState', t.sessionId)) === 'visible') { if (activeId !== id) moveFront(id); break; } } catch {}
      }
    }
    let entry = targets.get(activeId) || targets.get(tabOrder[0]);
    if (!entry) entry = await openTab('about:blank');
    if (!entry) throw new Error(NOT_OPEN);
    activeId = entry.targetId;
    await entry.init.catch(() => {});
    if (!windowFitted) await fitWindowOnce(entry);
    return entry;
  };

  const navAction = async (entry, action, url) => {
    if (action === 'goto' && typeof url === 'string' && /^(https?:\/\/|about:blank)/i.test(url.trim())) {
      await raceDialog(c.send('Page.navigate', { url: url.trim() }, entry.sessionId));
    } else if (action === 'reload') {
      await raceDialog(c.send('Page.reload', {}, entry.sessionId));
    } else if (action === 'back' || action === 'forward') {
      const h = await c.send('Page.getNavigationHistory', {}, entry.sessionId);
      const idx = h.currentIndex + (action === 'back' ? -1 : 1);
      if (h.entries && h.entries[idx]) await raceDialog(c.send('Page.navigateToHistoryEntry', { entryId: h.entries[idx].id }, entry.sessionId));
    }
    if (streaming) setTimeout(() => sendMeta(), 300);
  };

  const tabAction = async (action, id, url) => {
    if (action === 'new') { await openTab(url || 'about:blank'); return { tabs: tabList() }; }
    const t = byShort(id);
    if (!t) return { error: `No tab with id ${id}. List the tabs again.` };
    if (action === 'close' && targets.size <= 1) return { error: "That's the only tab; open another page instead of closing it." };
    if (action === 'switch') {
      await c.send('Target.activateTarget', { targetId: t.targetId });
      moveFront(t.targetId);
      if (streaming) await attachScreencast(true).catch(() => {});
    } else {
      await c.send('Target.closeTarget', { targetId: t.targetId });
      await sleep(150);
    }
    return { tabs: tabList() };
  };

  const mouseEvent = (sid, type, x, y, extra = {}) => raceDialog(c.send('Input.dispatchMouseEvent', { type, x, y, ...extra }, sid));

  const keyEvent = async (sid, k, kind) => {
    const base = { key: k.key || '', code: k.code || '', windowsVirtualKeyCode: Number(k.windowsVirtualKeyCode || k.keyCode) || 0, modifiers: Number(k.modifiers) || 0 };
    if (kind === 'up') return raceDialog(c.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' }, sid));
    const down = { ...base, type: k.text ? 'keyDown' : 'rawKeyDown', ...(k.text ? { text: k.text, unmodifiedText: k.text } : {}) };
    if (Array.isArray(k.commands) && k.commands.length) down.commands = k.commands;
    await raceDialog(c.send('Input.dispatchKeyEvent', down, sid));
    if (kind === 'press' && !pendingDialog) await raceDialog(c.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' }, sid));
  };

  // Single unified dispatcher for BOTH Bot RPC (`mode`) and live viewer (`type`) messages.
  const dispatch = async (req) => {
    const mode = req.mode || (req.type === 'dialog' ? 'dialog' : req.type === 'nav' ? 'viewer_nav' : req.type === 'tab' ? 'viewer_tab' : req.type === 'mouse' ? 'viewer_mouse' : req.type === 'key' ? 'viewer_key' : req.type === 'text' ? 'type' : '');
    if (mode === 'stream_start') { streaming = true; await ensureActive(); await attachScreencast(true); return { ok: true }; }
    if (mode === 'stream_stop') {
      streaming = false;
      if (streamingSession) { await c.send('Page.stopScreencast', {}, streamingSession).catch(() => {}); streamingSession = null; }
      return { ok: true };
    }
    if (mode === 'dialog') return handleDialog(req.accept, req.promptText);
    if (mode === 'open_tab') { await openTab(req.url || 'about:blank'); await sleep(1200); return { url: req.url || 'about:blank' }; }
    if (mode === 'tabs') return { tabs: tabList() };
    if (mode === 'switch' || mode === 'close') return tabAction(mode, req.id);
    if (mode === 'viewer_tab') return tabAction(req.action, req.id, req.url);
    if (mode === 'shield') {
      let fresh = false, shown = false;
      for (const t of [...targets.values()].filter((p) => protectedHost(p.url, req.sites))) {
        await t.init.catch(() => {});
        const r = await evaluate(c, `(${SHIELD})(${looksLikeCode})`, t.sessionId);
        fresh = fresh || r.fresh;
        shown = shown || r.shown || t.targetId === activeId;
      }
      return { fresh, shown };
    }
    if (mode === 'close_others' || mode === 'trim') {
      let keepId = activeId || tabOrder[0];
      const realTab = tabOrder.map((id) => targets.get(id)).find((p) => p && !BLANK.test(p.url));
      const keepPage = targets.get(keepId);
      if (mode === 'trim' && keepPage && BLANK.test(keepPage.url) && realTab) {
        keepId = realTab.targetId;
        await c.send('Target.activateTarget', { targetId: keepId }).catch(() => {});
        moveFront(keepId);
      }
      let extra = tabOrder.map((id) => targets.get(id)).filter((p) => p && p.targetId !== keepId);
      if (mode === 'trim') {
        const keep = Math.max(1, Number(req.keep) || 1) - 1, real = extra.filter((p) => !BLANK.test(p.url));
        extra = [...extra.filter((p) => BLANK.test(p.url)), ...real.slice(keep)];
      }
      for (const p of extra) await c.send('Target.closeTarget', { targetId: p.targetId }).catch(() => {});
      await sleep(150);
      return { tabs: tabList() };
    }

    const entry = await ensureActive(), sid = entry.sessionId;
    if (mode === 'viewer_nav') { await navAction(entry, req.action, req.url); return; }
    if (mode === 'viewer_mouse') {
      if (pendingDialog) return;
      const x = clamp(req.x, 0, VIEW_W - 1), y = clamp(req.y, 0, VIEW_H - 1), modifiers = Number(req.modifiers) || 0;
      if (req.kind === 'wheel') return mouseEvent(sid, 'mouseWheel', x, y, { deltaX: Number(req.deltaX) || 0, deltaY: Number(req.deltaY) || 0, modifiers });
      const type = req.kind === 'down' ? 'mousePressed' : req.kind === 'up' ? 'mouseReleased' : 'mouseMoved';
      const extra = { modifiers, ...(req.kind === 'down' || req.kind === 'up' ? { button: req.button || 'left', clickCount: Number(req.clickCount) || 1 } : req.buttons ? { buttons: Number(req.buttons) || 0 } : {}) };
      return mouseEvent(sid, type, x, y, extra);
    }
    if (mode === 'viewer_key') {
      if (pendingDialog) {
        if (req.kind !== 'up' && (req.key === 'Enter' || req.key === 'Escape')) return handleDialog(req.key === 'Enter');
        return;
      }
      return keyEvent(sid, req, req.kind === 'up' ? 'up' : 'down');
    }
    if (mode === 'screenshot') {
      if (pendingDialog) return { data: lastFrame || '', dialog: dialogInfo() };
      const shot = await raceDialog(c.send('Page.captureScreenshot', { format: 'jpeg', quality: 75 }, sid));
      if (pendingDialog) return { data: lastFrame || '', dialog: dialogInfo() };
      if (!shot || !shot.data) return { error: 'The screenshot came back empty' };
      lastFrame = shot.data;
      return { data: shot.data };
    }
    if (mode === 'click') {
      if (pendingDialog) return { ok: true, dialog: dialogInfo() };
      const x = Number(req.x) || 0, y = Number(req.y) || 0, button = req.button || 'left', count = Math.max(1, Math.min(3, Number(req.count) || 1));
      await mouseEvent(sid, 'mouseMoved', x, y);
      for (let i = 1; i <= count && !pendingDialog; i++) {
        await mouseEvent(sid, 'mousePressed', x, y, { button, clickCount: i });
        if (!pendingDialog) await mouseEvent(sid, 'mouseReleased', x, y, { button, clickCount: i });
        if (i < count && !pendingDialog) await sleep(60);
      }
      return pendingDialog ? { ok: true, dialog: dialogInfo() } : { ok: true };
    }
    if (mode === 'move') {
      if (!pendingDialog) await mouseEvent(sid, 'mouseMoved', Number(req.x) || 0, Number(req.y) || 0);
      return pendingDialog ? { ok: true, dialog: dialogInfo() } : { ok: true };
    }
    if (mode === 'drag') {
      if (pendingDialog) return { ok: true, dialog: dialogInfo() };
      const x1 = Number(req.x1) || 0, y1 = Number(req.y1) || 0, x2 = Number(req.x2) || 0, y2 = Number(req.y2) || 0;
      await mouseEvent(sid, 'mouseMoved', x1, y1);
      await mouseEvent(sid, 'mousePressed', x1, y1, { button: 'left', clickCount: 1 });
      for (let i = 1; i <= 5 && !pendingDialog; i++) {
        await mouseEvent(sid, 'mouseMoved', Math.round(x1 + ((x2 - x1) * i) / 5), Math.round(y1 + ((y2 - y1) * i) / 5), { buttons: 1 });
        await sleep(25);
      }
      if (!pendingDialog) await mouseEvent(sid, 'mouseReleased', x2, y2, { button: 'left', clickCount: 1 });
      return pendingDialog ? { ok: true, dialog: dialogInfo() } : { ok: true };
    }
    if (mode === 'scroll') {
      if (pendingDialog) return { ok: true, dialog: dialogInfo() };
      const x = Number(req.x) || 0, y = Number(req.y) || 0;
      await mouseEvent(sid, 'mouseMoved', x, y);
      await mouseEvent(sid, 'mouseWheel', x, y, scrollDelta(req.direction, req.amount));
      return pendingDialog ? { ok: true, dialog: dialogInfo() } : { ok: true };
    }
    if (mode === 'type') {
      if (pendingDialog) {
        if (pendingDialog.type === 'prompt') pendingDialog.promptText = String(req.text || '');
        return { ok: true, dialog: dialogInfo() };
      }
      await raceDialog(c.send('Input.insertText', { text: String(req.text || '') }, sid));
      return pendingDialog ? { ok: true, dialog: dialogInfo() } : { ok: true };
    }
    if (mode === 'key') {
      for (const combo of String(req.keys || '').trim().split(/\s+/).filter(Boolean)) {
        const k = parseKeySpec(combo);
        if (pendingDialog) {
          if (k.key === 'Enter') { await handleDialog(true); continue; }
          if (k.key === 'Escape') { await handleDialog(false); continue; }
          return { ok: true, dialog: dialogInfo() };
        }
        if (k.browserAction === 'address') return { error: `${combo} and the keys after it weren't pressed: this browser has no address bar. To go to an address, use computer_open.` };
        if (k.browserAction === 'new_tab') await openTab('about:blank');
        else if (k.browserAction === 'close_tab' && targets.size > 1) await c.send('Target.closeTarget', { targetId: entry.targetId });
        else if (k.browserAction === 'reload' || k.browserAction === 'back' || k.browserAction === 'forward') await navAction(entry, k.browserAction);
        else await keyEvent(sid, k, 'press');
        await sleep(50);
      }
      return pendingDialog ? { ok: true, dialog: dialogInfo() } : { ok: true };
    }
    if (mode === 'navigate') {
      if (pendingDialog && pendingDialog.type === 'beforeunload') await handleDialog(true);
      await navAction(entry, 'goto', req.url);
      await sleep(1200);
      return pendingDialog ? { url: req.url, dialog: dialogInfo() } : { url: req.url };
    }
    const url = pendingDialog ? entry.url : await evaluate(c, 'location.href', sid);
    if (mode === 'inspect') {
      const title = pendingDialog ? entry.title : ((await evaluate(c, 'document.title', sid).catch(() => '')) || entry.title);
      return { url, title };
    }
    if (mode === 'images') {
      if (protectedHost(url, req.sites)) return { url, images: [], protected: true };
      if (pendingDialog) return { url, images: [], protected: false, dialog: dialogInfo() };
      return { url, images: await evaluate(c, `(${IMAGES})()`, sid), protected: false };
    }
    if (mode === 'fill') {
      let host = '';
      try { const u = new URL(url); host = u.protocol === 'https:' ? u.hostname : ''; } catch {}
      if (!host || host !== req.host) return { error: `The page in front changed (it's now ${url}), so nothing was filled.` };
      const filled = [], missing = [];
      for (const f of req.fields || []) {
        const pwOnly = Boolean(f.secret || f.password || f.type === 'password' || f.target === 'password' || f.target === 'new_password');
        if (!(await evaluate(c, `(${FIND})(${JSON.stringify(f.target)}, ${JSON.stringify(pwOnly)})`, sid))) { missing.push(f.target); continue; }
        await c.send('Input.insertText', { text: f.value }, sid);
        filled.push(f.target);
      }
      return { url, filled, missing };
    }
    return { error: `Unknown browser command: ${mode}` };
  };

  let queue = Promise.resolve();
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on('close', () => finish());
  rl.on('line', (line) => {
    if (!line.trim()) return;
    let req;
    try { req = JSON.parse(line); } catch { return; }
    const run = async () => {
      try {
        const res = await dispatch(req);
        if (req.id !== undefined) emit({ id: req.id, ...(res || { ok: true }) });
      } catch (e) {
        if (req.id !== undefined) emit({ id: req.id, error: `Couldn't reach the browser on your screen (${e.message}).` });
      }
    };
    if (req.mode === 'stream_start' || req.mode === 'stream_stop' || req.mode === 'dialog' || req.type === 'dialog') run();
    else queue = queue.then(run, run);
  });
  process.on('SIGTERM', () => finish());
  process.on('SIGINT', () => finish());
}

if (process.env.OB_MODE === 'prep') {
  prepProfile(path.join(os.homedir(), '.obot', 'screens', process.env.OB_BOT || '', 'profile'));
} else if (process.env.OB_MODE === 'daemon') {
  runDaemon().catch((e) => { process.stdout.write(JSON.stringify({ type: 'closed', error: e.message }) + '\n'); process.exit(1); });
}
