// Settings › Vault: saved logins, contact info, secrets, CSV import, and persistent non-destructive search.

import { S, h, icon } from './state.js';
import { btn, card, confirmDialog, notConnected, note, openModal, pillBtn, row, section, showMenu } from './ui.js';
import { api, fail } from './net.js';
import { updateSettings } from './settings.js';
import { botScopePicker, scopeText } from './settings-connections.js';

function secretNameProblem(n) {
  if (!n) return 'Enter an environment variable name';
  if (n.length > 128) return 'Too long. Maximum length is 128.';
  if (!/^[A-Z][A-Z0-9_]*$/.test(n)) return 'Use an uppercase environment variable name (A-Z, 0-9, _) that starts with a letter';
  const rv = (S.settings && S.settings.vault_reserved) || { names: [], prefixes: [] };
  if (rv.names.includes(n)) return `${n} is reserved: the computer, Claude Code or oBot needs it to run Bots. Pick another name.`;
  const p = rv.prefixes.find((x) => n.startsWith(x));
  if (p) return `Names starting with ${p} are reserved: Claude Code or the computer uses them. Pick another name.`;
  return '';
}

function secretValueProblem(v) {
  if (!v) return 'Paste the secret';
  if (v.length < 8) return 'Too short. Minimum length is 8.';
  if (new Blob([v]).size > 4096) return 'Too large. Maximum size is 4 KiB.';
  return '';
}

function siteHost(s) {
  let x = String(s || '').trim().toLowerCase();
  x = x.includes('://') ? x.split('://')[1] : x;
  x = x.split(/[/?#]/)[0];
  x = x.slice(x.lastIndexOf('@') + 1).split(':')[0].replace(/^\*\./, '').replace(/^\.+|\.+$/g, '');
  return x.replace(/^www\./, '');
}

const validHost = (x) => /^[a-z0-9-]+(\.[a-z0-9-]+)+$/.test(x);

function vaultTile(kind, text) {
  if (kind === 'login') return h('span', { class: 'vault-tile', 'aria-hidden': 'true' }, (siteHost(text)[0] || '?').toUpperCase());
  return h('span', { class: 'vault-tile icon', 'aria-hidden': 'true' }, icon(kind === 'contact' ? 'person' : 'key', 16));
}

function marked(text, q) {
  text = String(text || '');
  if (!q) return text;
  const i = text.toLowerCase().indexOf(q);
  if (i < 0) return text;
  return h('span', null, text.slice(0, i), h('mark', null, text.slice(i, i + q.length)), text.slice(i + q.length));
}

const contactName = (c) => c.label || c.full_name || c.emails[0] || c.phones[0] || 'Contact info';
const loginTitle = (l) => l.sites[0] || 'Login';

const VAULT_TABS = [
  ['all', 'All'],
  ['logins', 'Logins'],
  ['contacts', 'Contact info'],
  ['secrets', 'Secrets'],
];

const EMPTY = {
  all: 'Nothing saved yet. Add a login, contact info or a secret with New item.',
  logins: 'No logins yet. Add one with New item, or save one from a secure form in a chat.',
  contacts: 'No contact info yet. Add some with New item.',
  secrets: 'No secrets yet. Add one with New item.',
};

export const vaultTab = {
  mount(ui) {
    const v = (ui.vault = ui.vault || { tab: 'all', q: '' });

    const notConnEl = notConnected();
    const wrap = h('div');

    const newBtn = h('button', { class: 'btn primary pill vault-new', 'aria-haspopup': 'menu' }, 'New item', icon('chevronDown', 14));
    newBtn.addEventListener('click', () => {
      const r = newBtn.getBoundingClientRect();
      showMenu(
        [
          { label: 'Login', icon: 'key', action: () => loginDialog(null) },
          { label: 'Contact info', icon: 'person', action: () => contactDialog(null) },
          { label: 'Secret (for commands)', icon: 'terminal', action: () => ((v.tab = 'secrets'), (ui.vaultForm = { mode: 'add' }), updateSettings()) },
          '-',
          { label: 'Import', icon: 'file', action: () => importDialog() },
        ],
        r.left,
        r.bottom + 6
      );
    });

    const head = h(
      'div',
      { class: 'set-head' },
      h('div', { class: 'set-head-text' }, h('div', { class: 'set-explain' }, 'Logins your Bots can sign in with, contact info they can fill forms with, and secrets for commands.')),
      newBtn
    );

    // Mount segmented tabs and .vault-search ONCE so typing never rebuilds the input or jumps the caret.
    const tabBtns = new Map();
    const tabBar = h(
      'div',
      { class: 'segmented vault-tabs', role: 'tablist', 'aria-label': 'Item type' },
      VAULT_TABS.map(([id, label]) => {
        const countEl = h('span', { class: 'vault-count' }, '0');
        const btnEl = h(
          'button',
          {
            class: 'seg',
            role: 'tab',
            onclick: () => {
              if (v.tab === id) return;
              v.tab = id;
              updateSettings();
            },
          },
          label,
          countEl
        );
        tabBtns.set(id, { btnEl, countEl });
        return btnEl;
      })
    );

    const search = h('input', { class: 'field vault-search', type: 'search', placeholder: 'Search Vault', value: v.q, 'aria-label': 'Search Vault' });
    search.addEventListener('input', () => {
      v.q = search.value;
      renderVaultList(ui);
    });
    search.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && search.value) {
        e.stopPropagation();
        search.value = '';
        v.q = '';
        renderVaultList(ui);
      }
    });

    const bar = h('div', { class: 'vault-bar' }, tabBar, search);
    const listSlot = h('div');
    const noteSlot = h('div');

    wrap.append(head, bar, listSlot, noteSlot);
    ui.tabState = { notConnEl, wrap, tabBtns, search, listSlot, noteSlot, secretFormCache: null };
    return h('div', null, notConnEl, wrap);
  },

  update(ui) {
    const st = ui.tabState;
    if (!st) return;
    const s = S.settings;
    st.notConnEl.hidden = !!s;
    st.wrap.hidden = !s;
    if (!s) return;

    const v = (ui.vault = ui.vault || { tab: 'all', q: '' });
    if (document.activeElement !== st.search) st.search.value = v.q;

    const logins = s.logins || [];
    const contacts = s.contacts || [];
    const secrets = s.vault || [];
    const counts = { all: logins.length + contacts.length + secrets.length, logins: logins.length, contacts: contacts.length, secrets: secrets.length };
    for (const [id, { btnEl, countEl }] of st.tabBtns) {
      const on = v.tab === id;
      btnEl.classList.toggle('on', on);
      btnEl.setAttribute('aria-selected', on ? 'true' : 'false');
      countEl.textContent = String(counts[id]);
    }
    renderVaultList(ui);
  },
};

function renderVaultList(ui) {
  const st = ui.tabState;
  const s = S.settings;
  if (!st || !s) return;
  const v = (ui.vault = ui.vault || { tab: 'all', q: '' });
  if (!ui.vaultForm) st.secretFormCache = null;

  const logins = s.logins || [];
  const contacts = s.contacts || [];
  const secrets = s.vault || [];
  const q = v.q.trim().toLowerCase();
  const has = (...xs) => !q || xs.some((x) => String(x || '').toLowerCase().includes(q));
  const fl = logins.filter((l) => has(...l.sites, l.username, l.hints));
  const fc = contacts.filter((c) => has(c.label, c.full_name, c.city, ...c.emails, ...c.phones));
  const fs = secrets.filter((x) => has(x.name, x.description));

  const loginRows = () =>
    fl.map((l) =>
      h(
        'button',
        { class: 'vault-row', onclick: () => loginDialog(l), 'aria-label': `View login for ${loginTitle(l)}${l.username ? ` (${l.username})` : ''}` },
        vaultTile('login', loginTitle(l)),
        h('span', { class: 'vault-row-text' }, h('span', { class: 'vault-row-title' }, marked(loginTitle(l), q), l.sites.length > 1 ? h('span', { class: 'vault-more' }, ` +${l.sites.length - 1}`) : null), h('span', { class: 'vault-row-sub' }, l.username ? marked(l.username, q) : l.hints ? `Hint: ${l.hints}` : 'No username'), l.locked ? h('span', { class: 'chip warn' }, 'Locked') : null),
        icon('chevronRight', 16)
      )
    );
  const contactRows = () =>
    fc.map((c) =>
      h(
        'button',
        { class: 'vault-row', onclick: () => contactDialog(c), 'aria-label': `Edit ${contactName(c)}` },
        vaultTile('contact'),
        h('span', { class: 'vault-row-text' }, h('span', { class: 'vault-row-title' }, marked(contactName(c), q)), h('span', { class: 'vault-row-sub' }, [c.full_name !== contactName(c) ? c.full_name : '', c.emails[0], c.phones[0], c.city].filter(Boolean).join(' · ') || 'Contact info')),
        icon('chevronRight', 16)
      )
    );
  const secretRows = () =>
    fs.map((x) =>
      h(
        'button',
        { class: 'vault-row', onclick: () => ((v.tab = 'secrets'), (ui.vaultForm = { mode: 'replace', name: x.name }), updateSettings()), 'aria-label': `Edit ${x.name}` },
        vaultTile('secret'),
        h('span', { class: 'vault-row-text' }, h('span', { class: 'vault-row-title mono' }, marked(x.name, q)), h('span', { class: 'vault-row-sub' }, x.description || x.hint || 'Secret')),
        icon('chevronRight', 16)
      )
    );

  const listCard = (rows, empty) => card(rows.length ? h('div', { class: 'vault-list' }, rows) : h('div', { class: 'set-empty' }, q ? `No matches for “${v.q.trim()}”` : empty));
  const kids = [];
  if (v.tab === 'all') {
    const groups = [
      ['Logins', loginRows()],
      ['Contact info', contactRows()],
      ['Secrets', secretRows()],
    ].filter(([, rows]) => rows.length);
    if (!groups.length) kids.push(listCard([], EMPTY.all));
    for (const [label, rows] of groups) kids.push(section(label, listCard(rows, '')));
  } else if (v.tab === 'logins') kids.push(listCard(loginRows(), EMPTY.logins));
  else if (v.tab === 'contacts') kids.push(listCard(contactRows(), EMPTY.contacts));
  else kids.push(secretsCard(fs, ui, st));

  st.listSlot.replaceChildren(...kids);
  st.noteSlot.replaceChildren(
    note(
      v.tab === 'secrets'
        ? 'Secrets are environment variables for your Bots’ shell commands. Bots see the names and what they are for, never the values. '
        : 'Bots never see saved passwords: oBot types them into the login page on the Bot’s screen, and only on the websites you saved them for. Bots can see usernames and contact info so they can type them in. ',
      h('span', { class: 'secret-protection' }, (s.vault_protection || 'Not encrypted') + '.')
    )
  );
}

function secretsCard(vault, ui, st) {
  const form = ui.vaultForm;
  const formNode = (existing) => {
    if (st.secretFormCache && st.secretFormCache.form === form) return st.secretFormCache.el;
    const el = secretForm(form, existing);
    st.secretFormCache = { form, el };
    return el;
  };
  const rows = vault.map((v) =>
    form && form.mode === 'replace' && form.name === v.name
      ? formNode(v)
      : row(
          h('span', { class: 'secret-name' }, icon('key', 15), h('span', { class: 'mono' }, v.name), v.hint && h('span', { class: 'secret-hint mono' }, v.hint), v.locked && h('span', { class: 'chip warn' }, 'Locked'), v.name_problem && h('span', { class: 'chip warn' }, 'Not used')),
          h(
            'div',
            { class: 'secret-ctl' },
            pillBtn('Edit', () => ((ui.vaultForm = { mode: 'replace', name: v.name }), updateSettings()), { disabled: !!form, 'aria-label': `Edit ${v.name}` }),
            pillBtn('Remove', () => removeSecret(v.name), { disabled: !!form, 'aria-label': `Remove ${v.name}` })
          ),
          h(
            'span',
            null,
            v.description ? h('span', { class: 'secret-desc' }, v.description) : null,
            h('span', { class: 'secret-access' }, scopeText(v.bots, 'Edit')),
            v.locked && h('span', { class: 'secret-problem' }, 'This value can’t be unlocked on this computer, so no Bot gets it. Use Edit to enter it again.'),
            v.name_problem && h('span', { class: 'secret-problem' }, v.name_problem + ' Bots don’t get it until you remove it and add it under another name.')
          )
        )
  );
  if (form && form.mode === 'add') rows.push(formNode(null));
  return h(
    'div',
    { class: 'set-section' },
    h('div', { class: 'vault-sub-head' }, pillBtn('Add secret', () => ((ui.vaultForm = { mode: 'add' }), updateSettings()), { disabled: !!form })),
    rows.length ? card(rows) : card(h('div', { class: 'set-empty' }, 'No secrets yet'))
  );
}

function vaultModal(cls, draw) {
  const box = h('div', { class: 'dialog vault-dlg ' + cls, role: 'dialog', 'aria-modal': 'true' });
  const close = openModal(box);
  const redraw = () => box.replaceChildren(...[].concat(draw()).filter(Boolean));
  redraw();
  return { box, close, redraw };
}

const dlgClose = (close) => h('button', { class: 'icon-btn dialog-close', 'aria-label': 'Close dialog', onclick: () => close() }, icon('x', 16));

async function vaultSave(st, path, method, body, after) {
  st.busy = true;
  st.err = '';
  st.redraw();
  try {
    S.settings = await api(path, { method, body });
    after && after();
    updateSettings();
  } catch (e) {
    st.busy = false;
    st.err = e.message || 'Didn’t save. Please retry.';
    st.redraw();
  }
}

function loginDialog(login, startEdit) {
  const st = {
    mode: login && !startEdit ? 'view' : 'edit',
    sites: login ? login.sites.slice() : [''],
    username: login ? login.username : '',
    password: '',
    hints: login ? login.hints : '',
    bots: login && login.bots ? login.bots.slice() : null,
    err: '',
    busy: false,
  };
  const start = JSON.stringify([st.sites, st.username, st.hints, st.bots]);
  const changed = () => st.password !== '' || JSON.stringify([st.sites.filter((x) => x.trim()), st.username, st.hints, st.bots]) !== start;
  const firstHost = () => siteHost(st.sites.find((x) => validHost(siteHost(x))) || '');
  let m;
  const remove = async () => {
    const ok = await confirmDialog({ title: 'Delete this saved login?', body: `Bots can no longer sign in to ${loginTitle(login)} with it.`, confirmText: 'Remove', danger: true });
    if (ok) vaultSave(st, '/api/vault/logins/' + encodeURIComponent(login.id), 'DELETE', undefined, () => m.close());
  };
  const view = () => {
    const r = (label, ...kids) => h('div', { class: 'vault-field' }, h('div', { class: 'vault-field-label' }, label), h('div', { class: 'vault-field-value' }, ...kids));
    return [
      dlgClose(() => m.close()),
      h('div', { class: 'vault-dlg-head' }, vaultTile('login', loginTitle(login)), h('h2', { class: 'dialog-title' }, loginTitle(login))),
      r('Website', ...login.sites.map((x) => h('div', { class: 'vault-site' }, h('span', null, x), h('a', { class: 'icon-btn', href: 'https://' + x, target: '_blank', rel: 'noopener noreferrer', 'aria-label': `Open ${x}` }, icon('external', 14))))),
      login.username ? r('Username', h('span', { class: 'mono' }, login.username)) : null,
      r('Password', login.locked ? h('span', { class: 'secret-problem' }, 'Can’t be unlocked on this computer. Use Edit to enter it again.') : h('span', { class: 'vault-dots', 'aria-label': 'Password (hidden)' }, '••••••••••')),
      login.hints ? r('Hints', login.hints) : null,
      r('Bots', scopeText(login.bots, 'Edit')),
      st.err ? h('div', { class: 'dialog-error', role: 'alert' }, st.err) : null,
      h('div', { class: 'dialog-actions split' }, h('button', { class: 'btn danger', disabled: st.busy, onclick: remove }, 'Remove'), h('span', { class: 'grow' }), btn('Edit', () => ((st.mode = 'edit'), m.redraw())), btn('Done', () => m.close(), 'primary')),
    ];
  };
  const edit = () => {
    const save = h('button', { class: 'btn primary', disabled: st.busy || !firstHost() || !changed() || (!login && !st.password) }, 'Save login');
    const sync = () => (save.disabled = st.busy || !firstHost() || !changed() || (!login && !st.password));
    const siteRows = st.sites.map((val, i) => {
      const inp = h('input', { class: 'field', value: val, placeholder: 'example.com', spellcheck: 'false', autocomplete: 'off', 'aria-label': i ? `Website ${i + 1}` : 'Website' });
      inp.addEventListener('input', () => {
        st.sites[i] = inp.value;
        sync();
        hint.textContent = firstHost() ? `Fills on ${firstHost()} and its subdomains` : '';
      });
      inp.addEventListener('paste', (e) => {
        const t = (e.clipboardData && e.clipboardData.getData('text')) || '';
        const parts = t.split(/\s+/).filter(Boolean);
        if (parts.length < 2) return;
        e.preventDefault();
        st.sites.splice(i, 1, ...parts);
        st.sites = st.sites.slice(0, 10);
        m.redraw();
      });
      return h('div', { class: 'vault-site-row' }, inp, i ? h('button', { class: 'icon-btn', 'aria-label': `Remove website ${i + 1}`, onclick: () => (st.sites.splice(i, 1), m.redraw()) }, icon('x', 14)) : null);
    });
    const hint = h('div', { class: 'f-hint' }, firstHost() ? `Fills on ${firstHost()} and its subdomains` : '');
    const user = h('input', { class: 'field', value: st.username, placeholder: 'name@example.com', autocomplete: 'off', spellcheck: 'false', 'aria-label': 'Username or email' });
    user.addEventListener('input', () => ((st.username = user.value), sync()));
    const pw = h('input', { class: 'field mono', type: 'password', value: st.password, placeholder: login && !login.locked ? 'Leave empty to keep the saved password' : '', autocomplete: 'new-password', 'aria-label': 'Password' });
    pw.addEventListener('input', () => ((st.password = pw.value), sync()));
    const hints = h('textarea', { class: 'field vault-hints', maxlength: '2000', placeholder: 'Use this for the student portal, not the staff one', 'aria-label': 'Hints' }, st.hints);
    hints.addEventListener('input', () => ((st.hints = hints.value), sync()));
    save.addEventListener('click', () => {
      const body = { sites: st.sites.filter((x) => x.trim()), username: st.username, password: st.password, hints: st.hints, bots: st.bots };
      vaultSave(st, login ? '/api/vault/logins/' + encodeURIComponent(login.id) : '/api/vault/logins', 'POST', body, () => m.close());
    });
    setTimeout(() => (login ? pw : m.box.querySelector('input')).focus(), 30);
    return [
      dlgClose(() => m.close()),
      h('h2', { class: 'dialog-title' }, login ? `Edit login for ${loginTitle(login)}` : 'New login'),
      h('label', { class: 'f-label' }, 'Website'),
      ...siteRows,
      st.sites.length < 10 ? h('button', { class: 'btn link vault-add', onclick: () => (st.sites.push(''), m.redraw()) }, icon('plus', 14), 'Add website') : null,
      hint,
      h('label', { class: 'f-label' }, 'Username or email'),
      user,
      h('label', { class: 'f-label' }, login && login.locked ? 'Password (enter it again)' : 'Password'),
      pw,
      h('label', { class: 'f-label' }, 'Hints'),
      hints,
      h('div', { class: 'f-hint' }, 'Tell the Bot when to use this login.'),
      h('label', { class: 'f-label' }, 'Which Bots can use it'),
      botScopePicker(st, sync),
      !login && firstHost() ? h('div', { class: 'f-hint vault-note' }, `Bots can use this login to sign in for you on ${firstHost()}.`) : null,
      st.err ? h('div', { class: 'dialog-error', role: 'alert' }, st.err) : null,
      h('div', { class: 'dialog-actions split' }, login ? h('button', { class: 'btn danger', disabled: st.busy, onclick: remove }, 'Remove') : null, h('span', { class: 'grow' }), btn('Cancel', () => (login && st.mode === 'edit' && !startEdit ? ((st.mode = 'view'), m.redraw()) : m.close())), save),
    ];
  };
  m = vaultModal('', () => (st.mode === 'view' ? view() : edit()));
  st.redraw = m.redraw;
}

function contactDialog(c) {
  const st = Object.assign({ full_name: '', address1: '', address2: '', city: '', region: '', postal_code: '', country: '', label: '', hints: '' }, c || {});
  st.phones = c ? c.phones.slice() : [''];
  st.emails = c ? c.emails.slice() : [''];
  st.bots = c && c.bots ? c.bots.slice() : null;
  st.err = '';
  st.busy = false;
  let m;
  const text = (key, label, attrs = {}) => {
    const inp = h('input', Object.assign({ class: 'field', value: st[key], 'aria-label': label, autocomplete: 'off' }, attrs));
    inp.addEventListener('input', () => (st[key] = inp.value));
    return h('div', { class: 'vault-cell' }, h('label', { class: 'f-label' }, label), inp);
  };
  const list = (key, label, check) => {
    const rows = st[key].map((val, i) => {
      const inp = h('input', { class: 'field', value: val, type: key === 'emails' ? 'email' : 'tel', 'aria-label': i ? `${label} ${i + 1}` : label, autocomplete: 'off' });
      const err = h('div', { class: 'f-err', role: 'alert', hidden: true });
      inp.addEventListener('input', () => ((st[key][i] = inp.value), (err.hidden = true)));
      inp.addEventListener('blur', () => {
        const p = check(inp.value.trim(), i);
        err.textContent = p;
        err.hidden = !p;
      });
      return h(
        'div',
        { class: 'vault-list-row' },
        h('label', { class: 'f-label' }, i ? `${label} ${i + 1}` : label),
        h('div', { class: 'vault-site-row' }, inp, i ? h('button', { class: 'btn link', onclick: () => (st[key].unshift(...st[key].splice(i, 1)), m.redraw()) }, 'Make primary') : null, st[key].length > 1 ? h('button', { class: 'icon-btn', 'aria-label': `Remove ${label.toLowerCase()} ${i + 1}`, onclick: () => (st[key].splice(i, 1), m.redraw()) }, icon('x', 14)) : null),
        err
      );
    });
    return [...rows, st[key].length < 10 ? h('button', { class: 'btn link vault-add', onclick: () => (st[key].push(''), m.redraw()) }, icon('plus', 14), `Add ${label.toLowerCase()}`) : null];
  };
  const phoneProblem = (v, i) => {
    if (!v) return '';
    const digits = v.replace(/\D/g, '').length;
    if (digits < 7 || digits > 15 || !/^[0-9 +\-().]+$/.test(v)) return 'That doesn’t look like a phone number';
    return st.phones.slice(0, i).some((x) => x.trim() === v) ? 'Duplicate of an earlier entry' : '';
  };
  const emailProblem = (v, i) => {
    if (!v) return '';
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(v)) return 'Enter a valid email';
    return st.emails.slice(0, i).some((x) => x.trim().toLowerCase() === v.toLowerCase()) ? 'Duplicate of an earlier entry' : '';
  };
  const remove = async () => {
    const ok = await confirmDialog({ title: `Remove “${contactName(c)}”?`, body: 'Bots can no longer use this contact info.', confirmText: 'Remove', danger: true });
    if (ok) vaultSave(st, '/api/vault/contacts/' + encodeURIComponent(c.id), 'DELETE', undefined, () => m.close());
  };
  const save = () => {
    const bad = st.phones.some((x, i) => phoneProblem(x.trim(), i)) || st.emails.some((x, i) => emailProblem(x.trim(), i));
    if (bad) {
      st.err = 'Fix the phone numbers and emails marked above.';
      return m.redraw();
    }
    const body = Object.assign({}, st, { phones: st.phones.map((x) => x.trim()).filter(Boolean), emails: st.emails.map((x) => x.trim()).filter(Boolean) });
    delete body.err;
    delete body.busy;
    delete body.redraw;
    vaultSave(st, c ? '/api/vault/contacts/' + encodeURIComponent(c.id) : '/api/vault/contacts', 'POST', body, () => m.close());
  };
  m = vaultModal('wide', () => [
    dlgClose(() => m.close()),
    h('h2', { class: 'dialog-title' }, c ? `Edit ${contactName(c)}` : 'New contact info'),
    text('full_name', 'Full name', { autocomplete: 'off' }),
    text('address1', 'Address'),
    text('address2', 'Address line 2'),
    h('div', { class: 'vault-pair' }, text('city', 'City'), text('region', 'State or region')),
    h('div', { class: 'vault-pair' }, text('postal_code', 'Postal code'), text('country', 'Country')),
    ...list('phones', 'Phone', phoneProblem),
    ...list('emails', 'Email', emailProblem),
    text('label', 'Label', { placeholder: 'Home, Work…' }),
    h('label', { class: 'f-label' }, 'Hints'),
    (() => {
      const t = h('textarea', { class: 'field vault-hints', maxlength: '2000', 'aria-label': 'Hints', placeholder: 'Use the work address for deliveries' }, st.hints);
      t.addEventListener('input', () => (st.hints = t.value));
      return t;
    })(),
    h('label', { class: 'f-label' }, 'Which Bots can use it'),
    botScopePicker(st),
    st.err ? h('div', { class: 'dialog-error', role: 'alert' }, st.err) : null,
    h('div', { class: 'dialog-actions split' }, c ? h('button', { class: 'btn danger', disabled: st.busy, onclick: remove }, 'Remove') : null, h('span', { class: 'grow' }), btn('Cancel', () => m.close()), h('button', { class: 'btn primary', disabled: st.busy, onclick: save }, 'Save contact info')),
  ]);
  st.redraw = m.redraw;
}

function parseCsv(text) {
  const rows = [];
  let rowArr = [];
  let cell = '';
  let quoted = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (quoted) {
      if (ch === '"' && text[i + 1] === '"') (cell += '"'), i++;
      else if (ch === '"') quoted = false;
      else cell += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === ',') rowArr.push(cell), (cell = '');
    else if (ch === '\n' || ch === '\r') {
      if (ch === '\r' && text[i + 1] === '\n') i++;
      rowArr.push(cell);
      rows.push(rowArr);
      rowArr = [];
      cell = '';
    } else cell += ch;
  }
  if (cell || rowArr.length) rowArr.push(cell), rows.push(rowArr);
  return rows;
}

function exportRows(text) {
  const table = parseCsv(text.replace(/^\uFEFF/, ''));
  if (table.length < 1) return null;
  const head = table[0].map((x) => x.trim().toLowerCase());
  const col = (...names) => names.map((n) => head.indexOf(n)).find((i) => i >= 0) ?? -1;
  const url = col('url', 'login_uri', 'website', 'login url');
  const user = col('username', 'login_username', 'user name', 'email');
  const pass = col('password', 'login_password');
  const name = col('name', 'title');
  const type = col('type');
  if (url < 0 || pass < 0) return null;
  return table
    .slice(1)
    .filter((r) => r.some((x) => x.trim()))
    .filter((r) => type < 0 || !r[type] || r[type].toLowerCase() === 'login')
    .map((r) => ({ url: r[url] || '', username: user >= 0 ? r[user] || '' : '', password: r[pass] || '', name: name >= 0 ? r[name] || '' : '' }));
}

function importDialog() {
  const st = { step: 'pick', rows: null, preview: null, result: null, err: '', busy: false };
  let m;
  const file = h('input', { type: 'file', accept: '.csv,text/csv', hidden: true });
  file.addEventListener('change', async () => {
    const f = file.files && file.files[0];
    file.value = '';
    if (!f) return;
    st.err = '';
    const rows = exportRows(await f.text());
    if (!rows) {
      st.err = 'This doesn’t look like a password export. Choose a CSV exported from a supported app.';
      return m.redraw();
    }
    st.busy = true;
    m.redraw();
    try {
      st.preview = await api('/api/vault/import', { method: 'POST', body: { rows, apply: false } });
      st.rows = rows;
      st.step = 'preview';
    } catch (e) {
      st.err = e.message;
    }
    st.busy = false;
    m.redraw();
  });
  const doImport = async () => {
    st.busy = true;
    m.redraw();
    try {
      const r = await api('/api/vault/import', { method: 'POST', body: { rows: st.rows, apply: true } });
      if (r.settings) S.settings = r.settings;
      st.result = r;
      st.rows = null;
      st.step = 'done';
      updateSettings();
    } catch (e) {
      st.err = e.message;
    }
    st.busy = false;
    m.redraw();
  };
  const LABEL = { ready: 'Ready', duplicate: 'Saved already', full: 'Vault full' };
  const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
  m = vaultModal('wide', () => {
    const head = [dlgClose(() => m.close()), h('h2', { class: 'dialog-title' }, 'Import logins')];
    const err = st.err ? h('div', { class: 'dialog-error', role: 'alert' }, st.err) : null;
    if (st.step === 'pick')
      return [
        ...head,
        h('p', { class: 'dialog-body' }, 'Import logins from a CSV file exported by 1Password, Chrome, Edge, Safari, Apple Passwords, Firefox, Bitwarden, or LastPass.'),
        file,
        err,
        h('div', { class: 'dialog-actions' }, btn('Cancel', () => m.close()), h('button', { class: 'btn primary', disabled: st.busy, onclick: () => file.click() }, st.busy ? 'Reading…' : 'Choose file')),
      ];
    if (st.step === 'preview') {
      const p = st.preview;
      const chips = [p.ready && `${p.ready} ready`, p.duplicates && `${p.duplicates} already in your vault`, p.errors && plural(p.errors, 'with errors', 'with errors'), p.skipped_full && `${p.skipped_full} skipped`].filter(Boolean);
      const items = p.items.slice(0, 300);
      return [
        ...head,
        h('div', { class: 'vault-chips' }, chips.map((t) => h('span', { class: 'chip' }, t))),
        h('div', { class: 'vault-import-list' }, items.map((it) => h('div', { class: 'vault-import-row' + (it.status === 'ready' ? '' : ' dim') }, vaultTile('login', it.title), h('span', { class: 'vault-row-text' }, h('span', { class: 'vault-row-title' }, it.title || 'No website'), h('span', { class: 'vault-row-sub' }, it.username || '')), h('span', { class: 'chip' + (it.status === 'error' ? ' warn' : '') }, it.error || LABEL[it.status])))),
        p.items.length > items.length ? h('div', { class: 'f-hint' }, `…and ${p.items.length - items.length} more`) : null,
        err,
        h('div', { class: 'dialog-actions' }, btn('Cancel', () => m.close()), h('button', { class: 'btn primary', disabled: st.busy || !p.ready, onclick: doImport }, st.busy ? 'Importing…' : `Import ${plural(p.ready, 'login', 'logins')}`)),
      ];
    }
    const r = st.result;
    return [
      ...head,
      h('p', { class: 'dialog-body' }, `Imported ${plural(r.ready, 'login', 'logins')}.`),
      r.duplicates ? h('p', { class: 'dialog-body' }, `Skipped ${plural(r.duplicates, 'item', 'items')} already in your vault.`) : null,
      r.skipped_full ? h('p', { class: 'dialog-body' }, `Your vault is full. ${plural(r.skipped_full, 'item', 'items')} couldn’t be imported.`) : null,
      h('p', { class: 'dialog-body vault-warn' }, 'Delete the exported file now: it has your passwords in plain text.'),
      h('div', { class: 'dialog-actions' }, btn('Done', () => m.close(), 'primary')),
    ];
  });
}

async function removeSecret(name) {
  const ok = await confirmDialog({ title: `Remove ${name}?`, body: 'Bots can no longer use this secret.', confirmText: 'Remove', danger: true });
  if (!ok) return;
  try {
    S.settings = await api('/api/vault/' + encodeURIComponent(name), { method: 'DELETE' });
  } catch (e) {
    fail(e);
  }
  updateSettings();
}

function secretForm(form, existing) {
  const ui = S.settingsUI;
  const nameIn = h('input', { class: 'field mono', value: existing ? existing.name : form.nameV || '', placeholder: 'GITHUB_TOKEN', maxlength: '128', spellcheck: 'false', autocomplete: 'off', 'aria-label': 'Variable name', disabled: !!existing });
  const descIn = h('input', { class: 'field', value: existing ? existing.description || '' : form.descV || '', placeholder: 'GitHub access for opening pull requests', maxlength: '300', 'aria-label': 'What it is for (shown to the Bot)' });
  const keepOk = existing && !existing.locked;
  const valIn = h('input', { class: 'field mono', type: 'password', placeholder: keepOk ? 'Leave empty to keep the current value' : '', autocomplete: 'new-password', 'aria-label': 'Value' });
  if (!('bots' in form)) form.bots = existing && existing.bots ? existing.bots.slice() : null;
  const botsErr = h('div', { class: 'f-err', role: 'alert', hidden: true });
  const picker = botScopePicker(form, () => (botsErr.hidden = true));
  const nameErr = h('div', { class: 'f-err', role: 'alert', hidden: true });
  const valErr = h('div', { class: 'f-err', role: 'alert', hidden: true });
  nameIn.addEventListener('input', () => {
    const p = nameIn.selectionStart;
    nameIn.value = nameIn.value.toUpperCase().replace(/[\s-]/g, '_');
    nameIn.setSelectionRange(p, p);
    nameErr.hidden = true;
  });
  valIn.addEventListener('input', () => (valErr.hidden = true));
  const save = async (e) => {
    const name = nameIn.value.trim();
    const value = valIn.value;
    const np = existing ? '' : secretNameProblem(name) || ((S.settings.vault || []).some((x) => x.name === name) ? `${name} already exists. Use Replace to change it.` : '');
    const vp = keepOk && !value ? '' : secretValueProblem(value);
    const bp = form.bots !== null && !form.bots.length ? 'Pick at least one Bot, or choose All Bots' : '';
    nameErr.textContent = np;
    nameErr.hidden = !np;
    valErr.textContent = vp;
    valErr.hidden = !vp;
    botsErr.textContent = bp;
    botsErr.hidden = !bp;
    if (np) return nameIn.focus();
    if (vp) return valIn.focus();
    if (bp) return;
    e.currentTarget.disabled = true;
    try {
      S.settings = await api('/api/vault', { method: 'POST', body: { name, value, description: descIn.value.trim(), bots: form.bots } });
      ui.vaultForm = null;
    } catch (x) {
      e.currentTarget.disabled = false;
      valErr.textContent = x.message;
      valErr.hidden = false;
      return;
    }
    updateSettings();
  };
  const cancel = () => {
    ui.vaultForm = null;
    updateSettings();
  };
  for (const el of [nameIn, descIn, valIn])
    el.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') save({ currentTarget: e.target.closest('.secret-form').querySelector('.btn.primary') });
      if (e.key === 'Escape') {
        e.stopPropagation();
        cancel();
      }
    });
  setTimeout(() => (existing ? valIn : nameIn).focus(), 0);
  return h(
    'div',
    { class: 'set-row stack secret-form' },
    h('label', { class: 'f-label' }, 'Variable name'),
    nameIn,
    nameErr,
    h('label', { class: 'f-label' }, 'What it is for (shown to the Bot)'),
    descIn,
    h('label', { class: 'f-label' }, existing && existing.locked ? 'Value (enter it again)' : 'Value'),
    valIn,
    valErr,
    h('label', { class: 'f-label' }, 'Which Bots can use it'),
    picker,
    botsErr,
    h('div', { class: 'row-actions' }, btn('Cancel', cancel), btn(existing ? 'Save' : 'Add secret', save, 'primary'))
  );
}
