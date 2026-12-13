// Modals launched from Settings › Computer: backup export/import migration and custom MCP plugin form.

import { S, h, icon, thisDevice } from './state.js';
import { btn, openModal, toast } from './ui.js';
import { api, fail, home } from './net.js';
import { updateSettings } from './settings.js';
import { savedComputer, statusLine } from './onboarding.js';
import { boot } from './main.js';

export async function exportBackupFile(includeSecrets = true) {
  try {
    const bundle = await api('/api/export?include_secrets=' + (includeSecrets ? '1' : '0'));
    const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: 'application/json' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    const day = new Date().toISOString().slice(0, 10);
    a.download = `obot-backup-${day}.json`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
    toast('Backup downloaded');
  } catch (e) {
    fail(e);
  }
}

export function openMigrationModal() {
  const saved = savedComputer();
  const st = { source: saved ? 'remote' : 'file', includeSecrets: true, code: '', file: null, busy: false, err: '', done: null };
  const needsCode = () => st.source === 'remote' && st.includeSecrets;
  const bodyEl = h('div');
  const errEl = h('div', { class: 'dialog-error', role: 'alert', hidden: true });
  const goBtn = h('button', { class: 'btn primary' }, 'Move Bots here');
  const fileIn = h('input', { type: 'file', accept: '.json,application/json', hidden: true });
  fileIn.addEventListener('change', () => {
    st.file = (fileIn.files && fileIn.files[0]) || null;
    st.err = '';
    paint();
  });
  const finishText = (r) => {
    const parts = [];
    if (r.bots) parts.push(`${r.bots} Bot${r.bots === 1 ? '' : 's'}`);
    if (r.memories) parts.push(`${r.memories} memor${r.memories === 1 ? 'y' : 'ies'}`);
    if (r.routines) parts.push(`${r.routines} routine${r.routines === 1 ? '' : 's'}`);
    if (r.files) parts.push(`${r.files} skill/media file${r.files === 1 ? '' : 's'}`);
    if (r.logins) parts.push(`${r.logins} Vault login${r.logins === 1 ? '' : 's'}`);
    if (r.secrets) parts.push(`${r.secrets} secret${r.secrets === 1 ? '' : 's'}`);
    if (r.accounts) parts.push(`${r.accounts} connected account${r.accounts === 1 ? '' : 's'}`);
    return (parts.length ? `Imported ${parts.join(', ')}.` : 'Everything was already up to date.') + ' A safety backup of your previous data was saved first.';
  };
  const paint = () => {
    bodyEl.textContent = '';
    errEl.hidden = !st.err;
    errEl.textContent = st.err;
    if (st.done) {
      bodyEl.append(statusLine('ok', finishText(st.done)));
      goBtn.hidden = true;
      return;
    }
    goBtn.hidden = false;
    goBtn.disabled = st.busy || (st.source === 'file' && !st.file) || (needsCode() && st.code.length !== 6);
    goBtn.textContent = st.busy ? 'Moving Bots…' : st.source === 'remote' ? `Bring from ${saved}` : 'Import backup file';
    if (saved) {
      const seg = h(
        'div',
        { class: 'segmented', role: 'radiogroup', 'aria-label': 'Import source' },
        [
          ['remote', `From ${saved}`],
          ['file', 'From backup file'],
        ].map(([v, l]) =>
          h(
            'button',
            {
              class: st.source === v ? 'on' : '',
              role: 'radio',
              'aria-checked': st.source === v ? 'true' : 'false',
              onclick: () => {
                st.source = v;
                st.err = '';
                paint();
              },
            },
            l
          )
        )
      );
      bodyEl.append(h('div', { class: 'f-inline' }, h('label', { class: 'f-label inline' }, 'Source'), seg));
    }
    if (st.source === 'remote') {
      bodyEl.append(h('p', { class: 'dialog-body' }, `Pulls your Bots, chats, memories, routines, skills, and settings directly from ${saved} over Tailscale. Your previous Mac data is backed up automatically first.`));
    } else {
      bodyEl.append(
        h('p', { class: 'dialog-body' }, 'Pick an oBot backup file exported from another computer.'),
        h('div', { class: 'inline-form' }, btn(st.file ? 'Change file' : 'Choose backup file…', () => fileIn.click()), h('span', { class: 'set-row-sub' }, st.file ? st.file.name : 'No file chosen'))
      );
    }
    const chk = h('input', { type: 'checkbox', checked: st.includeSecrets });
    chk.addEventListener('change', () => {
      st.includeSecrets = chk.checked;
      paint();
    });
    bodyEl.append(
      h(
        'label',
        { class: 'set-row', style: { cursor: 'pointer', paddingLeft: 0, paddingRight: 0 } },
        h('div', { class: 'set-row-text' }, h('div', { class: 'set-row-title' }, 'Include Vault logins, secrets & connected accounts'), h('div', { class: 'set-row-sub' }, 'Re-encrypted right away into your Mac Keychain so Gmail, Outlook, GitHub and Vault logins keep working.')),
        chk
      )
    );
    if (needsCode()) {
      const codeIn = h('input', { class: 'field mono', type: 'text', inputmode: 'numeric', autocomplete: 'one-time-code', maxlength: '6', placeholder: '123456', value: st.code, 'aria-label': `Pairing code from ${saved}` });
      codeIn.addEventListener('input', () => {
        st.code = codeIn.value.replace(/\D/g, '').slice(0, 6);
        if (codeIn.value !== st.code) codeIn.value = st.code;
        goBtn.disabled = st.busy || st.code.length !== 6;
      });
      bodyEl.append(
        h('label', { class: 'f-label' }, `Pairing code made on ${saved}`),
        codeIn,
        h(
          'p',
          { class: 'set-row-sub' },
          `For your safety, passwords only leave ${saved} with a code made on ${saved} itself: open oBot there and choose Settings › Computer › Pair a new device, or run `,
          h('span', { class: 'mono' }, 'obot-server pair'),
          ' in a terminal there. A code made from your phone or this Mac won’t work.'
        )
      );
    }
  };
  goBtn.addEventListener('click', async () => {
    st.busy = true;
    st.err = '';
    paint();
    try {
      let res;
      if (st.source === 'remote') {
        res = await home('/api/import/remote', { method: 'POST', body: { include_secrets: st.includeSecrets, code: st.code } });
      } else {
        const text = await st.file.text();
        let bundle;
        try {
          bundle = JSON.parse(text);
        } catch {
          throw new Error('That file isn’t a valid oBot backup.');
        }
        res = await home('/api/import', { method: 'POST', body: { bundle, include_secrets: st.includeSecrets } });
      }
      st.done = res;
      st.busy = false;
      paint();
      await boot();
      toast('Bots moved to ' + thisDevice());
    } catch (e) {
      st.busy = false;
      st.err = (e && e.message) || String(e);
      paint();
    }
  });
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': `Move Bots to ${thisDevice()}` },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, `Move Bots to ${thisDevice()}`),
    bodyEl,
    fileIn,
    errEl,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => close() }, 'Close'), goBtn)
  );
  paint();
  const close = openModal(box);
}

const mcpSlug = (n) => n.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');

export function openMcpForm() {
  const st = { editor: 'form', type: 'http', name: '', url: '', headers: [['', '']], command: '', args: [''], env: [['', '']], json: '' };
  const err = h('div', { class: 'dialog-error', role: 'alert', hidden: true });
  const addBtn = h('button', { class: 'btn primary' }, 'Add plugin');
  const bodyEl = h('div');
  const kvRows = (list, kph, vph, label) => {
    const wrap = h('div', { class: 'kv-list' });
    const paint = () => {
      wrap.textContent = '';
      if (!list.length || list[list.length - 1].some((x) => x)) list.push(Array.isArray(list[0]) || !list.length ? ['', ''] : '');
      list.forEach((pair, i) => {
        if (Array.isArray(pair)) {
          const k = h('input', { class: 'field mono', placeholder: kph, value: pair[0], 'aria-label': `${label} key ${i + 1}`, spellcheck: 'false' });
          const v = h('input', { class: 'field mono', placeholder: vph, value: pair[1], 'aria-label': `${label} value ${i + 1}`, spellcheck: 'false' });
          k.addEventListener('input', () => {
            pair[0] = k.value;
            if (i === list.length - 1 && k.value) paint(), wrap.querySelectorAll('input')[i * 2].focus();
          });
          v.addEventListener('input', () => {
            pair[1] = v.value;
            if (i === list.length - 1 && v.value) paint(), wrap.querySelectorAll('input')[i * 2 + 1].focus();
          });
          wrap.append(h('div', { class: 'kv-row' }, k, v));
        } else {
          const a = h('input', { class: 'field mono', placeholder: 'Argument', value: pair, 'aria-label': `Argument ${i + 1}`, spellcheck: 'false' });
          a.addEventListener('input', () => {
            list[i] = a.value;
            if (i === list.length - 1 && a.value) paint(), wrap.querySelectorAll('input')[i].focus();
          });
          wrap.append(h('div', { class: 'kv-row one' }, a));
        }
      });
    };
    paint();
    return wrap;
  };
  const paint = () => {
    bodyEl.textContent = '';
    err.hidden = true;
    const editorSeg = h(
      'div',
      { class: 'segmented', role: 'radiogroup', 'aria-label': 'Editor' },
      [
        ['form', 'Form'],
        ['json', 'JSON'],
      ].map(([v, l]) => h('button', { class: st.editor === v ? 'on' : '', role: 'radio', 'aria-checked': st.editor === v ? 'true' : 'false', onclick: () => ((st.editor = v), paint()) }, l))
    );
    bodyEl.append(h('div', { class: 'f-inline' }, h('label', { class: 'f-label inline' }, 'Editor'), editorSeg));
    if (st.editor === 'json') {
      const ta = h('textarea', { class: 'field mono', rows: '10', placeholder: '{\n  "my-server": {\n    "type": "http",\n    "url": "https://tools.example.org/mcp"\n  }\n}', 'aria-label': 'MCP server JSON', spellcheck: 'false' });
      ta.value = st.json;
      ta.addEventListener('input', () => (st.json = ta.value));
      bodyEl.append(h('label', { class: 'f-label' }, 'MCP server JSON'), ta);
      return;
    }
    const nameIn = h('input', { class: 'field', value: st.name, placeholder: 'My server', 'aria-label': 'Name' });
    nameIn.addEventListener('input', () => (st.name = nameIn.value));
    const typeSeg = h(
      'div',
      { class: 'segmented', role: 'radiogroup', 'aria-label': 'Type' },
      [
        ['http', 'Remote HTTPS'],
        ['stdio', 'Command'],
      ].map(([v, l]) => h('button', { class: st.type === v ? 'on' : '', role: 'radio', 'aria-checked': st.type === v ? 'true' : 'false', onclick: () => ((st.type = v), paint()) }, l))
    );
    bodyEl.append(h('label', { class: 'f-label' }, 'Name'), nameIn, h('label', { class: 'f-label' }, 'Type'), typeSeg);
    if (st.type === 'http') {
      const urlIn = h('input', { class: 'field mono', value: st.url, placeholder: 'https://tools.example.org/mcp', 'aria-label': 'Server URL', spellcheck: 'false' });
      urlIn.addEventListener('input', () => (st.url = urlIn.value));
      bodyEl.append(h('label', { class: 'f-label' }, 'Server URL'), urlIn, h('label', { class: 'f-label' }, 'HTTP headers'), kvRows(st.headers, 'Key', 'Value', 'Header'));
    } else {
      const cmdIn = h('input', { class: 'field mono', value: st.command, placeholder: 'npx', 'aria-label': 'Command', spellcheck: 'false' });
      cmdIn.addEventListener('input', () => (st.command = cmdIn.value));
      bodyEl.append(
        h('label', { class: 'f-label' }, 'Command'),
        cmdIn,
        h('label', { class: 'f-label' }, 'Arguments'),
        kvRows(st.args, '', '', 'Argument'),
        h('label', { class: 'f-label' }, 'Environment variables'),
        kvRows(st.env, 'Key', 'Value', 'Variable'),
        h('div', { class: 'f-hint' }, 'A command runs on the computer your Bots use, in every Bot’s conversations.')
      );
    }
  };
  const fromPairs = (list) => Object.fromEntries(list.filter((p) => p[0].trim()).map((p) => [p[0].trim(), p[1]]));
  const build = () => {
    if (st.editor === 'json') {
      let v;
      try {
        v = JSON.parse(st.json);
      } catch {
        throw new Error('Enter valid JSON');
      }
      if (!v || typeof v !== 'object' || Array.isArray(v)) throw new Error('Enter valid JSON');
      const servers = v.mcpServers && typeof v.mcpServers === 'object' ? v.mcpServers : v;
      const names = Object.keys(servers);
      if (names.length !== 1) throw new Error('Add a single server per entry');
      const cfg = servers[names[0]] || {};
      if (cfg.url) return { displayName: names[0], body: { type: 'http', url: String(cfg.url), headers: cfg.headers || {} } };
      if (cfg.command) return { displayName: names[0], body: { type: 'stdio', command: String(cfg.command), args: Array.isArray(cfg.args) ? cfg.args.map(String) : [], env: cfg.env || {} } };
      throw new Error('Give the server either a URL or a command');
    }
    if (st.type === 'http') {
      if (!st.url.trim()) throw new Error('Give the server either a URL or a command');
      return { displayName: st.name, body: { type: 'http', url: st.url.trim(), headers: fromPairs(st.headers) } };
    }
    if (!st.command.trim()) throw new Error('Give the server either a URL or a command');
    return { displayName: st.name, body: { type: 'stdio', command: st.command.trim(), args: st.args.filter((a) => a !== ''), env: fromPairs(st.env) } };
  };
  addBtn.addEventListener('click', async () => {
    err.hidden = true;
    let out;
    try {
      out = build();
      const slug = mcpSlug(out.displayName || '');
      if (!slug) throw new Error('Use at least one letter or digit in the name');
      if ((S.settings.mcp_servers || []).some((m) => mcpSlug(m.name) === slug) || slug === 'obot') throw new Error(`A server named "${out.displayName.trim()}" already exists`);
      out.body.name = slug;
    } catch (e) {
      err.textContent = e.message;
      err.hidden = false;
      return;
    }
    addBtn.disabled = true;
    try {
      S.settings = await api('/api/mcp-servers', { method: 'POST', body: out.body });
      close();
      updateSettings();
    } catch (e) {
      addBtn.disabled = false;
      err.textContent = e.message;
      err.hidden = false;
    }
  });
  const box = h(
    'div',
    { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Add plugin' },
    h('button', { class: 'icon-btn dialog-close', onclick: () => close(), 'aria-label': 'Close' }, icon('x', 16)),
    h('h2', { class: 'dialog-title' }, 'Add plugin'),
    h('p', { class: 'dialog-body' }, 'Connect a custom MCP server so every Bot can use its tools.'),
    bodyEl,
    err,
    h('div', { class: 'dialog-actions' }, h('button', { class: 'btn', onclick: () => close() }, 'Cancel'), addBtn)
  );
  paint();
  const close = openModal(box);
}
