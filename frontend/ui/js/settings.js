// Settings modal shell (non-destructive { mount, update, onEnter } tabs), General tab, and Web Push.

import { EFFORTS, PLATFORM, S, SAVE_ERR, TABS, TAB_ALIAS, TAURI, h, icon, modelName, modelOptions, onThisComputer } from './state.js';
import { applyTint, card, confirmDialog, openModal, pillBtn, row, searchSelect, section, selectEl, timezoneOptions, toast, toggleEl } from './ui.js';
import { api, copyText, home, savePrefs } from './net.js';
import { renderMe } from './sidebar.js';
import { renderMessages, selectBot } from './messages.js';
import { updateComposer } from './composer.js';
import { computerTab } from './settings-computer.js';
import { permissionsTab, renderUsageBanner, updatesTab, usageTab } from './settings-tabs.js';
import { vaultTab } from './settings-vault.js';
import { connectionsTab } from './settings-connections.js';
import { openOnboarding } from './onboarding.js';

export { TABS };

const TAB_IMPLS = {
  general: null, // assigned below
  computer: computerTab,
  permissions: permissionsTab,
  vault: vaultTab,
  connections: connectionsTab,
  usage: usageTab,
  updates: updatesTab,
};

export function openSettings(tab) {
  tab = TAB_ALIAS[tab] || tab;
  if (S.settingsUI) {
    if (tab && tab !== S.settingsUI.tab) switchSettingsTab(S.settingsUI, tab);
    else updateSettings();
    return;
  }
  const nav = h('nav', { class: 'set-nav', 'aria-label': 'Settings sections' });
  const titleEl = h('h1', { class: 'set-title' });
  const content = h('div');
  const body = h('div', { class: 'set-body' }, titleEl, content);
  const main = h('div', { class: 'set-main' }, body);
  const box = h(
    'div',
    { class: 'settings', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'oBot settings' },
    nav,
    main,
    h('button', { class: 'icon-btn set-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 20))
  );
  const close = openModal(box, {
    cls: 'settings-overlay',
    onClose: () => {
      S.settingsUI = null;
      S.connDraft = null;
    },
  });
  const navBtns = new Map();
  const ui = {
    tab: tab || 'general',
    nav,
    navBtns,
    titleEl,
    content,
    body,
    main,
    close,
    errs: new Set(),
    ruleEdit: null,
    vaultForm: null,
    upd: {},
    activeTab: null,
    tabState: null,
  };
  for (const [key, label, ic] of TABS) {
    const b = h(
      'button',
      {
        class: 'set-nav-item',
        onclick: () => {
          if (ui.tab === key) return;
          switchSettingsTab(ui, key);
        },
      },
      icon(ic, 20),
      h('span', null, label)
    );
    navBtns.set(key, b);
    nav.append(b);
  }
  S.settingsUI = ui;
  S.connDraft = null;
  mountSettingsTab(ui, ui.tab);
  refreshSettingsData();
}

function mountSettingsTab(ui, key) {
  const tabDef = TABS.find((t) => t[0] === key) || TABS[0];
  ui.tab = tabDef[0];
  for (const [k, b] of ui.navBtns) {
    const on = k === ui.tab;
    b.classList.toggle('active', on);
    if (on) b.setAttribute('aria-current', 'page');
    else b.removeAttribute('aria-current');
  }
  ui.titleEl.textContent = tabDef[1];
  ui.content.textContent = '';
  const impl = TAB_IMPLS[ui.tab];
  ui.activeTab = impl;
  ui.tabState = null;
  try {
    const root = impl.mount(ui);
    if (root) ui.content.append(root);
    impl.update(ui);
    if (impl.onEnter) impl.onEnter(ui);
  } catch (e) {
    console.error(e);
    ui.content.replaceChildren(h('div', { class: 'set-note' }, 'Couldn’t show this page: ' + e.message));
  }
}

export function switchSettingsTab(ui, key) {
  ui.ruleEdit = null;
  ui.vaultForm = null;
  ui.main.scrollTop = 0;
  mountSettingsTab(ui, key);
}

/** Update the currently mounted Settings tab in place without destroying inputs or layout. */
export function updateSettings() {
  const ui = S.settingsUI;
  if (!ui || !ui.activeTab) return;
  try {
    ui.activeTab.update(ui);
  } catch (e) {
    console.error(e);
  }
}

export async function refreshSettingsData() {
  const jobs = [home('/api/connection').then((c) => (S.conn = Object.assign({ mode: 'local', url: '', token: '' }, c || {})))];
  if (S.booted) {
    jobs.push(
      api('/api/computer').then((c) => (S.computer = c)),
      api('/api/usage').then((u) => {
        S.usage = u;
        renderUsageBanner();
      }),
      api('/api/settings').then(
        (s) => {
          S.settings = s;
          S.settingsLoadErr = false;
        },
        (e) => {
          S.settingsLoadErr = true;
          throw e;
        }
      )
    );
  }
  await Promise.allSettled(jobs);
  if (TAURI || onThisComputer()) {
    const localJobs = [
      home('/api/this-computer').then((t) => (S.thisComputer = t)).catch(() => null),
      home('/api/tailscale').then((t) => (S.macTailscale = t)).catch(() => null),
    ];
    if (TAURI && PLATFORM === 'mac') {
      localJobs.push(TAURI.invoke('mac_host_status').then((m) => (S.macHost = m)).catch(() => null));
    }
    await Promise.allSettled(localJobs);
  }
  updateSettings();
}

export function markSave(anchor, ok) {
  const ui = S.settingsUI;
  if (!ui || !anchor) return;
  if (ok) ui.errs.delete(anchor);
  else ui.errs.add(anchor);
}

export async function putSettings(patch, anchor) {
  try {
    const s = await api('/api/settings', { method: 'PUT', body: patch });
    if (s) S.settings = s;
    markSave(anchor, true);
    updateSettings();
    return true;
  } catch (e) {
    if (anchor) markSave(anchor, false);
    else toast(SAVE_ERR, 'error');
    updateSettings();
    return false;
  }
}

// ───────────────────────────── Web Push notifications (sw.js) ─────────────────────────────
const pushPossible = () => !TAURI && window.isSecureContext && 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;
const isIOS = () => /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const standalone = () => navigator.standalone === true || matchMedia('(display-mode: standalone)').matches;
let swReg = null;

export async function registerSW() {
  if (TAURI || !window.isSecureContext || !('serviceWorker' in navigator)) return null;
  try {
    swReg = await navigator.serviceWorker.register('/sw.js', { scope: '/' });
  } catch {
    swReg = null;
  }
  return swReg;
}

export function bindSwMessages() {
  if (!TAURI && 'serviceWorker' in navigator) {
    navigator.serviceWorker.addEventListener('message', (e) => {
      const bot = e.data && e.data.type === 'open-bot' && e.data.bot;
      if (bot && S.bots.has(bot)) selectBot(bot, { focus: true });
    });
  }
}

function b64urlToBytes(s) {
  const b = atob(s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (s.length % 4)) % 4));
  return Uint8Array.from(b, (c) => c.charCodeAt(0));
}

async function currentPushSub() {
  const reg = swReg || (await registerSW());
  return reg ? reg.pushManager.getSubscription() : null;
}

async function enablePush() {
  const perm = await Notification.requestPermission();
  if (perm !== 'granted') throw new Error(perm === 'denied' ? 'Notifications are blocked for oBot. Allow them in this phone’s Settings › Notifications › oBot.' : 'Notifications weren’t allowed.');
  const reg = swReg || (await registerSW());
  if (!reg) throw new Error('This browser can’t show notifications from oBot.');
  const { key } = await api('/api/push/key');
  let sub = await reg.pushManager.getSubscription();
  if (sub) {
    const k = sub.options && sub.options.applicationServerKey;
    const same = k && btoa(String.fromCharCode(...new Uint8Array(k))) === btoa(String.fromCharCode(...b64urlToBytes(key)));
    if (!same) {
      await sub.unsubscribe().catch(() => {});
      sub = null;
    }
  }
  if (!sub) sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: b64urlToBytes(key) });
  await api('/api/push/subscribe', { method: 'POST', body: sub.toJSON() });
  return sub;
}

async function disablePush() {
  const sub = await currentPushSub();
  if (!sub) return;
  await api('/api/push/unsubscribe', { method: 'POST', body: { endpoint: sub.endpoint } }).catch(() => {});
  await sub.unsubscribe().catch(() => {});
}

function loadPushSubscription() {
  if (TAURI || !pushPossible()) return;
  const st = (S.pushUI = S.pushUI || { sub: undefined, busy: false, msg: '' });
  if (st.sub !== undefined) return;
  st.sub = null;
  currentPushSub().then((sub) => {
    st.sub = sub || null;
    updateSettings();
  });
}

function renderPushSlot(slot) {
  slot.textContent = '';
  if (TAURI) return;
  const st = (S.pushUI = S.pushUI || { sub: undefined, busy: false, msg: '' });
  let body;
  if (isIOS() && !standalone()) {
    body = row('Notifications on this phone', null, 'Add oBot to your Home Screen first: tap Share, then Add to Home Screen. Open oBot from there and turn this on.');
  } else if (!pushPossible()) {
    body = row('Notifications on this device', null, window.isSecureContext ? 'This browser can’t show notifications from oBot.' : 'Open oBot at its https:// Tailscale address to get notifications.');
  } else {
    const on = !!st.sub;
    const toggle = toggleEl(on, async (v) => {
      st.busy = true;
      st.msg = '';
      try {
        if (v) st.sub = await enablePush();
        else {
          await disablePush();
          st.sub = null;
        }
      } catch (e) {
        st.msg = e.message;
        toggle.checked = !v;
      }
      st.busy = false;
      updateSettings();
    });
    toggle.disabled = st.busy;
    const test = async () => {
      st.msg = 'Sending…';
      updateSettings();
      try {
        await api('/api/push/test', { method: 'POST', body: { endpoint: st.sub.endpoint } });
        st.msg = 'Sent. It should arrive in a few seconds.';
      } catch (e) {
        st.msg = e.message;
        if (e.code === 'push_disabled' || (e.status === 502 && /turned off/.test(e.message))) st.sub = null;
      }
      updateSettings();
    };
    body = [
      row('Notifications on this device', toggle, st.msg || 'When a Bot finishes or needs you while oBot isn’t open anywhere. Bots you’ve muted stay quiet.'),
      on ? row('Test', pillBtn('Send a Test', test), 'Check that notifications reach this device') : null,
    ];
  }
  slot.append(section('Notifications', card(body)));
}

// ───────────────────────────── General tab ─────────────────────────────
const generalTab = {
  mount(ui) {
    const nameIn = h('input', { class: 'field inline-field strong', value: (S.prefs.userName || '').trim(), placeholder: 'Your name', maxlength: '40', 'aria-label': 'Your name' });
    const commitName = () => {
      const v = nameIn.value.trim();
      if (v === (S.prefs.userName || '')) return;
      S.prefs.userName = v;
      savePrefs();
      renderMe();
      updateSettings();
    };
    nameIn.addEventListener('blur', commitName);
    nameIn.addEventListener('keydown', (e) => e.key === 'Enter' && nameIn.blur());

    const acctSub = h('div');
    const acctCtl = h('div', { class: 'set-row-ctl' });
    const accountCard = card(h('div', { class: 'set-row' }, h('div', { class: 'set-row-text' }, nameIn, acctSub), acctCtl));

    const pushSlot = h('div');

    const accentSel = selectEl(S.prefs.accent === 'none' ? 'none' : 'bot', [['none', 'Black'], ['bot', 'Bot color']], (v) => {
      S.prefs.accent = v;
      savePrefs();
      applyTint();
    });
    const spellToggle = toggleEl(S.prefs.spellcheck !== false, (v) => {
      S.prefs.spellcheck = v;
      savePrefs();
      updateComposer();
    });
    const appearSec = section(
      'Appearance',
      card(row('Accent', accentSel), row('Language', selectEl('system', [['system', 'Follow System']], () => {})), row('Spell check', spellToggle))
    );

    const botSlot = h('div');
    const importSec = section(null, card(row('Bring memories into oBot', pillBtn('Import', () => openImportMemory()), 'Bring over what another AI assistant knows about you', '', 'import-memory')));
    const helpSec = section('Help', card(row('How oBot works', pillBtn('Show tour', () => (S.settingsUI && S.settingsUI.close(), openOnboarding())), 'Replay the short welcome tour')));

    ui.tabState = { nameIn, acctSub, acctCtl, pushSlot, accentSel, spellToggle, botSlot };
    return h('div', null, section('Account', accountCard), pushSlot, appearSec, botSlot, importSec, helpSec);
  },

  onEnter() {
    loadPushSubscription();
  },

  update(ui) {
    const st = ui.tabState;
    if (!st) return;
    const name = (S.prefs.userName || '').trim();
    if (document.activeElement !== st.nameIn) st.nameIn.value = name;

    const claude = (S.computer && S.computer.claude) || {};
    const signedIn = !!(claude.logged_in && claude.email);
    const signOut = async () => {
      const ok = await confirmDialog({
        title: 'Sign out?',
        body: 'Signing out logs Claude Code out on the computer where your Bots run. Your Bots and chats stay here and are back when you sign in again.',
        confirmText: 'Sign Out',
        danger: true,
      });
      if (!ok) return;
      try {
        await api('/api/claude/logout', { method: 'POST' });
        refreshSettingsData();
      } catch {
        toast('Couldn’t sign out. Run claude /logout in a terminal on that computer.', 'error');
      }
    };
    st.acctSub.replaceChildren(
      signedIn
        ? h('div', { class: 'acct-email' }, h('span', null, claude.email), h('button', { class: 'ghost-btn sm', 'aria-label': 'Copy email', 'data-tip': 'Copy email', onclick: () => copyText(claude.email) }, icon('copy', 14)))
        : h('div', { class: 'set-row-sub' }, claude.installed === false ? 'Not signed in. Install Claude Code on the computer where Bots run.' : 'Not signed in. Run claude in a terminal on that computer to sign in.')
    );
    st.acctCtl.hidden = !signedIn;
    st.acctCtl.replaceChildren(signedIn ? pillBtn('Sign Out', signOut) : '');

    renderPushSlot(st.pushSlot);

    if (document.activeElement !== st.accentSel) st.accentSel.value = S.prefs.accent === 'none' ? 'none' : 'bot';
    st.spellToggle.checked = S.prefs.spellcheck !== false;

    const s = S.settings;
    const tz = searchSelect({
      value: (s && s.timezone) || '',
      options: timezoneOptions,
      placeholder: 'Search timezone',
      label: 'Timezone',
      closeLabel: 'Close the time zone list',
      onChange: (v) => putSettings({ timezone: v }),
    });
    st.botSlot.replaceChildren(
      section(
        'Bot',
        card(
          row('Timezone', tz),
          s ? row('Model', selectEl(s.default_model || '', modelOptions(modelName(s.model_default || 'claude-sonnet-5-5') + ' (default)', s.default_model), (v) => putSettings({ default_model: v }, 'model')), 'Used by every Bot that doesn’t pick its own', '', 'model') : row('Model', null, 'Connect to a computer to change this.'),
          s ? row('Effort', selectEl(s.effort || 'xhigh', EFFORTS, (v) => putSettings({ effort: v }, 'effort')), 'How hard Bots think before answering. Higher is smarter but slower and uses more of your plan', '', 'effort') : null,
          s ? row('Routine model', selectEl(s.routine_model || '', modelOptions('Same as the Bot', s.routine_model), (v) => putSettings({ routine_model: v }, 'routine-model')), 'Used by routines that don’t pick their own. The Bot’s model writes each routine’s steps first, then this model follows them, and the Bot’s model takes over if it goes off track', '', 'routine-model') : null,
          s ? row('Routine effort', selectEl(s.routine_effort || 'high', EFFORTS, (v) => putSettings({ routine_effort: v }, 'routine-effort')), 'How hard the routine model thinks. Lower is cheaper but misses more', '', 'routine-effort') : null,
          row(
            'Show Tool Activity',
            toggleEl(S.prefs.showTools === true, (v) => {
              S.prefs.showTools = v;
              savePrefs();
              renderMessages(false);
            }),
            'Show each command and file edit as its own line in the chat'
          )
        )
      )
    );
  },
};
TAB_IMPLS.general = generalTab;

const IMPORT_PROMPT = [
  'I am moving to a new assistant and want to bring along what you know about me.',
  '',
  'Please list everything you have saved or learned about me: facts, preferences and standing instructions. Keep my own wording for instructions.',
  '',
  'Group the list under these headings, in this order:',
  '- Instructions: how I asked you to write or behave (tone, format, things to always or never do).',
  '- About me: name, where I live, school or work, family, languages, interests.',
  '- Work: jobs, roles and skills.',
  '- Projects: one line per project, starting with its name, saying what it is and where it stands.',
  '- Preferences: tastes and ways of working that apply in general.',
  '',
  'Write one item per line as: [YYYY-MM-DD] - the item. Use [unknown] when you don’t know the date. Oldest first within each heading.',
  '',
  'Put the whole list in one code block so I can copy it, then tell me if anything was left out.',
].join('\n');

function openImportMemory() {
  const copyBtn = h('button', { class: 'btn small' }, icon('copy', 14), h('span', null, 'Copy'));
  copyBtn.addEventListener('click', () => {
    copyText(IMPORT_PROMPT, 'Copied');
    copyBtn.lastChild.textContent = 'Copied';
    setTimeout(() => copyBtn.isConnected && (copyBtn.lastChild.textContent = 'Copy'), 2000);
  });
  const ta = h('textarea', { class: 'field', rows: '6', placeholder: 'Paste what your other assistant gave you', 'aria-label': 'Paste what your other assistant gave you' });
  const err = h('div', { class: 'dialog-error', role: 'alert', hidden: true });
  const addBtn = h('button', { class: 'btn primary', disabled: true }, 'Add to Memory');
  ta.addEventListener('input', () => (addBtn.disabled = !ta.value.trim()));
  addBtn.addEventListener('click', async () => {
    const raw = ta.value.trim();
    err.hidden = true;
    if (raw.length > 60000) {
      err.textContent = 'That’s too long. Paste a shorter export.';
      err.hidden = false;
      return;
    }
    const text = raw
      .split('\n')
      .map((l) => l.trim().replace(/^\[unknown\]\s*-\s*/i, ''))
      .filter((l) => l && !/^```/.test(l) && !/^#{1,6}\s/.test(l) && !/^\d+\.\s*\*\*[^*]+\*\*:?\s*$/.test(l) && !/^\*\*[^*]+\*\*:?$/.test(l))
      .join('\n');
    addBtn.disabled = true;
    addBtn.textContent = 'Adding…';
    try {
      const r = await api('/api/memories/import', { method: 'POST', body: { text } });
      close();
      toast(r && r.imported != null ? `Added ${r.imported} ${r.imported === 1 ? 'memory' : 'memories'}` : 'Added to memory');
    } catch (e) {
      addBtn.disabled = false;
      addBtn.textContent = 'Add to Memory';
      err.textContent = e && e.network ? 'Couldn’t add to memory. Make sure you’re online, then retry.' : e.message;
      err.hidden = false;
    }
  });
  const box = h(
    'div',
    { class: 'dialog wide', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Bring memories into oBot' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'Bring memories into oBot'),
    h('div', { class: 'im-step' }, h('span', { class: 'im-num' }, '1'), h('span', null, 'Paste this prompt into your other AI assistant')),
    h('div', { class: 'im-prompt' }, h('pre', null, IMPORT_PROMPT), h('div', { class: 'im-copy' }, copyBtn)),
    h('div', { class: 'im-step' }, h('span', { class: 'im-num' }, '2'), h('span', null, 'Paste the results below to add them to oBot’s memory')),
    ta,
    err,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => close() }, 'Cancel'), addBtn)
  );
  const close = openModal(box);
}
