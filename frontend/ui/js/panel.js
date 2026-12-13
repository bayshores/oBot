// Right-hand Bot panel: Details, Library, Bot settings sub-page, routines, skills, and memories.

import { $, S, clamp, curBot, fmtBytes, h, icon, isGroup, modelName, modelOptions, spinner, timeLabel } from './state.js';
import { avatar, botState, confirmDialog, menuAt, openModal, pokeAvatar, selectEl, syncAvatar, toast, toggleEl } from './ui.js';
import { api, fail, fileUrl } from './net.js';
import { choosePrimaryBot, deleteBot, layoutShell, patchBot, resetBot, setHidden } from './sidebar.js';
import { extOf, isImage, renderChatHeader } from './messages.js';
import { memberNames, openAvatarEditor, openNewBot, openTemplates, panelGroup } from './bots.js';

export { memberNames, openNewBot, openTemplates };

const panelEl = $('#panel');
let P = null; // { botId, page, tab, els... }

export function setPanel(open, opts = {}) {
  const b = curBot();
  open = !!open && !!b;
  if (S.panelOpen === open && !opts.focusName && !opts.page) return;
  S.panelOpen = open;
  panelEl.hidden = !open;
  layoutShell();
  $('#island').setAttribute('aria-expanded', open ? 'true' : 'false');
  if (open) {
    if (opts.page) S.panelView = { botId: b.id, page: opts.page, tab: 'details' };
    renderPanel();
    if (opts.focusName && P && P.name) setTimeout(() => P.name.focus(), 30);
  } else {
    panelEl.textContent = '';
    P = null;
  }
}

function panelView(b) {
  if (!S.panelView || S.panelView.botId !== b.id) S.panelView = { botId: b.id, page: 'main', tab: 'details' };
  return S.panelView;
}

export function inlineInput(cls, value, attrs, onCommit, { required = false } = {}) {
  const el = h('input', Object.assign({ class: cls, value: value || '', spellcheck: 'false' }, attrs));
  let start = value || '';
  el.addEventListener('focus', () => (start = el.value));
  el.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.isComposing) el.blur();
    if (e.key === 'Escape') {
      el.value = start;
      el.blur();
      e.stopPropagation();
    }
  });
  el.addEventListener('blur', () => {
    const v = el.value.trim();
    if (required && !v) {
      el.value = start;
      return;
    }
    if (v !== start.trim()) onCommit(v);
  });
  return el;
}

export function renderPanel() {
  const b = curBot();
  if (!b || !S.panelOpen) return;
  const view = panelView(b);
  panelEl.textContent = '';
  P = { botId: b.id, page: view.page, tab: view.tab };
  const head = h('div', { class: 'panel-head' });
  if (isGroup(b)) {
    head.append(h('span', { class: 'panel-head-title strong' }, 'Group chat'));
    head.append(h('button', { class: 'ghost-btn', 'aria-label': 'Close', 'data-tip': 'Close', 'data-kbd': 'Esc', onclick: () => setPanel(false) }, icon('x', 16)));
    const body = h('div', { class: 'panel-body' });
    panelEl.append(head, body);
    const refs = panelGroup(b, body);
    if (refs) Object.assign(P, refs);
    renderChatHeader();
    return;
  }
  if (view.page === 'settings') {
    head.append(
      h(
        'div',
        { class: 'panel-head-start' },
        h(
          'button',
          {
            class: 'ghost-btn',
            'aria-label': 'Back',
            'data-tip': 'Back',
            onclick: () => {
              view.page = 'main';
              renderPanel();
            },
          },
          icon('chevronLeft', 16)
        ),
        h('span', { class: 'panel-head-title strong' }, 'Bot settings')
      )
    );
  } else {
    head.append(
      h(
        'button',
        {
          class: 'ghost-btn',
          'aria-label': 'Bot settings',
          'data-tip': 'Bot settings',
          onclick: () => {
            view.page = 'settings';
            renderPanel();
          },
        },
        icon('gear', 16)
      )
    );
  }
  head.append(h('button', { class: 'ghost-btn', 'aria-label': 'Close', 'data-tip': 'Close', 'data-kbd': 'Esc', onclick: () => setPanel(false) }, icon('x', 16)));
  const body = h('div', { class: 'panel-body' });
  panelEl.append(head, body);
  if (view.page === 'settings') panelSettingsPage(b, body);
  else {
    const tabs = h(
      'div',
      { class: 'p-tabs', role: 'tablist' },
      [
        ['details', 'Details'],
        ['library', 'Library'],
      ].map(([k, l]) =>
        h(
          'button',
          {
            class: 'p-tab' + (view.tab === k ? ' on' : ''),
            role: 'tab',
            'aria-selected': view.tab === k ? 'true' : 'false',
            onclick: () => {
              if (view.tab === k) return;
              view.tab = k;
              renderPanel();
            },
          },
          l
        )
      )
    );
    body.append(tabs);
    if (view.tab === 'library') panelLibrary(b, body);
    else panelDetails(b, body);
  }
  renderChatHeader();
}

function panelDetails(b, body) {
  const av = avatar(b, 72, { live: true, state: botState(b), interactive: true, badge: b.main ? 'main' : null });
  av.addEventListener('click', () => pokeAvatar(av));
  av.setAttribute('aria-label', 'Poke ' + b.name);
  const name = inlineInput('p-name', b.name, { maxlength: '255', 'aria-label': 'Bot name' }, (v) => patchBot(b.id, { name: v }), { required: true });
  const label = inlineInput('p-label-in', b.label, { maxlength: '80', placeholder: 'Add a label', 'aria-label': 'Label' }, (v) => patchBot(b.id, { label: v }));
  const about = h('textarea', { class: 'p-text', placeholder: 'Tell this Bot what to do. It follows these instructions in every conversation.', 'aria-label': 'Instructions' });
  about.value = b.instructions || '';
  const more = h('button', { class: 'p-more', hidden: true }, 'Show more');
  let expanded = false;
  const growAbout = () => {
    about.style.height = 'auto';
    const full = about.scrollHeight;
    const cap = expanded || document.activeElement === about ? 480 : 132;
    about.style.height = clamp(full, 64, cap) + 'px';
    more.hidden = full <= 132;
    more.textContent = expanded ? 'Show less' : 'Show more';
  };
  more.addEventListener('click', () => {
    expanded = !expanded;
    growAbout();
  });
  about.addEventListener('input', growAbout);
  about.addEventListener('focus', growAbout);
  about.addEventListener('blur', () => {
    growAbout();
    const cur = S.bots.get(b.id);
    if (cur && about.value.trim() !== (cur.instructions || '').trim()) {
      patchBot(b.id, { instructions: about.value.trim() }).then((nb) => nb && toast('Instructions saved'));
    }
  });
  const routines = h('div', { class: 'panel-card' }, h('div', { class: 'p-empty' }, spinner('xs')));
  const skills = h('div', { class: 'panel-card' }, h('div', { class: 'p-empty' }, spinner('xs')));
  const memories = h('div', { class: 'panel-card' }, h('div', { class: 'p-empty' }, spinner('xs')));
  const addSkill = h('button', { class: 'ghost-btn sm', 'aria-label': 'Add skill', 'data-tip': 'Add skill', onclick: () => openSkillEditor(S.bots.get(b.id), null) }, icon('plus', 14));
  body.append(
    h(
      'div',
      { class: 'p-hero' },
      h('div', { class: 'p-avatar' }, av),
      name,
      h('div', { class: 'p-sub' }, b.running ? (b.activity && b.activity.label) || 'Working' : 'Private to you'),
      label
    ),
    h('div', { class: 'p-sec' }, h('div', { class: 'p-label' }, 'Instructions'), h('div', { class: 'panel-card' }, about), more),
    h('div', { class: 'p-sec' }, h('div', { class: 'p-label' }, h('span', null, 'Routines')), routines),
    h('div', { class: 'p-sec' }, h('div', { class: 'p-label' }, h('span', null, 'Skills'), addSkill), skills),
    h('div', { class: 'p-sec' }, h('div', { class: 'p-label' }, h('span', null, 'Memories')), memories)
  );
  Object.assign(P, { av, name, label, about, routines, skills, memories });
  requestAnimationFrame(growAbout);
  loadPanelLists();
}

function panelSettingsPage(b, body) {
  const avBtn = h(
    'button',
    { class: 'p-av-btn', 'aria-label': 'Edit Bot avatar', 'data-tip': 'Edit Bot avatar', onclick: () => openAvatarEditor(S.bots.get(b.id)) },
    avatar(b, 56, { badge: b.main ? 'main' : null }),
    h('span', { class: 'p-avatar-edit' }, icon('pencil', 12, '', 2))
  );
  const name = inlineInput('field', b.name, { maxlength: '255', placeholder: 'Bob', 'aria-label': 'Name' }, (v) => patchBot(b.id, { name: v }), { required: true });
  const label = inlineInput('field', b.label, { maxlength: '80', placeholder: 'e.g. Errands, Coding, Travel', 'aria-label': 'Label (optional)' }, (v) => patchBot(b.id, { label: v }));
  const notifSub = h('div', { class: 'p-row-sub' }, 'Alert me when this Bot is done or needs me');
  const notif = toggleEl(b.notifications !== false, async (v) => {
    const nb = await patchBotQuiet(b.id, { notifications: v });
    if (!nb) {
      notif.checked = !v;
      notifSub.textContent = 'Didn’t save. Please retry.';
      notifSub.classList.add('err');
    } else {
      notifSub.textContent = 'Alert me when this Bot is done or needs me';
      notifSub.classList.remove('err');
    }
  });
  notif.classList.add('sm');
  notif.setAttribute('aria-label', 'Notifications');
  const model = selectEl(b.model || '', modelOptions('Same as Settings', b.model), (v) => patchBot(b.id, { model: v }));
  model.classList.add('p-select');
  const local = S.conn.mode !== 'remote';
  const hideBtn = h('button', { class: 'p-action', onclick: () => setHidden(S.bots.get(b.id), !S.bots.get(b.id).hidden) }, icon(b.hidden ? 'eye' : 'eyeOff', 16), b.hidden ? 'Show in sidebar' : 'Hide in sidebar');
  body.append(
    h('div', { class: 'p-hero left' }, avBtn),
    h('label', { class: 'p-flabel' }, 'Name'),
    name,
    h('label', { class: 'p-flabel' }, 'Label (optional)'),
    label,
    h('div', { class: 'p-sec' }, h('div', { class: 'panel-card' }, h('div', { class: 'p-row' }, h('div', { class: 'p-row-text' }, h('div', { class: 'p-row-title' }, 'Notifications'), notifSub), notif))),
    h('div', { class: 'p-sec' }, h('div', { class: 'p-label' }, 'Model'), model),
    b.workdir &&
      h(
        'div',
        { class: 'p-sec' },
        h('div', { class: 'p-label' }, 'Folder'),
        h(
          'div',
          { class: 'panel-card' },
          h(
            'div',
            { class: 'p-row' },
            icon('folder', 16),
            h('div', { class: 'p-row-text' }, h('div', { class: 'p-row-sub mono', title: b.workdir, style: 'white-space:nowrap;overflow:hidden;text-overflow:ellipsis;direction:rtl;text-align:left' }, b.workdir)),
            local && h('button', { class: 'btn small', onclick: () => api('/api/open-folder', { method: 'POST', body: { path: b.workdir } }).catch(fail) }, 'Open')
          )
        )
      ),
    h(
      'div',
      { class: 'p-actions' },
      hideBtn,
      h('button', { class: 'p-action', onclick: () => resetBot(S.bots.get(b.id)) }, icon('reset', 16), 'Reset conversation'),
      b.main
        ? h('button', { class: 'p-action', onclick: () => choosePrimaryBot(S.bots.get(b.id)) }, icon('refresh', 16), 'Pick another main Bot')
        : h('button', { class: 'p-action danger', onclick: () => deleteBot(S.bots.get(b.id)) }, icon('trash', 16), 'Delete Bot')
    )
  );
  Object.assign(P, { nameField: name, labelField: label, notif, model });
}

async function patchBotQuiet(id, body) {
  try {
    const nb = await api(`/api/bots/${id}`, { method: 'PATCH', body });
    if (nb && nb.id) S.bots.set(nb.id, Object.assign(S.bots.get(nb.id) || {}, nb));
    return nb;
  } catch {
    return null;
  }
}

function panelLibrary(b, body) {
  const box = h('div', { class: 'p-lib' }, h('div', { class: 'p-empty' }, spinner('xs')));
  body.append(box);
  P.library = box;
  api(`/api/bots/${b.id}/library`)
    .then((list) => {
      if (!P || P.botId !== b.id || P.library !== box) return;
      box.textContent = '';
      list = Array.isArray(list) ? list : [];
      if (!list.length) return box.append(h('div', { class: 'p-empty center' }, `No files yet. Files ${b.name} makes or you send it show up here.`));
      for (const f of list) {
        const img = isImage(f) && !/\.(heic|svg)$/i.test(f.name || '');
        box.append(
          h(
            'a',
            { class: 'lib-row', href: fileUrl(f.url), target: '_blank', rel: 'noopener', title: f.path || f.name },
            img ? h('img', { class: 'lib-thumb', src: fileUrl(f.url), alt: '', loading: 'lazy' }) : h('span', { class: 'lib-icon' }, h('span', null, extOf(f.name).slice(0, 4))),
            h('span', { class: 'p-row-text' }, h('span', { class: 'p-row-title ellipsis' }, f.name), h('span', { class: 'p-row-sub' }, [fmtBytes(f.size || 0), f.modified ? timeLabel(f.modified) : ''].filter(Boolean).join(' · ')))
          )
        );
      }
    })
    .catch(() => {
      if (P && P.library === box) box.replaceChildren(h('div', { class: 'p-empty center' }, 'Couldn’t load files.'));
    });
}

export function refreshPanelBot() {
  const b = curBot();
  if (!P || !b) return;
  if (P.botId !== b.id) return renderPanel();
  if (isGroup(b)) {
    if (!(document.activeElement && panelEl.contains(document.activeElement))) renderPanel();
    return;
  }
  const ae = document.activeElement;
  if (P.av) syncAvatar(P.av, b, 72, { live: true, state: botState(b), badge: b.main ? 'main' : null });
  if (P.name && ae !== P.name) P.name.value = b.name;
  if (P.label && ae !== P.label) P.label.value = b.label || '';
  if (P.about && ae !== P.about) P.about.value = b.instructions || '';
  if (P.nameField && ae !== P.nameField) P.nameField.value = b.name;
  if (P.labelField && ae !== P.labelField) P.labelField.value = b.label || '';
  if (P.notif) P.notif.checked = b.notifications !== false;
  if (P.model && ae !== P.model) P.model.value = b.model || '';
  if (P.page === 'settings' && !(ae && panelEl.contains(ae))) renderPanel();
}

export async function loadPanelLists(which) {
  if (!P || !P.routines) return;
  const id = P.botId;
  const still = () => P && P.botId === id && P.routines;
  if (!which || which === 'routines') {
    api(`/api/bots/${id}/routines`)
      .then((r) => still() && paintRoutines(Array.isArray(r) ? r : []))
      .catch(() => still() && paintRoutines(null));
  }
  if (!which || which === 'memories') {
    api(`/api/bots/${id}/memories`)
      .then((r) => still() && paintMemories(Array.isArray(r) ? r : []))
      .catch(() => still() && paintMemories(null));
  }
  if (!which || which === 'skills') {
    api(`/api/bots/${id}/skills`)
      .then((r) => still() && paintSkills(Array.isArray(r) ? r : []))
      .catch(() => still() && paintSkills(null));
  }
}

// ── routines ──
const routineRuns = new Map();
const routineRunning = (r) => {
  const t = routineRuns.get(r.id);
  if (!t) return false;
  const b = S.bots.get(r.bot_id);
  if (Date.now() - t < 4000 || (b && b.running && Date.now() - t < 15 * 60000)) return true;
  routineRuns.delete(r.id);
  return false;
};

async function setRoutineEnabled(r, on) {
  try {
    await api(`/api/routines/${encodeURIComponent(r.id)}`, { method: 'PATCH', body: { enabled: on } });
    r.enabled = on;
    return true;
  } catch {
    toast(on ? 'Couldn’t resume this routine' : 'Couldn’t pause this routine', 'error');
    return false;
  } finally {
    loadPanelLists('routines');
  }
}

async function testRoutine(r) {
  routineRuns.set(r.id, Date.now());
  try {
    await api(`/api/routines/${encodeURIComponent(r.id)}/run`, { method: 'POST' });
  } catch (e) {
    routineRuns.delete(r.id);
    toast('Couldn’t start a test run. ' + (e && e.network ? 'Make sure you’re online, then retry' : 'This Bot can’t run right now'), 'error');
  }
}

async function deleteRoutine(r) {
  const ok = await confirmDialog({ title: `Delete “${r.name || 'Routine'}”`, body: "This deletes the routine and stops its future runs. This can't be undone.", confirmText: 'Delete', danger: true });
  if (!ok) return false;
  try {
    await api(`/api/routines/${encodeURIComponent(r.id)}`, { method: 'DELETE' });
    loadPanelLists('routines');
    return true;
  } catch (e) {
    fail(e);
    return false;
  }
}

function routineMenu(r, anchor) {
  const running = routineRunning(r);
  menuAt(anchor, [
    { label: r.enabled ? 'Pause' : 'Resume', icon: r.enabled ? 'pause' : 'play', action: () => setRoutineEnabled(r, !r.enabled) },
    { label: running ? 'Running…' : 'Test', icon: 'bolt', disabled: running, action: () => testRoutine(r) },
    { label: 'Edit', icon: 'pencil', action: () => openRoutine(r, true) },
    '-',
    { label: 'Delete', icon: 'trash', danger: true, action: () => deleteRoutine(r) },
  ]);
}

const usd = (c) => (c < 0.01 ? '<$0.01' : '$' + c.toFixed(2));
const routineSub = (r, sched) => [sched, r.model && modelName(r.model), r.last && typeof r.last.cost === 'number' && usd(r.last.cost) + ' last run'].filter(Boolean).join(' · ');

function paintRoutines(list) {
  const box = P.routines;
  box.textContent = '';
  const b = curBot();
  if (list == null) return box.append(h('div', { class: 'p-empty' }, 'Couldn’t load routines.'));
  if (!list.length) return box.append(h('div', { class: 'p-empty' }, `No routines yet. Ask ${b ? b.name : 'this Bot'} to do something on a schedule, like “every weekday at 8, summarize my inbox.”`));
  for (const r of list) {
    const sched = r.schedule_text || 'On a schedule';
    const sw = toggleEl(!!r.enabled, async (v) => {
      if (!(await setRoutineEnabled(r, v))) sw.checked = !v;
    });
    sw.classList.add('sm');
    sw.setAttribute('aria-label', `${r.enabled ? 'Pause' : 'Resume'} ${r.name || 'routine'}, ${sched}`);
    sw.addEventListener('click', (e) => e.stopPropagation());
    const rowEl = h(
      'div',
      {
        class: 'p-row clickable',
        role: 'button',
        tabindex: '0',
        'aria-haspopup': 'menu',
        'aria-label': `Routine actions, ${r.name || 'Routine'}`,
        onclick: () => routineMenu(r, rowEl),
        onkeydown: (e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            routineMenu(r, rowEl);
          }
        },
      },
      h('div', { class: 'p-row-text' }, h('div', { class: 'p-row-title' }, r.name || r.prompt || 'Routine'), h('div', { class: 'p-row-sub' }, r.enabled ? (r.paused_for_unread ? `${sched} · Paused until you read new messages` : routineSub(r, sched)) : 'Paused')),
      sw
    );
    box.append(rowEl);
  }
}

function openRoutine(r, editing = false) {
  const box = h('div', { class: 'dialog routine-dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': r.name || 'Routine' });
  const close = openModal(box);
  const paint = () => {
    box.textContent = '';
    const nameIn = h('input', { class: 'field', value: r.name || '', maxlength: '120', 'aria-label': 'Name' });
    const promptIn = h('textarea', { class: 'field', rows: '6', 'aria-label': 'Instruction' });
    promptIn.value = r.prompt || '';
    const playbookIn = h('textarea', { class: 'field mono', rows: '8', maxlength: '4000', 'aria-label': 'Playbook' });
    playbookIn.value = r.playbook || '';
    const modelSel = selectEl(r.model || '', modelOptions('Same as Settings', r.model), async (v) => {
      try {
        const nr = await api(`/api/routines/${encodeURIComponent(r.id)}`, { method: 'PATCH', body: { model: v } });
        Object.assign(r, nr && nr.id ? nr : { model: v });
        loadPanelLists('routines');
      } catch (err) {
        modelSel.value = r.model || '';
        fail(err);
      }
    }, 'p-select');
    modelSel.setAttribute('aria-label', 'Model');
    const running = routineRunning(r);
    box.append(
      h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
      editing ? h('div', { style: 'margin-right:36px' }, nameIn) : h('h2', { class: 'dialog-title' }, r.name || 'Routine'),
      h('div', { class: 'rt-label' }, 'Instruction'),
      editing ? promptIn : h('div', { class: 'rt-text' }, r.prompt || ''),
      h('div', { class: 'rt-label' }, 'When to run'),
      h('div', { class: 'rt-when' }, icon('clock', 15), h('span', null, r.schedule_text || 'On a schedule'), !r.enabled && h('span', { class: 'chip' }, 'Paused')),
      h('div', { class: 'rt-label' }, 'Model'),
      modelSel,
      h('div', { class: 'rt-label' }, 'Playbook', r.playbook_stale && !editing && h('span', { class: 'chip rt-chip' }, 'Rewritten on the next run')),
      editing
        ? playbookIn
        : r.playbook
          ? h('div', { class: 'rt-text rt-playbook mono' }, r.playbook)
          : h('div', { class: 'rt-sub' }, 'The Bot’s model writes the steps on the next run. A cheaper routine model then follows them.'),
      routineLastRun(r),
      editing
        ? h(
            'div',
            { class: 'dialog-actions' },
            h('button', { class: 'btn', onclick: () => { editing = false; paint(); } }, 'Cancel'),
            h(
              'button',
              {
                class: 'btn primary',
                onclick: async (e) => {
                  const name = nameIn.value.trim();
                  const prompt = promptIn.value.trim();
                  if (!name || !prompt) return (name ? promptIn : nameIn).focus();
                  const body = { name, prompt };
                  const playbook = playbookIn.value.trim();
                  if (playbook !== (r.playbook || '').trim()) body.playbook = playbook;
                  e.currentTarget.disabled = true;
                  try {
                    const nr = await api(`/api/routines/${encodeURIComponent(r.id)}`, { method: 'PATCH', body });
                    Object.assign(r, nr && nr.id ? nr : { name, prompt });
                    editing = false;
                    paint();
                    loadPanelLists('routines');
                  } catch (err) {
                    e.currentTarget.disabled = false;
                    fail(err);
                  }
                },
              },
              'Save'
            )
          )
        : h(
            'div',
            { class: 'dialog-actions rt-foot' },
            h('button', { class: 'btn', onclick: async () => (await setRoutineEnabled(r, !r.enabled)) && paint() }, r.enabled ? 'Pause' : 'Resume'),
            h('button', { class: 'btn', disabled: running, onclick: async () => { await testRoutine(r); paint(); } }, running ? 'Running…' : 'Test'),
            h('button', { class: 'btn', onclick: () => { editing = true; paint(); } }, 'Edit'),
            h('span', { style: 'flex:1' }),
            h('button', { class: 'circle-btn danger', 'aria-label': 'Delete routine', 'data-tip': 'Delete routine', onclick: async () => (await deleteRoutine(r)) && close() }, icon('trash', 16))
          )
    );
    if (editing) setTimeout(() => promptIn.focus(), 30);
  };
  paint();
}

function routineLastRun(r) {
  const l = r.last;
  if (!l || (!l.model && !l.skipped)) return null;
  const check = l.check === 'ok' ? 'Followed its playbook' : l.check || '';
  return h(
    'div',
    null,
    h('div', { class: 'rt-label' }, 'Last run'),
    h('div', { class: 'rt-sub' }, [l.model && modelName(l.model), !l.skipped && typeof l.cost === 'number' && usd(l.cost), check].filter(Boolean).join(' · ')),
    l.seen && h('div', { class: 'rt-sub rt-seen' }, 'What it saw: ' + l.seen)
  );
}

// ── skills ──
function paintSkills(list) {
  const box = P.skills;
  box.textContent = '';
  const b = curBot();
  if (list == null) return box.append(h('div', { class: 'p-empty' }, 'Couldn’t load skills.'));
  if (!list.length) return box.append(h('div', { class: 'p-empty' }, 'No skills yet. A skill is a saved set of steps the Bot follows, like “weekly-report”. The Bot saves one when it learns a task you’ll ask for again.'));
  for (const sk of list) {
    box.append(
      h(
        'div',
        { class: 'p-row clickable', role: 'button', tabindex: '0', onclick: () => openSkillEditor(b, sk), onkeydown: (e) => e.key === 'Enter' && openSkillEditor(b, sk) },
        icon('bolt', 15),
        h('div', { class: 'p-row-text' }, h('div', { class: 'p-row-title mono' }, sk.name), sk.description && h('div', { class: 'p-row-sub' }, sk.description)),
        icon('chevronRight', 14)
      )
    );
  }
}

function openSkillEditor(b, sk) {
  if (!b) return;
  const nameIn = h('input', { class: 'field mono', value: sk ? sk.name : '', placeholder: 'weekly-report', maxlength: '64', spellcheck: 'false', 'aria-label': 'Name', disabled: !!sk });
  const descIn = h('input', { class: 'field', value: sk ? sk.description || '' : '', placeholder: 'When should the Bot use this skill?', maxlength: '200', 'aria-label': 'Description' });
  const bodyIn = h('textarea', { class: 'field', rows: '9', placeholder: 'The steps the Bot follows', maxlength: '100000', 'aria-label': 'Instructions' });
  bodyIn.value = sk ? sk.body || '' : '';
  const err = h('div', { class: 'dialog-error', role: 'alert', hidden: true });
  nameIn.addEventListener('input', () => {
    const p = nameIn.selectionStart;
    nameIn.value = nameIn.value.toLowerCase().replace(/[\s_]+/g, '-').replace(/[^a-z0-9-]/g, '');
    nameIn.setSelectionRange(p, p);
  });
  const save = async (e) => {
    const name = nameIn.value.trim().replace(/^-+|-+$/g, '');
    err.hidden = true;
    const bad = (msg, el) => {
      err.textContent = msg;
      err.hidden = false;
      el.focus();
    };
    if (!/^[a-z0-9]+(-[a-z0-9]+)*$/.test(name)) return bad('Use lowercase letters, numbers and dashes, like weekly-report', nameIn);
    if (!bodyIn.value.trim()) return bad('Write the skill’s instructions', bodyIn);
    e.currentTarget.disabled = true;
    try {
      await api(`/api/bots/${b.id}/skills/${encodeURIComponent(name)}`, { method: 'PUT', body: { description: descIn.value.trim(), body: bodyIn.value } });
      close();
      loadPanelLists('skills');
    } catch (x) {
      e.currentTarget.disabled = false;
      bad(x.message, nameIn);
    }
  };
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': sk ? 'Edit skill' : 'New skill' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, sk ? 'Edit skill' : 'New skill'),
    h('label', { class: 'f-label' }, 'Name'),
    nameIn,
    h('label', { class: 'f-label' }, 'Description'),
    descIn,
    h('label', { class: 'f-label' }, 'Instructions'),
    bodyIn,
    err,
    h(
      'div',
      { class: 'dialog-actions' },
      sk &&
        h(
          'button',
          {
            class: 'btn danger',
            onclick: async () => {
              const ok = await confirmDialog({ title: `Delete “${sk.name}”`, body: "The Bot can no longer use this skill. This can't be undone.", confirmText: 'Delete', danger: true });
              if (!ok) return;
              try {
                await api(`/api/bots/${b.id}/skills/${encodeURIComponent(sk.name)}`, { method: 'DELETE' });
                close();
                loadPanelLists('skills');
              } catch (x) {
                fail(x);
              }
            },
          },
          'Delete'
        ),
      h('span', { style: 'flex:1' }),
      h('button', { class: 'btn', onclick: () => close() }, 'Cancel'),
      h('button', { class: 'btn primary', onclick: save }, sk ? 'Save' : 'Add skill')
    )
  );
  const close = openModal(box);
  setTimeout(() => (sk ? bodyIn : nameIn).focus(), 40);
}

// ── memories ──
function paintMemories(list) {
  const box = P.memories;
  box.textContent = '';
  if (list == null) return box.append(h('div', { class: 'p-empty' }, 'Couldn’t load memories.'));
  if (!list.length) return box.append(h('div', { class: 'p-empty' }, 'Nothing remembered yet. Say “remember that…” and it shows up here.'));
  const shared = list.filter((mm) => !mm.bot_id).length;
  const own = list.length - shared;
  const sub = [own && `${own} for this Bot`, shared && `${shared} about you`].filter(Boolean).join(' · ');
  const id = P.botId;
  const open = () => openMemories(S.bots.get(id));
  box.append(
    h(
      'div',
      {
        class: 'p-row clickable',
        role: 'button',
        tabindex: '0',
        'aria-label': 'See memories',
        onclick: open,
        onkeydown: (e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            open();
          }
        },
      },
      h('div', { class: 'p-row-text' }, h('div', { class: 'p-row-title' }, list.length === 1 ? '1 memory' : `${list.length} memories`), h('div', { class: 'p-row-sub' }, sub)),
      icon('chevronRight', 14)
    )
  );
}

function memoryParts(t) {
  const m = /^\s*\[(\d{4})-(\d{2})-(\d{2})\]\s*(?:-\s*)?/.exec(t || '');
  if (!m) return { date: '', text: t || '' };
  const d = new Date(+m[1], +m[2] - 1, +m[3]);
  const date = d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: d.getFullYear() === new Date().getFullYear() ? undefined : 'numeric' });
  return { date, text: t.slice(m[0].length) };
}

function openMemories(b) {
  if (!b) return;
  const q = h('input', { class: 'search-input', type: 'search', placeholder: 'Search memories', 'aria-label': 'Search memories' });
  const list = h('div', { class: 'mem-list' }, h('div', { class: 'p-empty' }, spinner('xs')));
  let all = [];
  const memRow = (mm) => {
    const { date, text } = memoryParts(mm.text);
    const body = h('div', { class: 'mem-text', title: 'Show all' }, text);
    body.addEventListener('click', () => body.classList.toggle('open'));
    return h(
      'div',
      { class: 'p-row mem-row' },
      h('div', { class: 'p-row-text' }, body, date && h('div', { class: 'p-row-sub' }, date)),
      h(
        'button',
        {
          class: 'ghost-btn sm danger mem-del',
          'aria-label': 'Forget this',
          'data-tip': mm.bot_id ? 'Forget' : 'Forget (for all Bots)',
          onclick: async () => {
            try {
              await api(`/api/memories/${encodeURIComponent(mm.id)}`, { method: 'DELETE' });
              all = all.filter((x) => x.id !== mm.id);
              paint();
              loadPanelLists('memories');
            } catch (e) {
              fail(e);
            }
          },
        },
        icon('trash', 14)
      )
    );
  };
  const paint = () => {
    list.textContent = '';
    const words = q.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const hit = (mm) => words.every((w) => (mm.text || '').toLowerCase().includes(w));
    const shown = all.filter(hit);
    const groups = [
      ['About you · shared with all Bots', shown.filter((mm) => !mm.bot_id && mm.tier !== 'log')],
      [`${b.name} · always remembered`, shown.filter((mm) => mm.bot_id && mm.tier !== 'log')],
      ['Notes · looked up when needed', shown.filter((mm) => mm.tier === 'log').reverse()],
    ].filter(([, l]) => l.length);
    if (!groups.length) return list.append(h('div', { class: 'p-empty center' }, all.length ? 'No memories match.' : 'Nothing remembered yet.'));
    for (const [label, items] of groups) {
      list.append(h('div', { class: 'p-group' }, `${label} (${items.length})`));
      const cardEl = h('div', { class: 'panel-card' });
      for (const mm of items) cardEl.append(memRow(mm));
      list.append(cardEl);
    }
  };
  q.addEventListener('input', paint);
  const box = h(
    'div',
    { class: 'dialog wide mem-dlg', role: 'dialog', 'aria-modal': 'true', 'aria-label': `${b.name}’s memories` },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'Memories'),
    h('p', { class: 'dialog-body' }, `What ${b.name} remembers. Facts about you are shared with all your Bots.`),
    h('div', { class: 'mem-search' }, icon('search', 15), q),
    list
  );
  const close = openModal(box);
  api(`/api/bots/${b.id}/memories`)
    .then((r) => {
      all = Array.isArray(r) ? r : [];
      paint();
    })
    .catch(() => {
      list.textContent = '';
      list.append(h('div', { class: 'p-empty' }, 'Couldn’t load memories.'));
    });
  setTimeout(() => q.focus(), 40);
}
