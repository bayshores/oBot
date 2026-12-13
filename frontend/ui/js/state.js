// Shared UI state, DOM/formatting helpers, icons, constants, and latestTask cancellation helper.

export const $ = (sel, root = document) => root.querySelector(sel);
export const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));

export function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  if (attrs) {
    for (const k in attrs) {
      const v = attrs[k];
      if (v == null || v === false) continue;
      if (k === 'class') el.className = v;
      else if (k === 'style') {
        if (typeof v === 'string') el.style.cssText = v;
        else for (const sk in v) el.style.setProperty(sk.startsWith('--') ? sk : sk.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()), v[sk]);
      } else if (k === 'html') el.innerHTML = v;
      else if (k === 'text') el.textContent = v;
      else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v);
      else if (k === 'value') el.value = v;
      else if (k === 'checked' || k === 'disabled' || k === 'selected' || k === 'hidden') el[k] = !!v;
      else el.setAttribute(k, v === true ? '' : String(v));
    }
  }
  appendKids(el, kids);
  return el;
}

export function appendKids(el, kids) {
  for (const k of kids) {
    if (k == null || k === false || k === true) continue;
    if (Array.isArray(k)) appendKids(el, k);
    else if (k instanceof Node) el.appendChild(k);
    else el.appendChild(document.createTextNode(String(k)));
  }
}

export const debounce = (fn, ms) => {
  let t;
  return (...a) => {
    clearTimeout(t);
    t = setTimeout(() => fn(...a), ms);
  };
};

export const clamp = (n, a, b) => Math.max(a, Math.min(b, n));
export const isMac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
export const modKey = (e) => (isMac ? e.metaKey : e.ctrlKey);
export const MOD = isMac ? '⌘' : 'Ctrl+';
export const isEditable = (el) => !!(el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable));
export const isPhone = () => innerWidth <= 520;

export function hostOf(url) {
  try {
    return new URL(url).host;
  } catch {
    return url || 'the computer';
  }
}

export function fmtBytes(n) {
  if (!n && n !== 0) return '—';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n >= 10 || i === 0 ? Math.round(n) : n.toFixed(1)} ${u[i]}`;
}

export function fmtDuration(secs) {
  if (secs == null) return '—';
  secs = Math.max(0, Math.floor(secs));
  const d = Math.floor(secs / 86400);
  const hr = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d) return `${d} day${d === 1 ? '' : 's'}${hr ? `, ${hr} hr` : ''}`;
  if (hr) return `${hr} hr${m ? ` ${m} min` : ''}`;
  if (m) return `${m} min`;
  return 'less than a minute';
}

export function fmtResetsIn(unixSecs) {
  const diff = unixSecs - Date.now() / 1000;
  if (diff <= 0) return 'Resets soon';
  const d = Math.round(diff / 86400);
  if (diff >= 86400 * 1.5) return `Resets in ${d} days`;
  if (diff >= 86400) return 'Resets in 1 day';
  const hr = Math.round(diff / 3600);
  if (diff >= 3600) return `Resets in ${hr} hour${hr === 1 ? '' : 's'}`;
  const m = Math.max(1, Math.round(diff / 60));
  return `Resets in ${m} minute${m === 1 ? '' : 's'}`;
}

export function fmtTime(ms) {
  try {
    return new Date(ms).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
  } catch {
    return '';
  }
}

export const fmtUsd = (n) => (n == null ? '—' : n < 0.01 && n > 0 ? '< $0.01' : `$${(n || 0).toFixed(2)}`);
export const clock = (ms) => new Date(ms).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });

// Centered time label: "Today 3:42 PM", "Yesterday 3:42 PM", "Tue, Nov 9 3:42 PM", "Nov 9, 2025 3:42 PM"
export function timeLabel(ms) {
  const d = new Date(ms);
  const now = new Date();
  const day0 = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diffDays = Math.round((day0(now) - day0(d)) / 86400000);
  const t = clock(ms);
  if (diffDays === 0) return `Today ${t}`;
  if (diffDays === 1) return `Yesterday ${t}`;
  if (d.getFullYear() === now.getFullYear()) return `${d.toLocaleDateString([], { weekday: 'short', month: 'short', day: 'numeric' })} ${t}`;
  return `${d.toLocaleDateString([], { month: 'short', day: 'numeric', year: 'numeric' })} ${t}`;
}

export const sameDay = (a, b) => new Date(a).toDateString() === new Date(b).toDateString();

export function fmtElapsed(ms) {
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  return `${Math.floor(s / 3600)}h`;
}

// "Here ![Blue jeans](/api/…) look" -> "Here 🖼️ Blue jeans look" (notifications, reply quotes).
export const noPictures = (t) => String(t || '').replace(/!\[([^\]]*)\]\([^)]*\)/g, (_, alt) => '🖼️ ' + (alt.trim() || 'Picture'));

// ───────────────────────────── icons ─────────────────────────────
export const ICONS = {
  search: '<circle cx="11" cy="11" r="6.5"/><path d="M16 16l4.5 4.5"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  gridPlus: '<rect x="4" y="4" width="6.5" height="6.5" rx="1.8"/><rect x="13.5" y="4" width="6.5" height="6.5" rx="1.8"/><rect x="4" y="13.5" width="6.5" height="6.5" rx="1.8"/><path d="M16.75 13.75v6M13.75 16.75h6"/>',
  gear: '<circle cx="12" cy="12" r="3"/><path d="M19.4 13.5a7.6 7.6 0 000-3l2-1.6-2-3.4-2.4 1a7.5 7.5 0 00-2.6-1.5L14 2.5h-4l-.4 2.5A7.5 7.5 0 007 6.5l-2.4-1-2 3.4 2 1.6a7.6 7.6 0 000 3l-2 1.6 2 3.4 2.4-1a7.5 7.5 0 002.6 1.5l.4 2.5h4l.4-2.5a7.5 7.5 0 002.6-1.5l2.4 1 2-3.4z"/>',
  power: '<path d="M12 3.5v8"/><path d="M7.2 6.6a7.5 7.5 0 109.6 0"/>',
  pointer: '<path d="M5.5 3.5l13 6.2-5.6 1.8-1.8 5.6z"/><path d="M13 13l5.5 5.5"/>',
  monitor: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8.5 20h7M12 16v4"/>',
  shield: '<path d="M12 3l7.5 3v5.5c0 4.6-3.2 8.3-7.5 9.5-4.3-1.2-7.5-4.9-7.5-9.5V6z"/>',
  vault: '<rect x="3.5" y="3.5" width="17" height="17" rx="2.5"/><circle cx="12" cy="12" r="3.3"/><path d="M12 8.7V6.8M12 17.2v-1.9M8.7 12H6.8M17.2 12h-1.9"/>',
  bars: '<path d="M6 20v-7M12 20V5M18 20v-9"/>',
  updates: '<path d="M7 17.5a4.5 4.5 0 01-.6-8.96A6 6 0 0118 9.5a4 4 0 01-.5 7.97"/><path d="M12 11v9M8.8 17l3.2 3.2 3.2-3.2"/>',
  x: '<path d="M6.5 6.5l11 11M17.5 6.5l-11 11"/>',
  wave: '<path d="M4 10.5v3M8 7.5v9M12 4.5v15M16 7.5v9M20 10.5v3"/>',
  arrowUp: '<path d="M12 19V5.5M6 11l6-6 6 6"/>',
  arrowDown: '<path d="M12 5v13.5M6 13l6 6 6-6"/>',
  stop: '<rect x="7" y="7" width="10" height="10" rx="2.2" fill="currentColor" stroke="none"/>',
  chevronDown: '<path d="M6 9l6 6 6-6"/>',
  chevronRight: '<path d="M9.5 6l6 6-6 6"/>',
  chevronLeft: '<path d="M14.5 6l-6 6 6 6"/>',
  terminal: '<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="M7 9l3 3-3 3M12.5 15H17"/>',
  file: '<path d="M14 3H7a2 2 0 00-2 2v14a2 2 0 002 2h10a2 2 0 002-2V8z"/><path d="M14 3v5h5"/>',
  pencil: '<path d="M4 20h4L19 9a2.8 2.8 0 00-4-4L4 16z"/><path d="M13.5 6.5l4 4"/>',
  globe: '<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c2.5 2.7 3.8 5.7 3.8 9s-1.3 6.3-3.8 9c-2.5-2.7-3.8-5.7-3.8-9S9.5 5.7 12 3z"/>',
  bolt: '<path d="M13 3L5 13.5h6L10 21l8-10.5h-6z"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>',
  alert: '<path d="M12 3.5L2.5 20h19z"/><path d="M12 10v4.5M12 17.3v.2"/>',
  copy: '<rect x="8.5" y="8.5" width="11.5" height="11.5" rx="2.5"/><path d="M15.5 8.5V6a2 2 0 00-2-2H6a2 2 0 00-2 2v7.5a2 2 0 002 2h2.5"/>',
  folder: '<path d="M3.5 7a2 2 0 012-2h4l2 2.5h7a2 2 0 012 2V17a2 2 0 01-2 2h-13a2 2 0 01-2-2z"/>',
  eye: '<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>',
  eyeOff: '<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/><path d="M4 4l16 16"/>',
  trash: '<path d="M4.5 7h15M10 11v6M14 11v6M6.5 7l1 12a2 2 0 002 2h5a2 2 0 002-2l1-12M9.5 7V4.5h5V7"/>',
  refresh: '<path d="M20 11a8 8 0 00-14.5-4.5L4 8M4 4v4h4M4 13a8 8 0 0014.5 4.5L20 16M20 20v-4h-4"/>',
  menu: '<path d="M4 7h16M4 12h16M4 17h16"/>',
  key: '<circle cx="8" cy="15" r="4"/><path d="M11 12l9-9M17 6l3 3M14.5 8.5l2 2"/>',
  sparkle: '<path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8z"/>',
  external: '<path d="M9 15L18 6M10.5 6H18v7.5"/><path d="M18 16.5V18a2 2 0 01-2 2H6a2 2 0 01-2-2V8a2 2 0 012-2h1.5"/>',
  reset: '<path d="M4 12a8 8 0 108-8 8.3 8.3 0 00-6 2.6L4 8.5"/><path d="M4 4v4.5h4.5"/>',
  mail: '<rect x="3.5" y="5.5" width="17" height="13" rx="2.5"/><path d="M4 7.5l8 5.5 8-5.5"/>',
  calendar: '<rect x="3.5" y="5" width="17" height="15" rx="2.5"/><path d="M3.5 10h17M8 3v4M16 3v4"/>',
  plug: '<path d="M9 3v4M15 3v4M7 7h10v4a5 5 0 01-10 0zM12 16v5"/>',
  link: '<path d="M10 14a4 4 0 005.7 0l3-3a4 4 0 00-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 00-5.7 0l-3 3a4 4 0 005.7 5.7l1-1"/>',
  image: '<rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><circle cx="9" cy="10" r="1.8"/><path d="M20.5 16l-5-5-9 8.5"/>',
  lock: '<rect x="5" y="11" width="14" height="10" rx="2.2"/><path d="M8 11V8a4 4 0 018 0v3"/>',
  download: '<path d="M12 4v11M7 10.5l5 5 5-5M5 19.5h14"/>',
  clock: '<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>',
  chart: '<path d="M4 20h16"/><path d="M7 16v-5M12 16V7M17 16v-8"/>',
  pin: '<path d="M9 4h6l-1 5 3 3v2H7v-2l3-3z"/><path d="M12 14v6"/>',
  more: '<circle cx="5.5" cy="12" r="1.2" fill="currentColor" stroke="none"/><circle cx="12" cy="12" r="1.2" fill="currentColor" stroke="none"/><circle cx="18.5" cy="12" r="1.2" fill="currentColor" stroke="none"/>',
  phone: '<rect x="7" y="3" width="10" height="18" rx="2.5"/><path d="M11 17.5h2"/>',
  star: '<path d="M12 3.6l2.6 5.3 5.8.8-4.2 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.2-4.1 5.8-.8z"/>',
  play: '<path d="M7 5l12 7-12 7z"/>',
  pause: '<path d="M8 5v14M16 5v14"/>',
  pinOff: '<path d="M9 4h6l-1 5 3 3v2H7v-2l3-3z"/><path d="M12 14v6M4 4l16 16"/>',
  bell: '<path d="M6 16V11a6 6 0 0112 0v5l1.5 2h-15z"/><path d="M10 20.5a2 2 0 004 0"/>',
  keyboard: '<rect x="3" y="6" width="18" height="12" rx="2.5"/><path d="M7 10h.01M10.5 10h.01M14 10h.01M17.5 10h.01M8 14h8"/>',
  smile: '<circle cx="12" cy="12" r="8.5"/><path d="M8.6 14.2a4.2 4.2 0 006.8 0"/><circle cx="9.3" cy="10" r=".9" fill="currentColor" stroke="none"/><circle cx="14.7" cy="10" r=".9" fill="currentColor" stroke="none"/>',
  reply: '<path d="M9.5 7L4.5 12l5 5"/><path d="M5 12h9a5.5 5.5 0 015.5 5.5V19"/>',
  users: '<circle cx="9" cy="8.5" r="3.2"/><path d="M3.5 19a5.5 5.5 0 0111 0"/><path d="M15.5 5.6a3.2 3.2 0 010 5.8M17 13.8a5.5 5.5 0 013.5 5.2"/>',
  person: '<circle cx="12" cy="8.5" r="3.5"/><path d="M5 20a7 7 0 0114 0"/>',
  brain: '<path d="M9 4.5a3 3 0 00-3 3 3 3 0 00-1.5 5.5A3 3 0 007 18a2.5 2.5 0 005 0V6.5a2 2 0 00-3-2zM15 4.5a3 3 0 013 3 3 3 0 011.5 5.5A3 3 0 0117 18a2.5 2.5 0 01-5 0"/>',
  sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4"/>',
  moon: '<path d="M19.5 14.5A8 8 0 019.5 4.5a8 8 0 1010 10z"/>',
  display: '<rect x="3" y="4.5" width="18" height="12" rx="2"/><path d="M9 20h6"/>',
  sidebar: '<rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><path d="M9.5 4.5v15"/>',
};

export function icon(name, size = 18, extraClass = '', sw = 1.8) {
  const span = document.createElement('span');
  span.className = 'ico ' + extraClass;
  span.innerHTML = `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="${sw}" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${ICONS[name] || ''}</svg>`;
  return span;
}

export const spinner = (cls = '') => h('span', { class: 'spinner ' + cls, 'aria-label': 'Working' });

// ───────────────────────────── constants ─────────────────────────────
export const MODEL_CHOICES = [
  ['claude-sonnet-5-5', 'Sonnet 5.5'],
  ['claude-opus-5-5', 'Opus 5.5'],
  ['claude-fable-5-2', 'Fable 5.2'],
  ['claude-haiku-5-5', 'Haiku 5.5'],
];

export const OLD_MODELS = {
  opus: 'Opus (latest)',
  sonnet: 'Sonnet (latest)',
  haiku: 'Haiku (latest)',
  fable: 'Fable (latest)',
  'claude-fable-5-1': 'Fable 5.1',
};

export const EFFORTS = [
  ['low', 'Low'],
  ['medium', 'Medium'],
  ['high', 'High'],
  ['xhigh', 'Extra high'],
  ['max', 'Max'],
];

// Model menus. `first` is the "not set" choice; a value from an older version stays selectable.
export function modelOptions(first, current) {
  const opts = [['', first]].concat(MODEL_CHOICES);
  if (current && !opts.some(([v]) => v === current)) opts.push([current, OLD_MODELS[current] || current]);
  return opts;
}

export const modelName = (v) => (MODEL_CHOICES.find(([m]) => m === v) || [v, OLD_MODELS[v] || v])[1];

export const TEMPLATES = [
  {
    name: 'General Bot',
    color: 'violet',
    shape: 'ball',
    blurb: 'Everyday help: questions, writing, and small tasks on the computer.',
    instructions:
      'You are a friendly, capable general assistant. Keep replies short and clear. When asked to do something on this computer, do it and report back briefly.',
  },
  {
    name: 'Research Assistant',
    color: 'galaxy',
    shape: 'ball',
    blurb: 'Digs through the web and answers with a summary and sources.',
    instructions:
      'You research topics thoroughly on the web, compare several sources, and answer with a short summary followed by the links you used.',
  },
  {
    name: 'Coding Helper',
    color: 'zebra',
    shape: 'ball',
    blurb: 'Writes, fixes, and explains code in its folder.',
    instructions:
      'You are a careful senior software engineer. Explain changes in plain language, run tests when possible, and never delete work without asking first.',
  },
  {
    name: 'Daily Planner',
    color: 'sunset',
    shape: 'ball',
    blurb: 'Turns messy to-dos into a clear plan for your day or week.',
    instructions:
      'You help plan days and weeks. Turn messy notes into prioritized task lists and short schedules. Be encouraging and concise.',
  },
];

export const WORK_PHRASES = ['Busy', 'On it', 'Thinking', 'Still going', 'Hard at work'];
export const SB_MIN = 240;
export const SB_MAX = 400;
export const SB_DEFAULT = 280;
export const RAIL = 88;
export const CHAT_MIN = 424;
export const PANEL_W = 320;
export const SAVE_ERR = 'Didn’t save. Please retry.';
export const USAGE_URL = 'https://claude.ai/settings/usage';
export const UPDATE_EVERY = 6 * 3600e3;
export const TABS = [
  ['general', 'General', 'gear'],
  ['computer', 'Computer', 'monitor'],
  ['permissions', 'Permissions', 'shield'],
  ['vault', 'Vault', 'vault'],
  ['connections', 'Connections', 'plug'],
  ['usage', 'Usage and plan', 'bars'],
  ['updates', 'Updates', 'updates'],
];
export const TAB_ALIAS = { account: 'usage' };

export const TAURI = window.__TAURI_INTERNALS__;
const UA = navigator.platform || navigator.userAgent || '';
export const PLATFORM = /Mac|iPhone|iPad/.test(UA) ? 'mac' : /Win/.test(UA) ? 'win' : 'other';
export const cap = (s) => (s ? s[0].toUpperCase() + s.slice(1) : s);
export const thisDevice = () => (PLATFORM === 'mac' ? 'this Mac' : PLATFORM === 'win' ? 'this PC' : 'this computer');
export const ThisDevice = () => cap(thisDevice());
export const onThisComputer = () => /^(localhost|127\.0\.0\.1|\[::1\])$/.test(location.hostname);
export const CLAUDE_INSTALL = { unix: 'curl -fsSL https://claude.ai/install.sh | bash', win: 'irm https://claude.ai/install.ps1 | iex' };
export const HOST_CMD = 'Set-ExecutionPolicy -Scope Process Bypass; .\\install-host.ps1 -KeepAwake';
export const GITHUB_URL = 'https://github.com/bayshores/oBot';
export const TAILSCALE_URL = 'https://tailscale.com/download';

export function osLabel(os) {
  if (!os) return '';
  if (/win/i.test(os)) return 'Windows';
  if (/mac|darwin/i.test(os)) return 'Mac';
  if (/linux/i.test(os)) return 'Linux';
  if (/ios|iphone|ipad/i.test(os)) return 'iPhone / iPad';
  if (/android/i.test(os)) return 'Android';
  return os;
}

export function prettyHost(u) {
  return hostOf(u).replace(/\.ts\.net$/, '').split('.')[0] || hostOf(u);
}

// ───────────────────────────── state ─────────────────────────────
export const S = {
  reply: null, // {botId, id, who, quote}: the message the user is replying to
  homeToken: null,
  apiBase: location.origin,
  apiToken: null,
  screensOn: new Set(), // bot ids whose screen is running
  screenStatus: null, // /api/screens/status
  screenSetup: null, // last screens.setup event
  screenUI: null, // the open screen viewer
  conn: { mode: 'local', url: '', token: '' },
  prefs: {},
  bots: new Map(),
  settings: null,
  computer: null,
  usage: null,
  version: '',
  current: null,
  msgs: new Map(),
  hasMore: new Map(),
  loading: new Set(),
  nodes: new Map(), // message id → {el, sig}
  seps: new Map(), // key → separator element
  expanded: new Set(),
  drafts: new Map(),
  pending: [],
  ws: null,
  wsGen: 0,
  wsOk: false,
  wsEverOpened: false,
  wsRetry: 1000,
  bannerTimer: null,
  settingsUI: null,
  connDraft: null,
  booted: false,
  panelOpen: false,
  hiddenOpen: false,
  runStart: new Map(),
  newDiv: null, // {botId, msgId}
  pinned: true,
  newCount: 0,
  notified: new Set(),
  lastNotify: new Map(),
  composerExpanded: false,
  initialRender: true,
};

export const curBot = () => (S.current ? S.bots.get(S.current) : null);
// A group chat is stored like a Bot (kind "group", with member Bot ids).
export const isGroup = (b) => !!b && b.kind === 'group';
export const realBots = () => [...S.bots.values()].filter((b) => !isGroup(b));
// The Bot that posted a message (in a group, the one whose name is on it).
export const ownerOf = (m) => S.bots.get((m.meta && m.meta.speaker) || m.bot_id);

export function computerName() {
  if (S.conn.mode !== 'remote') return thisDevice();
  return (S.computer && S.computer.hostname) || ((S.prefs.remoteNames || {})[S.conn.url]) || prettyHost(S.conn.url);
}

export function botComputerIsWindows() {
  if (S.computer && S.computer.os) return /win/i.test(S.computer.os);
  return S.conn.mode !== 'remote' && PLATFORM === 'win';
}

export const shellName = () => (botComputerIsWindows() ? 'PowerShell' : 'Terminal');
export const claudeReady = () => {
  const c = S.computer && S.computer.claude;
  return !c || !!(c.installed && c.logged_in);
};

// ───────────────────────────── latestTask (AbortController + sequence token) ─────────────────────────────
const _tasks = new Map();

/**
 * Starts a keyed async task. Any previous task for the same key is aborted and marked stale
 * so late responses from switching computers, chats, or screens can never overwrite newer state.
 */
export function latestTask(key, timeoutMs = 0) {
  const prev = _tasks.get(key);
  if (prev) {
    prev.aborted = true;
    clearTimeout(prev.timer);
    try {
      prev.ctl.abort();
    } catch {}
  }
  const ctl = new AbortController();
  const entry = { ctl, aborted: false, timer: 0 };
  if (timeoutMs > 0) entry.timer = setTimeout(() => ctl.abort(), timeoutMs);
  _tasks.set(key, entry);
  return {
    signal: ctl.signal,
    current: () => _tasks.get(key) === entry && !entry.aborted,
    clearTimer: () => clearTimeout(entry.timer),
    cancel: () => {
      entry.aborted = true;
      clearTimeout(entry.timer);
      try {
        ctl.abort();
      } catch {}
    },
  };
}

export const isAbortError = (e) => !!(e && (e.name === 'AbortError' || e.aborted));
