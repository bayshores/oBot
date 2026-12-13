// Shared UI primitives: toasts, tooltips, modals, menus, avatar wrappers, bot tints, and settings building blocks.

import { $, S, SAVE_ERR, clamp, curBot, h, icon, isGroup } from './state.js';

// ───────────────────────────── avatars (avatar.js) ─────────────────────────────
const OB = () => (window.OBAvatar && typeof window.OBAvatar.svg === 'function' ? window.OBAvatar : null);
const FALLBACK_SKINS = ['violet', 'coral', 'amber', 'lime', 'mint', 'sky', 'cobalt', 'rose'];
const FALLBACK_INK = { violet: '#8b5cf6', coral: '#ff6b57', amber: '#f5a524', lime: '#8fd14f', mint: '#2ec4a6', sky: '#38bdf8', cobalt: '#4f6bff', rose: '#f05c9c' };

function hashDefaults(id) {
  let h0 = 2166136261;
  for (const ch of String(id || '')) {
    h0 ^= ch.charCodeAt(0);
    h0 = Math.imul(h0, 16777619);
  }
  return { shape: 'ball', color: FALLBACK_SKINS[(h0 >>> 0) % FALLBACK_SKINS.length] };
}

export function defaultsFor(id) {
  const A = OB();
  try {
    if (A && A.defaults) return A.defaults(String(id || ''));
  } catch {}
  return hashDefaults(id);
}

// [{ id, label, kind: 'solid' | 'pattern' }]
export const skinList = () => {
  const A = OB();
  if (A && Array.isArray(A.COLORS)) return A.COLORS;
  return FALLBACK_SKINS.map((id) => ({ id, label: id[0].toUpperCase() + id.slice(1), kind: 'solid' }));
};

export function lookOf(bot) {
  bot = bot || {};
  const A = OB();
  if (bot.color && A && A.isSkin && A.isSkin(bot.color)) return A.normalize({ color: bot.color });
  return defaultsFor(bot.id);
}

export const inkOf = (color) => {
  const A = OB();
  try {
    if (A && A.ink) return A.ink(color);
  } catch {}
  return FALLBACK_INK[color] || '#8a94a6';
};

// Activity kind (bot.activity.kind) → avatar animation state (all keys exist in avatar.js STATE_MAP)
export const ACT_STATE = {
  thinking: 'thinking',
  searching_web: 'searching',
  reading_web: 'reading',
  reading_file: 'reading',
  writing_file: 'writing',
  running_commands: 'running',
  browsing: 'reading',
  on_its_computer: 'computing',
  connecting: 'orbit',
  waiting_for_you: 'waiting',
  working: 'working',
  status: 'working',
};

export function botState(b) {
  if (!b || !b.running) return 'idle';
  if (b.activity && ACT_STATE[b.activity.kind]) return ACT_STATE[b.activity.kind];
  return 'working';
}

// Draws a bot character into `el`. live=true mounts an animated controller.
// avatar.js auto-destroys detached live avatars in tick() when `!outer.isConnected`.
export function paintAvatar(el, look, size, { live = false, state = 'idle', interactive = false, badge = null } = {}) {
  if (el._av) {
    try {
      el._av.destroy();
    } catch {}
    el._av = null;
  }
  el.textContent = '';
  el._look = look.shape + '/' + look.color + '/' + (badge || '');
  el._live = live;
  const A = OB();
  if (A) {
    try {
      if (live && A.mount) {
        el._av = A.mount(el, Object.assign({ shape: look.shape, color: look.color, size, interactive, state }, badge ? { badge } : {}));
        el._state = state;
        if (state !== 'idle') setAvatarState(el, state, true);
        return;
      }
      el.innerHTML = A.svg(Object.assign({ shape: look.shape, color: look.color, size }, badge ? { badge } : {}));
      return;
    } catch (e) {
      console.warn('avatar failed', e);
      el.textContent = '';
    }
  }
  el.append(h('span', { class: 'av-fallback', style: { display: 'block', width: '100%', height: '100%', background: inkOf(look.color) } }));
}

export function avatar(bot, size = 36, opts = {}) {
  const el = h('span', { class: 'av', style: { width: size + 'px', height: size + 'px' } });
  el._size = size;
  if (isGroup(bot)) paintGroup(el, bot, size);
  else paintAvatar(el, lookOf(bot), size, opts);
  return el;
}

// A group's picture: its first Bots, overlapped using OBAvatar.group().
const groupKey = (g) => 'group:' + (g.members || []).filter((id) => S.bots.has(id)).slice(0, 3).map((id) => lookOf(S.bots.get(id)).color).join(',');

export function paintGroup(el, g, size) {
  if (el._av) {
    try {
      el._av.destroy();
    } catch {}
    el._av = null;
  }
  el.textContent = '';
  el._look = groupKey(g);
  el._live = false;
  const ids = (g.members || []).filter((id) => S.bots.has(id)).slice(0, 3);
  const A = OB();
  if (A && A.group) {
    el.classList.remove('av-group');
    el.innerHTML = A.group(ids.map((id) => ({ color: lookOf(S.bots.get(id)).color })), size);
    return;
  }
  el.classList.add('av-group');
  const n = Math.max(ids.length, 1);
  const sub = n === 1 ? size : Math.round(size * (n === 2 ? 0.68 : 0.56));
  ids.forEach((id, i) => {
    const s = h('span', { class: `av-sub n${n} i${i}`, style: { width: sub + 'px', height: sub + 'px' } });
    paintAvatar(s, lookOf(S.bots.get(id)), sub);
    el.append(s);
  });
}

// Each look stays at least this long, so quick steps don't make the picture flicker.
const HOLD_MS = 1200;

export function setAvatarState(el, state, force) {
  if (!el || !el._av) return;
  el._want = state;
  if (!force && el._state === state) return;
  const wait = (el._stateAt || 0) + HOLD_MS - Date.now();
  if (!force && wait > 0) {
    if (!el._stateT) {
      el._stateT = setTimeout(() => {
        el._stateT = null;
        if (el._av && el._want !== el._state) setAvatarState(el, el._want);
      }, wait);
    }
    return;
  }
  el._state = state;
  el._stateAt = Date.now();
  try {
    if (el._av.set) el._av.set({ state });
  } catch {}
}

export function pokeAvatar(el) {
  try {
    if (el && el._av && el._av.poke) el._av.poke();
  } catch {}
}

// Keep a mounted avatar in sync with a bot (repaint only when the look changes or its element was cleared).
export function syncAvatar(el, bot, size, opts = {}) {
  if (isGroup(bot)) {
    if (el._look !== groupKey(bot)) paintGroup(el, bot, size);
    return;
  }
  el.classList.remove('av-group');
  const look = lookOf(bot);
  const detachedLive = opts.live && (!el._av || (el._av.el && !el.contains(el._av.el)));
  if (detachedLive || el._look !== look.shape + '/' + look.color + '/' + (opts.badge || '') || !!el._live !== !!opts.live) {
    paintAvatar(el, look, size, opts);
  } else if (opts.live) {
    setAvatarState(el, opts.state || 'idle');
  }
}

// ───────────────────────────── bot colour tint ─────────────────────────────
// Dark mode palette per hue: [fill (= user bubble), bright (hover), text]
const HUES = {
  red: ['#cf2b35', '#fc2c3e', '#ff6463'],
  orange: ['#cd5309', '#f9670e', '#fe6600'],
  yellow: ['#c8770c', '#f69412', '#e28600'],
  green: ['#0e9f5a', '#14c370', '#00ba69'],
  cyan: ['#0e9886', '#13b8a3', '#00b7a2'],
  blue: ['#116dd2', '#1884fc', '#4d9bff'],
  purple: ['#7845d7', '#905afb', '#a582ff'],
  magenta: ['#cf297e', '#fb3499', '#ff55a4'],
  brown: ['#8c5d31', '#a16b39', '#c59e7d'],
};

const hueOf = (colorId) => {
  if (!colorId) return null;
  if (HUES[colorId]) return colorId;
  const A = OB();
  try {
    if (A && A.hue) return A.hue(colorId);
  } catch {}
  return null;
};

export function hueText(colorId) {
  const hu = HUES[hueOf(colorId)];
  return hu ? hu[2] : 'var(--text-2)';
}

export function applyTint() {
  const pref = S.prefs.accent || 'bot';
  let colorId = null;
  if (pref === 'bot') colorId = curBot() && !isGroup(curBot()) ? lookOf(curBot()).color : null;
  else if (pref !== 'none') colorId = pref;
  const hu = HUES[hueOf(colorId)];
  const st = document.documentElement.style;
  const props = ['--tint-bubble', '--tint-bubble-text', '--tint-cta', '--tint-cta-hover', '--tint-cta-text'];
  if (!hu) {
    props.forEach((p) => st.removeProperty(p));
    return;
  }
  st.setProperty('--tint-bubble', hu[0]);
  st.setProperty('--tint-bubble-text', '#f5f5f5');
  st.setProperty('--tint-cta', hu[0]);
  st.setProperty('--tint-cta-hover', hu[1]);
  st.setProperty('--tint-cta-text', '#f5f5f5');
}

export function applyTheme() {
  document.documentElement.dataset.theme = 'dark';
  applyTint();
}

// ───────────────────────────── toasts + tooltips ─────────────────────────────
export function toast(msg, kind = '') {
  const t = h('div', { class: 'toast ' + kind, role: 'status' }, kind === 'error' ? icon('alert', 16) : null, h('span', null, msg));
  $('#toasts').append(t);
  requestAnimationFrame(() => t.classList.add('show'));
  setTimeout(() => {
    t.classList.remove('show');
    setTimeout(() => t.remove(), 250);
  }, kind === 'error' ? 5200 : 2400);
}

let tipTimer = null;
let tipFor = null;
export function hideTip() {
  clearTimeout(tipTimer);
  tipFor = null;
  const tip = $('#tip');
  if (tip) tip.hidden = true;
}

export function bindTooltips() {
  document.addEventListener('mouseover', (e) => {
    const t = e.target.closest && e.target.closest('[data-tip]');
    if (t === tipFor) return;
    hideTip();
    if (!t) return;
    tipFor = t;
    tipTimer = setTimeout(() => {
      if (!t.isConnected || tipFor !== t) return;
      const tip = $('#tip');
      tip.textContent = t.dataset.tip;
      if (t.dataset.kbd) tip.append(h('kbd', null, t.dataset.kbd));
      tip.hidden = false;
      const r = t.getBoundingClientRect();
      const tr = tip.getBoundingClientRect();
      let top = r.bottom + 6;
      if (top + tr.height > innerHeight - 4) top = r.top - tr.height - 6;
      tip.style.top = top + 'px';
      tip.style.left = clamp(r.left + r.width / 2 - tr.width / 2, 4, innerWidth - tr.width - 4) + 'px';
    }, 550);
  });
  document.addEventListener('mousedown', hideTip, true);
}

// ───────────────────────────── modals / menus ─────────────────────────────
export const modalStack = [];

export function openModal(content, { cls = '', onClose, dismissable = true } = {}) {
  const overlay = h('div', { class: 'overlay ' + cls });
  overlay.append(content);
  overlay.addEventListener('mousedown', (e) => {
    if (e.target === overlay && entry.dismissable) close();
  });
  $('#layer').append(overlay);
  requestAnimationFrame(() => overlay.classList.add('open'));
  let closed = false;
  const entry = { close: () => close(), dismissable, overlay };
  function close() {
    if (closed) return;
    closed = true;
    const i = modalStack.indexOf(entry);
    if (i >= 0) modalStack.splice(i, 1);
    overlay.classList.remove('open');
    setTimeout(() => overlay.remove(), 180);
    if (onClose) onClose();
  }
  modalStack.push(entry);
  hideTip();
  return close;
}

export function confirmDialog({ title, body, confirmText = 'Confirm', danger = false }) {
  return new Promise((resolve) => {
    let done = false;
    const finish = (v) => {
      if (done) return;
      done = true;
      resolve(v);
      close();
    };
    const okBtn = h('button', { class: 'btn ' + (danger ? 'danger-fill' : 'primary'), onclick: () => finish(true) }, confirmText);
    const box = h(
      'div',
      { class: 'dialog confirm', role: 'dialog', 'aria-modal': 'true' },
      h('h2', { class: 'dialog-title' }, title),
      body && h('p', { class: 'dialog-body' }, body),
      h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => finish(false) }, 'Cancel'), okBtn)
    );
    const close = openModal(box, { onClose: () => finish(false) });
    setTimeout(() => okBtn.focus(), 30);
  });
}

let openMenuEl = null;
export const hasOpenMenu = () => !!openMenuEl;
export const setOpenMenu = (el) => {
  openMenuEl = el;
};

export function closeMenu() {
  if (openMenuEl) {
    openMenuEl.remove();
    openMenuEl = null;
  }
}

// items: {label, icon, action, danger, kbd, checked, disabled, el} | '-'
export function buildMenu(items) {
  const m = h('div', { class: 'menu', role: 'menu' });
  for (const it of items) {
    if (!it) continue;
    if (it === '-') {
      if (m.lastElementChild && !m.lastElementChild.classList.contains('menu-sep')) m.append(h('div', { class: 'menu-sep' }));
      continue;
    }
    if (it.el) {
      m.append(it.el);
      continue;
    }
    m.append(
      h(
        'button',
        {
          class: 'menu-item' + (it.danger ? ' danger' : ''),
          role: 'menuitem',
          onclick: () => {
            closeMenu();
            it.action();
          },
        },
        it.icon ? icon(it.icon, 16) : null,
        h('span', null, it.label),
        it.checked ? h('span', { class: 'kbd' }, icon('check', 14)) : it.kbd ? h('span', { class: 'kbd' }, it.kbd) : null
      )
    );
    if (it.disabled) m.lastElementChild.disabled = true;
  }
  while (m.lastElementChild && m.lastElementChild.classList.contains('menu-sep')) m.lastElementChild.remove();
  return m;
}

export function showMenu(items, x, y) {
  closeMenu();
  const m = buildMenu(items);
  document.body.append(m);
  const r = m.getBoundingClientRect();
  m.style.left = clamp(x, 8, innerWidth - r.width - 8) + 'px';
  m.style.top = clamp(y, 8, innerHeight - r.height - 8) + 'px';
  openMenuEl = m;
  hideTip();
}

export function menuAt(anchor, items, placement = 'bottom-start') {
  closeMenu();
  const m = buildMenu(items);
  document.body.append(m);
  const a = anchor.getBoundingClientRect();
  const r = m.getBoundingClientRect();
  const top = placement === 'top-start' ? a.top - r.height - 6 : a.bottom + 6;
  m.style.left = clamp(a.left, 8, innerWidth - r.width - 8) + 'px';
  m.style.top = clamp(top, 8, innerHeight - r.height - 8) + 'px';
  openMenuEl = m;
  hideTip();
}

export function bindMenuDismiss() {
  document.addEventListener('mousedown', (e) => {
    if (openMenuEl && !openMenuEl.contains(e.target)) closeMenu();
  });
  window.addEventListener('blur', closeMenu);
}

// ───────────────────────────── settings building blocks ─────────────────────────────
export const section = (label, ...kids) => h('div', { class: 'set-section' }, label ? h('div', { class: 'set-label' }, label) : null, ...kids);
export const card = (...rows) => h('div', { class: 'set-card' }, ...rows);
export const note = (...kids) => h('div', { class: 'set-note' }, ...kids);
export const notConnected = () => note('Not connected to a computer right now. Check the Computer page.');

export function row(title, control, sub, cls = '', anchor = null) {
  const err = anchor && S.settingsUI && S.settingsUI.errs.has(anchor);
  return h(
    'div',
    { class: 'set-row ' + cls, id: anchor ? 'set-' + anchor : null },
    h(
      'div',
      { class: 'set-row-text' },
      h('div', { class: 'set-row-title' }, title),
      err ? h('div', { class: 'set-row-sub err', role: 'alert' }, SAVE_ERR) : sub ? h('div', { class: 'set-row-sub' }, sub) : null
    ),
    control ? h('div', { class: 'set-row-ctl' }, control) : null
  );
}

export function toggleEl(checked, onchange) {
  const i = h('input', { type: 'checkbox', class: 'toggle', role: 'switch' });
  i.checked = !!checked;
  i.addEventListener('change', () => onchange(i.checked));
  return i;
}

export function selectEl(value, options, onchange, cls = '') {
  const s = h(
    'select',
    { class: 'pill-select ' + cls },
    options.map(([v, l]) => h('option', { value: v }, l))
  );
  s.value = value == null ? '' : value;
  s.addEventListener('change', () => onchange(s.value));
  return s;
}

export const btn = (label, onclick, cls = '') => h('button', { class: 'btn ' + cls, onclick }, label);
export const pillBtn = (label, onclick, attrs = {}) => h('button', Object.assign({ class: 'btn pill', onclick }, attrs), label);

// Searchable dropdown (Timezone)
export function searchSelect({ value, options, placeholder, label, closeLabel, onChange }) {
  const cur = () => options().find((o) => o.value === value) || options()[0];
  const labelEl = h('span', { class: 'pill-btn-text' }, cur().label);
  const b = h('button', { class: 'pill-btn', 'aria-haspopup': 'listbox', 'aria-label': label }, labelEl, icon('chevronDown', 12, '', 2));
  b._setValue = (next) => {
    value = next == null ? '' : next;
    labelEl.textContent = cur().label;
  };
  b.addEventListener('click', () => {
    closeMenu();
    const opts = options();
    const q = h('input', { class: 'sp-search', placeholder, 'aria-label': placeholder, spellcheck: 'false' });
    const list = h('div', { class: 'sp-list', role: 'listbox', 'aria-label': label });
    const pop = h('div', { class: 'menu search-pop' }, h('div', { class: 'sp-head' }, icon('search', 15), q, h('button', { class: 'ghost-btn sm', 'aria-label': closeLabel, onclick: () => closeMenu() }, icon('x', 13))), list);
    let shown = [];
    let sel = 0;
    const paint = () => {
      const t = q.value.trim().toLowerCase();
      shown = opts.filter((o) => !t || o.label.toLowerCase().includes(t) || (o.search || '').includes(t)).slice(0, 300);
      list.textContent = '';
      if (!shown.length) list.append(h('div', { class: 'p-empty' }, `No matches for “${q.value.trim()}”`));
      shown.forEach((o, i) =>
        list.append(
          h(
            'button',
            {
              class: 'menu-item' + (i === sel ? ' kb' : ''),
              role: 'option',
              'aria-selected': o.value === value ? 'true' : 'false',
              onclick: () => pick(o),
              onmousemove: () => {
                if (sel !== i) {
                  sel = i;
                  for (const [j, el] of [...list.children].entries()) el.classList.toggle('kb', j === i);
                }
              },
            },
            h('span', null, o.label),
            o.value === value ? h('span', { class: 'kbd' }, icon('check', 14)) : o.meta ? h('span', { class: 'kbd' }, o.meta) : null
          )
        )
      );
    };
    const pick = (o) => {
      closeMenu();
      value = o.value;
      labelEl.textContent = o.label;
      onChange(o.value);
    };
    q.addEventListener('input', () => {
      sel = 0;
      paint();
    });
    q.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        sel = clamp(sel + (e.key === 'ArrowDown' ? 1 : -1), 0, shown.length - 1);
        [...list.children].forEach((el, j) => el.classList.toggle('kb', j === sel));
        list.children[sel] && list.children[sel].scrollIntoView({ block: 'nearest' });
      } else if (e.key === 'Enter' && shown[sel]) {
        e.preventDefault();
        pick(shown[sel]);
      }
    });
    paint();
    document.body.append(pop);
    const a = b.getBoundingClientRect();
    const r = pop.getBoundingClientRect();
    pop.style.left = clamp(a.right - r.width, 8, innerWidth - r.width - 8) + 'px';
    pop.style.top = (a.bottom + 6 + r.height > innerHeight - 8 ? Math.max(8, a.top - r.height - 6) : a.bottom + 6) + 'px';
    setOpenMenu(pop);
    setTimeout(() => q.focus(), 0);
  });
  return b;
}

export function timezoneOptions() {
  const auto = Intl.DateTimeFormat().resolvedOptions().timeZone || '';
  let zones = [];
  try {
    zones = Intl.supportedValuesOf ? Intl.supportedValuesOf('timeZone') : [];
  } catch {}
  const now = new Date();
  const out = [{ value: '', label: auto ? `Auto-detect (${auto})` : 'Auto-detect' }];
  for (const z of zones) {
    let meta = '';
    try {
      meta = now.toLocaleTimeString([], { timeZone: z, hour: 'numeric', minute: '2-digit' });
    } catch {}
    out.push({ value: z, label: z.replace(/_/g, ' '), meta, search: z.toLowerCase() });
  }
  return out;
}
