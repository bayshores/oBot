// Onboarding tour, always-on computer setup wizard, Claude Code readiness checks, and sidebar connection banners.

import { $, CLAUDE_INSTALL, GITHUB_URL, HOST_CMD, PLATFORM, S, TAILSCALE_URL, ThisDevice, appendKids, botComputerIsWindows, cap, clamp, claudeReady, computerName, h, icon, isGroup, osLabel, prettyHost, realBots, shellName, spinner, thisDevice } from './state.js';
import { lookOf, openModal, paintAvatar, pokeAvatar, setAvatarState, toast } from './ui.js';
import { api, closeWS, connectWS, copyText, fail, home, openExternal, savePrefs, savePrefsNow } from './net.js';
import { orderedBots, renderMe } from './sidebar.js';
import { selectBot } from './messages.js';
import { updateComposer } from './composer.js';
import { openSettings, updateSettings } from './settings.js';
import { boot, resync } from './main.js';

const SUGGESTIONS = ['What can you do for me?', 'Every weekday at 8am, send me a short news summary', 'Help me plan my week'];

export function cmdBlock(cmd) {
  return h(
    'div',
    { class: 'ob-cmd' },
    h('code', null, cmd),
    h('button', { class: 'ghost-btn sm', 'aria-label': 'Copy command', 'data-tip': 'Copy', onclick: () => copyText(cmd, 'Copied') }, icon('copy', 14))
  );
}

export function statusLine(kind, ...text) {
  return h('div', { class: 'ob-status ' + kind }, kind === 'wait' ? spinner('xs') : icon(kind === 'ok' ? 'check' : 'alert', 15, '', 2.2), h('span', null, ...text));
}

const extLink = (label, url) => h('button', { class: 'link-btn ob-link', onclick: () => openExternal(url) }, label, icon('external', 12));

export async function recheckClaude() {
  try {
    S.computer = await api('/api/computer?refresh=1');
  } catch (e) {
    if (e && e.network) noteNetworkTrouble();
  }
  renderSysBanner();
  updateSettings();
}

function claudeCheckView(onChange) {
  const box = h('div', { class: 'ob-check' });
  let busy = false;
  const paint = () => {
    box.textContent = '';
    const c = S.computer && S.computer.claude;
    const where = computerName();
    const again = h('button', { class: 'btn', disabled: busy, onclick: check }, busy ? 'Checking…' : 'Check again');
    if (!c) {
      box.append(statusLine('wait', 'Checking Claude Code…'));
      return;
    }
    if (!c.installed) {
      box.append(
        statusLine('bad', `Claude Code isn’t installed on ${where}`),
        h('p', { class: 'ob-p' }, `oBot uses Claude Code to do the work. Open ${shellName()} on ${where}, paste this, and press Enter:`),
        cmdBlock(botComputerIsWindows() ? CLAUDE_INSTALL.win : CLAUDE_INSTALL.unix),
        h('p', { class: 'ob-p' }, 'When it finishes, type ', h('code', null, 'claude'), ' and sign in with your Claude account.'),
        h('div', { class: 'ob-row' }, again)
      );
    } else if (!c.logged_in) {
      box.append(
        statusLine('bad', `Claude isn’t signed in on ${where}`),
        h(
          'ol',
          { class: 'ob-steps' },
          h('li', null, `Open ${shellName()} on ${where}.`),
          h('li', null, 'Type ', h('code', null, 'claude'), ' and press Enter.'),
          h('li', null, 'Sign in with your Claude account, then come back here.')
        ),
        h('div', { class: 'ob-row' }, again, h('button', { class: 'link-btn', onclick: () => openSettings('usage') }, 'Or use an API key instead'))
      );
    } else {
      box.append(statusLine('ok', `Connected as ${c.email || 'your Claude account'}${c.subscription ? ` (${cap(c.subscription)})` : ''}`));
    }
  };
  async function check() {
    busy = true;
    paint();
    await recheckClaude();
    busy = false;
    paint();
    if (onChange) onChange();
  }
  paint();
  return { el: box, paint, check };
}

export function openClaudeHelp() {
  const view = claudeCheckView(() => claudeReady() && setTimeout(() => close(), 900));
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Set up Claude Code' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'Set up Claude Code'),
    h('p', { class: 'dialog-body' }, `Bots use Claude Code on ${computerName()} with your Claude subscription. It takes about a minute.`),
    view.el,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn primary', onclick: () => close() }, 'Done'))
  );
  const close = openModal(box);
}

function setupWizard(opts = {}) {
  const st = { step: opts.step || 0, ts: null, tsErr: false, tsBusy: false, disc: null, discBusy: false, sel: null, manual: !!opts.url, url: opts.url || 'https://', code: '', busy: false, err: '' };
  const root = h('div', { class: 'wz' });
  const STEP_NAMES = [`Tailscale on ${thisDevice()}`, 'The other computer', 'Connect'];

  async function loadTs() {
    st.tsBusy = true;
    paint();
    try {
      st.ts = await home('/api/tailscale');
      st.tsErr = false;
    } catch {
      st.tsErr = true;
    }
    st.tsBusy = false;
    paint();
  }

  async function discover() {
    st.discBusy = true;
    st.err = '';
    paint();
    try {
      const r = await home('/api/discover', { method: 'POST' });
      st.disc = (r && r.found) || [];
      if (r && r.tailscale) st.ts = r.tailscale;
    } catch {
      st.disc = [];
    }
    if (st.disc.length && !st.manual) st.sel = st.sel && st.disc.some((f) => f.url === st.sel) ? st.sel : st.disc[0].url;
    if (!st.disc.length) st.manual = true;
    st.discBusy = false;
    paint();
  }

  async function connect() {
    const code = st.code.replace(/\D/g, '');
    let url = st.manual || !st.sel ? st.url.trim() : st.sel;
    if (url && !/^https?:\/\//i.test(url)) url = 'https://' + url;
    url = url.replace(/\/+$/, '');
    st.err = '';
    if (!/^https?:\/\/[^/]+/.test(url) || /^https?:\/\/$/.test(url)) {
      st.err = 'Enter the address the other computer showed, like https://my-pc.tailnet.ts.net';
      return paint();
    }
    if (code.length !== 6) {
      st.err = 'Enter the 6-digit code the other computer showed.';
      return paint();
    }
    st.busy = true;
    paint();
    try {
      const r = await home('/api/connection/pair', { method: 'POST', body: { url, code } });
      if (!r || !r.ok || !r.token) throw new Error((r && r.error) || 'That code didn’t work. Check it and try again.');
      const found = (st.disc || []).find((f) => f.url === url);
      const name = (r.computer && r.computer.hostname) || (found && (found.computer_name || found.name)) || prettyHost(url);
      S.conn = await home('/api/connection', { method: 'PUT', body: { mode: 'remote', url, token: r.token } });
      S.prefs.remoteNames = Object.assign({}, S.prefs.remoteNames, { [S.conn.url || url]: name });
      await savePrefsNow();
      S.connDraft = null;
      S.current = null;
      await boot();
      toast(`Connected to ${name}`);
      st.busy = false;
      if (opts.onDone) opts.onDone(name);
    } catch (e) {
      st.busy = false;
      st.err = e && e.network ? 'Couldn’t reach oBot on this computer. Is the oBot app still running?' : e.status === 404 ? 'Couldn’t find oBot at that address. Check it and try again.' : String(e.message || '').replace(/`/g, '');
      paint();
    }
  }

  function header() {
    return h(
      'ol',
      { class: 'wz-steps', 'aria-label': 'Steps' },
      STEP_NAMES.map((n, i) =>
        h(
          'li',
          { class: 'wz-step' + (i === st.step ? ' on' : i < st.step ? ' done' : ''), 'aria-current': i === st.step ? 'step' : null },
          h('span', { class: 'wz-num' }, i < st.step ? icon('check', 12, '', 2.6) : String(i + 1)),
          h('span', { class: 'wz-name' }, n)
        )
      )
    );
  }

  function stepTailscale() {
    const t = st.ts;
    const again = h('button', { class: 'btn', disabled: st.tsBusy, onclick: loadTs }, st.tsBusy ? 'Checking…' : 'Check again');
    let status;
    if (!t && (st.tsBusy || !st.tsErr)) status = [statusLine('wait', 'Checking Tailscale…')];
    else if (st.tsErr) status = [statusLine('bad', 'Couldn’t check Tailscale on ', thisDevice(), '.'), h('div', { class: 'ob-row' }, again)];
    else if (!t.installed) status = [statusLine('bad', `Tailscale isn’t installed on ${thisDevice()}`), h('div', { class: 'ob-row' }, h('button', { class: 'btn primary', onclick: () => openExternal(TAILSCALE_URL) }, 'Download Tailscale', icon('external', 13)), again)];
    else if (t.needs_login || !t.running) status = [statusLine('bad', 'Tailscale is installed but not signed in'), h('p', { class: 'ob-p' }, 'Open Tailscale (in the menu bar on a Mac) and sign in. Use the same account you’ll use on the other computer.'), h('div', { class: 'ob-row' }, again)];
    else status = [statusLine('ok', `Tailscale is on (this device: ${(t.self && t.self.name) || thisDevice()})`)];
    return [
      h('h3', { class: 'wz-title' }, `Turn on Tailscale on ${thisDevice()}`),
      h('p', { class: 'ob-p' }, `Tailscale makes a private, encrypted link between your own devices, so ${thisDevice()} can reach your always-on computer from anywhere. It’s free for personal use.`),
      ...status,
    ];
  }

  function stepOther() {
    const t = st.ts;
    if (!st.otherOs) st.otherOs = 'mac';
    const peers = ((t && t.peers) || []).slice().sort((a, b) => (b.online ? 1 : 0) - (a.online ? 1 : 0));
    const list = peers.length
      ? h(
          'div',
          { class: 'wz-card' },
          peers.map((p) =>
            h(
              'div',
              { class: 'wz-dev' },
              h('span', { class: 'wz-os' }, icon(/ios|android/i.test(p.os || '') ? 'phone' : 'monitor', 16)),
              h('span', { class: 'wz-dev-text' }, h('span', { class: 'wz-dev-name' }, p.name || p.dns), h('span', { class: 'wz-dev-sub' }, osLabel(p.os))),
              h('span', { class: 'status-pill small ' + (p.online ? 'on' : 'off') }, h('i'), p.online ? 'Online' : 'Offline')
            )
          )
        )
      : h('div', { class: 'wz-card' }, h('div', { class: 'p-empty' }, t ? 'No other devices yet. They show up here once Tailscale is signed in on them.' : 'Checking your devices…'));
    const osSeg = h(
      'div',
      { class: 'segmented', role: 'radiogroup', 'aria-label': 'Other computer system', style: { marginBottom: '12px' } },
      [
        ['mac', 'Mac'],
        ['win', 'Windows PC'],
      ].map(([v, l]) =>
        h(
          'button',
          {
            class: st.otherOs === v ? 'on' : '',
            role: 'radio',
            'aria-checked': st.otherOs === v ? 'true' : 'false',
            onclick: () => {
              st.otherOs = v;
              paint();
            },
          },
          l
        )
      )
    );
    const stepsEl =
      st.otherOs === 'mac'
        ? h(
            'ol',
            { class: 'ob-steps big' },
            h('li', null, 'Install Tailscale on that Mac and sign in with the same account. ', extLink('Get Tailscale', TAILSCALE_URL)),
            h('li', null, 'Install Claude Code in Terminal, then run ', h('code', null, 'claude'), ' and sign in.', cmdBlock(CLAUDE_INSTALL.unix)),
            h('li', null, 'Install and open oBot on that Mac. ', extLink('Open GitHub', GITHUB_URL)),
            h('li', null, 'In that Mac’s oBot: open Settings › Computer, turn on ', h('strong', null, 'Reach from your phone (Tailscale)'), ' (plus Start at login / Keep awake if you like), then click ', h('strong', null, 'Pair a new device'), '.')
          )
        : h(
            'ol',
            { class: 'ob-steps big' },
            h('li', null, 'Install Tailscale and sign in with the same account. ', extLink('Get Tailscale', TAILSCALE_URL)),
            h('li', null, 'Install Claude Code: open PowerShell, paste this, press Enter, then type ', h('code', null, 'claude'), ' and sign in.', cmdBlock(CLAUDE_INSTALL.win)),
            h('li', null, 'Download ', h('code', null, 'obot-server.exe'), ' and ', h('code', null, 'install-host.ps1'), ' from the oBot GitHub page into one folder. ', extLink('Open GitHub', GITHUB_URL)),
            h('li', null, 'Open PowerShell as Administrator in that folder and run:', cmdBlock(HOST_CMD)),
            h('li', null, 'It shows an address and a 6-digit code. Keep them for the next step.')
          );
    return [
      h('h3', { class: 'wz-title' }, 'Set up the other computer'),
      h('p', { class: 'ob-p' }, 'Use a separate Mac or Windows PC that stays on. Do these steps on that computer:'),
      osSeg,
      stepsEl,
      h('div', { class: 'wz-sub' }, h('span', null, 'Your devices on Tailscale'), h('button', { class: 'link-btn', onclick: loadTs }, st.tsBusy ? 'Checking…' : 'Refresh')),
      list,
    ];
  }

  function stepConnect() {
    const out = [h('h3', { class: 'wz-title' }, 'Connect to it'), h('p', { class: 'ob-p' }, 'Pick your always-on computer and enter the 6-digit code it showed.')];
    if (st.discBusy) out.push(statusLine('wait', 'Looking for your computers…'));
    else if (st.disc && st.disc.length && !st.manual) {
      out.push(
        h(
          'div',
          { class: 'radio-list wz-found', role: 'radiogroup', 'aria-label': 'Computers running oBot' },
          st.disc.map((f) =>
            h(
              'button',
              {
                class: 'radio-item' + (st.sel === f.url ? ' on' : ''),
                role: 'radio',
                'aria-checked': st.sel === f.url ? 'true' : 'false',
                onclick: () => {
                  st.sel = f.url;
                  paint();
                },
              },
              h('span', { class: 'wz-os' }, icon('monitor', 16)),
              h('span', { class: 'radio-item-name' }, [f.computer_name || f.name, osLabel(f.os), f.version ? `oBot ${f.version}` : ''].filter(Boolean).join(' · ')),
              h('span', { class: 'radio-dot' })
            )
          )
        ),
        h('div', { class: 'ob-row' }, h('button', { class: 'link-btn', onclick: () => ((st.manual = true), paint()) }, 'Enter the address yourself'))
      );
    } else {
      if (st.disc && !st.disc.length) out.push(statusLine('bad', 'Didn’t find oBot on your devices yet'), h('div', { class: 'ob-row' }, h('button', { class: 'btn', onclick: discover }, 'Search again')));
      const urlIn = h('input', { class: 'field mono', value: st.url, placeholder: 'https://my-pc.tailnet.ts.net', spellcheck: 'false', autocomplete: 'off', 'aria-label': 'Computer address' });
      urlIn.addEventListener('input', () => (st.url = urlIn.value));
      out.push(h('label', { class: 'f-label' }, 'Address'), urlIn);
      if (st.disc && st.disc.length) out.push(h('div', { class: 'ob-row' }, h('button', { class: 'link-btn', onclick: () => ((st.manual = false), paint()) }, `Pick from the ${st.disc.length} found`)));
    }
    const codeIn = h('input', { class: 'field wz-code', value: st.code, placeholder: '123 456', inputmode: 'numeric', autocomplete: 'one-time-code', maxlength: '7', spellcheck: 'false', 'aria-label': '6-digit code' });
    codeIn.addEventListener('input', () => {
      const d = codeIn.value.replace(/\D/g, '').slice(0, 6);
      codeIn.value = d.length > 3 ? d.slice(0, 3) + ' ' + d.slice(3) : d;
      st.code = codeIn.value;
      if (st.err) {
        st.err = '';
        errEl.hidden = true;
      }
    });
    codeIn.addEventListener('keydown', (e) => e.key === 'Enter' && connect());
    const errEl = h('div', { class: 'dialog-error', role: 'alert', hidden: !st.err }, st.err);
    out.push(h('label', { class: 'f-label' }, '6-digit code'), codeIn, errEl);
    st.codeIn = codeIn;
    return out;
  }

  function paint() {
    const ae = document.activeElement;
    const refocus = ae && root.contains(ae) && ae.getAttribute('aria-label');
    root.textContent = '';
    const body = h('div', { class: 'wz-body' }, ...[stepTailscale, stepOther, stepConnect][st.step]());
    const back = st.step > 0 || opts.onBack ? h('button', { class: 'btn', onclick: () => (st.step > 0 ? goStep(st.step - 1) : opts.onBack()) }, 'Back') : null;
    const tsOk = st.ts && st.ts.installed && st.ts.running && !st.ts.needs_login;
    const next =
      st.step < 2
        ? h('button', { class: 'btn primary', onclick: () => goStep(st.step + 1) }, st.step === 0 && !tsOk ? 'Continue anyway' : 'Next')
        : h('button', { class: 'btn primary', disabled: st.busy || st.discBusy, onclick: connect }, st.busy ? 'Connecting…' : 'Connect');
    root.append(header(), body, h('div', { class: 'dialog-actions wz-foot' }, opts.onLater && h('button', { class: 'link-btn', onclick: opts.onLater }, 'Set up later'), h('span', { style: 'flex:1' }), back, next));
    if (refocus) {
      const el = root.querySelector(`[aria-label="${refocus}"]`);
      if (el) el.focus();
    }
  }

  function goStep(n) {
    st.step = n;
    st.err = '';
    paint();
    if (n === 2) {
      if (!st.disc && !st.discBusy && !opts.url) discover();
      setTimeout(() => st.codeIn && !st.discBusy && (st.manual ? root.querySelector('[aria-label="Computer address"]') || st.codeIn : st.codeIn).focus(), 30);
    }
    if (opts.onStep) opts.onStep(n);
  }

  paint();
  loadTs();
  if (st.step === 2) goStep(2);
  return { el: root, goStep };
}

export function openSetupWizard(opts = {}) {
  const box = h('div', { class: 'dialog wide wz-dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Set up an always-on computer' });
  const close = openModal(box);
  const wz = setupWizard(Object.assign({}, opts, { onDone: () => close() }));
  box.append(
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, opts.url ? `Pair ${thisDevice()} again` : 'Set up an always-on computer'),
    h('p', { class: 'dialog-body' }, opts.url ? 'Get a new 6-digit code on that computer: open oBot there and choose Settings › Computer › Pair a new device, or run obot-server pair.' : 'Your Bots keep working 24/7 on a computer that stays on, and you use them from here.'),
    wz.el
  );
  return close;
}

export function maybeOnboard() {
  if (S.prefs.onboarded || S.onboardingOpen) return;
  const used = !S.freshPrefs || S.bots.size > 1 || S.conn.mode === 'remote';
  if (used) {
    S.prefs.onboarded = true;
    savePrefs();
    return;
  }
  openOnboarding();
}

export function openOnboarding() {
  if (S.onboardingOpen) return;
  const mainBot = () => realBots().find((b) => b.main) || orderedBots().find((b) => !isGroup(b)) || null;
  const mb = mainBot();
  const look = mb ? lookOf(mb) : { shape: 'ball', color: 'violet' };
  const st = { i: 0, where: S.conn.mode === 'remote' ? 'remote' : 'local', name: S.prefs.userName || '', wz: null };
  const av = h('span', { class: 'av', style: { width: '96px', height: '96px' } });
  av._size = 96;
  paintAvatar(av, look, 96, { live: true, interactive: true });
  av.addEventListener('click', () => pokeAvatar(av));
  const art = h('div', { class: 'ob-art' }, av);
  const body = h('div', { class: 'ob-body' });
  const foot = h('div', { class: 'ob-foot' });
  const dots = h('div', { class: 'ob-dots', 'aria-hidden': 'true' });
  const skip = h('button', { class: 'link-btn ob-skip', onclick: () => finish() }, 'Skip');
  const box = h('div', { class: 'dialog onboard', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Welcome to oBot' }, skip, art, body, foot, dots);
  const onMove = (e) => {
    if (!av._av || !av._av.lookAt) return;
    const r = av.getBoundingClientRect();
    const nx = clamp((e.clientX - (r.left + r.width / 2)) / (innerWidth / 2), -1, 1);
    const ny = clamp((e.clientY - (r.top + r.height / 2)) / (innerHeight / 2), -1, 1);
    try {
      av._av.lookAt(nx, ny);
    } catch {}
  };
  window.addEventListener('pointermove', onMove);
  S.onboardingOpen = true;
  const close = openModal(box, {
    cls: 'onboard-overlay',
    dismissable: false,
    onClose: () => {
      window.removeEventListener('pointermove', onMove);
      S.onboardingOpen = false;
    },
  });
  const steps = () => ['welcome', 'name', 'where', ...(st.where === 'remote' && S.conn.mode !== 'remote' ? ['setup'] : []), 'claude', 'done'];
  const mood = (s) => setAvatarState(av, s, true);
  function go(i) {
    st.i = clamp(i, 0, steps().length - 1);
    paint();
  }
  function finish(suggestion) {
    if (st.name.trim() !== (S.prefs.userName || '')) S.prefs.userName = st.name.trim();
    S.prefs.onboarded = true;
    savePrefs();
    renderMe();
    close();
    const b = mainBot();
    if (b) {
      selectBot(b.id, { focus: true });
      if (suggestion) {
        const input = $('#input');
        input.value = suggestion;
        updateComposer();
        input.focus();
      }
    }
  }
  const nav = (nextLabel = 'Next', nextFn = () => go(st.i + 1), extra = null) =>
    h('div', { class: 'ob-nav' }, st.i > 0 ? h('button', { class: 'btn', onclick: () => go(st.i - 1) }, 'Back') : h('span'), extra, h('button', { class: 'btn primary', onclick: nextFn }, nextLabel));

  function paint() {
    const id = steps()[st.i];
    body.textContent = '';
    foot.textContent = '';
    box.classList.toggle('wide', id === 'setup');
    art.hidden = id === 'setup';
    skip.hidden = id === 'done';
    dots.textContent = '';
    steps().forEach((_, j) => dots.append(h('span', { class: j === st.i ? 'on' : '' })));
    if (id === 'welcome') {
      mood('idle');
      body.append(h('h1', { class: 'ob-title' }, 'oBot'), h('p', { class: 'ob-lead' }, 'Your always-on Bots that do real work on a computer, powered by your Claude subscription.'));
      foot.append(h('button', { class: 'btn primary ob-wide', onclick: () => go(1) }, 'Get started'));
    } else if (id === 'name') {
      mood('waking');
      const nameIn = h('input', { class: 'field ob-name', value: st.name, placeholder: 'Your name', maxlength: '40', 'aria-label': 'Your name', autocomplete: 'given-name' });
      nameIn.addEventListener('input', () => (st.name = nameIn.value));
      nameIn.addEventListener('keydown', (e) => e.key === 'Enter' && go(st.i + 1));
      body.append(h('h1', { class: 'ob-title' }, mb ? `Hi, I’m ${mb.name}` : 'Hi there'), h('p', { class: 'ob-lead' }, 'What should your Bots call you?'), nameIn, h('div', { class: 'f-hint center' }, 'Optional. You can change it later in Settings.'));
      foot.append(nav());
      setTimeout(() => nameIn.focus(), 60);
    } else if (id === 'where') {
      mood('thinking');
      setTimeout(() => steps()[st.i] === 'where' && mood('idle'), 1400);
      const choice = (key, title, sub, ic) =>
        h(
          'button',
          {
            class: 'ob-choice' + (st.where === key ? ' on' : ''),
            role: 'radio',
            'aria-checked': st.where === key ? 'true' : 'false',
            onclick: () => {
              st.where = key;
              paint();
            },
          },
          h('span', { class: 'ob-choice-ic' }, icon(ic, 20)),
          h('span', { class: 'ob-choice-text' }, h('span', { class: 'ob-choice-title' }, title), h('span', { class: 'ob-choice-sub' }, sub)),
          h('span', { class: 'radio-dot' })
        );
      const remoteNow = S.conn.mode === 'remote';
      body.append(
        h('h1', { class: 'ob-title' }, 'Where should your Bots work?'),
        h('p', { class: 'ob-lead' }, 'Bots use a real computer to open files, browse, and run tasks.'),
        h(
          'div',
          { class: 'ob-choices', role: 'radiogroup', 'aria-label': 'Where should your Bots work?' },
          choice('local', ThisDevice(), PLATFORM === 'mac' ? 'Everything runs right here on your Mac — Bot screens, Vault logins, sandboxed commands and phone access included.' : `Works right now right here on ${thisDevice()}.`, 'monitor'),
          choice('remote', 'Another computer', remoteNow ? `Connected to ${computerName()}. Bots keep working 24/7.` : 'A separate Mac or Windows PC that stays on 24/7, even when this one is off.', 'bolt')
        )
      );
      const toLocal = async () => {
        if (st.where === 'local' && S.conn.mode === 'remote') await useThisDevice(true);
        go(st.i + 1);
      };
      foot.append(nav(st.where === 'remote' && !remoteNow ? 'Set it up' : 'Next', toLocal));
    } else if (id === 'setup') {
      mood('working');
      if (!st.wz)
        st.wz = setupWizard({
          onBack: () => go(st.i - 1),
          onLater: () => {
            st.where = 'local';
            st.wz = null;
            go(steps().indexOf('claude'));
          },
          onDone: () => {
            st.wz = null;
            go(steps().indexOf('claude'));
          },
        });
      body.append(h('h1', { class: 'ob-title small' }, 'Set up an always-on computer'), st.wz.el);
    } else if (id === 'claude') {
      mood('working');
      const view = claudeCheckView(() => {
        mood(claudeReady() ? 'happy' : 'working');
        paintFoot();
      });
      body.append(h('h1', { class: 'ob-title' }, 'Connect your Claude account'), h('p', { class: 'ob-lead' }, `Bots do their work with Claude Code on ${computerName()}, using your Claude subscription.`), view.el);
      const paintFoot = () => {
        foot.textContent = '';
        foot.append(nav(claudeReady() ? 'Next' : 'Continue anyway'));
      };
      paintFoot();
      view.check();
    } else if (id === 'done') {
      mood('excited');
      setTimeout(() => S.onboardingOpen && mood('celebrate'), 1800);
      const b = mainBot();
      appendKids(body, [
        h('h1', { class: 'ob-title' }, 'You’re all set'),
        h('p', { class: 'ob-lead' }, b ? `${b.name} is your main Bot. Say hi, or try one of these:` : 'Create your first Bot with the + button.'),
        b && h('div', { class: 'ob-suggest' }, SUGGESTIONS.map((t) => h('button', { class: 'ob-chip', onclick: () => finish(t) }, t))),
      ]);
      foot.append(h('button', { class: 'btn primary ob-wide', onclick: () => finish() }, 'Start chatting'));
    }
  }
  paint();
}

export async function useThisDevice(quiet) {
  try {
    S.conn = await home('/api/connection', { method: 'PUT', body: { mode: 'local', url: '', token: '' } });
    S.connDraft = null;
    S.current = null;
    S.link = 'ok';
    await boot();
    if (!quiet) toast(`Bots now run on ${thisDevice()}`);
  } catch (e) {
    fail(e);
  }
}

export function savedComputer() {
  if (S.conn.mode === 'remote' || !S.conn.url || !S.conn.token) return '';
  return (S.prefs.remoteNames || {})[S.conn.url] || prettyHost(S.conn.url);
}

export async function useSavedComputer() {
  const { url, token } = S.conn;
  try {
    const r = await home('/api/connection/test', { method: 'POST', body: { url, token } });
    if (!r || !r.ok) {
      const rejected = (r && r.code === 'unpaired') || /rejected/.test((r && r.error) || '');
      toast(rejected ? `${savedComputer()} doesn’t know ${thisDevice()} anymore. Pair again with a new code.` : (r && r.error) || 'Couldn’t connect', 'error');
      if (rejected) openSetupWizard({ step: 2, url });
      return;
    }
    S.conn = await home('/api/connection', { method: 'PUT', body: { mode: 'remote', url, token } });
    S.connDraft = null;
    S.current = null;
    S.link = 'ok';
    await boot();
    toast(`Bots now run on ${computerName()}`);
  } catch (e) {
    fail(e);
  }
}

async function probeLink() {
  const ctl = new AbortController();
  const t = setTimeout(() => ctl.abort(), 6000);
  try {
    const r = await fetch(S.apiBase + '/api/computer', { headers: S.apiToken ? { Authorization: 'Bearer ' + S.apiToken } : {}, signal: ctl.signal });
    if (r.status === 401) return 'unpaired';
    if (!r.ok) return 'unreachable';
    try {
      S.computer = await r.json();
    } catch {}
    return 'ok';
  } catch {
    return 'unreachable';
  } finally {
    clearTimeout(t);
  }
}

export function setLink(v) {
  if (S.link === v) return;
  S.link = v;
  renderSysBanner();
  updateSettings();
}

let probing = false;
export async function noteNetworkTrouble(status) {
  if (status === 401) return setLink('unpaired');
  if (probing || !S.booted) return;
  probing = true;
  const v = await probeLink();
  probing = false;
  if (v !== 'ok') setLink(v);
}

function retryNow() {
  S.link = 'retrying';
  renderSysBanner();
  S.wsRetry = 1000;
  probeLink().then((v) => {
    if (v === 'ok') {
      if (!S.wsOk) {
        closeWS();
        connectWS();
      }
      setLink('ok');
      resync();
    } else setLink(v);
  });
}

function bannerModel() {
  if (!S.booted) return null;
  const remote = S.conn.mode === 'remote';
  const name = computerName();
  if (S.link === 'unpaired')
    return {
      kind: 'bad',
      title: `${ThisDevice()} isn’t paired with ${name} anymore`,
      body: 'It may have been removed from that computer’s paired devices. Pair again with a new 6-digit code.',
      actions: [
        ['Pair again', () => openSetupWizard({ step: 2, url: S.conn.url }), 'primary'],
        [`Use ${thisDevice()} instead`, () => useThisDevice()],
      ],
    };
  if (S.link === 'unreachable' || S.link === 'retrying')
    return {
      kind: 'bad',
      title: remote ? `Can’t reach ${name}` : 'Can’t reach oBot',
      list: remote ? [`Is ${name} turned on and awake?`, `Is Tailscale on, on ${thisDevice()} and on ${name}?`] : ['Is the oBot app still running?'],
      note: 'Trying again automatically…',
      actions: [
        [S.link === 'retrying' ? 'Retrying…' : 'Retry', retryNow, 'primary', S.link === 'retrying'],
        remote && [`Use ${thisDevice()} instead`, () => useThisDevice()],
        remote && ['Help', () => openSetupWizard({ step: 1 })],
      ],
    };
  if (S.link === 'connecting') return { kind: 'wait', title: 'Reaching your computer…' };
  const c = S.computer && S.computer.claude;
  if (c && !c.installed)
    return { kind: 'warn', title: `Claude Code isn’t installed on ${name}`, body: 'Your Bots need it to work.', actions: [['How to fix', openClaudeHelp, 'primary'], ['Check again', recheckClaude]] };
  if (c && !c.logged_in)
    return { kind: 'warn', title: `Claude isn’t signed in on ${name}`, body: `Open ${shellName()} there, type claude, and sign in.`, actions: [['How to fix', openClaudeHelp, 'primary'], ['Check again', recheckClaude]] };
  return null;
}

export function renderSysBanner() {
  const el = $('#sbBanner');
  const pill = $('#connBanner');
  const app = $('#app');
  if (!el) return;
  const m = bannerModel();
  el.textContent = '';
  el.hidden = !m;
  el.className = 'sb-banner' + (m ? ' ' + m.kind : '');
  if (m) {
    appendKids(el, [
      h('div', { class: 'sbb-head' }, m.kind === 'wait' ? spinner('xs') : icon('alert', 15, '', 2), h('span', { class: 'sbb-title' }, m.title)),
      m.body && h('div', { class: 'sbb-body' }, m.body),
      m.list && h('ul', { class: 'sbb-list' }, m.list.map((t) => h('li', null, t))),
      m.actions && h('div', { class: 'sbb-actions' }, m.actions.filter(Boolean).map(([l, fn, cls, dis]) => h('button', { class: 'btn small ' + (cls || ''), disabled: !!dis, onclick: fn }, l))),
      m.note && h('div', { class: 'sbb-note' }, m.note),
    ]);
  }
  const narrow = app.classList.contains('rail') || innerWidth <= 520;
  if (m && m.kind === 'bad') {
    clearTimeout(S.bannerTimer);
    pill.textContent = '';
    pill.append(icon('alert', 13, '', 2), h('span', null, m.title));
    if (narrow) pill.append(h('button', { class: 'pill-retry', onclick: retryNow }, 'Retry'));
    pill.classList.add('bad');
    pill.hidden = !narrow;
  } else if (pill.classList.contains('bad')) {
    pill.classList.remove('bad');
    pill.hidden = true;
  }
}
