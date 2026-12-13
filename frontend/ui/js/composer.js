// Message composer: auto-sizing pill/box, send/stop, staged attachments, paste and drag-and-drop uploads.

import { $, S, ThisDevice, clamp, claudeReady, computerName, curBot, debounce, fmtBytes, h, icon, isEditable, spinner } from './state.js';
import { modalStack } from './ui.js';
import { api, fail } from './net.js';
import { renderSidebar } from './sidebar.js';
import { adoptRow, cancelReply, extOf, removeMessage, renderReplyRow, saveDraft, scheduleRender, upsertMessage } from './messages.js';
import { openWidget } from './cards.js';
import { noteNetworkTrouble, openClaudeHelp } from './onboarding.js';

const MAX_FILES = 6;
const MAX_BYTES = 25 * 1024 * 1024;
let notice = null; // {text, err}

export function setNotice(text, err) {
  notice = text ? { text, err } : null;
  const n = $('#cNotice');
  n.hidden = !notice;
  n.textContent = notice ? notice.text : '';
  n.classList.toggle('err', !!(notice && notice.err));
  layoutComposer();
  if (notice) {
    clearTimeout(setNotice.t);
    setNotice.t = setTimeout(() => setNotice(null), 6000);
  }
}

// 44px pill ↔ expanded box
export function layoutComposer() {
  const input = $('#input');
  const composerEl = $('#composer');
  const hasText = input.value.length > 0;
  const replying = !!(S.reply && S.reply.botId === S.current);
  let exp = (S.composerExpanded && hasText) || input.value.includes('\n') || S.pending.length > 0 || !!notice || replying;
  if (!exp && hasText) {
    composerEl.classList.remove('expanded');
    input.style.height = 'auto';
    if (input.scrollHeight >= 39) exp = true;
  }
  S.composerExpanded = exp;
  composerEl.classList.toggle('expanded', exp);
  input.style.height = 'auto';
  const sh = input.scrollHeight;
  input.style.height = clamp(sh, 20, 120) + 'px';
  input.classList.toggle('scrolls', sh > 120);
  const H = exp ? $('#cContent').offsetHeight : 44;
  composerEl.style.height = H + 'px';
  const dock = $('#dock');
  dock.style.setProperty('--composer-h', H + 'px');
  const banners = ['#updateBanner', '#usageBanner'].map((id) => $(id)).filter((b) => b && !b.hidden);
  $('#chat').style.setProperty('--dock-h', H + 16 + banners.reduce((n, b) => n + b.offsetHeight + 8, 0) + 'px');
}

function placeholderFor(b) {
  const input = $('#input');
  if (!b) return 'Message your Bot or attach a file';
  if (S.reply && S.reply.botId === b.id) return 'Reply…';
  if (S.pending.length && !input.value) return 'Add a note, or press send';
  const list = S.msgs.get(b.id) || [];
  if (openWidget(list)) return 'Answer above, or write something else';
  return `Message ${b.name}`;
}

export function updateComposer() {
  const input = $('#input');
  const composerEl = $('#composer');
  const b = curBot();
  input.placeholder = placeholderFor(b);
  input.disabled = !b;
  input.spellcheck = S.prefs.spellcheck !== false;
  $('#attachBtn').disabled = !b || S.pending.length >= MAX_FILES;
  const hasText = input.value.trim().length > 0;
  const ready = S.pending.some((p) => !p.uploading && !p.error);
  const btn = $('#sendBtn');
  let mode;
  if (b && (hasText || ready)) mode = 'send';
  else if (b && b.running) mode = 'stop';
  else mode = 'disabled';
  btn.dataset.mode = mode;
  btn.disabled = mode === 'disabled';
  const labels = { send: 'Send message', stop: 'Stop', disabled: 'Send message' };
  btn.setAttribute('aria-label', labels[mode]);
  if (mode === 'stop') btn.dataset.tip = `Stop ${b.name}`;
  else delete btn.dataset.tip;
  composerEl.classList.toggle('disabled', !b);
  layoutComposer();
}

export async function stopBot() {
  const b = curBot();
  if (!b) return;
  try {
    await api(`/api/bots/${b.id}/stop`, { method: 'POST' });
  } catch (e) {
    fail(e);
  }
}

export async function send() {
  const input = $('#input');
  const b = curBot();
  if (!b) return;
  if (S.pending.some((p) => p.uploading)) return setNotice('Wait for files to finish uploading');
  if (S.link === 'unreachable' || S.link === 'retrying') return setNotice(`Can’t reach ${computerName()} right now. Your message is still here. Send it once it’s back.`, true);
  if (S.link === 'unpaired') return setNotice(`${ThisDevice()} isn’t paired with ${computerName()} anymore. Pair again to send messages.`, true);
  if (!claudeReady() && (input.value.trim() || S.pending.length)) {
    const c = (S.computer && S.computer.claude) || {};
    setNotice(c.installed ? `Claude isn’t signed in on ${computerName()}. Sign in, then send again.` : `Claude Code isn’t installed on ${computerName()} yet.`, true);
    return openClaudeHelp();
  }
  const text = input.value.trim();
  const atts = S.pending.filter((p) => !p.error && p.path).map(({ name, path, mime, url }) => ({ name, path, mime, url }));
  if (!text && !atts.length) return;
  const pendingCopy = S.pending;
  const reply = S.reply && S.reply.botId === b.id ? S.reply : null;
  S.reply = null;
  renderReplyRow();
  input.value = '';
  S.pending = [];
  S.composerExpanded = false;
  S.drafts.delete(b.id);
  saveDraft();
  S.newDiv = null;
  renderAttachRow();
  updateComposer();
  const tmp = {
    id: 'tmp-' + Date.now() + Math.random().toString(36).slice(2, 6),
    bot_id: b.id,
    role: 'user',
    text,
    html: '',
    status: 'done',
    meta: Object.assign(
      { attachments: atts.map((a) => Object.assign({}, a, { localUrl: (pendingCopy.find((p) => p.path === a.path) || {}).localUrl })) },
      reply ? { reply_to: { id: reply.id, who: reply.who, quote: reply.quote } } : {}
    ),
    created_at: Date.now(),
    _tmp: true,
  };
  if (!S.msgs.has(b.id)) S.msgs.set(b.id, []);
  S.pinned = true;
  upsertMessage(tmp, true);
  try {
    const m = await api(`/api/bots/${b.id}/messages`, { method: 'POST', body: { text, attachments: atts, reply_to: reply ? reply.id : '' } });
    const list = S.msgs.get(b.id) || [];
    const i = list.findIndex((x) => x.id === tmp.id);
    if (i >= 0) {
      if (m && m.id) adoptRow(tmp.id, m.id);
      list.splice(i, 1);
    }
    if (m && m.id) upsertMessage(m, true);
    else scheduleRender();
  } catch (e) {
    removeMessage(b.id, tmp.id);
    if (S.current === b.id && !input.value) {
      input.value = text;
      S.pending = pendingCopy;
      S.reply = reply;
      renderReplyRow();
      renderAttachRow();
      updateComposer();
    }
    if (e && (e.network || e.status === 401)) {
      noteNetworkTrouble(e.status);
      setNotice(`Couldn’t reach ${computerName()}. Your message is still here.`, true);
    } else setNotice('Couldn’t send your message. ' + (e && e.message ? e.message : ''), true);
  }
}

export function uploadFiles(files) {
  const input = $('#input');
  const b = curBot();
  if (!b || !files.length) return;
  let skipped = 0;
  for (const f of files) {
    if (S.pending.length >= MAX_FILES) {
      skipped++;
      continue;
    }
    if (f.size === 0) {
      setNotice(`“${f.name}” is empty, so it wasn’t attached`);
      continue;
    }
    if (f.size > MAX_BYTES) {
      setNotice(`“${f.name}” is too large to attach (max 25 MB)`);
      continue;
    }
    const item = {
      key: Math.random().toString(36).slice(2),
      name: f.name || 'pasted-file',
      mime: f.type,
      size: f.size,
      uploading: true,
      localUrl: f.type && f.type.startsWith('image/') ? URL.createObjectURL(f) : null,
    };
    S.pending.push(item);
    const fd = new FormData();
    fd.append('file', f, item.name);
    api(`/api/bots/${b.id}/upload`, { method: 'POST', form: fd })
      .then((res) => {
        const r = Array.isArray(res) ? res[0] : res;
        Object.assign(item, r || {}, { uploading: false });
      })
      .catch((e) => {
        item.uploading = false;
        item.error = true;
        setNotice(`Couldn’t attach “${item.name}”`, true);
        console.warn(e);
        const arr = S.current === b.id ? S.pending : (S.drafts.get(b.id) || {}).pending || [];
        const i = arr.indexOf(item);
        if (i >= 0) arr.splice(i, 1);
      })
      .finally(() => {
        renderAttachRow();
        updateComposer();
      });
  }
  if (skipped) setNotice(`Only ${MAX_FILES} attachments allowed — ${skipped} wasn’t added`);
  renderAttachRow();
  updateComposer();
  input.focus();
}

export function renderAttachRow() {
  const row = $('#attachRow');
  row.textContent = '';
  for (const p of S.pending) {
    const remove = h(
      'button',
      {
        class: 'pend-x',
        type: 'button',
        'aria-label': `Remove ${p.name}`,
        onclick: () => {
          S.pending = S.pending.filter((x) => x !== p);
          renderAttachRow();
          updateComposer();
        },
      },
      icon('x', 10, '', 2.6)
    );
    row.append(
      h(
        'div',
        { class: 'pend' + (p.uploading ? ' uploading' : ''), role: 'listitem', title: p.name },
        p.localUrl
          ? h('img', { class: 'pend-thumb', src: p.localUrl, alt: p.name })
          : h('div', { class: 'pend-file' }, h('span', { class: 'fc-icon' }, extOf(p.name).slice(0, 4)), h('span', { class: 'fc-text' }, h('span', { class: 'fc-name' }, p.name), h('span', { class: 'fc-meta' }, p.size ? fmtBytes(p.size) : ''))),
        p.uploading ? h('span', { class: 'pend-spin' }, spinner('xs')) : null,
        remove
      )
    );
  }
  row.hidden = !S.pending.length;
}

export function bindComposerEvents() {
  const input = $('#input');
  const composerEl = $('#composer');
  const chatEl = $('#chat');
  const saveDraftSoon = debounce(() => {
    saveDraft();
    renderSidebar();
  }, 500);

  input.addEventListener('input', () => {
    updateComposer();
    saveDraftSoon();
  });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing && !e.repeat) {
      e.preventDefault();
      send();
    } else if (e.key === 'Escape') {
      if (S.reply && S.reply.botId === S.current) {
        cancelReply();
        e.stopPropagation();
      } else input.blur();
    }
  });
  input.addEventListener('paste', (e) => {
    const files = Array.from((e.clipboardData && e.clipboardData.files) || []);
    if (files.length) {
      e.preventDefault();
      uploadFiles(files);
    }
  });
  composerEl.addEventListener('submit', (e) => {
    e.preventDefault();
    const mode = $('#sendBtn').dataset.mode;
    if (mode === 'send') send();
    else if (mode === 'stop') stopBot();
  });
  composerEl.addEventListener('mousedown', (e) => {
    if (e.target === composerEl || e.target.id === 'cContent') {
      e.preventDefault();
      input.focus();
    }
  });
  $('#attachBtn').addEventListener('click', () => $('#fileInput').click());
  $('#fileInput').addEventListener('change', (e) => {
    uploadFiles(Array.from(e.target.files || []));
    e.target.value = '';
  });

  // Drag & drop files anywhere on the window.
  let dragDepth = 0;
  const hasFiles = (e) => e.dataTransfer && Array.from(e.dataTransfer.types || []).includes('Files');
  const canDrop = () => !!curBot() && !modalStack.length;
  const endDrag = () => {
    dragDepth = 0;
    chatEl.classList.remove('dragging');
    composerEl.classList.remove('dragover');
  };
  window.addEventListener('dragenter', (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    if (!canDrop()) return;
    dragDepth++;
    chatEl.classList.add('dragging');
    composerEl.classList.add('dragover');
  });
  window.addEventListener('dragover', (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = canDrop() ? 'copy' : 'none';
  });
  window.addEventListener('dragleave', (e) => {
    if (!hasFiles(e)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (!dragDepth) endDrag();
  });
  window.addEventListener('drop', (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    const ok = canDrop();
    endDrag();
    if (ok) uploadFiles(Array.from(e.dataTransfer.files || []));
  });
  document.addEventListener('paste', (e) => {
    if (isEditable(document.activeElement) || !curBot() || modalStack.length) return;
    const files = Array.from((e.clipboardData && e.clipboardData.files) || []);
    if (files.length) {
      e.preventDefault();
      uploadFiles(files);
    }
  });
}
