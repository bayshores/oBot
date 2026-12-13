// Shell layout (sidebar width, rail, floating panel), sidebar bot list, bot menus, pins, rename, and read status.

import { $, CHAT_MIN, MOD, PANEL_W, RAIL, S, SB_DEFAULT, SB_MAX, SB_MIN, clamp, curBot, debounce, h, icon, isGroup, isPhone } from './state.js';
import { applyTint, avatar, botState, closeMenu, confirmDialog, openModal, showMenu, syncAvatar, toast } from './ui.js';
import { api, copyText, fail, savePrefs, updateBadge } from './net.js';
import { renderChatHeader, renderMessages, scheduleRender, selectBot } from './messages.js';
import { layoutComposer, updateComposer } from './composer.js';
import { refreshPanelBot, setPanel } from './panel.js';
import { renderSysBanner } from './onboarding.js';
import { onEvent, trackRun } from './main.js';

// ───────────────────────────── shell layout ─────────────────────────────
export function sidebarWidth() {
  return clamp(Number(S.prefs.sidebarWidth) || SB_DEFAULT, SB_MIN, SB_MAX);
}

export function layoutShell() {
  const app = $('#app');
  const w = sidebarWidth();
  const rail = !isPhone() && (!!S.prefs.sidebarCollapsed || innerWidth < w + CHAT_MIN);
  app.classList.toggle('rail', rail);
  app.style.setProperty('--sbw', (rail ? RAIL : w) + 'px');
  const sb = rail ? RAIL : w;
  app.classList.toggle('panel-float', S.panelOpen && !isPhone() && innerWidth - sb - PANEL_W < CHAT_MIN);
  if (S.booted && S.link && S.link !== 'ok') renderSysBanner();
}

export function animateShell(fn) {
  const app = $('#app');
  app.classList.add('sb-anim');
  fn();
  clearTimeout(animateShell.t);
  animateShell.t = setTimeout(() => app.classList.remove('sb-anim'), 260);
}

export function toggleRail() {
  const app = $('#app');
  if (isPhone()) {
    app.classList.toggle('sidebar-open');
    return;
  }
  const w = sidebarWidth();
  const autoRail = innerWidth < w + CHAT_MIN;
  if (autoRail && !S.prefs.sidebarCollapsed) {
    toast('Make the window wider to show the full sidebar');
    return;
  }
  animateShell(() => {
    S.prefs.sidebarCollapsed = !S.prefs.sidebarCollapsed;
    savePrefs();
    layoutShell();
  });
}

export function bindSidebarEvents() {
  window.addEventListener('resize', () => {
    layoutShell();
    closeMenu();
    layoutComposer();
  });

  // Drag the sidebar edge: 240–400px; below 210px snaps to the 88px rail, re-expands past 220px.
  const handle = $('#sbResize');
  let drag = null;
  handle.addEventListener('pointerdown', (e) => {
    if (isPhone()) return;
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    drag = { id: e.pointerId };
    document.body.classList.add('resizing');
  });
  handle.addEventListener('pointermove', (e) => {
    if (!drag) return;
    const x = e.clientX;
    if (S.prefs.sidebarCollapsed) {
      if (x > 220) {
        S.prefs.sidebarCollapsed = false;
        S.prefs.sidebarWidth = clamp(x, SB_MIN, SB_MAX);
      }
    } else if (x < 210) S.prefs.sidebarCollapsed = true;
    else S.prefs.sidebarWidth = clamp(x, SB_MIN, SB_MAX);
    layoutShell();
  });
  const end = () => {
    if (!drag) return;
    drag = null;
    document.body.classList.remove('resizing');
    savePrefs();
  };
  handle.addEventListener('pointerup', end);
  handle.addEventListener('pointercancel', end);
  handle.addEventListener('dblclick', () => {
    S.prefs.sidebarWidth = SB_DEFAULT;
    S.prefs.sidebarCollapsed = false;
    savePrefs();
    animateShell(layoutShell);
  });

  // Sidebar list fade: no top fade while scrolled to the top.
  const sbScroll = $('#sbScroll');
  sbScroll.addEventListener('scroll', (e) => e.currentTarget.classList.toggle('at-top', e.currentTarget.scrollTop < 2));
  sbScroll.classList.add('at-top');

  window.addEventListener('focus', markReadSoon);
  document.addEventListener('visibilitychange', markReadSoon);
}

// ───────────────────────────── sidebar list ─────────────────────────────
export const sortedBots = () => [...S.bots.values()].sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));

const pinnedIds = () => {
  const order = Array.isArray(S.prefs.pinOrder) ? S.prefs.pinOrder : [];
  const rank = (b) => {
    const i = order.indexOf(b.id);
    return i < 0 ? 1e6 + (b.created_at || 0) / 1e13 : i;
  };
  return [...S.bots.values()].filter((b) => b.pinned && !b.hidden).sort((a, b) => rank(a) - rank(b)).map((b) => b.id);
};

// Order used by ⌘1…⌘9, ⌥↑/↓ and "first bot": pinned tiles, then rows.
export function orderedBots() {
  const pins = pinnedIds();
  const rest = sortedBots().filter((b) => !b.hidden && !pins.includes(b.id));
  return [...pins.map((id) => S.bots.get(id)), ...rest];
}

export function renderMe() {
  const name = (S.prefs.userName || 'You').trim() || 'You';
  $('#meName').textContent = name;
}

export function isWaiting(b) {
  return !!(b.running && (b.waiting_reason || (b.activity && b.activity.kind === 'waiting_for_you') || /^Needs your OK: /.test(b.last_preview || '')));
}

export function previewOf(b) {
  if (isWaiting(b)) {
    const reason =
      b.waiting_reason ||
      (/^Needs your OK: /.test(b.last_preview || '') ? b.last_preview.replace(/^Needs your OK: /, '') : (b.activity && b.activity.label) || '');
    return { warn: true, text: 'Waiting for you' + (reason && reason !== 'Waiting for you' ? ': ' + reason : '') };
  }
  const d = b.id !== S.current && S.drafts.get(b.id);
  if (d && d.text && d.text.trim()) return { draft: d.text.trim().split('\n')[0] };
  const firstLine = (b.last_preview || '').split('\n').find((l) => l.trim()) || '';
  return { text: firstLine.trim() || 'No messages yet' };
}

const rowCache = new Map(); // key → {el, parts, layout}

function botRowEl(b, layout) {
  const key = layout + ':' + b.id;
  let c = rowCache.get(key);
  if (!c) {
    const av = h('span', { class: 'av', style: { width: (layout === 'tile' ? 60 : 36) + 'px', height: (layout === 'tile' ? 60 : 36) + 'px' } });
    av._size = layout === 'tile' ? 60 : 36;
    const badge = h('span', { class: 'av-badge' });
    let el;
    const parts = { av, badge };
    const handlers = {
      onclick: (e) => {
        if (e.detail > 1) return;
        selectBot(b.id);
      },
      ondblclick: () => startRename(b.id, parts),
      oncontextmenu: (e) => {
        e.preventDefault();
        botMenu(S.bots.get(b.id), e.clientX, e.clientY);
      },
      onkeydown: (e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          selectBot(b.id);
        }
      },
      onpointermove: (e) => {
        if (av._av && av._av.lookAt) {
          const r = av.getBoundingClientRect();
          if (!r.width) return;
          const nx = clamp((e.clientX - (r.left + r.width / 2)) / (r.width * 2), -1, 1);
          const ny = clamp((e.clientY - (r.top + r.height / 2)) / (r.height * 2), -1, 1);
          try {
            av._av.lookAt(nx, ny);
          } catch {}
        }
      },
      onpointerleave: () => {
        if (av._av && av._av.lookAt) {
          try {
            av._av.lookAt(null);
          } catch {}
        }
      },
    };
    if (layout === 'tile') {
      parts.name = h('span', { class: 'tile-name' });
      el = h('div', Object.assign({ class: 'tile', role: 'listitem', tabindex: '-1' }, handlers), h('span', { class: 'tile-av' }, av, badge), parts.name);
    } else {
      parts.name = h('span', { class: 'row-name' });
      parts.preview = h('span', { class: 'row-preview' });
      parts.dot = h('span', { class: 'row-dot' });
      parts.kbd = h('span', { class: 'row-kbd' });
      parts.more = h(
        'button',
        {
          class: 'row-more',
          'aria-label': 'Bot actions',
          tabindex: '-1',
          onclick: (e) => {
            e.stopPropagation();
            const r = e.currentTarget.getBoundingClientRect();
            botMenu(S.bots.get(b.id), r.left, r.bottom + 4);
          },
          ondblclick: (e) => e.stopPropagation(),
        },
        icon('more', 16)
      );
      el = h(
        'div',
        Object.assign({ class: 'row-item', role: 'listitem', tabindex: '-1' }, handlers),
        h('span', { class: 'row-av' }, av, badge),
        h('span', { class: 'row-body' }, parts.name, parts.preview),
        parts.dot,
        parts.kbd,
        parts.more
      );
    }
    c = { el, parts, layout };
    rowCache.set(key, c);
  }
  updateRowEl(c, b);
  return c.el;
}

function updateRowEl(c, b) {
  const { el, parts, layout } = c;
  const app = $('#app');
  const active = b.id === S.current;
  const waiting = isWaiting(b);
  const unread = !active && b.unread > 0;
  el.classList.toggle('active', active);
  el.setAttribute('aria-current', active ? 'page' : 'false');
  el.setAttribute('aria-label', b.name + (b.main ? ', Main Bot' : '') + (b.running ? ', Working' : '') + (unread ? ', Unread activity' : ''));
  el.tabIndex = active ? 0 : -1;
  el.classList.toggle('has-dot', unread || waiting);
  parts.badge.classList.toggle('warn', waiting);
  parts.badge.hidden = !(unread || waiting);
  if (!parts.renaming && parts.name.textContent !== b.name) parts.name.textContent = b.name;
  el.title = layout === 'tile' || app.classList.contains('rail') ? b.name : '';
  syncAvatar(parts.av, b, layout === 'tile' ? 60 : 36, { live: true, state: botState(b), badge: b.main ? 'main' : null });
  if (layout === 'row') {
    const p = previewOf(b);
    const key = (p.warn ? 'w:' : '') + (p.draft != null ? 'd:' + p.draft : p.text);
    if (parts.previewKey !== key) {
      parts.previewKey = key;
      parts.preview.textContent = '';
      parts.preview.classList.toggle('warn', !!p.warn);
      if (p.draft != null) parts.preview.append(h('span', { class: 'draft-label' }, 'Draft:'), ' ' + p.draft);
      else parts.preview.textContent = p.text;
    }
    parts.dot.hidden = !(unread || waiting);
    parts.dot.classList.toggle('warn', waiting);
    parts.dot.setAttribute('aria-label', waiting ? 'Needs attention' : 'Unread activity');
  }
}

// Make `parent` hold exactly `want`, in order, without detaching nodes that stay.
export function reconcile(parent, want) {
  const keep = new Set(want);
  for (const el of Array.from(parent.children)) if (!keep.has(el)) el.remove();
  want.forEach((el, i) => {
    if (parent.children[i] !== el) parent.insertBefore(el, parent.children[i] || null);
  });
}

let tilesEl = null;
let pinDivider = null;
let hiddenHead = null;

export function renderSidebar() {
  const list = $('#botList');
  const all = sortedBots();
  const pins = pinnedIds();
  const vis = all.filter((b) => !b.hidden && !pins.includes(b.id));
  const hid = all.filter((b) => b.hidden);
  const want = [];
  const used = new Set();
  if (pins.length) {
    if (!tilesEl) tilesEl = h('div', { class: 'tiles', role: 'list', 'aria-label': 'Pinned' });
    const tiles = pins.map((id) => {
      used.add('tile:' + id);
      return botRowEl(S.bots.get(id), 'tile');
    });
    reconcile(tilesEl, tiles);
    tilesEl.style.maxWidth = pins.length < 3 ? pins.length * 99 - 4 + 'px' : '';
    want.push(tilesEl);
    if (!pinDivider) pinDivider = h('div', { class: 'pinned-divider' });
    want.push(pinDivider);
  }
  if (!all.length) want.push(h('div', { class: 'sb-empty' }, 'No saved Bots yet'));
  vis.forEach((b, i) => {
    used.add('row:' + b.id);
    const el = botRowEl(b, 'row');
    const c = rowCache.get('row:' + b.id);
    const n = pins.length + i + 1;
    const kbd = n <= 9 ? MOD + n : '';
    if (c.parts.kbd.textContent !== kbd) c.parts.kbd.textContent = kbd;
    want.push(el);
  });
  if (hid.length) {
    if (!hiddenHead) {
      hiddenHead = h('button', {
        class: 'sec-head',
        onclick: () => {
          S.hiddenOpen = !S.hiddenOpen;
          renderSidebar();
        },
      });
    }
    hiddenHead.textContent = '';
    hiddenHead.classList.toggle('open', S.hiddenOpen);
    hiddenHead.setAttribute('aria-expanded', S.hiddenOpen ? 'true' : 'false');
    hiddenHead.append(h('span', null, 'Hidden'), h('span', { class: 'sec-count' }, h('span', { class: 'num' }, String(hid.length)), icon('chevronRight', 12, '', 2.2)));
    want.push(hiddenHead);
    if (S.hiddenOpen) {
      for (const b of hid) {
        used.add('row:' + b.id);
        const el = botRowEl(b, 'row');
        rowCache.get('row:' + b.id).parts.kbd.textContent = '';
        want.push(el);
      }
    }
  }
  reconcile(list, want);
  for (const [k] of rowCache) if (!used.has(k)) rowCache.delete(k);
  updateBadge();
}

export function startRename(id, parts) {
  const b = S.bots.get(id);
  if (!b || parts.renaming) return;
  parts.renaming = true;
  const inp = h('input', { class: 'rename-input', value: b.name, maxlength: '60', 'aria-label': 'Rename Bot' });
  parts.name.textContent = '';
  parts.name.append(inp);
  inp.focus();
  inp.select();
  let done = false;
  const finish = async (save) => {
    if (done) return;
    done = true;
    parts.renaming = false;
    const v = inp.value.trim();
    parts.name.textContent = b.name;
    if (save && v && v !== b.name) await patchBot(b.id, { name: v });
    renderSidebar();
  };
  inp.addEventListener('keydown', (e) => {
    e.stopPropagation();
    if (e.key === 'Enter') finish(true);
    else if (e.key === 'Escape') finish(false);
  });
  inp.addEventListener('blur', () => finish(true));
  inp.addEventListener('click', (e) => e.stopPropagation());
  inp.addEventListener('dblclick', (e) => e.stopPropagation());
}

export function botMenu(b, x, y) {
  if (!b) return;
  const app = $('#app');
  const pinned = !!b.pinned && !b.hidden;
  if (isGroup(b)) {
    showMenu(
      [
        { label: pinned ? 'Unpin' : 'Pin', icon: pinned ? 'pinOff' : 'pin', action: () => togglePin(b) },
        b.unread > 0 ? { label: 'Mark as Read', icon: 'bell', action: () => markRead(b) } : b.id !== S.current && { label: 'Mark as Unread', icon: 'bell', action: () => markUnread(b) },
        '-',
        {
          label: 'Group settings',
          icon: 'pencil',
          action: () => {
            selectBot(b.id);
            setPanel(true, { focusName: true });
          },
        },
        '-',
        { label: 'Delete group chat', icon: 'trash', danger: true, action: () => deleteBot(b) },
      ],
      x,
      y
    );
    return;
  }
  const rename = () => {
    const c = rowCache.get((pinned ? 'tile:' : 'row:') + b.id);
    if (c && c.layout === 'row' && !app.classList.contains('rail')) startRename(b.id, c.parts);
    else {
      selectBot(b.id);
      setPanel(true, { focusName: true });
    }
  };
  showMenu(
    [
      !b.hidden && { label: pinned ? 'Unpin' : 'Pin', icon: pinned ? 'pinOff' : 'pin', action: () => togglePin(b) },
      b.unread > 0 ? { label: 'Mark as Read', icon: 'bell', action: () => markRead(b) } : b.id !== S.current && { label: 'Mark as Unread', icon: 'bell', action: () => markUnread(b) },
      '-',
      { label: 'Rename Bot', icon: 'pencil', action: rename },
      '-',
      b.conversation_id && { label: 'Copy chat ID', icon: 'copy', action: () => copyText(b.conversation_id, 'Chat ID copied') },
      b.conversation_id && '-',
      { label: b.hidden ? 'Show in sidebar' : 'Hide in sidebar', icon: b.hidden ? 'eye' : 'eyeOff', action: () => setHidden(b, !b.hidden) },
      b.main
        ? { label: 'Pick another main Bot', icon: 'refresh', action: () => choosePrimaryBot(b) }
        : { label: 'Delete', icon: 'trash', danger: true, action: () => deleteBot(b) },
    ],
    x,
    y
  );
}

export function choosePrimaryBot(current) {
  let pick = current ? current.id : null;
  let q = '';
  const list = h('div', { class: 'radio-list', role: 'radiogroup', 'aria-label': 'Bots' });
  const search = h('input', { class: 'field', placeholder: 'Search Bots', 'aria-label': 'Search Bots', spellcheck: 'false' });
  const err = h('div', { class: 'dialog-error', role: 'alert', hidden: true });
  const okBtn = h('button', { class: 'btn primary', onclick: confirm }, 'Confirm');
  function paint() {
    list.textContent = '';
    const bots = sortedBots().filter((b) => !isGroup(b) && (!q || b.name.toLowerCase().includes(q)));
    if (!bots.length) list.append(h('div', { class: 'p-empty' }, `No matches for “${search.value.trim()}”`));
    for (const b of bots) {
      const on = pick === b.id;
      list.append(
        h(
          'button',
          {
            class: 'radio-item' + (on ? ' on' : ''),
            role: 'radio',
            'aria-checked': on ? 'true' : 'false',
            onclick: () => {
              pick = b.id;
              paint();
            },
          },
          avatar(b, 28),
          h('span', { class: 'radio-item-name' }, b.name),
          h('span', { class: 'radio-dot' })
        )
      );
    }
    okBtn.disabled = !pick || (current && pick === current.id);
  }
  search.addEventListener('input', () => {
    q = search.value.trim().toLowerCase();
    paint();
  });
  async function confirm() {
    if (!pick) return;
    okBtn.disabled = true;
    err.hidden = true;
    try {
      await api(`/api/bots/${pick}/make-main`, { method: 'POST' });
      for (const b of S.bots.values()) b.main = b.id === pick;
      renderSidebar();
      close();
    } catch {
      err.textContent = 'Couldn’t set the primary Bot';
      err.hidden = false;
      okBtn.disabled = false;
    }
  }
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Pick your main Bot' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'Pick your main Bot'),
    h('p', { class: 'dialog-body' }, 'The Bot you talk to first. It works on its own schedule and passes tasks to your other Bots.'),
    h('div', { style: 'margin-top:14px' }, search),
    list,
    err,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => close() }, 'Cancel'), okBtn)
  );
  const close = openModal(box);
  paint();
  setTimeout(() => search.focus(), 40);
}

export async function togglePin(b) {
  const pin = !b.pinned;
  const order = (Array.isArray(S.prefs.pinOrder) ? S.prefs.pinOrder : []).filter((id) => id !== b.id && S.bots.has(id));
  if (pin) order.push(b.id);
  S.prefs.pinOrder = order;
  savePrefs();
  b.pinned = pin;
  renderSidebar();
  const nb = await patchBot(b.id, { pinned: pin });
  if (!nb) {
    b.pinned = !pin;
    renderSidebar();
  }
}

export function migratePins() {
  const old = Array.isArray(S.prefs.pinned) ? S.prefs.pinned : null;
  if (!old) return;
  delete S.prefs.pinned;
  S.prefs.pinOrder = old.filter((id) => S.bots.has(id));
  savePrefs();
  for (const id of S.prefs.pinOrder) {
    const b = S.bots.get(id);
    if (b && !b.pinned) {
      b.pinned = true;
      api(`/api/bots/${id}`, { method: 'PATCH', body: { pinned: true } }).catch(() => {});
    }
  }
}

export async function markRead(b) {
  b.unread = 0;
  renderSidebar();
  api(`/api/bots/${b.id}/read`, { method: 'POST' }).catch(() => {});
}

export async function markUnread(b) {
  b.unread = 1;
  renderSidebar();
  api(`/api/bots/${b.id}/unread`, { method: 'POST' }).catch(() => {});
}

export const markReadSoon = debounce(() => {
  const b = curBot();
  if (!b || !(b.unread > 0) || document.hidden || !document.hasFocus()) return;
  b.unread = 0;
  renderSidebar();
  api(`/api/bots/${b.id}/read`, { method: 'POST' }).catch(() => {});
}, 300);

export async function patchBot(id, body) {
  try {
    const nb = await api(`/api/bots/${id}`, { method: 'PATCH', body });
    if (nb && nb.id) {
      const prev = S.bots.get(nb.id);
      S.bots.set(nb.id, nb);
      trackRun(nb, prev);
      renderSidebar();
      if (nb.id === S.current) {
        renderChatHeader();
        applyTint();
        updateComposer();
        scheduleRender();
        if (S.panelOpen) refreshPanelBot();
      }
    }
    return nb;
  } catch (e) {
    fail(e);
    return null;
  }
}

export async function setHidden(b, hidden) {
  const nb = await patchBot(b.id, { hidden });
  if (nb) toast(hidden ? `${b.name} is hidden` : `${b.name} is back in your sidebar`);
}

export async function resetBot(b) {
  const ok = await confirmDialog({
    title: 'Clear this chat and start over?',
    body: "The conversation history starts over. The Bot's memory, files, routines, and settings are kept.",
    confirmText: 'Reset',
    danger: true,
  });
  if (!ok) return;
  try {
    await api(`/api/bots/${b.id}/reset`, { method: 'POST' });
    S.msgs.set(b.id, []);
    S.hasMore.set(b.id, false);
    if (S.current === b.id) renderMessages(true);
  } catch (e) {
    fail(e);
  }
}

export async function deleteBot(b) {
  if (b.main) return choosePrimaryBot(b);
  const ok = await confirmDialog({
    title: `Delete “${b.name}”`,
    body: isGroup(b)
      ? "This deletes the group chat and its messages. The Bots and their own chats stay. This can't be undone."
      : "This permanently deletes the Bot and its chat history. This can't be undone.",
    confirmText: 'Delete',
    danger: true,
  });
  if (!ok) return;
  try {
    await api(`/api/bots/${b.id}`, { method: 'DELETE' });
    onEvent({ type: 'bot.deleted', bot_id: b.id });
  } catch {
    toast(`Couldn’t delete “${b.name}”`, 'error');
  }
}
