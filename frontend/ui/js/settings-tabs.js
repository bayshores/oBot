// Settings tabs: Permissions, Usage & plan (plus usage banner), and Updates (plus update banner).

import { $, EFFORTS, S, USAGE_URL, clamp, computerName, fmtUsd, h, icon, modelName } from './state.js';
import { avatar, btn, card, note, pillBtn, row, section, toast, toggleEl } from './ui.js';
import { api, copyText, openExternal } from './net.js';
import { layoutComposer } from './composer.js';
import { openSettings, putSettings, refreshSettingsData, updateSettings } from './settings.js';

// ───────────────────────────── Permissions ─────────────────────────────
const RULE = { noun: 'rule', max: 20, label: 'Applies to', hint: 'Say what the action is and who it involves, for example “Messages to sam@example.org”' };
const RULE_LISTS = [
  { key: 'review_ask', title: 'Ask first', explain: 'Check with me before any matching action', example: 'Spending more than $25', ...RULE },
  { key: 'review_allow', title: 'Auto-approve', explain: 'Run matching actions without asking', example: 'Messages to coworkers at example.org', ...RULE },
];
const PROTECTED_SITES = {
  key: 'protected_sites',
  title: 'Protected sites',
  explain: 'Bots can’t see code, pictures or files on these sites',
  example: 'teams.microsoft.com',
  noun: 'site',
  max: 50,
  label: 'Site',
  hint: 'Its subdomains are protected too. Add the sites its files open on as well. Code pasted as plain text is found by its look, so a short command inside a sentence can still show.',
  check: (v) => (/^\S+\.\S+$/.test(v) ? '' : 'Enter a website like example.com'),
};
const anchorOf = (L) => ({ review_ask: 'ask-first-rules', review_allow: 'auto-approve-rules' })[L.key] || L.key.replace(/_/g, '-');

async function saveRules(L, list) {
  const ui = S.settingsUI;
  ui.ruleBusy = true;
  const ok = await putSettings({ [L.key]: list }, anchorOf(L));
  ui.ruleBusy = false;
  if (ok) ui.ruleEdit = null;
  updateSettings();
}

function buildRuleEditor(L, rules, ed) {
  const ui = S.settingsUI;
  const ta = h('textarea', { class: 'field rule-input', rows: '1', maxlength: '1000', placeholder: L.example, 'aria-label': L.label });
  ta.value = ed.text || '';
  const err = h('div', { class: 'f-err', role: 'alert', hidden: true });
  const grow = () => {
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight + 2, 200) + 'px';
  };
  const cancel = () => {
    ui.ruleEdit = null;
    updateSettings();
  };
  const submit = () => {
    const curRules = (S.settings && S.settings[L.key]) || rules;
    const v = ta.value.trim();
    const bad = (m) => {
      err.textContent = m;
      err.hidden = false;
      ta.focus();
    };
    if (!v) return bad(`Enter a ${L.noun}`);
    const problem = L.check && L.check(v);
    if (problem) return bad(problem);
    if (curRules.some((r, i) => i !== ed.index && r.trim().toLowerCase() === v.toLowerCase())) return bad(`That ${L.noun} is already in the list`);
    if (ed.index === -1 && curRules.length >= L.max) return bad(`You can have up to ${L.max} ${L.noun}s`);
    const next = curRules.slice();
    if (ed.index === -1) next.push(v);
    else next[ed.index] = v;
    saveRules(L, next);
  };
  ta.addEventListener('input', () => {
    ed.text = ta.value;
    err.hidden = true;
    grow();
  });
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      submit();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      cancel();
    }
  });
  const el = h(
    'div',
    { class: 'set-row stack rule-editor' },
    h('label', { class: 'f-label' }, L.label),
    ta,
    err,
    h('div', { class: 'f-hint' }, L.hint),
    h('div', { class: 'row-actions' }, btn('Cancel', cancel), btn(`${ed.index === -1 ? 'Add' : 'Save'} ${L.noun}`, submit, 'primary'))
  );
  setTimeout(() => {
    if (ta.isConnected) {
      ta.focus();
      ta.setSelectionRange(ta.value.length, ta.value.length);
      grow();
    }
  }, 0);
  return el;
}

function renderRuleList(L, ui, st) {
  const rules = S.settings[L.key] || [];
  const Noun = L.noun[0].toUpperCase() + L.noun.slice(1);
  const ed = ui.ruleEdit && ui.ruleEdit.list === L.key ? ui.ruleEdit : null;
  const full = rules.length >= L.max;
  const addBtn = pillBtn(
    `Add ${Noun}`,
    () => {
      ui.ruleEdit = { list: L.key, index: -1, text: '' };
      updateSettings();
    },
    { 'aria-label': `Add ${Noun} to ${L.title}`, disabled: full || !!ui.ruleEdit || !!ui.ruleBusy }
  );
  const head = h(
    'div',
    { class: 'set-head', id: 'set-' + anchorOf(L) },
    h('div', { class: 'set-head-text' }, h('h3', { class: 'set-h3' }, L.title), h('div', { class: 'set-explain' }, L.explain)),
    full && h('span', { class: 'chip' }, `max ${L.max} ${L.noun}s`),
    addBtn
  );
  // Reuse the active editor DOM node so WS updates never steal focus from typing a rule.
  const editorNode = () => {
    if (st.editor && st.editor.ed === ed) return st.editor.el;
    const el = buildRuleEditor(L, rules, ed);
    st.editor = { ed, el };
    return el;
  };
  const rowsEl = [];
  rules.forEach((r, i) => {
    if (ed && ed.index === i) rowsEl.push(editorNode());
    else
      rowsEl.push(
        h(
          'div',
          { class: 'set-row rule-row' },
          h('div', { class: 'set-row-text' }, h('div', { class: 'rule-text' }, r)),
          h(
            'div',
            { class: 'set-row-ctl' },
            h('button', { class: 'ghost-btn', 'aria-label': `Edit ${L.title} ${L.noun} ${i + 1}`, 'data-tip': 'Edit', disabled: !!ui.ruleEdit, onclick: () => ((ui.ruleEdit = { list: L.key, index: i, text: r }), updateSettings()) }, icon('pencil', 15)),
            h('button', { class: 'ghost-btn danger', 'aria-label': `Delete ${L.title} ${L.noun} ${i + 1}`, 'data-tip': 'Delete', disabled: !!ui.ruleEdit, onclick: () => saveRules(L, rules.filter((_, j) => j !== i)) }, icon('trash', 15))
          )
        )
      );
  });
  if (ed && ed.index === -1) rowsEl.push(editorNode());
  return h('div', { class: 'set-section' }, head, rowsEl.length ? card(rowsEl) : null);
}

export const permissionsTab = {
  mount(ui) {
    const root = h('div');
    ui.tabState = { root, editor: null };
    return root;
  },
  update(ui) {
    const st = ui.tabState;
    if (!st) return;
    if (!ui.ruleEdit) st.editor = null;
    const s = S.settings;
    if (!s) {
      st.root.replaceChildren(
        !S.settingsLoadErr
          ? h('div', { class: 'set-card skeleton', 'aria-label': 'Loading' })
          : h(
              'div',
              { class: 'set-alert bad', role: 'alert' },
              h('div', { class: 'set-alert-text' }, h('div', { class: 'set-alert-title' }, 'Couldn’t load your permissions'), h('div', null, 'Rules and Auto-review settings can’t be shown or changed until they load')),
              pillBtn('Try again', () => refreshSettingsData())
            )
      );
      return;
    }
    const on = s.auto_review !== false;
    const kids = [h('div', { class: 'set-section' }, card(row('Auto-Review', toggleEl(on, (v) => putSettings({ auto_review: v }, 'auto-review')), 'Review oBot actions based on custom rules', '', 'auto-review')))];
    if (!on) {
      kids.push(
        h(
          'div',
          { class: 'set-alert warn' },
          icon('alert', 16),
          h('div', { class: 'set-alert-text' }, h('div', { class: 'set-alert-title' }, 'Rules are paused while Auto-review is turned off'), h('div', null, 'oBot runs actions without checking them. Tools set to Needs approval still ask.')),
          pillBtn('Turn on', () => putSettings({ auto_review: true }, 'auto-review'))
        )
      );
    }
    const lists = h('div', { class: 'rule-lists' + (on ? '' : ' dim') });
    for (const L of RULE_LISTS) lists.append(renderRuleList(L, ui, st));
    kids.push(lists, renderRuleList(PROTECTED_SITES, ui, st));

    const tr = s.allow_rules || [];
    if (tr.length) {
      kids.push(
        section(
          'Tool rules',
          card(tr.map((r) => row(h('span', { class: 'mono' }, r), h('button', { class: 'ghost-btn danger', 'aria-label': `Remove ${r}`, 'data-tip': 'Remove', onclick: () => putSettings({ allow_rules: tr.filter((x) => x !== r) }) }, icon('trash', 15))))),
          note('Exact tools and commands Claude Code runs without asking. “Always allow” on an approval adds one here.')
        )
      );
    }
    st.root.replaceChildren(...kids);
  },
};

// ───────────────────────────── Usage and plan ─────────────────────────────
function usageInfo() {
  const rl = S.usage && S.usage.rate_limit;
  if (!rl || rl.utilization == null) return null;
  return { pct: Math.round(clamp(rl.utilization, 0, 1.5) * 100), resetsAt: rl.resets_at || null, weekly: rl.window !== 'five_hour' };
}

function resetsText(unixSecs) {
  if (!unixSecs) return '';
  const d = new Date(unixSecs * 1000);
  const now = new Date();
  const day0 = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((day0(d) - day0(now)) / 86400000);
  if (days <= 0) return 'Resets today';
  return `Resets in ${days} day${days === 1 ? '' : 's'}`;
}

const plural = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? '' : 's'}`;
const fmtTokens = (n) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${(n / 1e3).toFixed(1)}k` : String(n || 0));

function usageByModel(rows, s) {
  const range = (S.settingsUI && S.settingsUI.usageRange) || 'week';
  const seg = h(
    'div',
    { class: 'segmented', role: 'radiogroup', 'aria-label': 'Time range' },
    [
      ['week', 'This week'],
      ['total', 'All time'],
    ].map(([v, l]) => h('button', { class: range === v ? 'on' : '', role: 'radio', 'aria-checked': String(range === v), onclick: () => ((S.settingsUI.usageRange = v), updateSettings()) }, l))
  );
  const chatModel = modelName((s && (s.default_model || s.model_default)) || 'claude-sonnet-5-5');
  const routineModel = s && s.routine_model ? `${modelName(s.routine_model)}, ${(EFFORTS.find(([v]) => v === (s.routine_effort || 'high')) || [, 'High'])[1].toLowerCase()} effort` : 'the Bot’s own model';
  const KINDS = [
    ['chat', 'Chats', `The Bot’s own model. Now ${chatModel}, unless a Bot picks its own.`],
    ['routine', 'Routines', `Now ${routineModel}. The Bot’s model also runs a routine when it writes the routine’s steps or takes over.`],
    ['check', 'Background checks', 'Auto-Review checking an action, and picking who answers in a group chat.'],
    ['', 'Earlier', 'Before oBot recorded models and tokens.'],
  ];
  const tokens = (t) => [`${fmtTokens(t.input)} in`, `${fmtTokens(t.output)} out`, `${fmtTokens(t.cache_read)} cache read`, `${fmtTokens(t.cache_write)} cache write`].join(' · ');
  const groups = KINDS.map(([kind, label, sub]) => {
    const mine = rows.filter((r) => r.kind === kind && r[range].runs > 0).sort((a, b) => b[range].cost_usd - a[range].cost_usd);
    if (!mine.length) return null;
    const sum = mine.reduce((n, r) => n + r[range].cost_usd, 0);
    return section(
      label,
      card(mine.map((r) => row(kind ? modelName(r.model) || 'Unknown model' : 'All models', h('span', { class: 'val' }, fmtUsd(r[range].cost_usd)), `${plural(r[range].runs, kind === 'check' ? 'check' : 'turn')} · ${tokens(r[range])}`))),
      note(`${sub} Total ${fmtUsd(sum)}.`)
    );
  }).filter(Boolean);
  return h(
    'div',
    null,
    section('Usage by model', card(row('Show', seg, range === 'week' ? 'The last 7 days' : 'Since oBot started counting'))),
    groups.length ? groups : note(range === 'week' ? 'Nothing used in the last 7 days.' : 'Nothing used yet.')
  );
}

export const usageTab = {
  mount(ui) {
    const meterSlot = h('div');
    const planSlot = h('div');

    // Mount API key input ONCE so live usage.updated WS events never wipe what the user is typing.
    const keyIn = h('input', { class: 'field', type: 'password', placeholder: 'sk-ant-…', autocomplete: 'off', 'aria-label': 'Anthropic API key' });
    const saveKey = () => {
      const v = keyIn.value.trim();
      if (!v) return keyIn.focus();
      putSettings({ api_key: v, auth_mode: 'api_key' }).then((ok) => {
        if (ok) {
          keyIn.value = '';
          toast('API key saved');
        }
      });
    };
    keyIn.addEventListener('keydown', (e) => e.key === 'Enter' && saveKey());
    const removeKeyBtn = btn('Remove', () => putSettings({ api_key: '', auth_mode: 'subscription' }).then((ok) => ok && toast('API key removed')), 'danger');
    const keyRow = h('div', { class: 'set-row' }, h('div', { class: 'inline-form grow' }, keyIn, btn('Save', saveKey, 'primary'), removeKeyBtn));

    const subRadio = h('input', { type: 'radio', name: 'auth' });
    const subSub = h('div', { class: 'set-row-sub' });
    const subLabel = h('label', { class: 'set-row radio-row' }, subRadio, h('span', { class: 'radio-dot' }), h('div', { class: 'set-row-text' }, h('div', { class: 'set-row-title' }, 'Claude subscription'), subSub));
    subRadio.addEventListener('change', () => putSettings({ auth_mode: 'subscription' }));

    const keyRadio = h('input', { type: 'radio', name: 'auth' });
    const keySub = h('div', { class: 'set-row-sub' });
    const keyLabel = h('label', { class: 'set-row radio-row' }, keyRadio, h('span', { class: 'radio-dot' }), h('div', { class: 'set-row-text' }, h('div', { class: 'set-row-title' }, 'Anthropic API key'), keySub));
    keyRadio.addEventListener('change', () => {
      if (S.settings && S.settings.api_key_set) putSettings({ auth_mode: 'api_key' });
      else {
        keyIn.focus();
        toast('Paste your API key and press Save');
      }
    });

    const authSec = section('Sign-in method', card(subLabel, keyLabel, keyRow), note('The key is stored only on the computer where bots run.'));
    const breakdownSlot = h('div');

    ui.tabState = { meterSlot, planSlot, authSec, keyIn, removeKeyBtn, subRadio, subSub, subLabel, keyRadio, keySub, keyLabel, breakdownSlot };
    return h('div', null, meterSlot, planSlot, authSec, breakdownSlot);
  },

  update(ui) {
    const st = ui.tabState;
    if (!st) return;
    const s = S.settings;
    const u = S.usage;
    const claude = (S.computer && S.computer.claude) || {};
    const info = usageInfo();

    st.meterSlot.replaceChildren(
      h(
        'div',
        { class: 'set-section', id: 'set-usage' },
        h(
          'div',
          { class: 'set-card usage-card' },
          h('div', { class: 'usage-title' }, info && !info.weekly ? 'Usage this 5-hour window' : 'Usage this week'),
          info ? h('div', { class: 'usage-big' }, h('span', { class: 'num' }, `${info.pct}%`), h('span', { class: 'unit' }, 'used')) : h('div', { class: 'usage-big' }, h('span', { class: 'num dim' }, '—')),
          h('div', { class: 'meter big' }, h('div', { class: 'meter-fill', style: { width: clamp(info ? info.pct : 0, 0, 100) + '%' } })),
          h('div', { class: 'usage-sub' }, info ? resetsText(info.resetsAt) : 'Shows up after your Bots’ next reply.')
        ),
        note(info && !info.weekly ? 'Part of your subscription. Renews every 5 hours.' : 'Part of your subscription. Renews every week.')
      )
    );

    const plan = claude.subscription ? claude.subscription[0].toUpperCase() + claude.subscription.slice(1) : '';
    st.planSlot.replaceChildren(
      section(
        'Your plan',
        card(row(plan ? `Current plan: ${plan}` : 'Current plan', pillBtn(h('span', { class: 'btn-ext' }, 'Open claude.ai', icon('external', 13)), () => openExternal(USAGE_URL)), 'View, change, or upgrade your plan on claude.ai'))
      )
    );

    st.authSec.hidden = !s;
    if (s) {
      const usingKey = s.auth_mode === 'api_key';
      st.subRadio.checked = !usingKey;
      st.subLabel.classList.toggle('on', !usingKey);
      st.subSub.textContent = claude.logged_in
        ? `Signed in to Claude Code as ${claude.email || 'your account'}${claude.subscription ? ` · ${claude.subscription}` : ''}`
        : claude.installed
          ? 'Claude Code isn’t signed in on that computer. Open a terminal there, run claude, and log in.'
          : 'Install Claude Code on the computer where bots run, then run claude and log in.';

      st.keyRadio.checked = usingKey;
      st.keyLabel.classList.toggle('on', usingKey);
      st.keySub.textContent = s.api_key_locked ? 'The saved key can’t be unlocked on this computer. Enter it again.' : s.api_key_set ? `Key saved: ${s.api_key_hint || '••••'}` : 'Pay per use with a key from console.anthropic.com.';
      st.keyIn.placeholder = s.api_key_set ? 'Enter a new key to replace it' : 'sk-ant-…';
      st.removeKeyBtn.hidden = !s.api_key_set;
    }

    const parts = [];
    if (u && (u.by_model || []).length) parts.push(usageByModel(u.by_model, s));
    if (u && (u.per_bot || []).length) {
      const per = u.per_bot.slice().sort((a, b) => (b.cost_usd || 0) - (a.cost_usd || 0));
      parts.push(
        section(
          'Usage by Bot',
          card(
            per.map((p) => {
              const b = S.bots.get(p.bot_id);
              return row(h('span', { class: 'bot-inline' }, avatar(b || {}, 22), h('span', null, b ? b.name : 'Deleted Bot')), h('span', { class: 'val' }, fmtUsd(p.cost_usd)), [plural(p.chat_turns || 0, 'chat turn'), p.routine_runs && plural(p.routine_runs, 'routine run')].filter(Boolean).join(' · '));
            })
          ),
          note(`This week ${fmtUsd(u.week_cost_usd)} · all time ${fmtUsd(u.total_cost_usd)}. Estimated by Claude Code. On a subscription you aren’t charged this. It shows what the same usage would cost with an API key.`)
        )
      );
    }
    st.breakdownSlot.replaceChildren(...parts);
  },
};

export function renderUsageBanner() {
  const el = $('#usageBanner');
  if (!el) return;
  const info = usageInfo();
  let th = 0;
  if (info && info.weekly) th = info.pct >= 100 ? 100 : info.pct >= 90 ? 90 : info.pct >= 75 ? 75 : 0;
  const key = th ? `${th}:${(info && info.resetsAt) || ''}` : '';
  let dismissed = '';
  try {
    dismissed = localStorage.getItem('obot.usageWarning') || '';
  } catch {}
  const show = !!th && dismissed !== key;
  const was = !el.hidden;
  el.hidden = !show;
  if (show) {
    el.textContent = '';
    el.append(
      icon('alert', 15),
      h('span', { class: 'ub-text' }, th === 100 ? 'You’ve used all of this week’s usage.' : `You’ve used ${info.pct}% of this week’s usage.`),
      h('button', { class: 'btn small primary', onclick: () => openExternal(USAGE_URL) }, th === 100 ? 'Upgrade' : 'See plans'),
      h(
        'button',
        {
          class: 'ghost-btn sm',
          'aria-label': 'Close usage notice',
          onclick: () => {
            try {
              localStorage.setItem('obot.usageWarning', key);
            } catch {}
            renderUsageBanner();
          },
        },
        icon('x', 14)
      )
    );
  }
  if (was !== show) layoutComposer();
}

// ───────────────────────────── oBot & Claude Code updates ─────────────────────────────
const serverUpdates = () => !window.__TAURI_INTERNALS__ || S.conn.mode === 'remote';

export async function checkForUpdates() {
  const T = window.__TAURI_INTERNALS__;
  const out = { app: null, server: null };
  const jobs = [];
  if (T) jobs.push(T.invoke('app_update_check').then((r) => (out.app = r), (e) => (out.app = { error: String(e) })));
  if (serverUpdates()) jobs.push(api('/api/update').then((r) => (out.server = r), (e) => (out.server = { error: (e && e.message) || 'Couldn’t check for updates.' })));
  await Promise.all(jobs);
  if (out.server && out.server.current) S.version = out.server.current;
  S.updates = out;
  renderUpdateBanner();
  updateSettings();
}

function pendingUpdate() {
  const u = S.updates || {};
  const server = u.server && u.server.available ? u.server : null;
  const app = u.app && u.app.available ? u.app : null;
  return server || app ? { version: (server || app).latest, server, app } : null;
}

async function waitForServer(version) {
  for (let i = 0; i < 60; i++) {
    await new Promise((r) => setTimeout(r, 2000));
    try {
      const r = await api('/api/hello');
      if (r && r.version === version) return true;
    } catch {}
  }
  return false;
}

async function installUpdates(which) {
  const p = pendingUpdate();
  if (!p || S.updating) return;
  const doServer = p.server && which !== 'app';
  const doApp = p.app && which !== 'server';
  if (doServer && !p.server.can_install) {
    openSettings('updates');
    return;
  }
  S.updating = true;
  renderUpdateBanner();
  updateSettings();
  try {
    if (doServer) {
      const where = window.__TAURI_INTERNALS__ ? computerName() : 'this computer';
      toast(`Updating oBot on ${where}… It’s back in a moment.`);
      await api('/api/update', { method: 'POST' });
      if (await waitForServer(p.server.latest)) toast(`oBot on ${where} is now version ${p.server.latest}`);
      else toast(`oBot on ${where} hasn’t come back yet. Check that it’s on.`, 'error');
    }
    if (doApp) {
      toast('Updating this app… It restarts by itself.');
      await window.__TAURI_INTERNALS__.invoke('app_update_install');
    }
  } catch (e) {
    toast((e && e.message) || String(e), 'error');
  }
  S.updating = false;
  checkForUpdates();
}

export function renderUpdateBanner() {
  const el = $('#updateBanner');
  if (!el) return;
  const p = pendingUpdate();
  let dismissed = '';
  try {
    dismissed = localStorage.getItem('obot.updateDismissed') || '';
  } catch {}
  const show = !!p && dismissed !== p.version && !S.updating;
  const was = !el.hidden;
  el.hidden = !show;
  if (show) {
    el.textContent = '';
    el.append(
      icon('download', 15),
      h('span', { class: 'ub-text' }, `oBot ${p.version} is available.`),
      h('button', { class: 'btn small primary', onclick: () => installUpdates() }, 'Update'),
      h(
        'button',
        {
          class: 'ghost-btn sm',
          'aria-label': 'Dismiss update notice',
          onclick: () => {
            try {
              localStorage.setItem('obot.updateDismissed', p.version);
            } catch {}
            renderUpdateBanner();
          },
        },
        icon('x', 14)
      )
    );
  }
  if (was !== show) layoutComposer();
}

function obotUpdateRows(copyBtn) {
  const ui = S.settingsUI;
  const U = S.updates || {};
  const checkBtn = () =>
    pillBtn(
      ui.updChecking ? 'Checking…' : 'Check for Updates',
      async () => {
        ui.updChecking = true;
        updateSettings();
        await checkForUpdates();
        ui.updChecking = false;
        updateSettings();
      },
      { disabled: !!ui.updChecking || !!S.updating }
    );
  const one = (label, info, current, which) => {
    let sub = 'Checks for a new version every few hours.';
    let action = checkBtn();
    if (info && info.error) sub = info.error;
    else if (info && info.available && info.can_install === false) sub = `Version ${info.latest} is available. ${info.why_not || ''}`;
    else if (info && info.available) {
      sub = `Version ${info.latest} is available.`;
      action = pillBtn(S.updating ? 'Updating…' : `Update to ${info.latest}`, () => installUpdates(which), { disabled: !!S.updating });
    } else if (info) sub = 'You’re up to date.';
    return row(label, h('span', { class: 'ver' }, `Version ${current || '—'}`, current && copyBtn(current), action), sub, '', 'update-' + which);
  };
  const rows = [];
  if (window.__TAURI_INTERNALS__) rows.push(one('This app', U.app, (U.app && U.app.current) || '', 'app'));
  if (serverUpdates()) rows.push(one(window.__TAURI_INTERNALS__ ? `oBot on ${computerName()}` : 'oBot', U.server, S.version, 'server'));
  if (serverUpdates() && S.settings) {
    rows.push(row('Update automatically', toggleEl(S.settings.auto_update !== false, (v) => putSettings({ auto_update: v }, 'auto-update')), `Installs new versions of oBot on ${window.__TAURI_INTERNALS__ ? computerName() : 'this computer'} by itself when no Bot is working.`, '', 'auto-update'));
  }
  return rows;
}

export const updatesTab = {
  mount(ui) {
    const root = h('div');
    ui.tabState = { root };
    return root;
  },
  update(ui) {
    const st = ui.tabState;
    if (!st) return;
    const claude = (S.computer && S.computer.claude) || {};
    const up = ui.upd;
    const cv = (claude.version || '').replace(/^v/, '').split(' ')[0];
    const check = async () => {
      up.busy = true;
      up.status = 'Looking for updates…';
      updateSettings();
      try {
        const r = await api('/api/claude/update', { method: 'POST' });
        const text = (r && r.output) || '';
        const last = text.split('\n').map((l) => l.trim()).filter(Boolean).pop() || '';
        const upToDate = (r && (r.code === 'up_to_date' || r.up_to_date)) || /up to date|latest/i.test(text);
        up.status = r && r.ok ? (upToDate ? 'You’re up to date' : last || 'Claude Code was updated') : last || 'Couldn’t check for updates. Make sure you’re online, then retry.';
        up.bad = !(r && r.ok);
        api('/api/computer').then((c) => {
          S.computer = c;
          updateSettings();
        });
      } catch (e) {
        up.status = e && e.network ? 'Couldn’t check for updates. Make sure you’re online, then retry.' : e.message;
        up.bad = true;
      }
      up.busy = false;
      updateSettings();
    };
    const copyBtn = (v) => h('button', { class: 'ghost-btn sm', 'aria-label': 'Copy version', 'data-tip': 'Copy version', onclick: () => copyText(v) }, icon('copy', 14));
    st.root.replaceChildren(
      section('oBot Updates', card(obotUpdateRows(copyBtn))),
      section(
        'Claude Code Updates',
        card(
          row(
            'Version',
            h('span', { class: 'ver' }, claude.installed ? `Version ${cv || '?'}` : 'Not installed', claude.installed && cv && copyBtn(cv), claude.installed && pillBtn(up.busy ? 'Checking…' : 'Check for Updates', check, { disabled: !!up.busy })),
            up.status ? h('span', { class: up.bad ? 'err' : '' }, up.status) : claude.installed ? 'Claude Code also updates itself in the background.' : 'Install Claude Code on the computer where Bots run.'
          )
        )
      )
    );
  },
};
