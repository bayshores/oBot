// Application entrypoint: boot, resync, WebSocket event dispatch, global controls, and keyboard shortcuts.

import { $, MOD, S, UPDATE_EVERY, clamp, curBot, h, icon, isAbortError, isEditable, isMac, latestTask, modKey } from './state.js';
import { applyTheme, applyTint, bindMenuDismiss, bindTooltips, closeMenu, hasOpenMenu, modalStack, toast } from './ui.js';
import { api, bindPresenceAndLifecycle, bootScreen, bootstrapPath, closeWS, connectWS, hideScreen, home, initToken, offlineScreen, tokenScreen } from './net.js';
import { bindSidebarEvents, layoutShell, markReadSoon, migratePins, orderedBots, renderMe, renderSidebar, toggleRail } from './sidebar.js';
import { bindTranscriptEvents, keepPlace, loadDraftStore, loadMessages, renderChat, renderChatHeader, renderMessages, scheduleRender, scrollBottom, selectBot, upsertMessage } from './messages.js';
import { bindVizResize, openWidget } from './cards.js';
import { bindComposerEvents, renderAttachRow, updateComposer } from './composer.js';
import { loadScreenStatus, openScreen, renderScreenBtn } from './screen.js';
import { loadPanelLists, refreshPanelBot, renderPanel, setPanel } from './panel.js';
import { newMenu, openNewBot, openNewGroup, openTemplates } from './bots.js';
import { accountMenu, openSearch, openShortcuts, receiveShare } from './search.js';
import { bindSwMessages, openSettings, registerSW, updateSettings } from './settings.js';
import { checkForUpdates, renderUsageBanner } from './settings-tabs.js';
import { refreshPairedDevices } from './settings-computer.js';
import { maybeOnboard, renderSysBanner } from './onboarding.js';

let bootSpinnerTimer = 0;

export async function boot() {
  const task = latestTask('boot');
  latestTask('boot-api').cancel();
  closeWS();
  clearTimeout(bootSpinnerTimer);
  if (!S.booted) bootSpinnerTimer = setTimeout(() => task.current() && !S.booted && $('#screen').hidden && bootScreen(), 400);
  if (!S.homeToken) return tokenScreen();

  try {
    const c = await home('/api/connection', { signal: task.signal });
    if (!task.current()) return;
    S.conn = Object.assign({ mode: 'local', url: '', token: '' }, c || {});
  } catch (e) {
    if (!task.current()) return;
    if (e.status === 401) return tokenScreen('That token didn’t work. Paste the token printed by obot-server.');
    if (e.network) return offlineScreen(e);
    S.conn = { mode: 'local', url: '', token: '' };
  }

  try {
    S.prefs = (await home('/api/prefs', { signal: task.signal })) || {};
    if (typeof S.prefs !== 'object') S.prefs = {};
  } catch (e) {
    if (!task.current()) return;
    S.prefs = S.prefs || {};
  }
  if (!task.current()) return;

  if (S.freshPrefs === undefined) S.freshPrefs = !S.prefs.onboarded && !S.prefs.lastBotId && !S.prefs.userName;
  applyTheme();
  layoutShell();

  const isRemote = S.conn.mode === 'remote' && !!S.conn.url;
  if (isRemote) {
    S.apiBase = S.conn.url.replace(/\/+$/, '');
    S.apiToken = S.conn.token;
  } else {
    S.apiBase = location.origin;
    S.apiToken = S.homeToken;
  }

  // Cap remote bootstrap wait at 6s so a sleeping remote computer shows the offline screen promptly.
  const apiTask = latestTask('boot-api', isRemote ? 6000 : 0);
  let b;
  try {
    b = await api(bootstrapPath(), { signal: apiTask.signal });
  } catch (e) {
    apiTask.clearTimer();
    if (!task.current()) return;
    S.booted = false;
    return offlineScreen(e);
  }
  apiTask.clearTimer();
  if (!task.current()) return;

  clearTimeout(offlineScreen.t);
  offlineScreen.wait = 0;
  S.link = 'ok';
  S.msgs.clear();
  S.hasMore.clear();
  S.nodes.clear();
  S.seps.clear();
  applyBootstrap(b);
  hideScreen();
  S.booted = true;
  $('#app').classList.remove('booting');
  renderMe();
  renderSidebar();

  const tapped = S.openBot && S.bots.has(S.openBot) ? S.openBot : null;
  S.openBot = null;
  const want = tapped || (S.current && S.bots.has(S.current) ? S.current : S.prefs.lastBotId);
  const first = (want && S.bots.has(want) && want) || (orderedBots()[0] || {}).id;
  if (first) selectBot(first, { focus: true });
  else {
    S.current = null;
    renderChat();
  }
  connectWS();
  renderSysBanner();
  updateSettings();
  receiveShare();
  maybeOnboard();
  loadScreenStatus();
}

function applyBootstrap(b) {
  S.bots.clear();
  for (const bot of (b && b.bots) || []) {
    S.bots.set(bot.id, bot);
    trackRun(bot);
  }
  S.settings = (b && b.settings) || S.settings;
  S.computer = (b && b.computer) || S.computer;
  S.usage = (b && b.usage) || S.usage;
  S.version = (b && b.version) || S.version;
  S.fileKey = (b && b.file_key) || S.fileKey;
  migratePins();
  renderUsageBanner();
  renderSysBanner();
  if (!S.updateTimer) {
    S.updateTimer = setInterval(checkForUpdates, UPDATE_EVERY);
    setTimeout(checkForUpdates, 5000);
  }
}

export function trackRun(bot, prev) {
  if (bot.running && !(prev && prev.running)) {
    if (!S.runStart.has(bot.id)) S.runStart.set(bot.id, Date.now());
  } else if (!bot.running) S.runStart.delete(bot.id);
}

export async function resync() {
  const task = latestTask('resync');
  try {
    const b = await api(bootstrapPath(), { signal: task.signal });
    if (!task.current()) return;
    applyBootstrap(b);
    const keep = S.current && S.bots.has(S.current) ? S.current : null;
    for (const id of [...S.msgs.keys()]) {
      if (id === keep) continue;
      S.msgs.delete(id);
      S.hasMore.delete(id);
    }
    renderSidebar();
    if (keep) {
      await loadMessages(keep);
      if (!task.current()) return;
      if (S.current === keep) keepPlace(() => renderMessages(false));
    } else renderChat();
    if (S.panelOpen) renderPanel();
    updateSettings();
  } catch (e) {
    if (!isAbortError(e)) console.warn('resync failed', e);
  }
}

export function onEvent(e) {
  switch (e.type) {
    case 'hello':
      if (e.version) S.version = e.version;
      break;
    case 'resync':
      resync();
      break;
    case 'bot.created':
    case 'bot.updated': {
      if (!e.bot) break;
      const prev = S.bots.get(e.bot.id);
      S.bots.set(e.bot.id, e.bot);
      trackRun(e.bot, prev);
      renderSidebar();
      if (e.bot.id === S.current) {
        renderChatHeader();
        applyTint();
        updateComposer();
        scheduleRender();
        if (e.bot.unread > 0) markReadSoon();
        if (S.panelOpen) refreshPanelBot();
      }
      break;
    }
    case 'bot.deleted': {
      S.bots.delete(e.bot_id);
      S.msgs.delete(e.bot_id);
      if (S.prefs.pinned) S.prefs.pinned = S.prefs.pinned.filter((x) => x !== e.bot_id);
      renderSidebar();
      if (S.current === e.bot_id) {
        const next = orderedBots()[0];
        if (next) selectBot(next.id);
        else {
          S.current = null;
          setPanel(false);
          renderChat();
        }
      }
      break;
    }
    case 'message.created':
    case 'message.updated':
      if (e.message) upsertMessage(e.message, e.type === 'message.created');
      break;
    case 'screen.updated':
      if (e.running) S.screensOn.add(e.bot_id);
      else S.screensOn.delete(e.bot_id);
      renderScreenBtn();
      if (S.screenUI && S.screenUI.botId === e.bot_id && !e.running) S.screenUI.stopped();
      break;
    case 'screens.setup':
      S.screenSetup = e;
      if (e.state !== 'running') loadScreenStatus();
      if (S.settingsUI && S.settingsUI.tab === 'computer') updateSettings();
      if (e.state === 'done') toast('Bot screens are set up');
      if (e.state === 'error') toast('Setting up Bot screens didn’t finish', 'error');
      break;
    case 'messages.deleted': {
      const gone = new Set(e.ids || []);
      if (S.msgs.has(e.bot_id)) S.msgs.set(e.bot_id, S.msgs.get(e.bot_id).filter((x) => !gone.has(x.id)));
      if (e.bot_id === S.current) keepPlace(() => renderMessages(false));
      break;
    }
    case 'messages.cleared':
      if (S.msgs.has(e.bot_id)) S.msgs.set(e.bot_id, []);
      S.hasMore.set(e.bot_id, false);
      if (e.bot_id === S.current) renderMessages(true);
      break;
    case 'usage.updated':
      S.usage = e.usage;
      renderUsageBanner();
      if (S.settingsUI && S.settingsUI.tab === 'usage') updateSettings();
      break;
    case 'settings.updated':
      S.settings = e.settings;
      updateSettings();
      break;
    case 'github.connected':
      if (S.settingsUI) {
        S.settingsUI.github = null;
        updateSettings();
      }
      toast(`GitHub is connected as ${e.login}`);
      break;
    case 'github.failed':
      if (S.settingsUI && S.settingsUI.github) {
        S.settingsUI.github.err = e.error;
        updateSettings();
      }
      break;
    case 'account.connected':
      if (S.settingsUI && S.settingsUI.connect) {
        S.settingsUI.connect = null;
        updateSettings();
      }
      toast(`${e.email} is connected`);
      break;
    case 'devices.updated':
      if (S.devicesUI) {
        S.devicesUI.list = null;
        S.devicesUI.err = null;
        if (S.settingsUI && S.settingsUI.tab === 'computer') refreshPairedDevices(true);
      }
      break;
    case 'routines.updated':
      if (S.panelOpen && (!e.bot_id || e.bot_id === S.current)) loadPanelLists('routines');
      break;
    case 'memories.updated':
      if (S.panelOpen && (!e.bot_id || e.bot_id === S.current)) loadPanelLists('memories');
      break;
    case 'skills.updated':
      if (S.panelOpen && (!e.bot_id || e.bot_id === S.current)) loadPanelLists('skills');
      break;
    default:
      break;
  }
}

// ───────────────────────────── global wiring & startup ─────────────────────────────
function bindGlobalUI() {
  const app = $('#app');
  const input = $('#input');
  const panelEl = $('#panel');

  // Desktop app bridges
  window.obotOpenSettings = (tab) => openSettings(tab);
  window.obotOpenBot = (id) => S.booted && S.bots.has(id) && selectBot(id);
  window.obotShare = () => S.booted && receiveShare();

  $('#searchBtn').append(icon('search', 20));
  $('#newBotBtn').append(icon('plus', 20));
  $('#railSearchBtn').append(icon('search', 20));
  $('#railNewBtn').append(icon('plus', 20));
  $('#templatesBtn').append(icon('gridPlus', 20));
  $('#settingsBtn').append(icon('gear', 19));
  $('#menuBtn').append(icon('menu', 18));
  $('#screenBtn').append(icon('monitor', 18), h('span', { class: 'bs-dot', 'aria-hidden': 'true' }));
  $('#screenBtn').addEventListener('click', () => {
    const b = curBot();
    if (b) openScreen(b.id);
  });
  $('#attachBtn').append(icon('plus', 16, '', 2.2));
  $('#sendBtn').append(icon('arrowUp', 16, 'g-send', 2.4), icon('stop', 22, 'g-stop'));
  $('#toBottom').append(icon('arrowDown', 18, '', 2));
  $('#searchBtn').dataset.kbd = MOD + 'K';
  $('#newBotBtn').dataset.kbd = MOD + 'N';
  $('#railSearchBtn').dataset.kbd = MOD + 'K';
  $('#railNewBtn').dataset.kbd = MOD + 'N';
  $('#settingsBtn').dataset.kbd = MOD + ',';

  $('#searchBtn').addEventListener('click', () => S.booted && openSearch());
  $('#railSearchBtn').addEventListener('click', () => S.booted && openSearch());
  $('#searchBtn').addEventListener('keydown', (e) => {
    if (e.key.length === 1 && !e.metaKey && !e.ctrlKey && !e.altKey && e.key !== ' ') {
      e.preventDefault();
      openSearch(e.key);
    }
  });
  $('#newBotBtn').addEventListener('click', (e) => S.booted && newMenu(e.currentTarget));
  $('#railNewBtn').addEventListener('click', (e) => S.booted && newMenu(e.currentTarget));
  $('#templatesBtn').addEventListener('click', () => S.booted && openTemplates());
  $('#settingsBtn').addEventListener('click', () => (app.classList.contains('rail') ? accountMenu($('#settingsBtn')) : openSettings('general')));
  $('#meBtn').addEventListener('click', () => accountMenu());
  $('#island').addEventListener('click', () => setPanel(!S.panelOpen));
  $('#menuBtn').addEventListener('click', () => app.classList.toggle('sidebar-open'));
  $('#scrim').addEventListener('click', () => app.classList.remove('sidebar-open'));
  $('#toBottom').addEventListener('click', () => scrollBottom(true));
  $('#newPill').addEventListener('click', () => scrollBottom(true));

  let kbdTimer = null;
  const hideKbd = () => {
    clearTimeout(kbdTimer);
    kbdTimer = null;
    $('#sidebar').classList.remove('show-kbd');
  };
  window.addEventListener('blur', hideKbd);
  document.addEventListener('keyup', (e) => {
    if (e.key === 'Meta' || e.key === 'Control') hideKbd();
  });

  document.addEventListener('keydown', (e) => {
    if ((isMac ? e.key === 'Meta' : e.key === 'Control') && !kbdTimer) {
      kbdTimer = setTimeout(() => $('#sidebar').classList.add('show-kbd'), 500);
    } else if (kbdTimer && !(e.key === 'Meta' || e.key === 'Control')) hideKbd();

    if (e.key === 'Escape') {
      if (hasOpenMenu()) return closeMenu();
      const top = modalStack[modalStack.length - 1];
      if (top && top.dismissable) {
        e.preventDefault();
        top.close();
        return;
      }
      if (S.panelOpen && !(document.activeElement && panelEl.contains(document.activeElement) && isEditable(document.activeElement))) {
        setPanel(false);
        return;
      }
      if (app.classList.contains('sidebar-open')) app.classList.remove('sidebar-open');
      return;
    }
    if (!S.booted) return;
    const mod = modKey(e);
    const k = e.key.toLowerCase();
    if (mod && !e.altKey) {
      if (k === 'k' && !e.shiftKey) {
        e.preventDefault();
        if (S.paletteClose) S.paletteClose();
        else if (!modalStack.length) openSearch();
        return;
      }
      if (k === 'f' && e.shiftKey) {
        e.preventDefault();
        if (!modalStack.length) openSearch();
        return;
      }
      if (modalStack.length) return;
      if ((e.code === 'Comma' || k === ',' || k === '<') && e.shiftKey) {
        e.preventDefault();
        setPanel(!S.panelOpen);
      } else if (k === ',') {
        e.preventDefault();
        openSettings();
      } else if (k === 'n' && !e.shiftKey) {
        e.preventDefault();
        openNewBot();
      } else if (k === 'n' && e.shiftKey) {
        e.preventDefault();
        openNewGroup();
      } else if (k === 'b' && !e.shiftKey) {
        e.preventDefault();
        toggleRail();
      } else if (k === 'i' && !e.shiftKey) {
        e.preventDefault();
        input.focus();
      } else if (k === '/' || e.code === 'Slash') {
        e.preventDefault();
        openShortcuts();
      } else if (/^[1-9]$/.test(e.key) && !e.shiftKey) {
        e.preventDefault();
        const b = orderedBots()[Number(e.key) - 1];
        if (b) selectBot(b.id);
      }
      return;
    }
    if (e.altKey && !mod && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
      if (modalStack.length) return;
      e.preventDefault();
      const order = orderedBots();
      const i = order.findIndex((b) => b.id === S.current);
      const next = order[clamp(i + (e.key === 'ArrowDown' ? 1 : -1), 0, order.length - 1)];
      if (next) selectBot(next.id);
      return;
    }
    if (!modalStack.length && !isEditable(document.activeElement) && !e.ctrlKey && !e.metaKey && !e.altKey && /^[a-z]$/i.test(e.key) && !input.value) {
      const b = curBot();
      const w = b && openWidget(S.msgs.get(b.id) || []);
      const c = w && S.nodes.get(w.id);
      const cardEl = c && $('.card.widget', c.el);
      const i = e.key.toUpperCase().charCodeAt(0) - 65;
      if (cardEl && cardEl._opts && i < cardEl._opts.length) {
        e.preventDefault();
        cardEl._answer(cardEl._opts[i]);
        return;
      }
    }
    if (!modalStack.length && !isEditable(document.activeElement) && !e.ctrlKey && !e.metaKey && !e.altKey && e.key.length === 1 && curBot() && !input.disabled) {
      if (e.key === ' ' && document.activeElement && document.activeElement.tagName === 'BUTTON') return;
      input.focus();
    }
  });

  setInterval(() => {
    if (S.settingsUI && (S.settingsUI.tab === 'usage' || S.settingsUI.tab === 'computer')) updateSettings();
  }, 60000);
}

// Start the app
bindTooltips();
bindMenuDismiss();
bindPresenceAndLifecycle();
bindSidebarEvents();
bindTranscriptEvents();
bindVizResize();
bindComposerEvents();
bindSwMessages();
bindGlobalUI();

initToken();
registerSW();
loadDraftStore();
applyTheme();
layoutShell();
renderMe();
updateComposer();
renderAttachRow();
boot();
