// Settings › Connections: Google, Microsoft, GitHub OAuth, shared bot-scope picker, and bookmarklet share.

import { S, h, icon, isGroup, spinner } from './state.js';
import { avatar, btn, card, confirmDialog, notConnected, note, pillBtn, row, selectEl, toast } from './ui.js';
import { api, fail, openExternal } from './net.js';
import { orderedBots } from './sidebar.js';
import { shareSection } from './search.js';
import { updateSettings } from './settings.js';

const PROVIDER_LOGO = {
  google:
    '<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path fill="#4285F4" d="M22.6 12.3c0-.8-.1-1.5-.2-2.3H12v4.3h5.9a5 5 0 01-2.2 3.3v2.8h3.6c2.1-1.9 3.3-4.8 3.3-8.1z"/><path fill="#34A853" d="M12 23c3 0 5.5-1 7.3-2.7l-3.6-2.8c-1 .7-2.2 1.1-3.7 1.1-2.9 0-5.3-1.9-6.2-4.5H2.1v2.9A11 11 0 0012 23z"/><path fill="#FBBC05" d="M5.8 14.1a6.6 6.6 0 010-4.2V7H2.1a11 11 0 000 10z"/><path fill="#EA4335" d="M12 5.4c1.6 0 3.1.6 4.2 1.7l3.2-3.2A11 11 0 002.1 7l3.7 2.9C6.7 7.3 9.1 5.4 12 5.4z"/></svg>',
  github:
    '<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path fill="currentColor" d="M12 1.5a10.5 10.5 0 00-3.3 20.5c.5.1.7-.2.7-.5v-1.8c-2.9.6-3.5-1.4-3.5-1.4-.5-1.2-1.2-1.5-1.2-1.5-.9-.6.1-.6.1-.6 1 .1 1.6 1.1 1.6 1.1.9 1.6 2.5 1.1 3.1.9.1-.7.4-1.1.7-1.4-2.3-.3-4.8-1.2-4.8-5.2 0-1.1.4-2.1 1.1-2.8-.1-.3-.5-1.3.1-2.8 0 0 .9-.3 2.9 1.1a10 10 0 015.2 0c2-1.4 2.9-1.1 2.9-1.1.6 1.5.2 2.5.1 2.8.7.8 1.1 1.7 1.1 2.8 0 4-2.5 4.9-4.8 5.2.4.3.7 1 .7 1.9v2.9c0 .3.2.6.7.5A10.5 10.5 0 0012 1.5z"/></svg>',
  microsoft:
    '<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path fill="#F25022" d="M2 2h9.5v9.5H2z"/><path fill="#7FBA00" d="M12.5 2H22v9.5h-9.5z"/><path fill="#00A4EF" d="M2 12.5h9.5V22H2z"/><path fill="#FFB900" d="M12.5 12.5H22V22h-9.5z"/></svg>',
};
const PROVIDER_NAME = { google: 'Google', microsoft: 'Microsoft', github: 'GitHub' };

function providerLogo(p) {
  const el = h('span', { class: 'acct-logo' });
  el.innerHTML = PROVIDER_LOGO[p] || '';
  return el;
}

function signInReturn() {
  const local = /^(127\.0\.0\.1|localhost|\[::1\])$/.test(location.hostname);
  return local ? location.origin + '/oauth/callback' : null;
}

async function connectAccount(provider, reconnect) {
  const ui = S.settingsUI;
  const back = signInReturn() || 'http://127.0.0.1:1/oauth/callback';
  try {
    const r = await api('/api/accounts/connect', { method: 'POST', body: { provider, redirect: back, reconnect: reconnect || null } });
    ui.connect = { provider, reconnect: reconnect || null, url: r.url, paste: '', manual: !signInReturn(), err: '' };
    openExternal(r.url);
  } catch (e) {
    fail(e);
    return;
  }
  updateSettings();
}

export function scopeText(bots, button) {
  if (!bots) return 'All Bots can use it';
  const names = bots.map((id) => S.bots.get(id)).filter(Boolean).map((b) => b.name);
  if (!names.length) return `No Bots can use it. Use ${button} to pick some.`;
  const list = names.length === 1 ? names[0] : names.slice(0, -1).join(', ') + ' and ' + names[names.length - 1];
  return `Only ${list} can use it`;
}

export function botScopePicker(st, onChange) {
  const wrap = h('div', { class: 'scope-pick' });
  const list = h('div', { class: 'secret-bots', role: 'group', 'aria-label': 'Bots that can use it' });
  const draw = () => {
    list.hidden = st.bots === null;
    list.replaceChildren(
      ...orderedBots().filter((b) => !isGroup(b)).map((b) => {
        const on = st.bots !== null && st.bots.includes(b.id);
        return h(
          'button',
          {
            type: 'button',
            class: 'secret-bot' + (on ? ' on' : ''),
            'aria-pressed': on ? 'true' : 'false',
            onclick: () => {
              st.bots = on ? st.bots.filter((x) => x !== b.id) : [...st.bots, b.id];
              draw();
              onChange && onChange();
            },
          },
          avatar(b, 20),
          h('span', null, b.name),
          on ? icon('check', 14) : null
        );
      })
    );
  };
  const sel = selectEl(st.bots === null ? 'all' : 'some', [['all', 'All Bots'], ['some', 'Only the Bots I pick']], (v) => {
    st.bots = v === 'all' ? null : st.bots || [];
    draw();
    onChange && onChange();
  });
  draw();
  wrap.append(sel, list);
  return wrap;
}

async function connectGithub() {
  const ui = S.settingsUI;
  try {
    const r = await api('/api/github/connect', { method: 'POST' });
    ui.github = { code: r.user_code, url: r.verification_uri || 'https://github.com/login/device', err: '' };
  } catch (e) {
    fail(e);
    return;
  }
  updateSettings();
}

function githubCodeCard(c) {
  const ui = S.settingsUI;
  const copyOpen = async () => {
    try {
      await navigator.clipboard.writeText(c.code);
      toast('Code copied');
    } catch (_) {}
    openExternal(c.url);
  };
  const cancel = () => {
    api('/api/github/connect', { method: 'DELETE' }).catch(() => {});
    ui.github = null;
    updateSettings();
  };
  return card(
    h(
      'div',
      { class: 'set-row stack acct-wait' },
      c.err ? h('div', { class: 'f-err', role: 'alert' }, c.err) : h('div', { class: 'acct-wait-head' }, spinner('xs'), h('span', null, 'Enter this code on GitHub')),
      !c.err && h('div', { class: 'gh-code mono', 'aria-label': 'Code: ' + c.code.split('').join(' ') }, c.code),
      !c.err && h('div', { class: 'f-hint' }, `Open ${c.url.replace(/^https:\/\//, '')}, type the code, then click Authorize. This page updates by itself when you’re done.`),
      h('div', { class: 'row-actions' }, btn('Cancel', cancel), c.err ? btn('Try again', () => ((ui.github = null), connectGithub()), 'primary') : btn('Copy code and open GitHub', copyOpen, 'primary'))
    )
  );
}

function githubScopeForm(gh) {
  const ui = S.settingsUI;
  const ed = ui.ghEdit;
  const err = h('div', { class: 'f-err', role: 'alert', hidden: true });
  const save = async (e) => {
    if (ed.bots !== null && !ed.bots.length) {
      err.textContent = 'Pick at least one Bot, or choose All Bots';
      err.hidden = false;
      return;
    }
    e.currentTarget.disabled = true;
    try {
      S.settings = await api('/api/github', { method: 'PATCH', body: { bots: ed.bots } });
      ui.ghEdit = null;
    } catch (x) {
      e.currentTarget.disabled = false;
      err.textContent = x.message;
      err.hidden = false;
      return;
    }
    updateSettings();
  };
  return h(
    'div',
    { class: 'set-row stack secret-form' },
    h('div', { class: 'acct-name' }, providerLogo('github'), h('span', null, gh.login)),
    h('label', { class: 'f-label' }, 'Which Bots can use it'),
    botScopePicker(ed, () => (err.hidden = true)),
    err,
    h('div', { class: 'row-actions' }, btn('Cancel', () => ((ui.ghEdit = null), updateSettings())), btn('Save', save, 'primary'))
  );
}

async function removeGithub() {
  const gh = S.settings && S.settings.github;
  const ok = await confirmDialog({
    title: `Remove GitHub (${gh ? gh.login : ''})?`,
    body: 'Bots can no longer use GitHub, and oBot forgets its access. To also remove oBot from your GitHub account, open github.com › Settings › Applications › Authorized OAuth Apps.',
    confirmText: 'Remove',
    danger: true,
  });
  if (!ok) return;
  try {
    S.settings = await api('/api/github', { method: 'DELETE' });
  } catch (e) {
    fail(e);
  }
  updateSettings();
}

function githubSection(s, busy) {
  const ui = S.settingsUI;
  const gh = s.github;
  const ready = (s.accounts_ready || {}).github;
  const body = [];
  if (ui.github) body.push(githubCodeCard(ui.github));
  else if (gh && ui.ghEdit) body.push(card(githubScopeForm(gh)));
  else if (gh)
    body.push(
      card(
        row(
          h('span', { class: 'acct-name' }, providerLogo('github'), h('span', null, gh.login), gh.needs_reconnect && h('span', { class: 'chip warn' }, 'Signed out')),
          h(
            'div',
            { class: 'secret-ctl' },
            gh.needs_reconnect && pillBtn('Reconnect', connectGithub, { disabled: busy || !ready }),
            pillBtn('Bots', () => ((ui.ghEdit = { bots: gh.bots ? gh.bots.slice() : null }), updateSettings()), { disabled: busy, 'aria-label': 'Which Bots can use GitHub' }),
            pillBtn('Remove', removeGithub, { disabled: busy, 'aria-label': 'Remove GitHub' })
          ),
          h(
            'span',
            null,
            h('span', { class: 'secret-desc' }, 'Repos, files, issues and pull requests, including private ones'),
            h('span', { class: 'secret-access' }, scopeText(gh.bots, 'Bots')),
            gh.needs_reconnect && h('span', { class: 'secret-problem' }, 'GitHub stopped accepting oBot’s access (for example after it was removed on github.com). Click Reconnect.')
          )
        )
      )
    );
  else body.push(h('div', { class: 'acct-connects' }, h('button', { class: 'btn pill acct-connect', disabled: busy || !ready, onclick: connectGithub }, providerLogo('github'), h('span', null, 'Connect GitHub'))), !ready ? h('div', { class: 'f-hint' }, 'GitHub sign-in isn’t set up in this version of oBot yet.') : null);
  return h(
    'div',
    { class: 'set-section' },
    h('div', { class: 'set-head' }, h('div', { class: 'set-head-text' }, h('h3', { class: 'set-h3' }, 'GitHub'), h('div', { class: 'set-explain' }, 'Lets your Bots read your repos, issues and pull requests, and work on code. Comments, new issues and pushes always ask you first.'))),
    ...body
  );
}

function buildConnectingCard(c) {
  const ui = S.settingsUI;
  const name = PROVIDER_NAME[c.provider];
  const pasteIn = h('input', { class: 'field mono', value: c.paste || '', placeholder: 'http://127.0.0.1:…/oauth/callback?state=…&code=…', spellcheck: 'false', autocomplete: 'off', 'aria-label': 'Address from the browser' });
  const err = h('div', { class: 'f-err', role: 'alert', hidden: !c.err }, c.err || '');
  pasteIn.addEventListener('input', () => ((c.paste = pasteIn.value), (err.hidden = true)));
  const finish = async (e) => {
    const url = pasteIn.value.trim();
    if (!url) return pasteIn.focus();
    e.currentTarget.disabled = true;
    try {
      const r = await api('/api/accounts/finish', { method: 'POST', body: { url } });
      ui.connect = null;
      toast(`${r.email} is connected`);
    } catch (x) {
      c.err = x.message;
      e.currentTarget.disabled = false;
      err.textContent = x.message;
      err.hidden = false;
      return;
    }
    updateSettings();
  };
  return h(
    'div',
    { class: 'set-section' },
    card(
      h(
        'div',
        { class: 'set-row stack acct-wait' },
        h('div', { class: 'acct-wait-head' }, spinner('xs'), h('span', null, `Sign in to ${name} in your browser`)),
        h('div', { class: 'f-hint' }, c.manual ? 'When you finish, the browser shows an error page. That’s expected: copy the whole address from its address bar and paste it below.' : 'Choose your account and allow access. This page updates by itself when you’re done.'),
        h('label', { class: 'f-label' }, c.manual ? 'Address from the browser' : 'Didn’t come back? Paste the address from your browser’s address bar'),
        pasteIn,
        err,
        h(
          'div',
          { class: 'row-actions' },
          btn('Open sign-in again', () => openExternal(c.url)),
          btn('Cancel', () => ((ui.connect = null), updateSettings())),
          btn('Finish', finish, 'primary')
        )
      )
    )
  );
}

function accountScopeForm(a) {
  const ui = S.settingsUI;
  const ed = ui.acctEdit;
  const err = h('div', { class: 'f-err', role: 'alert', hidden: true });
  const save = async (e) => {
    if (ed.bots !== null && !ed.bots.length) {
      err.textContent = 'Pick at least one Bot, or choose All Bots';
      err.hidden = false;
      return;
    }
    e.currentTarget.disabled = true;
    try {
      S.settings = await api('/api/accounts/' + encodeURIComponent(a.id), { method: 'PATCH', body: { bots: ed.bots } });
      ui.acctEdit = null;
    } catch (x) {
      e.currentTarget.disabled = false;
      err.textContent = x.message;
      err.hidden = false;
      return;
    }
    updateSettings();
  };
  return h(
    'div',
    { class: 'set-row stack secret-form' },
    h('div', { class: 'acct-name' }, providerLogo(a.provider), h('span', null, a.email)),
    h('label', { class: 'f-label' }, 'Which Bots can use it'),
    botScopePicker(ed, () => (err.hidden = true)),
    err,
    h('div', { class: 'row-actions' }, btn('Cancel', () => ((ui.acctEdit = null), updateSettings())), btn('Save', save, 'primary'))
  );
}

async function removeAccount(a) {
  const ok = await confirmDialog({ title: `Remove ${a.email}?`, body: 'Bots can no longer use this account. oBot signs out of it and forgets the sign-in.', confirmText: 'Remove', danger: true });
  if (!ok) return;
  try {
    S.settings = await api('/api/accounts/' + encodeURIComponent(a.id), { method: 'DELETE' });
  } catch (e) {
    fail(e);
  }
  updateSettings();
}

export const connectionsTab = {
  mount(ui) {
    const root = h('div');
    ui.tabState = { root, connectCard: null };
    return root;
  },
  update(ui) {
    const st = ui.tabState;
    if (!st) return;
    const s = S.settings;
    if (!s) {
      st.root.replaceChildren(notConnected());
      return;
    }
    const ready = s.accounts_ready || {};
    const accounts = s.accounts || [];
    const busy = !!ui.connect || !!ui.acctEdit || !!ui.github || !!ui.ghEdit;
    const connectBtn = (p) =>
      h('button', { class: 'btn pill acct-connect', disabled: busy || !ready[p], onclick: () => connectAccount(p) }, providerLogo(p), h('span', null, p === 'google' ? 'Connect Google' : 'Connect Microsoft'));

    const kids = [
      h(
        'div',
        { class: 'set-section' },
        h('div', { class: 'set-head' }, h('div', { class: 'set-head-text' }, h('h3', { class: 'set-h3' }, 'Email, calendar and files'), h('div', { class: 'set-explain' }, 'Connect Google or Microsoft so your Bots can read, write and organize email, manage your calendar and, with Google, work with your Google Drive files. You sign in once and stay connected.'))),
        h('div', { class: 'acct-connects' }, connectBtn('google'), connectBtn('microsoft')),
        !ready.google || !ready.microsoft ? h('div', { class: 'f-hint' }, `${[!ready.google && 'Google', !ready.microsoft && 'Microsoft'].filter(Boolean).join(' and ')} sign-in isn’t set up in this version of oBot yet.`) : null
      ),
    ];

    if (ui.connect) {
      if (!st.connectCard || st.connectCard.ref !== ui.connect) st.connectCard = { ref: ui.connect, el: buildConnectingCard(ui.connect) };
      kids.push(st.connectCard.el);
    } else {
      st.connectCard = null;
    }

    const rows = accounts.map((a) => {
      if (ui.acctEdit && ui.acctEdit.id === a.id) return accountScopeForm(a);
      return row(
        h('span', { class: 'acct-name' }, providerLogo(a.provider), h('span', null, a.email), a.needs_reconnect && h('span', { class: 'chip warn' }, 'Signed out')),
        h(
          'div',
          { class: 'secret-ctl' },
          a.needs_reconnect && pillBtn('Reconnect', () => connectAccount(a.provider, a.id), { disabled: busy }),
          !a.needs_reconnect && a.missing && a.missing.length > 0 && pillBtn('Update permissions', () => connectAccount(a.provider, a.id), { disabled: busy, 'aria-label': `Allow more features for ${a.email}` }),
          pillBtn('Bots', () => ((ui.acctEdit = { id: a.id, bots: a.bots ? a.bots.slice() : null }), updateSettings()), { disabled: busy, 'aria-label': `Which Bots can use ${a.email}` }),
          pillBtn('Remove', () => removeAccount(a), { disabled: busy, 'aria-label': `Remove ${a.email}` })
        ),
        h(
          'span',
          null,
          h('span', { class: 'secret-desc' }, a.services),
          h('span', { class: 'secret-access' }, scopeText(a.bots, 'Bots')),
          a.needs_reconnect && h('span', { class: 'secret-problem' }, `${PROVIDER_NAME[a.provider]} stopped accepting oBot’s sign-in (for example after a password change). Click Reconnect and sign in again.`),
          !a.needs_reconnect && a.missing && a.missing.length > 0 && h('span', { class: 'secret-access' }, `Not allowed yet: ${a.missing.join(', ')}. Click Update permissions, sign in and tick every box on the permission screen.`)
        )
      );
    });
    kids.push(
      h('div', { class: 'set-section' }, h('div', { class: 'set-label' }, 'Connected accounts'), rows.length ? card(rows) : card(h('div', { class: 'set-empty' }, 'No accounts connected yet'))),
      note('Sending email, inviting people to events and deleting always ask you first with an Allow / Deny card. oBot keeps the sign-in encrypted on the computer your Bots run on.'),
      githubSection(s, busy),
      shareSection()
    );
    st.root.replaceChildren(...kids);
  },
};
