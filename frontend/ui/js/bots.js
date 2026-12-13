// Bot & group creation, starter templates, group panel, and avatar customization dialogs.

import { MOD, S, TEMPLATES, debounce, h, icon, isGroup, isMac, realBots } from './state.js';
import { avatar, defaultsFor, lookOf, menuAt, modalStack, openModal, paintAvatar, pokeAvatar, skinList, toggleEl } from './ui.js';
import { api } from './net.js';
import { deleteBot, orderedBots, patchBot, renderSidebar } from './sidebar.js';
import { selectBot } from './messages.js';
import { inlineInput } from './panel.js';

const MAX_GROUP = 6;
const GROUP_COST_NOTE = 'Group chats use more of your Claude usage, because each Bot reads every message. For most work, chat with one Bot instead.';

export function avatarPicker(st, onChange) {
  const grid = h('div', { class: 'shape-grid', role: 'radiogroup', 'aria-label': 'Character color' });
  const sw = h('div', { class: 'shape-grid', role: 'radiogroup', 'aria-label': 'Character pattern' });
  function paint() {
    grid.textContent = '';
    sw.textContent = '';
    for (const skin of skinList()) {
      const on = st.color === skin.id;
      const cell = h(
        'button',
        {
          class: 'shape-cell' + (on ? ' on' : ''),
          role: 'radio',
          'aria-checked': on ? 'true' : 'false',
          'aria-label': skin.label,
          'data-tip': skin.label,
          onclick: () => {
            st.shape = 'ball';
            st.color = skin.id;
            paint();
            onChange(Object.assign({}, st));
          },
        },
        avatar({ shape: 'ball', color: skin.id }, 36)
      );
      (skin.kind === 'pattern' ? sw : grid).append(cell);
    }
  }
  paint();
  return { grid, sw, paint };
}

export function openAvatarEditor(b) {
  if (!b) return;
  const st = lookOf(b);
  const prev = h('span', { class: 'av', style: { width: '96px', height: '96px' } });
  prev._size = 96;
  paintAvatar(prev, st, 96, { live: true, interactive: true });
  prev.addEventListener('click', () => pokeAvatar(prev));
  const save = debounce((next) => patchBot(b.id, { shape: next.shape, color: next.color }), 250);
  const picker = avatarPicker(st, (next) => {
    paintAvatar(prev, next, 96, { live: true, interactive: true });
    pokeAvatar(prev);
    save(next);
    resetLink.hidden = false;
  });
  const resetLink = h(
    'button',
    {
      class: 'link-btn',
      hidden: !(b.shape || b.color),
      onclick: async () => {
        const nb = await patchBot(b.id, { shape: '', color: '' });
        if (nb) {
          const d = lookOf(nb);
          st.shape = d.shape;
          st.color = d.color;
          picker.paint();
          paintAvatar(prev, d, 96, { live: true, interactive: true });
          resetLink.hidden = true;
        }
      },
    },
    'Restore the original look'
  );
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Avatar editor' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, b.name),
    h('div', { class: 'ne-preview' }, prev),
    h('label', { class: 'f-label' }, 'Color'),
    picker.grid,
    h('label', { class: 'f-label' }, 'Pattern'),
    picker.sw,
    h('div', { class: 'dialog-actions', style: 'justify-content:space-between;align-items:center' }, resetLink, h('span', { style: 'flex:1' }), h('button', { class: 'btn primary', onclick: () => close() }, 'Done'))
  );
  const close = openModal(box);
}

export function memberNames(g) {
  const names = (g.members || []).map((id) => S.bots.get(id)).filter(Boolean).map((x) => x.name);
  if (names.length <= 2) return names.join(' and ') || 'No Bots yet';
  return names.slice(0, -1).join(', ') + ', and ' + names[names.length - 1];
}

export function panelGroup(g, body) {
  const av = avatar(g, 72);
  const name = inlineInput('p-name', g.name, { maxlength: '72', 'aria-label': 'Group name', placeholder: memberNames(g) }, (v) => patchBot(g.id, { name: v }));
  const list = h('div', { class: 'panel-card g-members' });
  const members = (g.members || []).map((id) => S.bots.get(id)).filter(Boolean);
  for (const m of members) {
    list.append(
      h(
        'div',
        { class: 'g-member' },
        avatar(m, 28),
        h('button', { class: 'g-member-name', onclick: () => selectBot(m.id) }, m.name),
        members.length > 1
          ? h('button', { class: 'ghost-btn sm', 'aria-label': `Remove ${m.name}`, 'data-tip': `Remove ${m.name}`, onclick: () => patchBot(g.id, { members: g.members.filter((x) => x !== m.id) }) }, icon('x', 14))
          : null
      )
    );
  }
  const canAdd = members.length < MAX_GROUP && realBots().some((x) => !g.members.includes(x.id));
  const addBtn = h('button', { class: 'ghost-btn sm', 'aria-label': 'Add Bots', 'data-tip': canAdd ? 'Add Bots' : `Up to ${MAX_GROUP} Bots`, disabled: !canAdd, onclick: () => openGroupPicker(g) }, icon('plus', 14));
  const notif = toggleEl(g.notifications !== false, (on) => patchBot(g.id, { notifications: on }));
  body.append(
    h('div', { class: 'p-hero' }, h('div', { class: 'p-avatar' }, av), name, h('div', { class: 'p-sub' }, g.running ? (g.activity && g.activity.label) || 'Working' : `${members.length} ${members.length === 1 ? 'Bot' : 'Bots'}`)),
    h('div', { class: 'p-sec' }, h('div', { class: 'p-label' }, h('span', null, 'Bots'), addBtn), list),
    h('div', { class: 'p-sec' }, h('div', { class: 'panel-card g-row' }, h('span', null, 'Notifications'), notif)),
    h('div', { class: 'p-sec' }, h('div', { class: 'p-note' }, GROUP_COST_NOTE)),
    h('div', { class: 'p-sec' }, h('button', { class: 'btn danger', onclick: () => deleteBot(S.bots.get(g.id)) }, 'Delete group chat'))
  );
  return { name };
}

function botChecklist(chosen, onChange, exclude = []) {
  const box = h('div', { class: 'g-pick', role: 'group', 'aria-label': 'Bots' });
  const bots = orderedBots().filter((b) => !isGroup(b) && !exclude.includes(b.id));
  const paint = () => {
    box.textContent = '';
    for (const b of bots) {
      const on = chosen.includes(b.id);
      const full = !on && chosen.length + exclude.length >= MAX_GROUP;
      box.append(
        h(
          'button',
          {
            class: 'g-pick-row' + (on ? ' on' : ''),
            role: 'checkbox',
            'aria-checked': on ? 'true' : 'false',
            disabled: full,
            onclick: () => {
              if (on) chosen.splice(chosen.indexOf(b.id), 1);
              else chosen.push(b.id);
              paint();
              onChange();
            },
          },
          avatar(b, 28),
          h('span', { class: 'g-pick-name' }, b.name, b.label ? h('span', { class: 'g-pick-sub' }, b.label) : null),
          h('span', { class: 'g-check' }, on ? icon('check', 13, '', 2.4) : null)
        )
      );
    }
  };
  paint();
  return box;
}

function openGroupPicker(g) {
  const chosen = [];
  const addBtn = h('button', { class: 'btn primary', disabled: true }, 'Add');
  const list = botChecklist(chosen, () => (addBtn.disabled = !chosen.length), g.members);
  addBtn.addEventListener('click', async () => {
    close();
    await patchBot(g.id, { members: [...g.members, ...chosen] });
  });
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Add Bots' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'Add to group chat'),
    list,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => close() }, 'Cancel'), addBtn)
  );
  const close = openModal(box);
}

export function openNewGroup() {
  const chosen = [];
  const nameIn = h('input', { class: 'field', placeholder: 'Group name (optional)', maxlength: '72', 'aria-label': 'Group name' });
  const err = h('div', { class: 'dialog-error', role: 'alert', hidden: true });
  const createBtn = h('button', { class: 'btn primary', disabled: true }, 'Create group chat');
  const sync = () => {
    createBtn.disabled = busy || chosen.length < 2;
    nameIn.placeholder = chosen.length ? memberNames({ members: chosen }) : 'Group name (optional)';
  };
  let busy = false;
  const list = botChecklist(chosen, sync);
  createBtn.addEventListener('click', async () => {
    if (busy || chosen.length < 2) return;
    busy = true;
    sync();
    err.hidden = true;
    try {
      const g = await api('/api/groups', { method: 'POST', body: { name: nameIn.value.trim(), members: chosen } });
      close();
      if (g && g.id) {
        S.bots.set(g.id, g);
        renderSidebar();
        selectBot(g.id);
      }
    } catch (e) {
      busy = false;
      err.textContent = e && e.message ? e.message : 'Couldn’t make the group chat. Try again.';
      err.hidden = false;
      sync();
    }
  });
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'New group chat' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'New group chat'),
    h('div', { class: 'dialog-sub' }, `Pick 2 to ${MAX_GROUP} Bots. Each one answers when the message is for it, and stays quiet otherwise.`),
    list,
    nameIn,
    h('div', { class: 'set-note g-note' }, GROUP_COST_NOTE),
    err,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => close() }, 'Cancel'), createBtn)
  );
  const close = openModal(box);
}

export function newMenu(anchor) {
  menuAt(anchor, [
    { label: 'New Bot', icon: 'plus', kbd: MOD + 'N', action: () => openNewBot() },
    { label: 'New group chat', icon: 'users', kbd: (isMac ? '⌘⇧' : 'Ctrl+Shift+') + 'N', action: () => openNewGroup() },
  ]);
}

export function openNewBot(preset) {
  const d = defaultsFor('new-' + Math.random());
  const used = new Set([...S.bots.values()].map((b) => lookOf(b).color));
  const freeColor = skinList().filter((k) => k.kind === 'solid' && k.id !== 'ink' && k.id !== 'snow').map((k) => k.id).find((c) => !used.has(c));
  const st = {
    shape: preset ? preset.shape : d.shape,
    color: preset ? preset.color : used.has(d.color) && freeColor ? freeColor : d.color,
  };
  const prev = h('span', { class: 'av', style: { width: '96px', height: '96px' } });
  prev._size = 96;
  paintAvatar(prev, st, 96, { live: true, interactive: true });
  prev.addEventListener('click', () => pokeAvatar(prev));
  const picker = avatarPicker(st, (next) => {
    paintAvatar(prev, next, 96, { live: true, interactive: true });
    pokeAvatar(prev);
  });
  const nameIn = h('input', { class: 'field ne-name', value: preset ? preset.name : '', placeholder: 'Bot name', maxlength: '255', 'aria-label': 'Bot name' });
  const err = h('div', { class: 'dialog-error', role: 'alert', hidden: true });
  const createBtn = h('button', { class: 'btn primary', onclick: create }, 'Create');
  let busy = false;
  const sync = () => (createBtn.disabled = busy || !nameIn.value.trim());
  async function create() {
    const name = nameIn.value.trim();
    if (!name || busy) return;
    busy = true;
    sync();
    createBtn.textContent = 'Creating…';
    err.hidden = true;
    entry.dismissable = false;
    try {
      const nb = await api('/api/bots', { method: 'POST', body: { name, color: st.color, shape: st.shape, instructions: preset ? preset.instructions || '' : '', model: '' } });
      entry.dismissable = true;
      close();
      if (nb && nb.id) {
        S.bots.set(nb.id, nb);
        if (!S.msgs.has(nb.id)) S.msgs.set(nb.id, []);
        renderSidebar();
        selectBot(nb.id);
      }
    } catch (e) {
      busy = false;
      entry.dismissable = true;
      createBtn.textContent = 'Create';
      err.textContent = e && e.message ? e.message : 'Couldn’t create the Bot. Try again.';
      err.hidden = false;
      sync();
    }
  }
  nameIn.addEventListener('input', sync);
  nameIn.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.isComposing) create();
  });
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'New Bot' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => !busy && close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'New Bot'),
    h('div', { class: 'ne-preview' }, prev),
    nameIn,
    h('label', { class: 'f-label' }, 'Color'),
    picker.grid,
    h('label', { class: 'f-label' }, 'Pattern'),
    picker.sw,
    err,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => !busy && close() }, 'Cancel'), createBtn)
  );
  const close = openModal(box);
  const entry = modalStack[modalStack.length - 1];
  sync();
  setTimeout(() => nameIn.focus(), 40);
}

export function templateCard(t, onclick) {
  return h('button', { class: 'template-card', onclick }, avatar({ shape: t.shape, color: t.color }, 40), h('span', { class: 'tc-name' }, t.name), h('span', { class: 'tc-blurb' }, t.blurb));
}

export function openTemplates() {
  const close = openModal(
    h(
      'div',
      { class: 'dialog wide', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Starter Bots' },
      h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
      h('h2', { class: 'dialog-title' }, 'Starter Bots'),
      h('p', { class: 'dialog-body' }, 'Start from a template or make your own. You can change everything later.'),
      h(
        'div',
        { class: 'template-grid' },
        TEMPLATES.map((t) =>
          templateCard(t, () => {
            close();
            openNewBot(t);
          })
        ),
        h(
          'button',
          {
            class: 'template-card',
            onclick: () => {
              close();
              openNewBot();
            },
          },
          h('span', { class: 'blank-plus' }, icon('plus', 18)),
          h('span', { class: 'tc-name' }, 'Start from scratch'),
          h('span', { class: 'tc-blurb' }, 'Pick a name and a character.')
        )
      )
    )
  );
}
