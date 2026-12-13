// Bot live screen viewer (CDP screencast and noVNC), toolbar indicator, and Computer settings status row.

import { $, S, curBot, h, icon, isAbortError, isGroup, latestTask, spinner } from './state.js';
import { btn, openModal, row } from './ui.js';
import { api, fail } from './net.js';
import { openSettings, updateSettings } from './settings.js';

export async function loadScreenStatus() {
  try {
    S.screenStatus = await api('/api/screens/status');
    if (S.screenStatus.setup_running && !S.screenSetup) S.screenSetup = { state: 'running' };
    S.screensOn = new Set(S.screenStatus.running || []);
  } catch {
    S.screenStatus = null;
  }
  renderScreenBtn();
  if (S.settingsUI && S.settingsUI.tab === 'computer') updateSettings();
}

export function renderScreenBtn() {
  const btnEl = $('#screenBtn');
  if (!btnEl) return;
  const b = curBot();
  btnEl.hidden = !b || isGroup(b) || !(S.screenStatus && S.screenStatus.supported);
  const on = !!b && S.screensOn.has(b.id);
  btnEl.classList.toggle('live', on);
  btnEl.dataset.tip = on ? 'Bot’s screen (on)' : 'Bot’s screen';
  btnEl.setAttribute('aria-label', on ? 'Bot’s screen, on' : 'Bot’s screen');
}

export function screensRow() {
  const st = S.screenStatus;
  if (!st || !st.supported) return null;
  const isCdp = st.mode === 'cdp';
  const busy = S.screenSetup && S.screenSetup.state === 'running';
  const failed = S.screenSetup && S.screenSetup.state === 'error' ? S.screenSetup.error : '';
  let sub;
  let ctl;
  if (busy) {
    sub = isCdp ? 'Setting up Chromium for Bot screens on this Mac. This takes a minute.' : 'Installing the screen programs and a browser in Linux. This takes a few minutes.';
    ctl = h('span', { class: 'set-status' }, spinner('xs'), 'Setting up…');
  } else if (st.ready) {
    sub = isCdp
      ? `Each Bot gets its own browser screen (${st.where || 'Chrome on this Mac'}). Watch it or take control from the screen button at the top of a chat.`
      : `Each Bot gets its own screen with a browser (in ${st.where || 'Linux'}). Watch it or take control from the screen button at the top of a chat.`;
    ctl = h('span', { class: 'set-status ok' }, icon('check', 14, '', 2.4), 'Ready');
  } else {
    const missing = (st.missing || []).concat(st.browser || isCdp ? [] : ['a browser']);
    sub = isCdp
      ? `Bots need Chrome (or Chromium) and Node.js on this Mac for their own screen${missing.length ? ` (missing: ${missing.join(', ')})` : ''}.`
      : `Bots need a few Linux programs to get their own screen${missing.length ? ` (missing: ${missing.join(', ')})` : ''}.`;
    ctl = btn('Set up', async () => {
      S.screenSetup = { state: 'running' };
      updateSettings();
      try {
        await api('/api/screens/setup', { method: 'POST' });
      } catch (e) {
        S.screenSetup = { state: 'error', error: (e && e.message) || String(e) };
        updateSettings();
      }
    });
  }
  return h('div', null, row('Bot screens', ctl, sub, '', 'bot-screens'), failed ? h('pre', { class: 'set-log err', role: 'alert' }, failed) : null);
}

// The live viewer. control:true starts with "Use screen" on (used by the hand-over card).
export function openScreen(botId, { control = false } = {}) {
  if (S.screenUI) S.screenUI.close();
  const bot = S.bots.get(botId);
  const name = bot ? bot.name : 'Bot';
  let rfb = null;
  let cdp = null; // { ws, canvas, send, focus, close }
  let closing = false;
  let ctl = false;
  let connectTask = null;
  let lastTabs = [];

  const status = h('span', { class: 'bs-status' }, 'Starting the screen…');
  const ctlBtn = h('button', { class: 'btn primary', disabled: true, onclick: () => setControl(!ctl) });
  const reBtn = h('button', { class: 'btn', hidden: true, onclick: () => connect() }, icon('refresh', 15), 'Reconnect');
  const stopBtn = h(
    'button',
    {
      class: 'ghost-btn',
      'data-tip': 'Turn off the screen (its browser closes; logins are kept)',
      'aria-label': 'Turn off the screen',
      onclick: () => {
        close();
        api(`/api/bots/${encodeURIComponent(botId)}/screen/stop`, { method: 'POST' }).catch(fail);
      },
    },
    icon('power', 17)
  );
  const closeBtn = h('button', { class: 'ghost-btn', 'aria-label': 'Close', 'data-tip': 'Close', onclick: () => close() }, icon('x', 17, '', 2.2));

  // Slim browser bar shown for macOS CDP screens. Mutating actions require active control (`ctl`).
  const cdpTabsEl = h('div', { class: 'bs-cdp-tabs' });
  const cdpUrlIn = h('input', { class: 'field mono bs-cdp-url', type: 'text', placeholder: 'https://…', 'aria-label': 'Page address', spellcheck: 'false', readonly: true });
  const cdpSend = (obj) => {
    if (!ctl || !cdp) return;
    cdp.send(obj);
  };
  cdpUrlIn.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      if (!ctl) return;
      let u = cdpUrlIn.value.trim();
      if (!u) return;
      if (!/^(https?:\/\/|about:)/i.test(u)) u = 'https://' + u;
      cdpSend({ type: 'nav', action: 'goto', url: u });
      if (cdp && cdp.canvas) cdp.canvas.focus();
    }
  });
  const backBtn = h('button', { class: 'btn sm', 'aria-label': 'Back', 'data-tip': 'Back', disabled: true, onclick: () => cdpSend({ type: 'nav', action: 'back' }) }, '←');
  const fwdBtn = h('button', { class: 'btn sm', 'aria-label': 'Forward', 'data-tip': 'Forward', disabled: true, onclick: () => cdpSend({ type: 'nav', action: 'forward' }) }, '→');
  const reloadBtn = h('button', { class: 'btn sm', 'aria-label': 'Reload', 'data-tip': 'Reload', disabled: true, onclick: () => cdpSend({ type: 'nav', action: 'reload' }) }, icon('refresh', 14));
  const cdpBar = h('div', { class: 'bs-cdp-bar view-only', hidden: true }, h('div', { class: 'bs-cdp-nav' }, backBtn, fwdBtn, reloadBtn, cdpUrlIn), cdpTabsEl);

  function renderCdpTabs(tabs) {
    lastTabs = tabs;
    cdpTabsEl.textContent = '';
    for (const t of tabs) {
      const tabBtn = h(
        'button',
        {
          class: 'bs-tab' + (t.front ? ' on' : ''),
          title: t.url || t.title || 'Tab',
          disabled: !ctl,
          onclick: () => cdpSend({ type: 'tab', action: 'switch', id: t.id }),
        },
        h('span', { class: 'bs-tab-label' }, t.title || t.url || 'New tab'),
        ctl && tabs.length > 1
          ? h(
              'span',
              {
                class: 'bs-tab-x',
                role: 'button',
                'aria-label': 'Close tab',
                onclick: (e) => {
                  e.stopPropagation();
                  cdpSend({ type: 'tab', action: 'close', id: t.id });
                },
              },
              '×'
            )
          : null
      );
      cdpTabsEl.append(tabBtn);
    }
    if (ctl) {
      cdpTabsEl.append(h('button', { class: 'bs-tab', 'aria-label': 'New tab', 'data-tip': 'New tab', onclick: () => cdpSend({ type: 'tab', action: 'new', url: 'about:blank' }) }, '+'));
    }
  }

  function syncCdpControls() {
    cdpBar.classList.toggle('view-only', !ctl);
    backBtn.disabled = !ctl;
    fwdBtn.disabled = !ctl;
    reloadBtn.disabled = !ctl;
    cdpUrlIn.readOnly = !ctl;
    if (!ctl && document.activeElement === cdpUrlIn) cdpUrlIn.blur();
    if (lastTabs.length || cdpTabsEl.childElementCount) renderCdpTabs(lastTabs);
  }

  const msg = h('div', { class: 'bs-msg' }, spinner('lg'));
  const stage = h('div', { class: 'bs-stage' }, msg);
  const hint = h('div', { class: 'bs-hint' });
  const box = h(
    'div',
    { class: 'dialog bs-dlg', role: 'dialog', 'aria-modal': 'true', 'aria-label': `${name}’s screen` },
    h('div', { class: 'bs-head' }, h('div', { class: 'bs-title' }, h('h2', { class: 'dialog-title' }, `${name}’s screen`), status), h('div', { class: 'bs-actions' }, reBtn, ctlBtn, stopBtn, closeBtn)),
    cdpBar,
    stage,
    hint
  );
  const closeModal = openModal(box, { cls: 'bs-overlay', onClose: () => cleanup() });
  S.screenUI = {
    botId,
    close: () => close(),
    stopped: () => {
      if (closing) return;
      showMsg('The screen was turned off.', true);
    },
  };

  function close() {
    closeModal();
  }
  function disconnectView() {
    if (rfb) {
      rfb.disconnect();
      rfb = null;
    }
    if (cdp) {
      cdp.close();
      cdp = null;
    }
  }
  function cleanup() {
    closing = true;
    if (connectTask) {
      connectTask.cancel();
      connectTask = null;
    }
    disconnectView();
    if (S.screenUI && S.screenUI.botId === botId) S.screenUI = null;
  }
  function setStatus(text, kind = '') {
    status.textContent = text;
    status.dataset.kind = kind;
  }
  function showMsg(text, retry) {
    msg.textContent = '';
    msg.append(h('div', null, text));
    if (retry) msg.append(h('button', { class: 'btn', onclick: () => connect() }, icon('refresh', 15), 'Start it again'));
    msg.hidden = false;
    ctlBtn.disabled = true;
    hint.textContent = '';
    setStatus('Off', 'off');
  }
  function setControl(on) {
    ctl = on;
    ctlBtn.textContent = '';
    ctlBtn.append(icon(on ? 'check' : 'pointer', 15, '', 2.2), on ? 'Give back' : 'Use screen');
    ctlBtn.classList.toggle('primary', !on);
    stage.classList.toggle('controlling', on);
    syncCdpControls();
    if (rfb) {
      rfb.viewOnly = !on;
      if (on) rfb.focus();
    }
    if (cdp && on) cdp.focus();
    if ((!rfb && !cdp) || !msg.hidden) return;
    setStatus(on ? 'You’re using it' : 'Live', on ? 'ctl' : 'live');
    hint.textContent = on
      ? 'Your mouse and keyboard now go to the Bot’s screen. Choose Give back when you’re done.'
      : 'You’re watching. The Bot keeps working; choose Use screen to use it yourself.';
  }

  function connectCdp(u, width, height) {
    const w = width || 1280;
    const hgt = height || 800;
    const canvas = h('canvas', { class: 'bs-canvas', width: String(w), height: String(hgt), tabindex: '0' });
    const ctx = canvas.getContext('2d');
    stage.querySelectorAll('.bs-canvas').forEach((el) => el.remove());
    stage.append(canvas);
    cdpBar.hidden = false;
    syncCdpControls();
    const ws = new WebSocket(u.toString(), ['obot', 'obot.auth.' + (S.apiToken || '')]);
    const send = (obj) => ws.readyState === 1 && ws.send(JSON.stringify(obj));
    const mods = (e) => (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0);
    const pos = (e) => {
      const r = canvas.getBoundingClientRect();
      const scale = Math.min(r.width / w, r.height / hgt);
      if (!scale) return { x: 0, y: 0 };
      const left = r.left + (r.width - w * scale) / 2;
      const top = r.top + (r.height - hgt * scale) / 2;
      return {
        x: Math.max(0, Math.min(w - 1, Math.round((e.clientX - left) / scale))),
        y: Math.max(0, Math.min(hgt - 1, Math.round((e.clientY - top) / scale))),
      };
    };
    const btnName = (b) => (b === 2 ? 'right' : b === 1 ? 'middle' : 'left');
    let lastMove = 0;
    let clicks = { n: 0, t: 0, x: 0, y: 0, b: -1 };
    canvas.addEventListener('pointerdown', (e) => {
      if (!ctl) return;
      e.preventDefault();
      canvas.focus();
      const p = pos(e);
      const now = performance.now();
      const again = e.button === clicks.b && now - clicks.t < 500 && Math.abs(p.x - clicks.x) < 5 && Math.abs(p.y - clicks.y) < 5;
      clicks = { n: again ? Math.min(clicks.n + 1, 3) : 1, t: now, x: p.x, y: p.y, b: e.button };
      send({ type: 'mouse', kind: 'down', x: p.x, y: p.y, button: btnName(e.button), clickCount: clicks.n, modifiers: mods(e) });
    });
    canvas.addEventListener('pointerup', (e) => {
      if (!ctl) return;
      e.preventDefault();
      const p = pos(e);
      send({ type: 'mouse', kind: 'up', x: p.x, y: p.y, button: btnName(e.button), clickCount: clicks.n || 1, modifiers: mods(e) });
    });
    canvas.addEventListener('pointermove', (e) => {
      if (!ctl) return;
      const now = performance.now();
      if (now - lastMove < 25 && !e.buttons) return;
      lastMove = now;
      const p = pos(e);
      send({ type: 'mouse', kind: 'move', x: p.x, y: p.y, buttons: e.buttons, modifiers: mods(e) });
    });
    canvas.addEventListener('contextmenu', (e) => ctl && e.preventDefault());
    canvas.addEventListener(
      'wheel',
      (e) => {
        if (!ctl) return;
        e.preventDefault();
        const p = pos(e);
        send({ type: 'mouse', kind: 'wheel', x: p.x, y: p.y, deltaX: e.deltaX, deltaY: e.deltaY, modifiers: mods(e) });
      },
      { passive: false }
    );
    canvas.addEventListener('keydown', (e) => {
      if (!ctl) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'v') return;
      e.preventDefault();
      const m = mods(e);
      const cmds = [];
      if ((e.metaKey || e.ctrlKey) && !e.altKey) {
        const map = { a: 'selectAll', c: 'copy', x: 'cut', z: e.shiftKey ? 'redo' : 'undo', y: 'redo' };
        if (map[e.key.toLowerCase()]) cmds.push(map[e.key.toLowerCase()]);
      }
      const shortcut = e.metaKey || (e.ctrlKey && !e.altKey);
      const text = e.key.length === 1 && !shortcut ? e.key : e.key === 'Enter' ? '\r' : '';
      send({ type: 'key', kind: 'down', key: e.key, code: e.code, keyCode: e.keyCode || 0, text, modifiers: m, commands: cmds });
    });
    canvas.addEventListener('keyup', (e) => {
      if (!ctl) return;
      e.preventDefault();
      send({ type: 'key', kind: 'up', key: e.key, code: e.code, keyCode: e.keyCode || 0, modifiers: mods(e) });
    });
    canvas.addEventListener('paste', (e) => {
      if (!ctl) return;
      const t = e.clipboardData && e.clipboardData.getData('text/plain');
      if (t) {
        e.preventDefault();
        send({ type: 'text', text: t });
      }
    });
    const inst = {
      ws,
      canvas,
      send,
      focus: () => canvas.focus(),
      close: () => {
        try {
          ws.close();
        } catch {}
        canvas.remove();
      },
    };
    cdp = inst;
    let connected = false;
    ws.addEventListener('message', (ev) => {
      if (cdp !== inst) return;
      let m;
      try {
        m = JSON.parse(ev.data);
      } catch {
        return;
      }
      if (m.type === 'frame' && m.data) {
        const img = new Image();
        img.onload = () => {
          if (cdp !== inst) return;
          ctx.drawImage(img, 0, 0, w, hgt);
          if (!connected) {
            connected = true;
            msg.hidden = true;
            ctlBtn.disabled = false;
            setControl(ctl);
          }
        };
        img.src = 'data:image/jpeg;base64,' + m.data;
      } else if (m.type === 'meta') {
        if (document.activeElement !== cdpUrlIn) cdpUrlIn.value = m.url || '';
        renderCdpTabs(m.tabs || []);
      }
    });
    ws.addEventListener('close', () => {
      if (cdp !== inst || closing) return;
      cdp = null;
      if (status.dataset.kind === 'off') return;
      ctlBtn.disabled = true;
      msg.textContent = '';
      msg.append(h('div', null, 'The screen disconnected.'));
      msg.hidden = false;
      reBtn.hidden = false;
      hint.textContent = '';
      setStatus('Disconnected', 'off');
    });
  }

  async function connect() {
    const task = (connectTask = latestTask('screen:' + botId));
    reBtn.hidden = true;
    msg.textContent = '';
    msg.append(spinner('lg'));
    msg.hidden = false;
    setStatus('Starting the screen…');
    disconnectView();
    let info;
    let RFB;
    try {
      info = await api(`/api/bots/${encodeURIComponent(botId)}/screen/start`, { method: 'POST', signal: task.signal });
      if (!task.current() || closing) return;
      if (info.mode !== 'cdp') ({ default: RFB } = await import('/vendor/novnc/core/rfb.js'));
    } catch (e) {
      if (!task.current() || closing || isAbortError(e)) return;
      const text = (e && e.message) || 'The screen couldn’t start.';
      msg.textContent = '';
      msg.append(h('div', null, text));
      if ((e && e.code === 'setup_required') || /set up/i.test(text)) {
        msg.append(h('button', { class: 'btn primary', onclick: () => { close(); openSettings('computer'); } }, 'Open Settings'));
      } else {
        msg.append(h('button', { class: 'btn', onclick: () => connect() }, icon('refresh', 15), 'Try again'));
      }
      setStatus('Off', 'off');
      return;
    }
    if (!task.current() || closing) return;
    S.screensOn.add(botId);
    renderScreenBtn();
    const u = new URL(S.apiBase);
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
    u.pathname = `/api/bots/${encodeURIComponent(botId)}/screen/ws`;
    if (info.mode === 'cdp') {
      connectCdp(u, info.width, info.height);
      return;
    }
    cdpBar.hidden = true;
    const r = new RFB(stage, u.toString(), { credentials: { password: info.password }, wsProtocols: ['binary', 'obot.auth.' + (S.apiToken || '')] });
    rfb = r;
    r.scaleViewport = true;
    r.resizeSession = false;
    r.background = 'transparent';
    r.viewOnly = !ctl;
    r.addEventListener('connect', () => {
      if (rfb !== r) return;
      msg.hidden = true;
      ctlBtn.disabled = false;
      setControl(ctl);
    });
    r.addEventListener('disconnect', (ev) => {
      if (rfb !== r || closing) return;
      rfb = null;
      ctlBtn.disabled = true;
      msg.textContent = '';
      msg.append(h('div', null, ev.detail && ev.detail.clean ? 'The screen closed.' : 'Lost the connection to the screen.'));
      msg.hidden = false;
      reBtn.hidden = false;
      hint.textContent = '';
      setStatus('Disconnected', 'off');
    });
    r.addEventListener('credentialsrequired', () => r.sendCredentials({ password: info.password }));
    r.addEventListener('securityfailure', () => {
      if (rfb === r) setStatus('Couldn’t sign in to the screen', 'off');
    });
  }

  setControl(control);
  ctlBtn.disabled = true;
  setStatus('Starting the screen…');
  connect();
}
