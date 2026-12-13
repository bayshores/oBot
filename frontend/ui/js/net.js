// HTTP/WebSocket transport, token/prefs storage, Tauri desktop bridge, and full-screen auth/offline views.

import { $, PLATFORM, S, TAURI, ThisDevice, computerName, debounce, h, hostOf, icon, isAbortError, onThisComputer, spinner, thisDevice } from './state.js';
import { avatar, toast } from './ui.js';
import { boot, onEvent, resync } from './main.js';
import { noteNetworkTrouble, openSetupWizard, setLink, useThisDevice } from './onboarding.js';
import { updateSettings } from './settings.js';

// ───────────────────────────── HTTP ─────────────────────────────
export async function req(base, token, path, { method = 'GET', body, form, signal } = {}) {
  const headers = {};
  if (token) headers.Authorization = 'Bearer ' + token;
  let payload;
  if (form) payload = form;
  else if (body !== undefined) {
    headers['Content-Type'] = 'application/json';
    payload = JSON.stringify(body);
  }
  let res;
  try {
    res = await fetch(base + path, { method, headers, body: payload, signal });
  } catch (e) {
    if (e && e.name === 'AbortError') {
      const err = new Error('Request cancelled');
      err.name = 'AbortError';
      err.aborted = true;
      err.network = true;
      throw err;
    }
    const err = new Error(`Can’t reach ${hostOf(base)}`);
    err.network = true;
    throw err;
  }
  const text = await res.text();
  let data = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = text;
    }
  }
  if (!res.ok) {
    const err = new Error((data && data.error) || (typeof data === 'string' && data) || `Request failed (${res.status})`);
    err.status = res.status;
    err.code = (data && typeof data === 'object' && data.code) || null;
    throw err;
  }
  return data;
}

export const home = (p, o) => req(location.origin, S.homeToken, p, o);
export const api = (p, o) => req(S.apiBase, S.apiToken, p, o);

export function fileUrl(rel) {
  if (!rel) return '';
  if (/^(blob:|data:)/.test(rel)) return rel;
  const abs = /^https?:/.test(rel) ? rel : S.apiBase + rel;
  // A file-only key, not the token (an <img> can't send a header; see file_key in api.rs).
  return abs + (abs.includes('?') ? '&' : '?') + 'fk=' + encodeURIComponent(S.fileKey || '');
}

// The desktop app tells the computer it's a Mac or a PC, so Bots can be told where you are writing from.
export const bootstrapPath = () =>
  '/api/bootstrap' + (TAURI ? '?platform=' + encodeURIComponent(PLATFORM === 'mac' ? 'Mac' : PLATFORM === 'win' ? 'Windows PC' : 'Linux PC') : '');

// Saved before the rename to oBot under "openbot.*" names: migrate once.
function moveOldStorage() {
  for (const store of [localStorage, sessionStorage]) {
    try {
      for (const k of Object.keys(store)) {
        if (!k.startsWith('openbot.')) continue;
        const nk = 'obot.' + k.slice(8);
        if (store.getItem(nk) == null) store.setItem(nk, store.getItem(k));
        store.removeItem(k);
      }
    } catch {}
  }
}

export function initToken() {
  moveOldStorage();
  const bm = /(?:^#|&)bot=([\w-]{1,64})(?:&|$)/.exec(location.hash);
  if (bm) {
    S.openBot = bm[1];
    history.replaceState(null, '', location.pathname + location.search);
  }
  const sm = /(?:^#|&)share=([zp][\w-]+)/.exec(location.hash);
  if (sm) {
    try {
      sessionStorage.setItem('obot.share', sm[1]);
    } catch {}
    history.replaceState(null, '', location.pathname + location.search);
  }
  const pm = /(?:^#|&)pair=(\d{6})(?:&|$)/.exec(location.hash);
  if (pm) {
    S.pairCode = pm[1];
    history.replaceState(null, '', location.pathname + location.search);
  }
  const u = new URL(location.href);
  const t = u.searchParams.get('token');
  if (t) {
    try {
      sessionStorage.setItem('obot.token', t);
    } catch {}
    u.searchParams.delete('token');
    history.replaceState(null, '', u.pathname + u.search + u.hash);
    S.homeToken = t;
    return;
  }
  try {
    S.homeToken = sessionStorage.getItem('obot.token') || localStorage.getItem('obot.token');
  } catch {}
}

export const savePrefs = debounce(() => {
  home('/api/prefs', { method: 'PUT', body: S.prefs }).catch(() => {});
}, 400);

export const savePrefsNow = () => home('/api/prefs', { method: 'PUT', body: S.prefs }).catch(() => {});

// Errors from an unreachable or unpaired computer go to the sidebar banner, not a pile of red toasts.
export function fail(e) {
  if (isAbortError(e)) return;
  if (e && (e.network || e.status === 401) && S.booted && S.apiBase !== location.origin) return noteNetworkTrouble(e.status);
  if (e && e.network && S.booted) {
    noteNetworkTrouble();
    if (S.link === 'unreachable' || Date.now() - (fail.last || 0) < 15000) return;
    fail.last = Date.now();
  }
  toast(e && e.message ? e.message : String(e), 'error');
}

export function copyText(text, msg = 'Copied') {
  const done = () => toast(msg);
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).then(done, () => fallback());
  } else fallback();
  function fallback() {
    const t = h('textarea', { style: { position: 'fixed', opacity: 0 } }, text);
    document.body.append(t);
    t.select();
    try {
      document.execCommand('copy');
      done();
    } catch {}
    t.remove();
  }
}

export function openExternal(url) {
  const T = window.__TAURI_INTERNALS__;
  if (T && /^https?:\/\//.test(url)) {
    T.invoke('open_url', { url }).catch(() => copyText(url, 'Link copied. Paste it in your browser.'));
    return;
  }
  const w = window.open(url, '_blank', 'noopener');
  if (!w) copyText(url, 'Link copied. Paste it in your browser.');
}

// ───────────────────────────── desktop bridge (Tauri) ─────────────────────────────
export async function invoke(cmd, args) {
  if (!TAURI || typeof TAURI.invoke !== 'function') return null;
  try {
    return await TAURI.invoke(cmd, args || {});
  } catch {
    return null;
  }
}

let lastBadge = -1;
export function updateBadge() {
  if (!TAURI && !navigator.setAppBadge) return;
  let n = 0;
  for (const b of S.bots.values()) if (!b.hidden && b.unread > 0) n += b.unread;
  if (n === lastBadge) return;
  lastBadge = n;
  if (TAURI) invoke('set_badge', { count: n });
  else (n > 0 ? navigator.setAppBadge(n) : navigator.clearAppBadge()).catch(() => {});
}

export async function maybeNotify(bot, kind, body, key) {
  if (!TAURI || !bot || bot.hidden || bot.notifications === false) return;
  if (key) {
    if (S.notified.has(key)) return;
    S.notified.add(key);
  }
  const focused = await invoke('is_focused');
  if (focused && S.current === bot.id) return;
  if (kind === 'done') {
    const last = S.lastNotify.get(bot.id) || 0;
    if (Date.now() - last < 5000) return;
  }
  S.lastNotify.set(bot.id, Date.now());
  let text = String(body || '').replace(/\s+/g, ' ').trim();
  if (text.length > 140) text = text.slice(0, 139) + '…';
  if (kind === 'done') invoke('notify', { title: bot.name, body: text || 'Open oBot to see what it did', botId: bot.id });
  else invoke('notify', { title: `${bot.name} is waiting for you`, body: text || 'Waiting for you', botId: bot.id });
}

// ───────────────────────────── full screens (token / pair / offline / boot) ─────────────────────────────
export function showScreen(content) {
  const s = $('#screen');
  s.textContent = '';
  s.append(content);
  s.hidden = false;
}

export function hideScreen() {
  $('#screen').hidden = true;
  $('#screen').textContent = '';
}

export function bootScreen() {
  const remote = S.conn && S.conn.mode === 'remote' && S.conn.url;
  showScreen(
    h(
      'div',
      { class: 'screen-card plain' },
      spinner('lg'),
      h('div', { class: 'screen-sub' }, remote ? `Connecting to ${computerName()}…` : 'Starting oBot…'),
      remote && (TAURI || onThisComputer())
        ? h('div', { class: 'screen-actions' }, h('button', { class: 'btn', onclick: () => useThisDevice() }, `Use ${thisDevice()} instead`))
        : null
    )
  );
}

export function browserDeviceName() {
  const ua = navigator.userAgent || '';
  if (/iPhone/.test(ua)) return 'iPhone';
  if (/iPad/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1)) return 'iPad';
  if (/Android/.test(ua)) return /Mobile/.test(ua) ? 'Android phone' : 'Android tablet';
  return 'Web browser';
}

export function pairScreen(msg) {
  const input = h('input', { class: 'field pair-input', type: 'text', inputmode: 'numeric', autocomplete: 'one-time-code', maxlength: '7', placeholder: '123 456', 'aria-label': 'Pairing code' });
  const status = h('div', { class: 'screen-note', role: 'status' }, msg || '');
  const go = async () => {
    const code = input.value.replace(/\D/g, '');
    if (code.length !== 6) {
      status.textContent = 'Enter the 6-digit code.';
      return input.focus();
    }
    pair.disabled = true;
    status.textContent = 'Pairing…';
    try {
      const r = await req(location.origin, null, '/api/pair', { method: 'POST', body: { code, device_name: browserDeviceName() } });
      S.homeToken = r.token;
      try {
        localStorage.setItem('obot.token', r.token);
        sessionStorage.setItem('obot.token', r.token);
      } catch {}
      S.pairCode = null;
      boot();
    } catch (e) {
      S.pairCode = null;
      pair.disabled = false;
      status.textContent = e.message;
      input.select();
    }
  };
  const pair = h('button', { class: 'btn primary', onclick: go }, 'Pair');
  input.addEventListener('keydown', (e) => e.key === 'Enter' && go());
  input.addEventListener('input', () => {
    const d = input.value.replace(/\D/g, '').slice(0, 6);
    const v = d.length > 3 ? d.slice(0, 3) + ' ' + d.slice(3) : d;
    if (v !== input.value) input.value = v;
  });
  showScreen(
    h(
      'div',
      { class: 'screen-card' },
      h('div', { class: 'screen-art' }, avatar({ id: 'oBot', shape: 'ball', color: 'violet' }, 72, { live: true })),
      h('h1', { class: 'screen-title' }, `Pair this ${browserDeviceName() === 'Web browser' ? 'browser' : browserDeviceName()} with oBot`),
      h('p', { class: 'screen-sub' }, 'On the computer that runs your Bots, open oBot › Settings › Computer and choose Pair a new device. Scan the QR code with this phone’s camera, or type the 6-digit code here.'),
      h('div', { class: 'screen-form' }, input, pair),
      status,
      h('button', { class: 'btn ghost sm screen-alt', onclick: () => tokenScreen(null, { token: true }) }, 'Use a token instead')
    )
  );
  if (S.pairCode) {
    input.value = S.pairCode.slice(0, 3) + ' ' + S.pairCode.slice(3);
    go();
  } else setTimeout(() => input.focus(), 50);
}

export function tokenScreen(msg, opts) {
  if (!TAURI && !onThisComputer() && !(opts && opts.token)) return pairScreen(msg && 'This device isn’t paired anymore. Pair it again with a new code.');
  const input = h('input', { class: 'field', type: 'password', placeholder: 'Paste your oBot token', autocomplete: 'off' });
  const go = () => {
    const v = input.value.trim();
    if (!v) return input.focus();
    S.homeToken = v;
    try {
      sessionStorage.setItem('obot.token', v);
      localStorage.setItem('obot.token', v);
    } catch {}
    boot();
  };
  input.addEventListener('keydown', (e) => e.key === 'Enter' && go());
  showScreen(
    h(
      'div',
      { class: 'screen-card' },
      h('div', { class: 'screen-art' }, avatar({ id: 'oBot', shape: 'ball', color: 'violet' }, 72, { live: true })),
      h('h1', { class: 'screen-title' }, 'Welcome to oBot'),
      h('p', { class: 'screen-sub' }, msg || 'This page needs your oBot token. Open oBot from the app, or paste the token that obot-server printed when it started.'),
      h('div', { class: 'screen-form' }, input, h('button', { class: 'btn primary', onclick: go }, 'Continue'))
    )
  );
  setTimeout(() => input.focus(), 50);
}

export function offlineScreen(err) {
  const remote = S.conn.mode === 'remote';
  const name = computerName();
  const unauthorized = err && (err.status === 401 || err.code === 'unpaired');
  clearTimeout(offlineScreen.t);
  const status = h('div', { class: 'screen-note' });
  const actions = h('div', { class: 'screen-actions' });
  let title;
  let sub;
  let list = null;
  if (unauthorized && remote) {
    title = `${ThisDevice()} isn’t paired with ${name} anymore`;
    sub = 'It may have been removed from that computer’s paired devices. Pair again with a new 6-digit code from that computer.';
    actions.append(
      h('button', { class: 'btn primary', onclick: () => openSetupWizard({ step: 2, url: S.conn.url }) }, 'Pair again'),
      h('button', { class: 'btn', onclick: () => useThisDevice() }, `Use ${thisDevice()} instead`)
    );
  } else if (remote) {
    title = `Can’t reach ${name}`;
    sub = 'oBot keeps trying in the background. Check that:';
    list = h('ul', { class: 'screen-list' }, h('li', null, `${name} is turned on and awake`), h('li', null, `Tailscale is on, on ${thisDevice()} and on ${name}`), h('li', null, `oBot is running on ${name}`));
    actions.append(
      h('button', { class: 'btn primary', onclick: () => useThisDevice() }, `Use ${thisDevice()}`),
      h('button', { class: 'btn', onclick: () => boot() }, icon('refresh', 15), 'Retry'),
      h('button', { class: 'btn', onclick: () => openSetupWizard({ step: 1 }) }, 'Help')
    );
    const wait = Math.min(30, (offlineScreen.wait = offlineScreen.wait ? offlineScreen.wait * 2 : 5));
    let left = wait;
    const tick = async () => {
      if (!status.isConnected) return;
      if (left <= 0) {
        status.textContent = 'Trying again…';
        const ok = await fetch((remote ? S.conn.url.replace(/\/+$/, '') : '') + '/api/hello').then((r) => r.ok, () => false);
        if (!status.isConnected) return;
        if (ok) return boot();
        return offlineScreen(err);
      }
      status.textContent = `Trying again in ${left} s…`;
      left--;
      offlineScreen.t = setTimeout(tick, 1000);
    };
    offlineScreen.t = setTimeout(tick, 0);
  } else {
    title = 'oBot couldn’t start';
    sub = `Its local service isn’t answering. Quit oBot and open it again. ${err && err.message ? err.message : ''}`;
    actions.append(h('button', { class: 'btn primary', onclick: () => boot() }, icon('refresh', 15), 'Try again'));
  }
  showScreen(
    h(
      'div',
      { class: 'screen-card' },
      h('div', { class: 'screen-art' }, avatar({ id: 'offline', shape: 'ball', color: 'slate' }, 72, { live: true, state: 'sleeping' })),
      h('h1', { class: 'screen-title' }, title),
      h('p', { class: 'screen-sub' + (list ? ' tight' : '') }, sub),
      list,
      actions,
      status
    )
  );
}

// ───────────────────────────── websocket + presence ─────────────────────────────
export function closeWS() {
  S.wsGen++;
  if (S.ws) {
    try {
      S.ws.close();
    } catch {}
  }
  S.ws = null;
  S.wsOk = false;
  S.wsEverOpened = false;
  S.wsRetry = 1000;
  setConnBanner(false);
}

export function connectWS() {
  const gen = ++S.wsGen;
  let u;
  try {
    u = new URL(S.apiBase);
  } catch {
    return;
  }
  u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
  u.pathname = '/api/events';
  let ws;
  try {
    ws = new WebSocket(u.toString(), ['obot', 'obot.auth.' + (S.apiToken || '')]);
  } catch {
    return scheduleReconnect(gen);
  }
  S.ws = ws;
  ws.onopen = () => {
    if (gen !== S.wsGen) return;
    const reconnected = S.wsEverOpened;
    S.wsOk = true;
    S.wsEverOpened = true;
    S.wsRetry = 1000;
    S.wsFails = 0;
    setConnBanner(false);
    setLink('ok');
    presence.sent = null;
    sendPresence(true);
    if (reconnected) resync();
    updateSettings();
  };
  ws.onmessage = (ev) => {
    if (gen !== S.wsGen) return;
    let e;
    try {
      e = JSON.parse(ev.data);
    } catch {
      return;
    }
    try {
      onEvent(e);
    } catch (err) {
      console.error('event error', err, e);
    }
  };
  ws.onclose = () => {
    if (gen !== S.wsGen) return;
    S.wsOk = false;
    S.wsFails = (S.wsFails || 0) + 1;
    setConnBanner(true);
    scheduleReconnect(gen);
    if (S.wsFails >= 2 && S.link !== 'unreachable' && S.link !== 'unpaired') noteNetworkTrouble();
    updateSettings();
  };
  ws.onerror = () => {};
}

const presence = { lastInput: Date.now(), sent: null, hiddenAt: 0 };
const isActive = () => document.visibilityState === 'visible' && document.hasFocus() && Date.now() - presence.lastInput < 120000;

export function sendPresence(force) {
  const a = isActive();
  if (!force && a === presence.sent) return;
  if (!S.ws || S.ws.readyState !== 1) return;
  try {
    S.ws.send(JSON.stringify({ type: 'presence', active: a }));
    presence.sent = a;
  } catch {}
}

export function wake() {
  if (!S.booted) return;
  const away = presence.hiddenAt ? Date.now() - presence.hiddenAt : 0;
  presence.hiddenAt = 0;
  const ws = S.ws;
  if (!ws || ws.readyState > 1 || away > 15000) {
    S.wsGen++;
    try {
      if (ws) ws.close();
    } catch {}
    S.wsRetry = 1000;
    connectWS();
  }
  sendPresence(true);
}

export function bindPresenceAndLifecycle() {
  for (const ev of ['pointerdown', 'keydown', 'touchstart', 'wheel', 'mousemove']) {
    addEventListener(
      ev,
      () => {
        presence.lastInput = Date.now();
        if (presence.sent === false) sendPresence();
      },
      { passive: true, capture: true }
    );
  }
  addEventListener('focus', () => sendPresence());
  addEventListener('blur', () => sendPresence());
  setInterval(() => sendPresence(), 30000);
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') wake();
    else {
      presence.hiddenAt = Date.now();
      sendPresence();
    }
  });
  addEventListener('pageshow', (e) => e.persisted && wake());
  addEventListener('online', () => wake());
}

function scheduleReconnect(gen) {
  setTimeout(() => {
    if (gen === S.wsGen) connectWS();
  }, S.link === 'unpaired' ? 30000 : S.wsRetry);
  S.wsRetry = Math.min(S.wsRetry * 2, 10000);
}

export function setConnBanner(show) {
  clearTimeout(S.bannerTimer);
  const el = $('#connBanner');
  if (!el) return;
  if (!show) {
    if (!el.classList.contains('bad')) el.hidden = true;
    return;
  }
  if (el.classList.contains('bad')) return;
  S.bannerTimer = setTimeout(() => {
    if (S.wsOk || el.classList.contains('bad')) return;
    el.textContent = '';
    el.append(spinner('xs'), h('span', null, `Reconnecting to ${S.conn.mode === 'remote' ? hostOf(S.apiBase) : 'oBot'}…`));
    el.hidden = false;
  }, 1500);
}
