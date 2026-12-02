// Controls the browser on a Bot's screen through its local debugging port: which page is in front,
// filling boxes (saved logins, secure forms), opening pages, managing tabs, and (on macOS)
// screenshots, pointer/keyboard input and live screencast streaming.
//
// screen.rs runs this with `node -e`. The browser writes its port to DevToolsActivePort in its
// profile (it's started with --remote-debugging-port=0, local only).
// Input (environment):
//   OB_BOT  the Bot's id (its browser profile is ~/.obot/screens/<id>/profile)
//   OB_REQ  JSON, one of:
//     {mode: "inspect"}                          -> {url, title}
//     {mode: "fill", host, fields: [{target, value}]} -> {url, filled: [targets], missing: [targets]}
//         target: "username" | "password" | "new_password" | "one_time_code" | "focused" | a CSS selector
//     {mode: "navigate", url}                    -> {url}   (in the tab in front)
//     {mode: "open_tab", url}                    -> {url}   (new tab)
//     {mode: "screenshot"}                       -> {data}  (base64 JPEG, 1280x800)
//     {mode: "click", x, y, button, count}       -> {ok: true}
//     {mode: "move", x, y}                       -> {ok: true}
//     {mode: "drag", x1, y1, x2, y2}             -> {ok: true}
//     {mode: "scroll", x, y, direction, amount}  -> {ok: true}
//     {mode: "type", text}                       -> {ok: true}
//     {mode: "key", keys}                        -> {ok: true}
//     {mode: "stream"}                           -> newline-delimited JSON frames/meta on stdout; input commands on stdin
//     {mode: "images", sites}                    -> {url, images: [{src, alt, w, h, link}], protected}  pictures on the page
//                                                   (none on a protected site: `sites` = Settings › Protected sites)
//     {mode: "shield", sites}                    -> {fresh, shown}  covers code, pictures and files in every tab on a
//                                                   protected site; fresh = a page didn't have the cover yet,
//                                                   shown = a covered page is the one on screen
//     {mode: "tabs"}                             -> {tabs: [{id, title, url, front}]}  most recently used first
//     {mode: "switch", id} / {mode: "close", id} -> {tabs}
//     {mode: "close_others"}                     -> {tabs}
//     {mode: "trim", keep}                       -> {tabs}   close the oldest tabs beyond `keep` (blank ones first)
// Output: one JSON line, or {error: "sentence for the Bot"}. Values are only typed into the page, never printed.
'use strict';
const fs = require('fs');
const os = require('os');
const readline = require('readline');
const { execFileSync } = require('child_process');

const VIEW_W = 1280;
const VIEW_H = 800;

// A blocking write: on macOS process.stdout.write to a pipe is asynchronous, and exiting right
// after it cut every answer bigger than 64 KB (most screenshots) short.
const done = (o) => {
  fs.writeSync(1, JSON.stringify(o) + '\n');
  process.exit(0);
};
const NOT_OPEN = "The browser on your screen isn't open. Open the page with computer_open first.";

// A minimal client for the browser's debugging protocol.
function connect(url, onEvent) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const waiting = new Map();
    let next = 0;
    const timer = setTimeout(() => reject(new Error('timed out')), 5000);
    ws.onerror = () => {
      clearTimeout(timer);
      reject(new Error('no connection'));
    };
    ws.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.id) {
        const w = waiting.get(m.id);
        if (!w) return;
        waiting.delete(m.id);
        if (m.error) w.reject(new Error(m.error.message));
        else w.resolve(m.result);
      } else if (m.method && onEvent) {
        onEvent(m.method, m.params || {});
      }
    };
    ws.onopen = () => {
      clearTimeout(timer);
      resolve({
        send(method, params = {}) {
          return new Promise((res, rej) => {
            // A closed connection (its tab or the browser is gone) would only answer after the timeout.
            if (ws.readyState !== WebSocket.OPEN) return rej(new Error('the page is gone'));
            const id = ++next;
            waiting.set(id, { resolve: res, reject: rej });
            ws.send(JSON.stringify({ id, method, params }));
            setTimeout(() => waiting.delete(id) && rej(new Error('timed out')), 10000);
          });
        },
        close() {
          try {
            ws.close();
          } catch {}
        },
        onClose(fn) {
          ws.onclose = fn;
        },
      });
    };
  });
}

async function evaluate(c, expression) {
  const r = await c.send('Runtime.evaluate', { expression, returnByValue: true });
  if (r.exceptionDetails) throw new Error('the page script failed');
  return r.result.value;
}

// Runs inside the page: finds the box for `target`, focuses it and selects what's in it (so the
// typed value replaces it). Returns false if there's no such box.
const FIND = function (target) {
  const shown = (e) => {
    if (!e || e.disabled || e.readOnly) return false;
    const r = e.getBoundingClientRect();
    const s = getComputedStyle(e);
    return r.width > 2 && r.height > 2 && s.visibility !== 'hidden' && s.display !== 'none' && s.opacity !== '0';
  };
  const words = (e) => [e.name, e.id, e.placeholder, e.getAttribute('aria-label'), e.autocomplete].join(' ').toLowerCase();
  const inputs = [...document.querySelectorAll('input')].filter(shown);
  const texty = inputs.filter((e) => ['text', 'email', 'tel', 'number', 'url'].includes(e.type));
  const passwords = inputs.filter((e) => e.type === 'password');
  let el = null;
  if (target === 'password') el = passwords.find((e) => e.autocomplete !== 'new-password') || passwords[0];
  else if (target === 'new_password') el = passwords.find((e) => e.autocomplete === 'new-password') || passwords[passwords.length - 1];
  else if (target === 'username') {
    const pw = passwords[0];
    const before = pw ? texty.filter((e) => e.compareDocumentPosition(pw) & Node.DOCUMENT_POSITION_FOLLOWING) : [];
    el =
      texty.find((e) => /\b(username|email)\b/.test(e.autocomplete)) ||
      before[before.length - 1] ||
      texty.find((e) => /user|email|e-mail|login|account|ident/.test(words(e))) ||
      (texty.length === 1 ? texty[0] : null);
  } else if (target === 'one_time_code') {
    el =
      inputs.find((e) => e.autocomplete === 'one-time-code') ||
      texty.find((e) => /otp|code|token|passcode|2fa|mfa|verif|\bpin\b/.test(words(e))) ||
      (texty.length === 1 ? texty[0] : null);
  } else if (target === 'focused') {
    const a = document.activeElement;
    el = a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA') && shown(a) ? a : null;
  } else {
    try {
      el = document.querySelector(target);
    } catch (e) {}
    if (!shown(el)) el = null;
  }
  if (!el) return false;
  el.scrollIntoView({ block: 'center' });
  el.focus();
  try {
    el.select();
  } catch (e) {}
  if (el.value && el.selectionStart === el.selectionEnd) {
    el.value = '';
    el.dispatchEvent(new Event('input', { bubbles: true }));
  }
  return document.activeElement === el;
};

// Runs inside the page: its preview picture, then the pictures big enough to matter, top to bottom.
const IMAGES = function () {
  const out = [];
  const seen = new Set();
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

// Is this page on one of the protected sites (or a subdomain of one)?
const protectedHost = (url, sites) => {
  let host = '';
  try {
    host = new URL(url).hostname.toLowerCase();
  } catch {}
  return !!host && (sites || []).some((s) => host === s || host.endsWith('.' + s));
};

// Does this text look like program code, a command, data or an error trace? Used on protected sites
// to hide code pasted as plain text. When unsure it says yes: hiding a normal line costs little.
// Runs inside the page too, so it uses nothing from outside itself.
const looksLikeCode = function (text) {
  const SIGNS = [
    /[;{}]\s*$/, // a statement or block ends the line
    /^\s*[{}[\]]/, // a line opens or closes a block, list or object
    /=>|===?|!==?|&&|\|\||::|->|<\/?[a-z][\w-]*(\s[^>]*)?\/?>/i, // operators, markup tags
    /^\s*(def|func|fn|function|class|interface|struct|enum|impl|module)\s+[\w$]+\s*[(<:{]/,
    /^\s*(const|let|var|val|local|my)\s+[\w$[\]{},\s]+=/,
    /^\s*(import\s+(\{|\*|[\w.]+\s*(;|,|$|\s+as\s|\s+from\s))|from\s+[\w.]+\s+import\s|#include\s*[<"]|package\s+[\w.]+;?\s*$|using\s+[\w.]+;)/,
    /^\s*(if|for|while|switch|catch|elif|else\s+if)\s*\(.*\)/,
    /^\s*[\w$.[\]'"]+\s*(=|\+=|-=|\*=|\/=|:=)\s*\S/, // assignment
    /^\s*[\w$.]+\(.*\)\s*;?\s*$/, // the whole line is a call
    /\b[\w$]+\.[\w$]+\(/, // method call
    /^\s*(SELECT|INSERT\s+INTO|UPDATE\s+\w+\s+SET|DELETE\s+FROM|CREATE\s+(TABLE|INDEX|VIEW|DATABASE)|ALTER\s+TABLE|DROP\s+(TABLE|INDEX))\b/,
    /^\s*(\$|>>>|PS [A-Z]:\\[^>]*>|[\w.-]+@[\w.-]+:[~/][^$]*\$)\s/, // shell prompts
    /^\s*(sudo|npm|npx|pnpm|yarn|pip3?|git|curl|wget|docker|kubectl|ssh|scp|chmod|chown|cargo|mvn|gradle|brew|apt(-get)?)\s+-{0,2}[\w./~$-]/,
    /^\s*at\s+[\w$.<>]+\s*\(.*:\d+(:\d+)?\)\s*$/, // JavaScript / Java stack trace
    /Traceback \(most recent call last\)|^\s*File ".+", line \d+/, // Python stack trace
    /\b\w+(Error|Exception):\s/,
    /^\s*["'][\w-]+["']\s*:/, // JSON
  ];
  const lines = String(text || '').split('\n').filter((l) => l.trim());
  for (const line of lines) {
    if (SIGNS.some((r) => r.test(line))) return true;
    const t = line.replace(/\s/g, '');
    const n = (t.match(/[{}[\]();=<>]/g) || []).length;
    if (n >= 6 && n / t.length >= 0.12) return true;
  }
  // Pasted code whose indentation survived.
  const indented = lines.filter((l) => /^( {2,}|\t)\S/.test(l)).length;
  return indented >= 2 && indented / lines.length >= 0.5;
};

// Runs inside a page on a protected site: covers code, pictures and files with a grey box, now and
// whenever the page changes (a MutationObserver runs before the page is drawn again). Returns
// {fresh: true} when it was put in just now, false when the page already had it (it then checks the
// page again), and shown = this page is the one on screen.
const SHIELD = function (looksLikeCode) {
  const KEY = '__obotShield';
  if (window[KEY]) {
    window[KEY]();
    return { fresh: false, shown: document.visibilityState === 'visible' };
  }
  const MARK = 'data-obot-hidden';
  const NOBG = 'data-obot-nobg';
  const GREY = '#6b7280';
  const style = document.createElement('style');
  style.textContent = `
pre, code, kbd, samp, [${MARK}] {
  color: transparent !important; -webkit-text-fill-color: transparent !important; text-shadow: none !important;
  background: ${GREY} !important; border-radius: 4px !important;
}
pre *, code *, kbd *, samp *, [${MARK}] * { visibility: hidden !important; }
pre::after, [${MARK}]::after {
  content: 'Hidden from Bots'; visibility: visible !important; color: #fff !important;
  -webkit-text-fill-color: #fff !important; font: 12px/1.6 system-ui, sans-serif !important; padding: 0 6px;
}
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
    if (!display.has(el)) {
      const d = getComputedStyle(el).display;
      display.set(el, d !== 'contents' && !d.startsWith('inline'));
    }
    return display.get(el);
  };
  // Text is judged per block (a paragraph, a message), so a code line hides the block around it.
  // A hidden block stays hidden: its covered text no longer counts, so judging it again could show it.
  const checkText = (root) => {
    const blocks = new Set();
    const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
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
  const all = () => {
    place();
    scan(document.documentElement);
  };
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

const short = (id) => id.slice(0, 6).toLowerCase();
const BLANK = /^(about:blank|chrome:\/\/newtab|chrome:\/\/new-tab-page)/;

// Map xdotool-style key names (Return, Tab, Page_Down, ctrl+l, ...) to CDP Input.dispatchKeyEvent
// payloads (plus high-level browser/editing actions so headless Chrome on macOS handles shortcuts).
const SPECIAL_KEYS = {
  return: ['Enter', 'Enter', 13, '\r'],
  enter: ['Enter', 'Enter', 13, '\r'],
  kp_enter: ['Enter', 'NumpadEnter', 13, '\r'],
  tab: ['Tab', 'Tab', 9, ''],
  escape: ['Escape', 'Escape', 27, ''],
  esc: ['Escape', 'Escape', 27, ''],
  backspace: ['Backspace', 'Backspace', 8, ''],
  delete: ['Delete', 'Delete', 46, ''],
  space: [' ', 'Space', 32, ' '],
  home: ['Home', 'Home', 36, ''],
  end: ['End', 'End', 35, ''],
  page_up: ['PageUp', 'PageUp', 33, ''],
  prior: ['PageUp', 'PageUp', 33, ''],
  page_down: ['PageDown', 'PageDown', 34, ''],
  next: ['PageDown', 'PageDown', 34, ''],
  up: ['ArrowUp', 'ArrowUp', 38, ''],
  down: ['ArrowDown', 'ArrowDown', 40, ''],
  left: ['ArrowLeft', 'ArrowLeft', 37, ''],
  right: ['ArrowRight', 'ArrowRight', 39, ''],
  insert: ['Insert', 'Insert', 45, ''],
};

const EDIT_COMMANDS = { a: 'selectAll', c: 'copy', x: 'cut', v: 'paste', z: 'undo', y: 'redo' };

function parseKeySpec(combo, platform = process.platform) {
  const parts = String(combo || '').split('+').filter(Boolean);
  let modifiers = 0;
  let main = parts[parts.length - 1] || '';
  for (let i = 0; i < parts.length - 1; i++) {
    const m = parts[i].toLowerCase();
    if (m === 'alt' || m === 'option') modifiers |= 1;
    else if (m === 'ctrl' || m === 'control') modifiers |= 2;
    else if (m === 'super' || m === 'meta' || m === 'cmd' || m === 'command') modifiers |= 4;
    else if (m === 'shift') modifiers |= 8;
  }
  const low = main.toLowerCase();
  const isMac = platform === 'darwin';
  const hasPrimary = (modifiers & (isMac ? 6 : 2)) !== 0; // Ctrl or Meta on macOS
  if (hasPrimary && !(modifiers & 1) && !(modifiers & 8)) {
    if (low === 't') return { browserAction: 'new_tab' };
    if (low === 'w') return { browserAction: 'close_tab' };
    if (low === 'r') return { browserAction: 'reload' };
    // The address bar: this browser has none, and a URL typed next would go into the page.
    if (low === 'l') return { browserAction: 'address' };
  }
  if (((modifiers & 1) && low === 'left') || (isMac && (modifiers & 4) && low === 'left')) return { browserAction: 'back' };
  if (((modifiers & 1) && low === 'right') || (isMac && (modifiers & 4) && low === 'right')) return { browserAction: 'forward' };
  if (low === 'f5' && modifiers === 0) return { browserAction: 'reload' };

  let key = main;
  let code = '';
  let windowsVirtualKeyCode = 0;
  let text = '';
  if (SPECIAL_KEYS[low]) {
    [key, code, windowsVirtualKeyCode, text] = SPECIAL_KEYS[low];
  } else if (/^f([1-9]|1[0-9]|2[0-4])$/.test(low)) {
    const n = Number(low.slice(1));
    key = 'F' + n;
    code = key;
    windowsVirtualKeyCode = 111 + n;
  } else if (main.length === 1) {
    const ch = (modifiers & 8) ? main.toUpperCase() : main;
    key = ch;
    const upper = main.toUpperCase();
    if (/^[A-Z]$/.test(upper)) {
      code = 'Key' + upper;
      windowsVirtualKeyCode = upper.charCodeAt(0);
    } else if (/^[0-9]$/.test(main)) {
      code = 'Digit' + main;
      windowsVirtualKeyCode = main.charCodeAt(0);
    }
    if ((modifiers & 7) === 0) text = ch;
  }
  const commands = [];
  if (hasPrimary && !(modifiers & 1)) {
    if ((modifiers & 8) && low === 'z') commands.push('redo');
    else if (!(modifiers & 8) && EDIT_COMMANDS[low]) commands.push(EDIT_COMMANDS[low]);
  }
  // On macOS, Bots often send ctrl+a/c/v expecting Linux; translate primary shortcut modifier to Meta.
  if (isMac && (modifiers & 2) && !(modifiers & 4) && commands.length) {
    modifiers = (modifiers & ~2) | 4;
  }
  return { key, code, windowsVirtualKeyCode, modifiers, text, commands };
}

function scrollDelta(direction, amount) {
  const px = Math.max(1, Math.min(30, Number(amount) || 5)) * 100;
  if (direction === 'up') return { deltaX: 0, deltaY: -px };
  if (direction === 'down') return { deltaX: 0, deltaY: px };
  if (direction === 'left') return { deltaX: -px, deltaY: 0 };
  if (direction === 'right') return { deltaX: px, deltaY: 0 };
  return { deltaX: 0, deltaY: px };
}

// Passes a screencast frame on, and lets the browser send the next one only once this one is out:
// a slow viewer (a phone far away) then gets fewer frames instead of an ever longer, later queue.
function passFrame(out, data, ack) {
  if (out.write(JSON.stringify({ type: 'frame', data }) + '\n')) ack();
  else out.once('drain', ack);
}

// Runs inside the page and its frames that share its address, so no one is stuck on the Bot's screen.
// A headless browser opens two things in windows of their own that never show on the screen:
// - A dropdown's list, which then takes the next clicks and keys. Lists are drawn inside the page
//   instead (Chrome's in-page "base-select" look).
// - A site's alert / confirm / prompt pop-up ("I certify I have worked..."), which freezes the whole
//   page until it's answered, so every click, key and screenshot timed out. The page gets "Cancel" at
//   once and the same pop-up is drawn on the page instead. Its OK repeats the click (or key or form
//   send) that asked, this time answered OK (or with the typed text).
const PAGE_FIXES = function () {
  const wins = [];
  const walk = (w) => {
    try {
      if (w.document) wins.push(w);
      for (let i = 0; i < w.frames.length; i++) walk(w.frames[i]);
    } catch (e) {}
  };
  walk(window);
  // The pop-up goes in the biggest document (a page made of frames has a small toolbar frame).
  const host = () => {
    const all = [];
    const each = (w) => {
      try {
        const b = w.document.body;
        if (b && b.tagName !== 'FRAMESET') all.push(w);
        for (let i = 0; i < w.frames.length; i++) each(w.frames[i]);
      } catch (e) {}
    };
    each(window.top);
    if (!all.length) each(window);
    return all.sort((a, b) => b.innerWidth * b.innerHeight - a.innerWidth * a.innerHeight)[0];
  };
  const show = (w, kind, message, value, src) => {
    const h = host();
    if (!h) return;
    const d = h.document;
    const old = d.getElementById('__obot_dialog');
    if (old) old.remove();
    const el = (tag, css, text) => {
      const e = d.createElement(tag);
      e.style.cssText = css;
      if (text != null) e.textContent = text;
      return e;
    };
    const box = el('div', 'all:initial;position:fixed;inset:0;z-index:2147483647;background:rgba(0,0,0,.3);display:flex;align-items:flex-start;justify-content:center');
    box.id = '__obot_dialog';
    const card = el('div', 'all:initial;display:block;margin-top:40px;width:min(440px,90vw);max-height:80vh;overflow:auto;box-sizing:border-box;padding:20px;background:#fff;color:#111;border-radius:12px;box-shadow:0 10px 40px rgba(0,0,0,.4);font:14px/1.4 -apple-system,system-ui,sans-serif');
    let site = '';
    try { site = w.location.host; } catch (e) {}
    card.append(el('div', 'all:initial;display:block;font:600 15px -apple-system,system-ui,sans-serif;color:#111;margin-bottom:8px', (site || 'This page') + ' says'));
    card.append(el('div', 'all:initial;display:block;white-space:pre-wrap;font:14px/1.4 -apple-system,system-ui,sans-serif;color:#111', message));
    let input = null;
    if (kind === 'prompt' && src) {
      input = el('input', 'all:initial;display:block;box-sizing:border-box;width:100%;margin-top:12px;padding:6px 8px;border:1px solid #999;border-radius:6px;font:14px -apple-system,system-ui,sans-serif;color:#111;background:#fff');
      input.value = value == null ? '' : String(value);
    }
    if (input) card.append(input);
    if (kind !== 'alert' && !src) card.append(el('div', 'all:initial;display:block;margin-top:8px;font:12px -apple-system,system-ui,sans-serif;color:#666', 'Answered Cancel: the page asked without a click to repeat.'));
    const row = el('div', 'all:initial;display:flex;justify-content:flex-end;gap:8px;margin-top:16px');
    const button = (label, primary) => el('button', 'all:initial;cursor:pointer;padding:6px 16px;border-radius:6px;font:14px -apple-system,system-ui,sans-serif;' + (primary ? 'background:#0a66ff;color:#fff' : 'background:#e8e8e8;color:#111'), label);
    const close = () => box.remove();
    const ok = button(src ? 'OK' : 'Close', true);
    ok.onclick = () => {
      close();
      if (!src || kind === 'alert') return;
      const answer = { kind, value: kind === 'prompt' ? input.value : true };
      w.__obotAnswer = answer;
      // Answers only the question the repeat asks, even when that runs a moment later (a link to
      // "javascript:..." runs after the click).
      setTimeout(() => { if (w.__obotAnswer === answer) w.__obotAnswer = null; }, 1000);
      const t = src.target;
      if (src.type === 'submit' && t.requestSubmit) t.requestSubmit(src.submitter || undefined);
      else if (src.type === 'click' && t.click) t.click();
      else t.dispatchEvent(new src.constructor(src.type, src));
    };
    if (kind !== 'alert' && src) {
      const cancel = button('Cancel', false);
      cancel.onclick = close;
      row.append(cancel);
    }
    row.append(ok);
    card.append(row);
    box.append(card);
    box.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') close();
      if (e.key === 'Enter' && e.target === input) ok.click();
    });
    (d.body || d.documentElement).append(box);
    // Like Chrome's own pop-up: the typed answer replaces the suggested one.
    if (input) input.select();
    else ok.focus();
  };
  // The last click on the page or any of its frames, for a pop-up asked just after one (a
  // "javascript:" link asks after the click is over).
  let top = window;
  try { if (window.top.document) top = window.top; } catch (e) {}
  for (const w of wins) {
    const d = w.document;
    if (d.documentElement && !d.getElementById('__obot_select')) {
      const s = d.createElement('style');
      s.id = '__obot_select';
      s.textContent = 'select, ::picker(select) { appearance: base-select; }';
      d.documentElement.appendChild(s);
    }
    if (w.__obotDialogs) continue;
    w.__obotDialogs = true;
    d.addEventListener('click', (e) => { if (!e.target.closest || !e.target.closest('#__obot_dialog')) top.__obotLast = { e, at: Date.now() }; }, true);
    const ask = (kind) => function (message, value) {
      const a = w.__obotAnswer;
      if (a && a.kind === kind) {
        w.__obotAnswer = null;
        return a.value;
      }
      const last = top.__obotLast;
      const src = w.event || (last && Date.now() - last.at < 2000 ? last.e : null);
      show(w, kind, message == null ? '' : String(message), value, src && src.target ? src : null);
      return kind === 'confirm' ? false : kind === 'prompt' ? null : undefined;
    };
    w.alert = ask('alert');
    w.confirm = ask('confirm');
    w.prompt = ask('prompt');
  }
};

// Gets the page in front ready for the screen: its size, dropdowns and pop-ups that show on it.
async function prepare(c) {
  await fitWindow(c);
  await evaluate(c, `(${PAGE_FIXES})()`).catch(() => {});
}

// Sizes the browser window so the page is exactly VIEW_W x VIEW_H. Headless Chrome keeps room for a
// toolbar it doesn't draw, so --window-size=1280,800 gives a 1280x713 page. A viewport override would
// end when this connection closes (and take the live viewer's with it); the window size stays.
async function fitWindow(c) {
  try {
    const [w, h] = await evaluate(c, '[innerWidth, innerHeight]');
    if (w === VIEW_W && h === VIEW_H) return;
    const { windowId, bounds } = await c.send('Browser.getWindowForTarget');
    await c.send('Browser.setWindowBounds', { windowId, bounds: { windowState: 'normal' } }).catch(() => {});
    await c.send('Browser.setWindowBounds', { windowId, bounds: { width: bounds.width + VIEW_W - w, height: bounds.height + VIEW_H - h } });
  } catch {}
}

// Only run when screen.rs asks for something (the tests load this file just for the functions above).
if (process.env.OB_REQ) (async () => {
  if (typeof WebSocket !== 'function') done({ error: 'Controlling the browser needs Node.js 22 or newer.' });
  const req = JSON.parse(process.env.OB_REQ || '{}');
  const profile = `${os.homedir()}/.obot/screens/${process.env.OB_BOT}/profile`;
  const portFile = `${profile}/DevToolsActivePort`;
  // A browser that hangs gives an error after a while instead of a wait that never ends.
  const http = (port, path, method = 'GET') => fetch(`http://127.0.0.1:${port}${path}`, { method, signal: AbortSignal.timeout(5000) });
  const openTab = async (port, targetUrl) => {
    const q = `/json/new?${encodeURIComponent(targetUrl)}`;
    let r = await http(port, q, 'PUT');
    if (!r.ok) r = await http(port, q, 'GET');
    const created = await r.json();
    if (created && created.id) await http(port, `/json/activate/${created.id}`).catch(() => {});
    return created;
  };
  // A browser that just started may still be writing its port or restoring tabs: wait a little.
  let port = '';
  let pages = null;
  for (let i = 0; i < (req.mode === 'trim' || req.mode === 'stream' ? 10 : 1); i++) {
    try {
      port = fs.readFileSync(portFile, 'utf8').split('\n')[0].trim();
      pages = await (await http(port, '/json/list')).json();
      break;
    } catch {
      await new Promise((r) => setTimeout(r, 1000));
    }
  }
  if (!pages) {
    // No browser running means nothing to cover. A running browser that can't be reached is an error,
    // so a protected page is never shown without its cover.
    if (req.mode === 'shield') {
      let running = true;
      try {
        execFileSync('pgrep', ['-f', '--', `--user-data-dir=${profile}`], { timeout: 3000 });
      } catch (e) {
        running = e.status !== 1; // pgrep's "no such process"
      }
      if (!running) done({ fresh: false, shown: false });
    }
    done({ error: NOT_OPEN });
  }
  pages = pages.filter((p) => p.type === 'page' && p.webSocketDebuggerUrl);

  if (req.mode === 'open_tab') {
    await openTab(port, req.url || 'about:blank');
    await new Promise((r) => setTimeout(r, 1500));
    done({ url: req.url || 'about:blank' });
  }

  if (req.mode === 'shield') {
    let fresh = false;
    let shown = false;
    for (const p of pages.filter((p) => protectedHost(p.url, req.sites))) {
      const c = await connect(p.webSocketDebuggerUrl);
      try {
        const r = await evaluate(c, `(${SHIELD})(${looksLikeCode})`);
        fresh = fresh || r.fresh;
        shown = shown || r.shown;
      } finally {
        c.close();
      }
    }
    done({ fresh, shown });
  }

  // Live viewer mode (macOS CDP screencast + interactive pointer/keyboard/navigation bridge).
  if (req.mode === 'stream') {
    const emit = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
    let cur = null; // { id, c }
    let lastMeta = '';
    let stopped = false;
    let misses = 0; // checks in a row that couldn't reach the browser

    // The browser's tabs, or null when it can't be reached. A browser started again (after a
    // crash, or after the screen was off) has a new port: follow it.
    const getPages = async () => {
      try {
        const now = fs.readFileSync(portFile, 'utf8').split('\n')[0].trim();
        if (now !== port) {
          port = now;
          if (cur) cur.c.close();
          cur = null;
        }
        return (await (await http(port, '/json/list')).json()).filter((p) => p.type === 'page' && p.webSocketDebuggerUrl);
      } catch {
        return null;
      }
    };

    const sendMeta = (list, fid) => {
      const tabs = list.map((p) => ({ id: short(p.id), title: p.title || '', url: p.url || '', front: p.id === fid }));
      const active = list.find((p) => p.id === fid) || list[0];
      const payload = { type: 'meta', url: (active && active.url) || '', title: (active && active.title) || '', tabs };
      const s = JSON.stringify(payload);
      if (s !== lastMeta) {
        lastMeta = s;
        emit(payload);
      }
    };

    const attach = async (page) => {
      if (stopped || !page) return;
      if (cur && cur.id === page.id) return;
      if (cur) {
        try {
          await cur.c.send('Page.stopScreencast');
        } catch {}
        cur.c.close();
        cur = null;
      }
      const c = await connect(page.webSocketDebuggerUrl, (method, params) => {
        if (method === 'Page.screencastFrame' && params.data) {
          passFrame(process.stdout, params.data, () => c.send('Page.screencastFrameAck', { sessionId: params.sessionId }).catch(() => {}));
        }
      });
      cur = { id: page.id, c };
      await c.send('Page.enable').catch(() => {});
      // Every page and frame that opens while you watch is fixed before its own scripts run, so a
      // click right after it loads can't freeze it on a pop-up.
      await c.send('Page.addScriptToEvaluateOnNewDocument', { source: `(${PAGE_FIXES})()` }).catch(() => {});
      await prepare(c);
      await c.send('Page.bringToFront').catch(() => {});
      // Emit one immediate frame so static pages render right away before the next paint.
      try {
        const shot = await c.send('Page.captureScreenshot', { format: 'jpeg', quality: 70 });
        if (shot && shot.data) emit({ type: 'frame', data: shot.data });
      } catch {}
      await c.send('Page.startScreencast', { format: 'jpeg', quality: 70, maxWidth: VIEW_W, maxHeight: VIEW_H, everyNthFrame: 1 }).catch(() => {});
    };

    let timer = null;
    const finish = async () => {
      if (stopped) return;
      stopped = true;
      clearInterval(timer);
      if (cur) {
        try {
          await cur.c.send('Page.stopScreencast');
        } catch {}
        cur.c.close();
      }
      process.exit(0);
    };

    const doSync = async (preferId) => {
      if (stopped) return;
      const list = await getPages();
      if (!list) {
        // The browser is gone (the screen was turned off, or it crashed): end, so the viewer says so
        // and can connect again, instead of showing the last picture as live.
        if (++misses >= 3) await finish();
        return;
      }
      misses = 0;
      if (!list.length) {
        const created = await openTab(port, 'about:blank').catch(() => null);
        if (created && created.id) return doSync(created.id);
        return;
      }
      const target = (preferId && list.find((p) => p.id === preferId)) || list[0];
      await attach(target).catch(() => {});
      // A page that just opened gets its dropdowns and pop-ups fixed within a second.
      if (cur) await evaluate(cur.c, `(${PAGE_FIXES})()`).catch(() => {});
      sendMeta(list, target.id);
    };
    // One at a time: two at once could each start a screencast and leave one running.
    let queue = Promise.resolve();
    let queued = 0;
    const sync = (preferId) => {
      queued++;
      queue = queue.then(() => doSync(preferId)).catch(() => {}).finally(() => queued--);
      return queue;
    };

    await sync();
    timer = setInterval(() => queued || sync(), 1000);
    process.on('SIGTERM', finish);
    process.on('SIGINT', finish);

    const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
    rl.on('close', finish);
    rl.on('line', async (line) => {
      if (!line.trim() || !cur) return;
      let m;
      try {
        m = JSON.parse(line);
      } catch {
        return;
      }
      try {
        const c = cur.c;
        if (m.type === 'mouse') {
          const x = Math.max(0, Math.min(VIEW_W - 1, Math.round(Number(m.x) || 0)));
          const y = Math.max(0, Math.min(VIEW_H - 1, Math.round(Number(m.y) || 0)));
          const modifiers = Number(m.modifiers) || 0;
          if (m.kind === 'wheel') {
            await c.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: Number(m.deltaX) || 0, deltaY: Number(m.deltaY) || 0, modifiers });
          } else {
            const type = m.kind === 'down' ? 'mousePressed' : m.kind === 'up' ? 'mouseReleased' : 'mouseMoved';
            const p = { type, x, y, modifiers };
            if (m.kind === 'down' || m.kind === 'up') {
              p.button = m.button || 'left';
              p.clickCount = Number(m.clickCount) || 1;
            } else if (m.buttons) {
              p.buttons = Number(m.buttons) || 0;
            }
            await c.send('Input.dispatchMouseEvent', p);
          }
        } else if (m.type === 'key') {
          const p = {
            type: m.kind === 'up' ? 'keyUp' : 'rawKeyDown',
            key: m.key || '',
            code: m.code || '',
            windowsVirtualKeyCode: Number(m.keyCode) || 0,
            modifiers: Number(m.modifiers) || 0,
          };
          if (m.kind !== 'up' && m.text) {
            p.type = 'keyDown';
            p.text = m.text;
            p.unmodifiedText = m.text;
          }
          if (m.kind !== 'up' && Array.isArray(m.commands) && m.commands.length) p.commands = m.commands;
          await c.send('Input.dispatchKeyEvent', p);
        } else if (m.type === 'text' && m.text) {
          await c.send('Input.insertText', { text: String(m.text) });
        } else if (m.type === 'nav') {
          if (m.action === 'goto' && typeof m.url === 'string' && /^(https?:\/\/|about:blank)/i.test(m.url.trim())) {
            await c.send('Page.navigate', { url: m.url.trim() });
          } else if (m.action === 'reload') {
            await c.send('Page.reload');
          } else if (m.action === 'back' || m.action === 'forward') {
            const h = await c.send('Page.getNavigationHistory');
            const idx = h.currentIndex + (m.action === 'back' ? -1 : 1);
            if (h.entries && h.entries[idx]) await c.send('Page.navigateToHistoryEntry', { entryId: h.entries[idx].id });
          }
          setTimeout(() => sync(cur && cur.id).catch(() => {}), 300);
        } else if (m.type === 'tab') {
          const list = (await getPages()) || [];
          if (m.action === 'new') {
            const created = await openTab(port, m.url || 'about:blank');
            if (created && created.id) await sync(created.id);
          } else if (m.action === 'switch') {
            const t = list.find((p) => short(p.id) === String(m.id || '').toLowerCase());
            if (t) {
              await http(port, `/json/activate/${t.id}`);
              await sync(t.id);
            }
          } else if (m.action === 'close' && list.length > 1) {
            const t = list.find((p) => short(p.id) === String(m.id || '').toLowerCase());
            if (t) {
              await http(port, `/json/close/${t.id}`);
              await sync();
            }
          }
        }
      } catch {}
    });
    return;
  }

  // The tab in front is the visible one. With several browser windows, the window title decides.
  let front = [];
  for (const p of pages) {
    try {
      const c = await connect(p.webSocketDebuggerUrl);
      if ((await evaluate(c, 'document.visibilityState')) === 'visible') front.push({ p, c });
      else c.close();
    } catch {}
  }
  if (front.length > 1) {
    let win = '';
    try {
      win = execFileSync('xdotool', ['getactivewindow', 'getwindowname'], { encoding: 'utf8', timeout: 3000 }).trim();
    } catch {}
    if (win) {
      front = front.filter(({ p }) => p.title && (win === p.title || win.startsWith(p.title + ' - ')));
      // Longest title wins, so a "Login" tab doesn't match a window showing "Login - Portal".
      const longest = Math.max(0, ...front.map(({ p }) => p.title.length));
      front = front.filter(({ p }) => p.title.length === longest);
    } else {
      // Headless / macOS: no X11 window manager; Chrome lists the active tab first.
      front.slice(1).forEach(({ c }) => c.close());
      front = [front[0]];
    }
  }
  if (front.length === 0 && pages.length > 0) {
    // Headless tabs can report hidden until explicitly brought to front.
    try {
      const c = await connect(pages[0].webSocketDebuggerUrl);
      await c.send('Page.bringToFront').catch(() => {});
      front = [{ p: pages[0], c }];
    } catch {}
  }
  const frontId = front.length === 1 ? front[0].p.id : null;

  // Tab management.
  const list = async (fid = frontId) => {
    await new Promise((r) => setTimeout(r, 300));
    const now = (await (await http(port, '/json/list')).json()).filter((p) => p.type === 'page');
    if (!now.some((p) => p.id === fid)) fid = now[0] && now[0].id;
    return now.map((p) => ({ id: short(p.id), title: p.title, url: p.url, front: p.id === fid }));
  };
  const byShort = (id) => pages.find((p) => short(p.id) === String(id || '').toLowerCase());
  if (req.mode === 'tabs') done({ tabs: await list() });
  if (req.mode === 'switch' || req.mode === 'close') {
    const t = byShort(req.id);
    if (!t) done({ error: `No tab with id ${req.id}. List the tabs again.` });
    if (req.mode === 'close' && pages.length === 1) done({ error: "That's the only tab; open another page instead of closing it." });
    await http(port, `/json/${req.mode === 'switch' ? 'activate' : 'close'}/${t.id}`);
    done({ tabs: await list(req.mode === 'switch' ? t.id : frontId) });
  }
  if (req.mode === 'close_others' || req.mode === 'trim') {
    let keepId = frontId || (pages[0] && pages[0].id);
    // A blank tab in front (a freshly started browser) gives way to the last real page.
    const realTab = pages.find((p) => !BLANK.test(p.url));
    const keepPage = pages.find((p) => p.id === keepId);
    if (req.mode === 'trim' && keepPage && BLANK.test(keepPage.url) && realTab) {
      keepId = realTab.id;
      await http(port, `/json/activate/${keepId}`);
    }
    let extra = pages.filter((p) => p.id !== keepId);
    if (req.mode === 'trim') {
      // Blank tabs go first, then the least recently used ones.
      const keep = Math.max(1, Number(req.keep) || 1) - 1;
      const real = extra.filter((p) => !BLANK.test(p.url));
      extra = [...extra.filter((p) => BLANK.test(p.url)), ...real.slice(keep)];
    }
    for (const p of extra) await http(port, `/json/close/${p.id}`);
    done({ tabs: await list(keepId) });
  }

  if (!frontId) done({ error: "Can't tell which page is in front on your screen. Close extra browser windows or click on the page, then try again." });
  const { p, c } = front[0];

  // Direct CDP screen actions (used on macOS where there is no X11/xdotool).
  if (req.mode === 'screenshot') {
    await prepare(c);
    const shot = await c.send('Page.captureScreenshot', { format: 'jpeg', quality: 75 });
    if (!shot || !shot.data) done({ error: 'The screenshot came back empty' });
    done({ data: shot.data });
  }
  if (req.mode === 'click') {
    await prepare(c);
    const x = Number(req.x) || 0;
    const y = Number(req.y) || 0;
    const button = req.button || 'left';
    const count = Math.max(1, Math.min(3, Number(req.count) || 1));
    await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    for (let i = 1; i <= count; i++) {
      await c.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button, clickCount: i });
      await c.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button, clickCount: i });
      if (i < count) await new Promise((r) => setTimeout(r, 60));
    }
    done({ ok: true });
  }
  if (req.mode === 'move') {
    await prepare(c);
    await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: Number(req.x) || 0, y: Number(req.y) || 0 });
    done({ ok: true });
  }
  if (req.mode === 'drag') {
    await prepare(c);
    const x1 = Number(req.x1) || 0;
    const y1 = Number(req.y1) || 0;
    const x2 = Number(req.x2) || 0;
    const y2 = Number(req.y2) || 0;
    await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: x1, y: y1 });
    await c.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: x1, y: y1, button: 'left', clickCount: 1 });
    for (let i = 1; i <= 5; i++) {
      await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: Math.round(x1 + ((x2 - x1) * i) / 5), y: Math.round(y1 + ((y2 - y1) * i) / 5), buttons: 1 });
      await new Promise((r) => setTimeout(r, 25));
    }
    await c.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: x2, y: y2, button: 'left', clickCount: 1 });
    done({ ok: true });
  }
  if (req.mode === 'scroll') {
    await prepare(c);
    const x = Number(req.x) || 0;
    const y = Number(req.y) || 0;
    const { deltaX, deltaY } = scrollDelta(req.direction, req.amount);
    await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await c.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX, deltaY });
    done({ ok: true });
  }
  if (req.mode === 'type') {
    await prepare(c);
    await c.send('Input.insertText', { text: String(req.text || '') });
    done({ ok: true });
  }
  if (req.mode === 'key') {
    await prepare(c);
    for (const combo of String(req.keys || '').trim().split(/\s+/).filter(Boolean)) {
      const k = parseKeySpec(combo);
      if (k.browserAction === 'address') {
        done({ error: `${combo} and the keys after it weren't pressed: this browser has no address bar. To go to an address, use computer_open.` });
      } else if (k.browserAction === 'new_tab') {
        await openTab(port, 'about:blank');
      } else if (k.browserAction === 'close_tab' && pages.length > 1) {
        await http(port, `/json/close/${frontId}`);
      } else if (k.browserAction === 'reload') {
        await c.send('Page.reload');
      } else if (k.browserAction === 'back' || k.browserAction === 'forward') {
        const h = await c.send('Page.getNavigationHistory');
        const idx = h.currentIndex + (k.browserAction === 'back' ? -1 : 1);
        if (h.entries && h.entries[idx]) await c.send('Page.navigateToHistoryEntry', { entryId: h.entries[idx].id });
      } else {
        const down = {
          type: k.text ? 'keyDown' : 'rawKeyDown',
          key: k.key,
          code: k.code,
          windowsVirtualKeyCode: k.windowsVirtualKeyCode,
          modifiers: k.modifiers,
        };
        if (k.text) {
          down.text = k.text;
          down.unmodifiedText = k.text;
        }
        if (k.commands && k.commands.length) down.commands = k.commands;
        await c.send('Input.dispatchKeyEvent', down);
        await c.send('Input.dispatchKeyEvent', { type: 'keyUp', key: k.key, code: k.code, windowsVirtualKeyCode: k.windowsVirtualKeyCode, modifiers: k.modifiers });
      }
      await new Promise((r) => setTimeout(r, 50));
    }
    done({ ok: true });
  }

  if (req.mode === 'navigate') {
    await prepare(c);
    await c.send('Page.navigate', { url: req.url });
    await new Promise((r) => setTimeout(r, 1500));
    done({ url: req.url });
  }
  const url = await evaluate(c, 'location.href');
  if (req.mode === 'inspect') done({ url, title: p.title });
  if (req.mode === 'images') {
    if (protectedHost(url, req.sites)) done({ url, images: [], protected: true });
    done({ url, images: await evaluate(c, `(${IMAGES})()`), protected: false });
  }

  // Only fill the page oBot checked: same https website as when it decided.
  let host = '';
  try {
    const u = new URL(url);
    host = u.protocol === 'https:' ? u.hostname : '';
  } catch {}
  if (!host || host !== req.host) done({ error: `The page in front changed (it's now ${url}), so nothing was filled.` });
  const filled = [];
  const missing = [];
  for (const f of req.fields || []) {
    if (!(await evaluate(c, `(${FIND})(${JSON.stringify(f.target)})`))) {
      missing.push(f.target);
      continue;
    }
    await c.send('Input.insertText', { text: f.value });
    filled.push(f.target);
  }
  done({ url, filled, missing });
})().catch((e) => done({ error: `Couldn't reach the browser on your screen (${e.message}).` }));
