// Chat selection, message loading, transcript rendering, bubbles, reactions, replies, markdown, and attachments.

import { $, S, TAURI, WORK_PHRASES, curBot, debounce, fmtBytes, fmtElapsed, fmtTime, h, icon, isAbortError, isGroup, isMac, isPhone, latestTask, noPictures, ownerOf, sameDay, spinner, timeLabel } from './state.js';
import { applyTint, avatar, botState, closeMenu, hasOpenMenu, inkOf, lookOf, menuAt, openModal, pokeAvatar, showMenu, syncAvatar, toast } from './ui.js';
import { api, fail, fileUrl, maybeNotify, savePrefs } from './net.js';
import { markReadSoon, reconcile, renderSidebar } from './sidebar.js';
import { approvalAnswers, approvalCard, calendarCard, errorActions, eventLine, formCard, isLastError, mentionify, openWidget, queuedRow, relayRow, toolView, vizCard, widgetCard } from './cards.js';
import { renderAttachRow, updateComposer } from './composer.js';
import { memberNames, openNewBot, openTemplates, renderPanel } from './panel.js';
import { openScreen, renderScreenBtn } from './screen.js';
import { attachmentMsg, extOf, fileCard, fillBotBubble, imageRow, isImage, mdBlock, openLightbox, saveFile } from './media.js';

export { extOf, isImage, mdBlock, openLightbox, saveFile };

const HOLD_MS = 1200;

// ───────────────────────────── drafts & chat selection ─────────────────────────────
export function loadDraftStore() {
  try {
    const raw = JSON.parse(localStorage.getItem('obot.drafts') || '{}');
    for (const k in raw) if (raw[k]) S.drafts.set(k, { text: raw[k], pending: [] });
  } catch {}
}

const persistDrafts = debounce(() => {
  const o = {};
  for (const [k, v] of S.drafts) if (v.text) o[k] = v.text;
  try {
    localStorage.setItem('obot.drafts', JSON.stringify(o));
  } catch {}
}, 500);

export function saveDraft() {
  const b = curBot();
  if (!b) return;
  const input = $('#input');
  if (input.value || S.pending.length) S.drafts.set(b.id, { text: input.value, pending: S.pending });
  else S.drafts.delete(b.id);
  persistDrafts();
}

export function restoreDraft() {
  const input = $('#input');
  const d = S.current && S.drafts.get(S.current);
  input.value = d ? d.text : '';
  S.pending = d ? d.pending || [] : [];
  S.composerExpanded = false;
  renderAttachRow();
  renderReplyRow();
  updateComposer();
}

export async function selectBot(id, { focus = true } = {}) {
  if (!S.bots.has(id)) return;
  if (S.current !== id) {
    saveDraft();
    S.current = id;
    S.prefs.lastBotId = id;
    savePrefs();
    restoreDraft();
    S.nodes.clear();
    S.seps.clear();
    S.newCount = 0;
    S.newDiv = null;
    S.initialRender = true;
    const b = S.bots.get(id);
    if (b.unread > 0) S.newDiv = { botId: id, unread: b.unread, msgId: null };
  }
  renderSidebar();
  applyTint();
  renderChat();
  if (S.panelOpen) renderPanel();
  $('#app').classList.remove('sidebar-open');
  if (focus && !isPhone()) $('#input').focus({ preventScroll: true });
  if (!S.msgs.has(id)) {
    await loadMessages(id);
    if (S.current === id) renderMessages(true);
  }
  markReadSoon();
}

// Loads one page of a chat (200 messages). Uses latestTask() so stale newest-page loads never overwrite.
export async function loadMessages(id, before) {
  const limit = 200;
  const url = `/api/bots/${id}/messages?limit=${limit}${before ? '&before=' + before : ''}`;
  if (before) {
    if (S.loading.has(id)) return false;
    S.loading.add(id);
    try {
      const list = (await api(url)) || [];
      const cur = S.msgs.get(id);
      const oldest = cur && cur.find((m) => !m._tmp);
      if (!oldest || oldest.created_at !== before) return false;
      const ids = new Set(cur.map((m) => m.id));
      S.msgs.set(id, [...list.filter((m) => !ids.has(m.id)), ...cur]);
      S.hasMore.set(id, list.length >= limit);
      return true;
    } catch (e) {
      fail(e);
      return false;
    } finally {
      S.loading.delete(id);
    }
  }
  const task = latestTask('messages:' + id);
  const had = new Set((S.msgs.get(id) || []).map((m) => m.id));
  try {
    const list = (await api(url, { signal: task.signal })) || [];
    if (!task.current()) return;
    const cur = S.msgs.get(id) || [];
    const real = cur.filter((m) => !m._tmp);
    const ids = new Set(list.map((m) => m.id));
    const first = list.length ? list[0].created_at : 0;
    const joins = list.length >= limit && real.length > 0 && real[real.length - 1].created_at >= first;
    const older = joins ? real.filter((m) => m.created_at < first && !ids.has(m.id)) : [];
    const arrived = real.filter((m) => !ids.has(m.id) && !had.has(m.id));
    const sent = new Set(list.filter((m) => m.role === 'user').map((m) => m.text));
    const sending = cur.filter((m) => m._tmp && !sent.has(m.text));
    S.msgs.set(id, [...older, ...list, ...arrived, ...sending]);
    if (!older.length) S.hasMore.set(id, list.length >= limit);
  } catch (e) {
    if (!task.current() || isAbortError(e)) return;
    if (!S.msgs.has(id)) S.msgs.set(id, []);
    fail(e);
  }
}

export function renderChat() {
  renderChatHeader();
  renderMessages(true);
  updateComposer();
}

let islandAv = null;
export function renderChatHeader() {
  const pill = $('#island');
  const b = curBot();
  if (!b) {
    pill.hidden = true;
    return;
  }
  pill.hidden = false;
  if (!islandAv) {
    islandAv = h('span', { class: 'av', style: { width: '24px', height: '24px' } });
    islandAv._size = 24;
    pill.append(islandAv, h('span', { class: 'island-name' }), h('span', { class: 'island-chev' }, icon('chevronRight', 12, '', 2.6)));
  }
  syncAvatar(islandAv, b, 24);
  const nm = $('.island-name', pill);
  if (nm.textContent !== b.name) nm.textContent = b.name;
  pill.title = b.name;
  pill.setAttribute('aria-expanded', S.panelOpen ? 'true' : 'false');
  pill.dataset.tip = isGroup(b) ? 'Group settings' : 'Bot settings';
  pill.dataset.kbd = isMac ? '⌘⇧,' : 'Ctrl+Shift+,';
  renderScreenBtn();
}

// ───────────────────────────── transcript scrolling & rendering ─────────────────────────────
const distFromBottom = () => {
  const msgsEl = $('#messages');
  return msgsEl.scrollHeight - msgsEl.scrollTop - msgsEl.clientHeight;
};

export function scrollBottom(smooth) {
  const msgsEl = $('#messages');
  msgsEl.scrollTo({ top: msgsEl.scrollHeight, behavior: smooth ? 'smooth' : 'auto' });
  S.pinned = true;
  S.newCount = 0;
  updateJump();
}

export function updateJump() {
  const d = distFromBottom();
  const pill = $('#newPill');
  const btn = $('#toBottom');
  if (d < 8) S.newCount = 0;
  pill.hidden = !(S.newCount > 0);
  if (!pill.hidden) {
    pill.textContent = '';
    pill.append(icon('arrowDown', 20), h('span', null, S.newCount === 1 ? 'New message' : `${S.newCount} new messages`));
    pill.append(
      h(
        'button',
        {
          class: 'x',
          'aria-label': 'Hide the new messages notice',
          onclick: (e) => {
            e.stopPropagation();
            S.newCount = 0;
            updateJump();
          },
        },
        icon('x', 12, '', 2.4)
      )
    );
  }
  btn.hidden = !pill.hidden || d <= 80 || !curBot();
}

const maybeLoadOlder = debounce(async () => {
  const msgsEl = $('#messages');
  const b = curBot();
  if (!b || msgsEl.scrollTop > 120 || !S.hasMore.get(b.id) || S.loading.has(b.id)) return;
  const oldest = (S.msgs.get(b.id) || []).find((m) => !m._tmp);
  if (!oldest) return;
  const load = loadMessages(b.id, oldest.created_at);
  renderMessages(false);
  const added = await load;
  if (S.current !== b.id) return;
  keepPlace(() => renderMessages(false));
  if (added) maybeLoadOlder();
}, 120);

export function bindTranscriptEvents() {
  const msgsEl = $('#messages');
  new ResizeObserver(() => {
    if (S.pinned) msgsEl.scrollTop = msgsEl.scrollHeight;
  }).observe(msgsEl);
  let lastBox = '';
  msgsEl.addEventListener('scroll', () => {
    if (hasOpenMenu() && document.querySelector('.menu .react-box')) closeMenu();
    const box = msgsEl.clientWidth + 'x' + msgsEl.clientHeight;
    if (box === lastBox) S.pinned = distFromBottom() < 8;
    else if (S.pinned) msgsEl.scrollTop = msgsEl.scrollHeight;
    lastBox = box;
    updateJump();
    maybeLoadOlder();
  });
  setInterval(tickActivity, 1000);
}

// Redraw without moving what the reader is looking at.
export function keepPlace(draw) {
  const msgsEl = $('#messages');
  const colEl = $('#msgInner');
  let anchor = null;
  let y = 0;
  if (!S.pinned && distFromBottom() >= 8) {
    const top = msgsEl.getBoundingClientRect().top;
    for (const el of colEl.children) {
      if (!el.classList.contains('row')) continue;
      const r = el.getBoundingClientRect();
      if (r.bottom > top) {
        anchor = el;
        y = r.top;
        break;
      }
    }
  }
  draw();
  if (anchor && anchor.isConnected) msgsEl.scrollTop += anchor.getBoundingClientRect().top - y;
}

export const isShown = (m) => (m.role === 'tool' || m.role === 'note' ? S.prefs.showTools === true : true);
const speakerOf = (role) => (role === 'user' ? 'user' : role === 'event' || role === 'system' || role === 'relay' ? 'center' : 'bot');

function sigOf(m) {
  const meta = m.meta || {};
  return [
    m.role,
    m.status,
    m.text ? m.text.length : 0,
    m.html ? m.html.length : 0,
    meta.answer == null ? '' : meta.answer,
    m._tmp ? 1 : 0,
    (m.role === 'tool' || m.role === 'relay') && S.expanded.has(m.id) ? 1 : 0,
    m.role === 'approval' ? (approvalAnswers.get(meta.approval_id) || '') + (meta.where && meta.where.open && S.thisComputer ? ':here' : '') : '',
    reactionsOf(m).map((r) => r.emoji + r.by).join(','),
  ].join('|');
}

let renderQueued = false;
export function scheduleRender() {
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    renderMessages(false);
  });
}

let emptyEl = null;
let olderEl = null;

function olderRow(loading) {
  if (!olderEl) olderEl = h('div', { class: 'load-older' });
  if (olderEl._loading !== loading) {
    olderEl._loading = loading;
    olderEl.textContent = '';
    if (loading) olderEl.append(spinner('lg'));
  }
  return olderEl;
}

export function renderMessages(toBottom) {
  const msgsEl = $('#messages');
  const colEl = $('#msgInner');
  const b = curBot();
  const wasPinned = S.pinned || distFromBottom() < 8;
  if (!b) {
    colEl.textContent = '';
    S.nodes.clear();
    colEl.append(noBotState());
    updateJump();
    return;
  }
  const list = S.msgs.get(b.id);
  if (!list) {
    reconcile(colEl, [h('div', { class: 'tx-spacer' }), olderRow(true)]);
    return;
  }
  const shown = list.filter(isShown);
  const want = [h('div', { class: 'tx-spacer' })];
  want[0] = colEl.firstElementChild && colEl.firstElementChild.classList.contains('tx-spacer') ? colEl.firstElementChild : want[0];
  const act = activityFor(b, list);
  if (!shown.length && !act && !S.hasMore.get(b.id)) {
    if (!emptyEl || emptyEl._bot !== b.id) emptyEl = emptyChat(b);
    reconcile(colEl, [emptyEl]);
    S.nodes.clear();
    updateJump();
    return;
  }
  if (S.hasMore.get(b.id)) want.push(olderRow(S.loading.has(b.id)));
  if (S.newDiv && S.newDiv.botId === b.id && !S.newDiv.msgId && S.newDiv.unread > 0) {
    let n = 0;
    for (let i = shown.length - 1; i >= 0; i--) {
      if (shown[i].role === 'user') break;
      n++;
      if (n >= S.newDiv.unread) {
        S.newDiv.msgId = shown[i].id;
        break;
      }
    }
    if (!S.newDiv.msgId && n > 0) S.newDiv.msgId = shown[shown.length - n].id;
  }
  const seen = new Set();
  let prev = null;
  for (const m of shown) {
    if (!prev || m.created_at - prev.created_at >= 15 * 60 * 1000 || !sameDay(prev.created_at, m.created_at)) {
      const key = 't:' + m.id;
      let sep = S.seps.get(key);
      if (!sep) {
        sep = h('div', { class: 'tsep', role: 'separator' }, timeLabel(m.created_at));
        S.seps.set(key, sep);
      }
      want.push(sep);
    }
    if (S.newDiv && S.newDiv.botId === b.id && S.newDiv.msgId === m.id) {
      let nd = S.seps.get('new');
      if (!nd) {
        nd = h('div', { class: 'newdiv', role: 'separator', 'aria-label': 'New messages' }, h('span', null, 'New'));
        S.seps.set('new', nd);
      }
      want.push(nd);
    }
    want.push(rowFor(m));
    seen.add(m.id);
    prev = m;
  }
  if (act) want.push(act);
  reconcile(colEl, want);
  for (const id of [...S.nodes.keys()]) if (!seen.has(id)) S.nodes.delete(id);
  regroup();
  S.initialRender = false;
  if (toBottom || wasPinned) {
    msgsEl.scrollTop = msgsEl.scrollHeight;
    S.pinned = true;
    if (toBottom) requestAnimationFrame(() => (msgsEl.scrollTop = msgsEl.scrollHeight));
  }
  updateJump();
  if (S.hasMore.get(b.id) && msgsEl.scrollTop <= 120) maybeLoadOlder();
}

function rowFor(m) {
  const sig = sigOf(m);
  const c = S.nodes.get(m.id);
  if (c && c.sig === sig) return c.el;
  if (c && m.role === 'bot' && c.role === 'bot') {
    const bubble = $('.bubble', c.el);
    if (bubble) {
      fillBotBubble(bubble, m);
      const w = bubble.closest('.bwrap');
      if (w) paintPills(w, m);
      c.el.classList.toggle('reacted', reactionsOf(m).length > 0);
      c.sig = sig;
      return c.el;
    }
  }
  const el = msgNode(m);
  if (!c && !S.initialRender) {
    el.classList.add('enter');
    const done = (e) => {
      if (e.target !== el || e.animationName !== 'row-in') return;
      el.classList.remove('enter');
      el.removeEventListener('animationend', done);
    };
    el.addEventListener('animationend', done);
  }
  if (c) el.className = el.className + (c.el.classList.contains('gs') ? ' gs' : '');
  S.nodes.set(m.id, { el, sig, role: m.role });
  return el;
}

function regroup() {
  const colEl = $('#msgInner');
  const rows = Array.from(colEl.children);
  for (let i = 0; i < rows.length; i++) {
    const n = rows[i];
    const sp = n.dataset.speaker;
    if (!sp) continue;
    const p = rows[i - 1];
    const nx = rows[i + 1];
    const pSp = p && p.dataset.speaker;
    const nSp = nx && nx.dataset.speaker;
    n.classList.toggle('gs', !!(pSp && pSp !== sp && sp !== 'center'));
    if (n.classList.contains('grp')) {
      n.classList.toggle('run-first', pSp !== sp);
      n.classList.toggle('run-last', nSp !== sp);
    }
    const bubble = n.querySelector(':scope > .stack > .bwrap:last-child > .bubble, :scope > .gcol > .stack > .bwrap:last-child > .bubble');
    const firstBubble = n.querySelector(':scope > .stack > .bwrap:first-child > .bubble, :scope > .gcol > .stack > .bwrap:first-child > .bubble');
    if (firstBubble) firstBubble.classList.toggle('cp', !!(pSp === sp && sp !== 'center' && p.dataset.bubbleEnd === '1'));
    if (bubble) bubble.classList.toggle('cn', !!(nSp === sp && sp !== 'center' && nx.dataset.bubbleStart === '1'));
  }
}

// ───────────────────────────── activity line ─────────────────────────────
let actEl = null;

function activityFor(b, list) {
  if (!b.running) return null;
  const last = list[list.length - 1];
  const helping = !!(b.activity && b.activity.helpers && b.activity.helpers.length);
  if (!helping && last && last.role === 'approval' && last.status === 'pending') return null;
  if (!helping && last && (last.role === 'widget' || last.role === 'form') && openWidget(list)) return null;
  if (!actEl) {
    const av = h('span', { class: 'av', style: { width: '28px', height: '28px' } });
    av._size = 28;
    av.addEventListener('click', () => pokeAvatar(av));
    const phrase = h('span', { class: 'act-phrase shimmer' });
    const elapsed = h('span', { class: 'act-elapsed' });
    actEl = h(
      'div',
      { class: 'row bot', 'data-speaker': 'bot', 'data-bubble-start': '1', role: 'status' },
      h('div', { class: 'activity' }, av, h('span', { class: 'act-text' }, phrase, elapsed))
    );
    const watch = h('button', { class: 'act-watch', hidden: true, 'data-tip': 'Watch its screen', onclick: () => openScreen(actEl._bot) }, icon('monitor', 13, '', 2), 'Watch');
    $('.activity', actEl).append(watch);
    const helpers = h('div', { class: 'act-helpers', hidden: true });
    actEl.append(helpers);
    actEl._parts = { av, phrase, elapsed, watch, helpers };
  }
  const { av, phrase, watch } = actEl._parts;
  actEl._bot = b.id;
  syncHelpers(actEl._parts.helpers, (b.activity && b.activity.helpers) || []);
  watch.hidden = !(b.activity && b.activity.kind === 'on_its_computer');
  if (av._bot !== b.id) {
    av._bot = b.id;
    av._look = null;
    phrase.textContent = '';
    phrase._at = 0;
  }
  const working = isGroup(b) && b.activity && Array.isArray(b.activity.members) ? Object.assign({}, b, { members: b.activity.members }) : b;
  syncAvatar(av, working, 28, { live: true, state: botState(b) });
  const start = S.runStart.get(b.id) || Date.now();
  const text = (b.activity && b.activity.label) || WORK_PHRASES[Math.floor(start / 1000) % WORK_PHRASES.length];
  setPhrase(phrase, text);
  tickActivity();
  return actEl;
}

function syncHelpers(box, list) {
  const key = JSON.stringify(list);
  if (box._key === key) return;
  box._key = key;
  box.hidden = !list.length;
  box.replaceChildren(
    ...list.map((x) => {
      const working = x.state === 'working';
      const note = working ? x.step || 'Working' : x.state === 'done' ? 'Finished' : x.state === 'failed' ? 'Failed' : 'Stopped';
      return h(
        'div',
        { class: 'act-helper ' + x.state },
        working ? spinner('xs') : icon(x.state === 'done' ? 'check' : 'x', 12, '', 2.2),
        h('span', { class: 'act-helper-name' }, x.name || 'Helper'),
        h('span', { class: 'act-helper-step' }, note)
      );
    })
  );
}

function setPhrase(phrase, text) {
  phrase._want = text;
  if (phrase.textContent === text) return;
  const wait = (phrase._at || 0) + HOLD_MS - Date.now();
  if (phrase.textContent && wait > 0) {
    if (!phrase._t) {
      phrase._t = setTimeout(() => {
        phrase._t = null;
        setPhrase(phrase, phrase._want);
      }, wait);
    }
    return;
  }
  const had = !!phrase.textContent;
  phrase.textContent = text;
  phrase._at = Date.now();
  if (had) {
    phrase.classList.remove('swap');
    void phrase.offsetWidth;
    phrase.classList.add('swap');
  }
}

function tickActivity() {
  if (!actEl || !actEl.isConnected) return;
  const b = curBot();
  if (!b) return;
  const start = S.runStart.get(b.id);
  const ms = start ? Date.now() - start : 0;
  actEl._parts.elapsed.textContent = ms >= 5000 ? ` · ${fmtElapsed(ms)}` : '';
}

function noBotState() {
  return h(
    'div',
    { class: 'empty-chat' },
    avatar({ id: 'new', shape: 'ball', color: 'violet' }, 72, { live: true }),
    h('div', { class: 'empty-name' }, 'Create your first Bot'),
    h('div', { class: 'empty-sub' }, 'Bots are Claude-powered helpers that work on your computer. Each one gets its own folder and remembers your chat.'),
    h('div', { class: 'empty-actions' }, h('button', { class: 'btn primary', onclick: () => openNewBot() }, icon('plus', 15, '', 2), 'New Bot'), h('button', { class: 'btn', onclick: () => openTemplates() }, 'Browse templates'))
  );
}

function emptyChat(b) {
  const av = avatar(b, 72, { live: true, interactive: true });
  av.addEventListener('click', () => pokeAvatar(av));
  const sub = isGroup(b) ? memberNames(b) : 'No messages yet';
  const el = h('div', { class: 'empty-chat', role: 'note' }, av, h('div', { class: 'empty-name' }, b.name), h('div', { class: 'empty-sub' }, sub));
  el._bot = b.id;
  return el;
}

// ───────────────────────────── message rows & bubbles ─────────────────────────────
const EMOJI_ONLY = /^(?:\p{Extended_Pictographic}(?:️|\p{Emoji_Modifier}|‍\p{Extended_Pictographic})*\s*){1,3}$/u;

function msgNode(m) {
  const sp = speakerOf(m.role);
  const wrap = h('div', { class: 'row ' + sp, 'data-speaker': sp, 'data-id': m.id, 'data-role': m.role });
  const stack = h('div', { class: 'stack' });
  wrap.append(stack);
  let bubbleStart = false;
  let bubbleEnd = false;
  const title = m.created_at ? fmtTime(m.created_at) : null;
  switch (m.role) {
    case 'user': {
      const rt = m.meta && m.meta.reply_to;
      if (rt && rt.id) stack.append(h('button', { class: 'quote-pill', 'data-tip': 'Go to the original message', onclick: () => jumpToMessage(rt.id) }, icon('reply', 12, '', 2), h('span', { class: 'qp-who' }, rt.who), h('span', { class: 'qp-text' }, rt.quote)));
      const atts = (m.meta && m.meta.attachments) || [];
      const imgs = atts.filter(isImage);
      const files = atts.filter((a) => !isImage(a));
      if (imgs.length) stack.append(imageRow(imgs));
      for (const f of files) stack.append(fileCard(f));
      if (m.text) {
        const t = m.text;
        const emoji = EMOJI_ONLY.test(t.trim());
        const bubble = h('div', { class: 'bubble user' + (m._tmp ? ' sending' : '') + (emoji ? ' emoji' : !emoji && [...t.trim()].length <= 2 ? ' glyph' : '') }, t);
        stack.append(bwrap(bubble, t, m));
        bubbleEnd = true;
        bubbleStart = !imgs.length && !files.length;
      }
      const qrow = queuedRow(m);
      if (qrow) stack.append(qrow);
      break;
    }
    case 'bot': {
      const emoji = !m.html && EMOJI_ONLY.test((m.text || '').trim());
      const bubble = h('div', { class: 'bubble agent' + (emoji ? ' emoji' : '') });
      fillBotBubble(bubble, m);
      stack.append(bwrap(bubble, null, m));
      bubbleStart = bubbleEnd = true;
      break;
    }
    case 'attachment':
      stack.append(...attachmentMsg(m));
      if (m.text) {
        stack.append(bwrap(h('div', { class: 'bubble agent' }, m.text), m.text, m));
        bubbleEnd = true;
      }
      break;
    case 'widget':
      stack.append(widgetCard(m));
      break;
    case 'form':
      stack.append(formCard(m));
      break;
    case 'visualization':
      stack.append(vizCard(m));
      break;
    case 'approval':
      stack.append(approvalCard(m));
      break;
    case 'calendar':
      stack.append(calendarCard(m));
      break;
    case 'tool':
      stack.append(toolView(m));
      break;
    case 'error':
      stack.append(h('div', { class: 'bwrap' }, h('div', { class: 'bubble err', role: 'alert' }, icon('alert', 15), h('span', null, m.text || 'Something went wrong.'))));
      if (m.meta && Array.isArray(m.meta.actions) && m.meta.actions.length && isLastError(m)) stack.append(errorActions(m));
      break;
    case 'event':
      stack.append(eventLine(m));
      break;
    case 'relay':
      stack.append(relayRow(m));
      break;
    case 'note':
      stack.append(h('div', { class: 'note-line', title }, m.text || ''));
      break;
    default:
      stack.append(h('div', { class: 'event-line', title }, m.text));
  }
  if (bubbleStart) wrap.dataset.bubbleStart = '1';
  if (bubbleEnd) wrap.dataset.bubbleEnd = '1';
  wrap.classList.toggle('reacted', reactionsOf(m).length > 0);
  const speaker = sp === 'bot' && m.meta && m.meta.speaker;
  if (speaker) {
    const who = S.bots.get(speaker) || { id: speaker, name: 'A Bot' };
    wrap.dataset.speaker = 'bot:' + speaker;
    wrap.classList.add('grp');
    wrap.textContent = '';
    wrap.append(
      h('span', { class: 'gav', 'aria-hidden': 'true' }, avatar(who, 22)),
      h('div', { class: 'gcol' }, h('div', { class: 'sender', style: { color: inkOf(lookOf(who).color) } }, who.name), stack)
    );
  }
  return wrap;
}

function bwrap(bubble, copyText, m) {
  const w = h('div', { class: 'bwrap' }, bubble);
  const copy = () => {
    const txt = copyText != null ? copyText : (m && m.text) || bubble.innerText;
    navigator.clipboard.writeText(txt).then(() => toast('Copied'), () => toast('Couldn’t copy', 'error'));
  };
  const real = m && !m._tmp && m.id && !String(m.id).startsWith('tmp-');
  const bar = h('div', { class: 'hover-bar', role: 'toolbar', 'aria-label': 'Message actions' });
  if (real) {
    bar.append(
      h('button', { class: 'hb-btn', 'aria-label': 'Add reaction', 'data-tip': 'Add reaction', onclick: (e) => menuAt(e.currentTarget, [{ el: reactBar(m) }]) }, icon('smile', 15)),
      h('button', { class: 'hb-btn', 'aria-label': 'More message actions', 'data-tip': 'More', onclick: (e) => menuAt(e.currentTarget, messageMenu(m, copy)) }, icon('more', 15))
    );
    bubble.addEventListener('contextmenu', (e) => {
      if (window.getSelection && String(window.getSelection()).trim()) return;
      e.preventDefault();
      showMenu(messageMenu(m, copy), e.clientX, e.clientY);
    });
    paintPills(w, m);
  } else bar.append(h('button', { class: 'hb-btn', 'aria-label': 'Copy', 'data-tip': 'Copy', onclick: copy }, icon('copy', 15)));
  w.append(bar);
  return w;
}

// ───────────────────────────── reactions and replies ─────────────────────────────
const QUICK_EMOJI = ['👍', '👎', '❤️', '😂', '🎉'];
const MORE_EMOJI = ['😊', '😮', '😢', '🙏', '🔥', '👏', '💯', '✅', '👀', '🤔', '😅', '🥳', '😍', '🙌', '💪', '👌', '🤝', '⭐', '😎', '🤯', '😭', '😬', '🫡', '💡', '🚀', '☕', '🍕', '📌', '❓', '❗'];
const reactionsOf = (m) => (m && m.meta && Array.isArray(m.meta.reactions) ? m.meta.reactions : []);
const mine = (m, e) => reactionsOf(m).some((r) => r.by === 'user' && r.emoji === e);

async function react(m, emoji) {
  const cur = (S.msgs.get(m.bot_id) || []).find((x) => x.id === m.id) || m;
  try {
    const nm = await api(`/api/messages/${m.id}/react`, { method: 'POST', body: { emoji, on: !mine(cur, emoji) } });
    if (nm && nm.id) upsertMessage(nm, false);
  } catch (e) {
    fail(e);
  }
}

function reactBar(m) {
  const cur = () => (S.msgs.get(m.bot_id) || []).find((x) => x.id === m.id) || m;
  const pick = (e) => {
    closeMenu();
    react(m, e);
  };
  const cell = (e) => h('button', { class: 'react-q' + (mine(cur(), e) ? ' on' : ''), 'aria-label': 'React ' + e, onclick: () => pick(e) }, e);
  const bar = h('div', { class: 'react-bar' }, ...QUICK_EMOJI.map(cell));
  const grid = h('div', { class: 'react-grid', hidden: true }, ...MORE_EMOJI.map(cell));
  bar.append(
    h(
      'button',
      {
        class: 'react-q more',
        'aria-label': 'More emoji',
        onclick: (e) => {
          grid.hidden = !grid.hidden;
          e.currentTarget.classList.toggle('on', !grid.hidden);
          const menu = e.currentTarget.closest('.menu');
          const r = menu && menu.getBoundingClientRect();
          if (r && r.bottom > innerHeight - 8) menu.style.top = Math.max(8, innerHeight - r.height - 8) + 'px';
        },
      },
      icon('plus', 14, '', 2)
    )
  );
  return h('div', { class: 'react-box' }, bar, grid);
}

function messageMenu(m, copy) {
  const items = [{ el: reactBar(m) }, '-', { label: 'Reply', icon: 'reply', action: () => startReply(m) }, { label: 'Copy', icon: 'copy', action: copy }];
  if (m && m.created_at) items.push('-', { el: h('div', { class: 'menu-meta' }, fmtTime(m.created_at)) });
  return items;
}

function paintPills(w, m) {
  let box = w.querySelector(':scope > .react-pills');
  const list = reactionsOf(m);
  if (!list.length) {
    if (box) box.remove();
    return;
  }
  if (!box) {
    box = h('div', { class: 'react-pills' });
    w.append(box);
  }
  box.textContent = '';
  const groups = new Map();
  for (const r of list) {
    const g = groups.get(r.emoji) || { emoji: r.emoji, by: [] };
    g.by.push(r.by);
    groups.set(r.emoji, g);
  }
  const all = [...groups.values()].sort((a, b) => b.by.includes('user') - a.by.includes('user') || b.by.length - a.by.length);
  for (const g of all.slice(0, 3)) {
    const names = g.by.map((b) => (b === 'user' ? 'You' : (S.bots.get(b) || {}).name || 'A Bot')).join(', ');
    box.append(
      h(
        'button',
        { class: 'react-pill' + (g.by.includes('user') ? ' on' : ''), 'data-tip': names, 'aria-label': `${g.emoji} from ${names}`, onclick: () => react(m, g.emoji) },
        h('span', { class: 'rp-emoji' }, g.emoji),
        g.by.length > 1 ? h('span', { class: 'rp-count' }, String(g.by.length)) : null
      )
    );
  }
}

function replyInfo(m) {
  const who = m.role === 'user' ? 'You' : (ownerOf(m) || {}).name || 'Bot';
  const quote = noPictures(m.text || (m.meta && m.meta.name) || 'a message').replace(/\s+/g, ' ').replace(/[*`#>]/g, '').replace(/^[-+\s]+/, '').trim();
  return { id: m.id, who, quote: quote.length > 140 ? quote.slice(0, 139) + '…' : quote };
}

export function startReply(m) {
  S.reply = Object.assign({ botId: m.bot_id }, replyInfo(m));
  renderReplyRow();
  updateComposer();
  $('#input').focus();
}

export function cancelReply() {
  S.reply = null;
  renderReplyRow();
  updateComposer();
}

// Unified jump-to-message: accepts either a message id string (in current chat) or a { bot_id, id } search hit.
export async function jumpToMessage(target) {
  let id;
  if (typeof target === 'string') {
    id = target;
  } else if (target && typeof target === 'object') {
    if (target.bot_id && target.bot_id !== S.current) await selectBot(target.bot_id);
    id = target.id;
  } else return;
  const c = S.nodes.get(id);
  if (!c || !c.el.isConnected) {
    if (typeof target === 'string') toast('That message isn’t loaded here');
    return;
  }
  c.el.scrollIntoView({ block: 'center', behavior: 'smooth' });
  c.el.classList.remove('flash');
  void c.el.offsetWidth;
  c.el.classList.add('flash');
  setTimeout(() => c.el.classList.remove('flash'), 2600);
}

export function renderReplyRow() {
  let row = $('#replyRow');
  if (!row) {
    row = h('div', { class: 'c-reply', id: 'replyRow', hidden: true });
    $('#cContent').insertBefore(row, $('#attachRow'));
  }
  const r = S.reply && S.reply.botId === S.current ? S.reply : null;
  row.hidden = !r;
  row.textContent = '';
  if (!r) return;
  row.append(
    h('button', { class: 'c-reply-body', type: 'button', 'data-tip': 'Jump to message', onclick: () => jumpToMessage(r.id) }, icon('reply', 13, '', 2), h('span', { class: 'c-reply-who' }, `Reply to ${r.who}`), h('span', { class: 'c-reply-quote' }, r.quote)),
    h('button', { class: 'pend-x', type: 'button', 'aria-label': 'Cancel reply', onclick: () => cancelReply() }, icon('x', 12, '', 2.4))
  );
}

// ───────────────────────────── incoming messages ─────────────────────────────
export function upsertMessage(m, created) {
  noteForNotify(m, created);
  const list = S.msgs.get(m.bot_id);
  if (!list) return;
  let idx = list.findIndex((x) => x.id === m.id);
  if (idx < 0 && m.role === 'user') {
    const t = list.findIndex((x) => x._tmp && x.text === m.text);
    if (t >= 0) {
      adoptRow(list[t].id, m.id);
      list.splice(t, 1);
      idx = -1;
    }
  }
  idx = list.findIndex((x) => x.id === m.id);
  const isNew = idx < 0;
  if (isNew) {
    let at = list.length;
    while (at > 0 && list[at - 1].created_at > m.created_at && !list[at - 1]._tmp) at--;
    list.splice(at, 0, m);
  } else list[idx] = m;
  if (m.bot_id !== S.current) return;
  if (m.role === 'user' && !m._tmp && S.newDiv) S.newDiv = null;
  if (isNew && m.role !== 'user' && isShown(m) && !S.pinned) S.newCount++;
  if (m.role === 'user' && isNew) S.pinned = true;
  scheduleRender();
}

export function adoptRow(tmpId, id) {
  const c = S.nodes.get(tmpId);
  if (c && !S.nodes.has(id)) {
    S.nodes.delete(tmpId);
    c.el.classList.remove('enter');
    S.nodes.set(id, c);
  }
  const sep = S.seps.get('t:' + tmpId);
  if (sep && !S.seps.has('t:' + id)) {
    S.seps.delete('t:' + tmpId);
    S.seps.set('t:' + id, sep);
  }
}

export function removeMessage(botId, id) {
  const list = S.msgs.get(botId);
  if (!list) return;
  const i = list.findIndex((x) => x.id === id);
  if (i >= 0) list.splice(i, 1);
  if (botId === S.current) scheduleRender();
}

function noteForNotify(m, created) {
  const b = S.bots.get(m.bot_id);
  if (!b || !TAURI) return;
  const who = isGroup(b) ? ownerOf(m) : null;
  if (who && who.id !== b.id) {
    const orig = m;
    m = Object.assign({}, orig, {
      text: `${who.name}: ${orig.text || ''}`,
      meta: Object.assign({}, orig.meta, orig.meta && orig.meta.summary ? { summary: `${who.name}: ${orig.meta.summary}` } : {}),
    });
  }
  if (m.role === 'bot' && m.status === 'done' && (m.text || '').trim() && !(m.meta && m.meta.update)) maybeNotify(b, 'done', noPictures(m.text), 'd:' + m.id);
  else if (m.role === 'attachment' && created) maybeNotify(b, 'done', m.text || `Sent ${(m.meta && m.meta.name) || 'a file'}`, 'd:' + m.id);
  else if (m.role === 'visualization' && created) maybeNotify(b, 'done', (m.meta && m.meta.title) || 'Made a page', 'd:' + m.id);
  else if (m.role === 'approval' && m.status === 'pending') maybeNotify(b, 'needs', (m.meta && m.meta.summary) || m.text, 'a:' + m.id);
  else if (m.role === 'widget' && m.meta && m.meta.answer == null && m.status === 'done') maybeNotify(b, 'needs', m.meta.question || m.text, 'w:' + m.id);
  else if (m.role === 'form' && m.status === 'pending') maybeNotify(b, 'needs', (m.meta && m.meta.title) || m.text, 'f:' + m.id);
}
