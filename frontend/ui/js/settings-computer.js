// Settings › Computer: execution policy, sandbox, Mac host controls, remote pairing, status, paired devices, plugins, and workspace.

import { PLATFORM, S, TAILSCALE_URL, TAURI, ThisDevice, clamp, computerName, fmtBytes, fmtDuration, fmtTime, h, hostOf, icon, onThisComputer, thisDevice } from './state.js';
import { btn, card, confirmDialog, pillBtn, row, section, selectEl, toast, toggleEl } from './ui.js';
import { api, browserDeviceName, fail, home, openExternal, savePrefsNow } from './net.js';
import { screensRow } from './screen.js';
import { putSettings, updateSettings } from './settings.js';
import { exportBackupFile, openMcpForm, openMigrationModal } from './settings-computer-modals.js';
import { openSetupWizard, savedComputer, useSavedComputer, useThisDevice } from './onboarding.js';
import { boot } from './main.js';

const EXEC_OPTS = [
  ['allow_all', 'Always allow'],
  ['ask', 'Ask every time'],
  ['never', 'Never allow'],
];

export const sharesThisComputer = () => (TAURI || onThisComputer()) && S.conn && S.conn.mode === 'remote';

async function putThisComputer(patch) {
  try {
    S.thisComputer = await home('/api/this-computer', { method: 'PUT', body: patch });
    updateSettings();
    setTimeout(async () => {
      const t = await home('/api/this-computer').catch(() => null);
      if (t) S.thisComputer = t;
      updateSettings();
    }, 1500);
  } catch (e) {
    fail(e);
    updateSettings();
  }
}

async function pickFolder(title) {
  try {
    const p = await TAURI.invoke('plugin:dialog|open', { options: { directory: true, multiple: false, title } });
    return typeof p === 'string' ? p : null;
  } catch (e) {
    fail(e);
    return null;
  }
}

function thisComputerSection() {
  const t = S.thisComputer;
  const dev = thisDevice();
  const host = computerName();
  if (!t) return section(ThisDevice(), card(row(`Let Bots work on ${dev}`, null, 'Loading…')));
  const on = !!t.enabled;
  const problem =
    t.status === 'needs_pairing'
      ? `To use this, connect to ${host} with a pairing code instead of a token.`
      : on && /^error/.test(t.status || '')
        ? `Can’t reach ${host} right now. Bots can work on ${dev} again when it’s back.`
        : '';
  const what = on
    ? `Bots on ${host} can run commands and work with files in the folders below, while oBot is open on ${dev}. ` +
      (t.sandbox ? 'Commands can’t change anything outside these folders and can’t read your other folders.' : 'Every command asks you first.')
    : `Off: Bots on ${host} can’t reach ${dev}. Turn it on to let them run commands and work with files here, only in folders you pick.`;
  const rows = [
    row(`Let Bots work on ${dev}`, toggleEl(on, (v) => putThisComputer({ enabled: v })), problem ? h('span', null, what, ' ', h('span', { class: 'err' }, problem)) : what, '', 'this-computer'),
  ];
  if (on) {
    rows.push(
      row(
        'Bots’ own folder',
        h(
          'div',
          { class: 'inline-form' },
          TAURI &&
            btn('Change', async () => {
              const p = await pickFolder('Pick the folder Bots keep their own work in');
              if (p) putThisComputer({ home: p });
            }),
          btn('Open', () => home('/api/open-folder', { method: 'POST', body: { path: t.home } }).catch(fail))
        ),
        h('span', null, h('span', { class: 'mono' }, t.home), h('br'), 'Each Bot gets a folder of its own in here and works there unless a task names another folder.')
      )
    );
    const add = (p) => p && putThisComputer({ folders: [...(t.folders || []), p] });
    let control;
    if (TAURI) control = btn('Add folder', async () => add(await pickFolder('Pick a folder Bots may use')));
    else {
      const input = h('input', { class: 'field', type: 'text', placeholder: '/Users/you/Code/project', 'aria-label': 'Folder path', spellcheck: 'false' });
      control = h('div', { class: 'inline-form' }, input, btn('Add', () => add(input.value.trim())));
    }
    rows.push(row('Other folders Bots may use', control, `For work on a project of yours, add its folder. Bots can’t use anything else on ${dev}.`));
    for (const f of t.folders || [])
      rows.push(
        row(f.split(/[\\/]/).filter(Boolean).pop() || f, btn('Remove', () => putThisComputer({ folders: t.folders.filter((x) => x !== f) })), h('span', { class: 'mono' }, f))
      );
  }
  return section(ThisDevice(), card(...rows));
}

function localMacFoldersRows() {
  const t = S.thisComputer;
  if (!t) return [];
  const add = (p) => p && putThisComputer({ folders: [...(t.folders || []), p] });
  let control;
  if (TAURI) control = btn('Add folder', async () => add(await pickFolder('Pick a project folder Bots may use')));
  else {
    const input = h('input', { class: 'field', type: 'text', placeholder: '/Users/you/Code/project', 'aria-label': 'Folder path', spellcheck: 'false' });
    control = h('div', { class: 'inline-form' }, input, btn('Add', () => add(input.value.trim())));
  }
  const rows = [row('Project folders Bots may use', control, 'Bots can work in their own folder and any project folder you add here.')];
  for (const f of t.folders || []) {
    rows.push(row(f.split(/[\\/]/).filter(Boolean).pop() || f, btn('Remove', () => putThisComputer({ folders: t.folders.filter((x) => x !== f) })), h('span', { class: 'mono' }, f)));
  }
  return rows;
}

function macStayRunningSection() {
  const host = S.macHost;
  const ts = S.macTailscale;
  const rows = [];
  if (TAURI && PLATFORM === 'mac' && host && host.supported) {
    rows.push(
      row(
        'Start oBot when I log in',
        toggleEl(!!host.login_item, async (v) => {
          try {
            S.macHost = await TAURI.invoke('mac_host_set', { loginItem: v });
            updateSettings();
          } catch (e) {
            fail(e);
            updateSettings();
          }
        }),
        'Starts oBot quietly in the menu bar when your Mac starts so routines and phone access stay ready.',
        '',
        'mac-login-item'
      ),
      row(
        'Keep this Mac awake while plugged in',
        toggleEl(!!host.keep_awake, async (v) => {
          try {
            S.macHost = await TAURI.invoke('mac_host_set', { keepAwake: v });
            updateSettings();
          } catch (e) {
            fail(e);
            updateSettings();
          }
        }),
        'Prevents sleep only while connected to power. Your display still sleeps, and battery mode is unchanged.',
        '',
        'mac-keep-awake'
      )
    );
  }
  if (ts) {
    const serve = ts.serve || {};
    if (!ts.installed) {
      rows.push(row('Reach from your phone (Tailscale)', btn('Get Tailscale', () => openExternal(TAILSCALE_URL)), 'Install Tailscale on this Mac and your iPhone to chat with your Bots from anywhere, privately.'));
    } else if (!ts.running) {
      rows.push(
        row(
          'Reach from your phone (Tailscale)',
          btn('Refresh', async () => {
            S.macTailscale = await home('/api/tailscale').catch(() => null);
            updateSettings();
          }),
          'Open Tailscale in your menu bar and sign in, then click Refresh.'
        )
      );
    } else if (serve.serving_other) {
      rows.push(row('Reach from your phone (Tailscale)', h('span', { class: 'status-pill off' }, h('i'), 'In use'), 'Tailscale Serve is already forwarding to another app on this Mac.'));
    } else {
      const portNote = host && host.port && !host.fixed_port ? ` (Running on temporary port ${host.port} because port 7777 was in use.)` : '';
      rows.push(
        row(
          'Reach from your phone (Tailscale)',
          toggleEl(!!serve.serving_obot, async (v) => {
            try {
              const updated = await home('/api/tailscale/serve', { method: 'POST', body: { enabled: v } });
              S.macTailscale = Object.assign({}, S.macTailscale, { serve: updated });
              updateSettings();
              toast(v ? 'Phone access is on — scan a QR code under Paired devices' : 'Phone access turned off');
            } catch (e) {
              fail(e);
              updateSettings();
            }
          }),
          serve.serving_obot && serve.url
            ? h('span', null, 'Private address: ', h('span', { class: 'mono' }, serve.url), '. Pair your iPhone under Paired devices below.', portNote)
            : 'Turns on private Tailscale HTTPS for this Mac so your iPhone can connect and pair with a QR code.' + portNote,
          '',
          'mac-tailscale-serve'
        )
      );
    }
  }
  return rows.length ? section('Stay running & phone access', card(...rows)) : null;
}

function devicesState() {
  if (!S.devicesUI || S.devicesUI.base !== S.apiBase) {
    S.devicesUI = { base: S.apiBase, list: null, err: null, code: null, loading: false };
  }
  return S.devicesUI;
}

/** Explicit fetch trigger for paired devices (called from onEnter, Try again, Done, or devices.updated). */
export async function refreshPairedDevices(force = false) {
  const st = devicesState();
  if (st.loading) return;
  if (!force && st.list !== null && !st.err) return;
  st.loading = true;
  try {
    st.list = await api('/api/devices');
    st.err = null;
  } catch (e) {
    st.err = e.message;
  }
  st.loading = false;
  updateSettings();
}

function renderPairedDevicesSection() {
  const wrap = h('div', { class: 'set-section' });
  const st = devicesState();
  const makeCode = async () => {
    try {
      st.code = await api('/api/pair/code', { method: 'POST' });
      updateSettings();
    } catch (e) {
      fail(e);
    }
  };
  const where = S.conn.mode === 'remote' ? hostOf(S.conn.url) : 'this computer';
  wrap.append(
    h(
      'div',
      { class: 'set-head' },
      h('div', { class: 'set-head-text' }, h('h3', { class: 'set-h3' }, 'Paired devices'), h('div', { class: 'set-explain' }, `Devices that can use the bots on ${where}. Remove any you don’t recognize.`)),
      pillBtn('Pair a new device', makeCode)
    )
  );
  const rows = [];
  if (st.code) {
    const left = Math.max(0, Math.round((st.code.expires_at - Date.now()) / 60000));
    rows.push(
      row(
        h('span', { class: 'mono pair-code' }, st.code.code.slice(0, 3) + ' ' + st.code.code.slice(3)),
        btn('Done', () => {
          st.code = null;
          refreshPairedDevices(true);
        }),
        `Enter this code on the new device. It works once, for ${left} more minute${left === 1 ? '' : 's'}.`
      )
    );
    if (st.code.qr) {
      rows.push(
        h(
          'div',
          { class: 'set-row pair-qr-row' },
          h('div', { class: 'pair-qr', html: st.code.qr, role: 'img', 'aria-label': 'QR code for pairing a phone' }),
          h(
            'div',
            { class: 'set-row-text' },
            h('div', { class: 'set-row-title' }, 'Pair your phone'),
            h('div', { class: 'set-row-sub' }, 'Turn on Tailscale on your phone, then scan this with its camera. On an iPhone, tap Share › Add to Home Screen afterwards to open oBot like an app.'),
            h('div', { class: 'set-row-sub mono ellipsis', title: st.code.link }, st.code.link.split('#')[0])
          )
        )
      );
    } else if (st.code.tailscale_running && !st.code.serve_ready && S.conn.mode !== 'remote' && (TAURI || onThisComputer())) {
      rows.push(
        row(
          'Need a QR code for your phone?',
          btn(
            'Turn on phone access',
            async () => {
              try {
                const updated = await home('/api/tailscale/serve', { method: 'POST', body: { enabled: true } });
                S.macTailscale = Object.assign({}, S.macTailscale, { serve: updated });
                await makeCode();
              } catch (e) {
                fail(e);
              }
            },
            'primary'
          ),
          'Turns on Tailscale Serve on this computer so your iPhone can scan a QR code and connect privately.'
        )
      );
    }
  }
  if (st.err) rows.push(row('Couldn’t load paired devices', btn('Try again', () => refreshPairedDevices(true)), st.err));
  else if (st.list && !st.list.length) rows.push(row('No paired devices', null, 'Only this computer’s own oBot app can use it right now.'));
  for (const dv of st.list || []) {
    rows.push(
      row(
        h('span', null, dv.name, dv.current ? h('span', { class: 'chip' }, 'This device') : null, dv.shared && dv.shared.enabled ? h('span', { class: 'chip', title: [dv.shared.home, ...(dv.shared.folders || [])].join('\n') }, dv.shared.online ? 'Bots can work here' : 'Bots can work here when its oBot app is open') : null),
        h(
          'button',
          {
            class: 'btn sm',
            'aria-label': `Remove ${dv.name}`,
            onclick: async () => {
              const ok = await confirmDialog({
                title: `Remove “${dv.name}”?`,
                body: dv.current ? 'This device will be disconnected right away. You’ll need a new pairing code to connect again.' : 'That device will lose access right away. It can only come back with a new pairing code.',
                confirmText: 'Remove',
                danger: true,
              });
              if (!ok) return;
              try {
                await api('/api/devices/' + encodeURIComponent(dv.id), { method: 'DELETE' });
                st.list = st.list.filter((x) => x.id !== dv.id);
                updateSettings();
              } catch (e) {
                fail(e);
              }
            },
          },
          'Remove'
        ),
        `Paired ${fmtTime(dv.created_at)} · last used ${fmtTime(dv.last_seen)}`
      )
    );
  }
  if (rows.length) wrap.append(card(rows));
  else if (!st.list) wrap.append(card(row('Loading…')));
  return wrap;
}

function normalizeUrl(u) {
  u = (u || '').trim();
  if (!u) return '';
  if (!/^https?:\/\//i.test(u)) u = 'http://' + u;
  return u.replace(/\/+$/, '');
}

function ensureConnDraft() {
  const conn = S.conn;
  if (!S.connDraft) S.connDraft = { mode: conn.mode === 'remote' ? 'remote' : 'local', url: conn.url || '', code: '', token: '', useToken: false, result: null, busy: false };
  return S.connDraft;
}

export const computerTab = {
  mount(ui) {
    const execSlot = h('div');
    const staySlot = h('div');
    const thisCompSlot = h('div');

    // Mount remote connection form inputs ONCE so live WS updates never interrupt typing.
    const urlIn = h('input', { class: 'field', placeholder: 'https://my-pc.your-tailnet.ts.net', spellcheck: 'false', autocomplete: 'off', 'aria-label': 'Computer address' });
    const codeIn = h('input', { class: 'field mono', placeholder: '123 456', inputmode: 'numeric', autocomplete: 'one-time-code', maxlength: '7', 'aria-label': 'Pairing code' });
    const tokIn = h('input', { class: 'field', type: 'password', placeholder: 'Token', autocomplete: 'off', 'aria-label': 'Token' });
    const insecureWarn = h('div', { class: 'conn-result bad', hidden: true }, icon('alert', 15), h('span', null, 'This address isn’t encrypted. Use the https://…ts.net address from Tailscale Serve, or an SSH tunnel to http://127.0.0.1.'));
    const credLabel = h('label', { class: 'f-label' }, 'Pairing code');
    const resultSlot = h('div');
    const toggleAuthLink = h('button', { class: 'link-btn' });
    const connectBtn = h('button', { class: 'btn primary' }, 'Connect');

    const updateInsecure = () => {
      const norm = normalizeUrl(urlIn.value);
      insecureWarn.hidden = !(/^http:\/\//i.test(norm) && !/^http:\/\/(127\.0\.0\.1|localhost)(:|\/|$)/i.test(norm));
    };
    urlIn.addEventListener('input', () => {
      ensureConnDraft().url = urlIn.value;
      updateInsecure();
    });
    codeIn.addEventListener('input', () => (ensureConnDraft().code = codeIn.value));
    tokIn.addEventListener('input', () => (ensureConnDraft().token = tokIn.value));
    toggleAuthLink.addEventListener('click', () => {
      const d = ensureConnDraft();
      d.useToken = !d.useToken;
      d.result = null;
      updateSettings();
    });
    const finishRemote = async (url, token, name) => {
      S.conn = await home('/api/connection', { method: 'PUT', body: { mode: 'remote', url, token } });
      if (name) {
        S.prefs.remoteNames = Object.assign({}, S.prefs.remoteNames, { [S.conn.url || url]: name });
        await savePrefsNow();
      }
      S.connDraft = null;
      S.current = null;
      await boot();
      toast(`Connected to ${hostOf(url)}`);
    };
    connectBtn.addEventListener('click', async () => {
      const d = ensureConnDraft();
      const url = normalizeUrl(d.url);
      if (!url) return urlIn.focus();
      const code = (d.code || '').replace(/\D/g, '');
      if (!d.useToken && code.length !== 6) {
        d.result = { ok: false, text: 'Enter the 6-digit pairing code shown on that computer.' };
        updateSettings();
        return;
      }
      if (d.useToken && !d.token.trim()) return tokIn.focus();
      d.busy = true;
      d.result = null;
      updateSettings();
      try {
        if (d.useToken) {
          const r = await home('/api/connection/test', { method: 'POST', body: { url, token: d.token.trim() } });
          if (!r || !r.ok) throw new Error((r && r.error) || 'Couldn’t connect');
          await finishRemote(url, d.token.trim());
        } else {
          const r = await home('/api/connection/pair', { method: 'POST', body: { url, code } });
          if (!r || !r.ok) throw new Error((r && r.error) || 'Couldn’t pair');
          await finishRemote(url, r.token, r.computer && r.computer.hostname);
        }
      } catch (e) {
        d.busy = false;
        d.result = { ok: false, text: e.message };
        updateSettings();
      }
    });

    const remoteFormRow = h(
      'div',
      { class: 'set-row stack', hidden: true },
      h('div', { class: 'set-row-sub' }, 'Connect to a separate Mac or Windows PC over Tailscale. ', h('button', { class: 'link-btn', onclick: () => openSetupWizard() }, 'Open setup guide')),
      h('label', { class: 'f-label' }, 'Address'),
      urlIn,
      insecureWarn,
      credLabel,
      codeIn,
      tokIn,
      resultSlot,
      h('div', { class: 'row-actions' }, toggleAuthLink, connectBtn)
    );

    const whereHeaderSlot = h('div');
    const switchBackSlot = h('div');
    const whereCard = card(whereHeaderSlot, remoteFormRow, switchBackSlot);
    const whereSection = section('Where your Bots live', whereCard);

    const backupsSlot = h('div');
    const statusSlot = h('div');
    const devicesSlot = h('div');
    const pluginsSlot = h('div');

    // Mount workspace input ONCE so WS updates never wipe it while editing.
    const wsIn = h('input', { class: 'field mono', spellcheck: 'false', 'aria-label': 'Bot folders path' });
    const wsOpenBtn = btn('Open', () => S.settings && api('/api/open-folder', { method: 'POST', body: { path: S.settings.workspace_root } }).catch(fail));
    const wsSec = section(
      'Workspace',
      card(
        h(
          'div',
          { class: 'set-row stack' },
          h('div', { class: 'set-row-title' }, 'Bot folders'),
          h('div', { class: 'set-row-sub' }, 'Each bot gets its own folder inside this one, where it keeps files it makes.'),
          h('div', { class: 'inline-form' }, wsIn, btn('Save', () => putSettings({ workspace_root: wsIn.value.trim() }).then((ok) => ok && toast('Workspace folder saved'))), wsOpenBtn)
        )
      )
    );

    ui.tabState = {
      execSlot,
      staySlot,
      thisCompSlot,
      whereHeaderSlot,
      remoteFormRow,
      switchBackSlot,
      urlIn,
      codeIn,
      tokIn,
      insecureWarn,
      updateInsecure,
      credLabel,
      resultSlot,
      toggleAuthLink,
      connectBtn,
      backupsSlot,
      statusSlot,
      devicesSlot,
      pluginsSlot,
      wsSec,
      wsIn,
      wsOpenBtn,
    };
    return h('div', null, execSlot, staySlot, thisCompSlot, whereSection, backupsSlot, statusSlot, devicesSlot, pluginsSlot, wsSec);
  },

  onEnter() {
    refreshPairedDevices();
  },

  update(ui) {
    const st = ui.tabState;
    if (!st) return;
    const c = S.computer;
    const conn = S.conn;
    const isLocal = conn.mode !== 'remote';
    const d = ensureConnDraft();
    const s = S.settings;

    // 1. Execution / Sandbox / Folders / Screens
    if (s) {
      const pm = s.permission_mode === 'allow_all' || s.permission_mode === 'never' ? s.permission_mode : 'ask';
      const pc = conn.mode === 'remote' && c && c.hostname ? c.hostname : thisDevice();
      st.execSlot.replaceChildren(
        section(
          isLocal ? ThisDevice() : 'Your computer',
          card(
            row(`Running actions on ${pc}`, selectEl(pm, EXEC_OPTS, (v) => putSettings({ permission_mode: v }, 'local-execution'), 'ghost'), 'Let oBot open files and run tasks on your computer. Auto-review screens each action before it runs.', '', 'local-execution'),
            s.mac_sandbox_available
              ? row('Sandbox commands', toggleEl(s.mac_sandbox !== false, (v) => putSettings({ mac_sandbox: v }, 'mac-sandbox')), 'Commands run in macOS’s built-in sandbox and can only change files inside each Bot’s folder and the project folders you add below.', '', 'mac-sandbox')
              : null,
            isLocal && s.mac_sandbox_available ? localMacFoldersRows() : null,
            s.wsl_available
              ? row(
                  `Commands on ${pc}`,
                  selectEl(s.runner === 'wsl' ? 'wsl' : 'native', [['native', 'Run in Windows'], ['wsl', `Run in Linux (WSL: ${s.wsl_distro || 'Ubuntu'}), sandboxed`]], (v) => putSettings({ runner: v }, 'bot-runner'), 'ghost'),
                  'In Linux, commands run in Claude Code’s sandbox and can only change files in the Bot’s folder. Needs Claude Code installed and logged in inside WSL.',
                  '',
                  'bot-runner'
                )
              : null,
            screensRow()
          )
        )
      );
    } else {
      st.execSlot.replaceChildren(section('Your computer', card(row('Running actions on this computer', null, S.settingsLoadErr ? 'Couldn’t load this setting' : 'Loading…'))));
    }

    // 2. Mac stay running & phone access
    const stay = isLocal && (TAURI || onThisComputer()) ? macStayRunningSection() : null;
    st.staySlot.replaceChildren(stay || '');

    // 3. Let Bots work on this device (skip rebuild while user is typing in its folder input)
    if (sharesThisComputer()) {
      const ae = document.activeElement;
      if (!(ae && st.thisCompSlot.contains(ae) && ae.tagName === 'INPUT' && ae.type === 'text')) {
        st.thisCompSlot.replaceChildren(thisComputerSection());
      }
    } else {
      st.thisCompSlot.textContent = '';
    }

    // 4. Where your Bots live
    if (!TAURI && !onThisComputer()) {
      st.whereHeaderSlot.replaceChildren(
        row(h('span', { class: 'comp-name' }, icon('monitor', 16), computerName()), null, `Your Bots work on this computer. This ${browserDeviceName() === 'Web browser' ? 'browser' : browserDeviceName()} is paired with it.`)
      );
      st.remoteFormRow.hidden = true;
      st.switchBackSlot.textContent = '';
    } else {
      const seg = h(
        'div',
        { class: 'segmented' },
        [
          ['local', ThisDevice()],
          ['remote', 'Another computer'],
        ].map(([v, l]) =>
          h(
            'button',
            {
              class: d.mode === v ? 'on' : '',
              onclick: () => {
                d.mode = v;
                d.result = null;
                updateSettings();
              },
            },
            l
          )
        )
      );
      const linkOk = S.wsOk && (!S.link || S.link === 'ok');
      const current =
        conn.mode === 'remote'
          ? row(
              h('span', { class: 'comp-name' }, icon('monitor', 16), computerName()),
              h('div', { class: 'secret-ctl' }, h('span', { class: 'status-pill ' + (linkOk ? 'on' : 'off') }, h('i'), linkOk ? 'Online' : S.link === 'unpaired' ? 'Not paired' : 'Can’t reach'), pillBtn(`Switch to ${thisDevice()}`, () => useThisDevice())),
              `Your Bots live here · ${hostOf(conn.url)}`
            )
          : row(
              h('span', { class: 'comp-name' }, icon('monitor', 16), ThisDevice()),
              savedComputer() ? pillBtn(`Switch to ${savedComputer()}`, useSavedComputer) : null,
              `Your Bots live and run right here on ${thisDevice()}.`
            );
      st.whereHeaderSlot.replaceChildren(current, row('Your Bots live on', seg, conn.mode === 'remote' ? `Connected to ${hostOf(conn.url)}` : `Bots are using ${thisDevice()}.`));

      const showRemote = d.mode === 'remote';
      st.remoteFormRow.hidden = !showRemote;
      if (showRemote) {
        if (document.activeElement !== st.urlIn) st.urlIn.value = d.url || '';
        if (document.activeElement !== st.codeIn) st.codeIn.value = d.code || '';
        if (document.activeElement !== st.tokIn) st.tokIn.value = d.token || '';
        st.updateInsecure();
        st.credLabel.textContent = d.useToken ? 'Token' : 'Pairing code';
        st.codeIn.hidden = !!d.useToken;
        st.tokIn.hidden = !d.useToken;
        st.toggleAuthLink.textContent = d.useToken ? 'Use a pairing code instead' : 'Use a token instead (SSH tunnel)';
        st.connectBtn.textContent = d.busy ? 'Connecting…' : 'Connect';
        st.connectBtn.disabled = !!d.busy;
        st.resultSlot.replaceChildren(
          d.result ? h('div', { class: 'conn-result ' + (d.result.ok ? 'ok' : 'bad') }, d.result.ok ? icon('check', 15) : icon('alert', 15), h('span', null, d.result.text)) : ''
        );
      }
      st.switchBackSlot.replaceChildren(
        !showRemote && conn.mode === 'remote' ? row('', btn(`Use ${thisDevice()}`, () => useThisDevice(), 'primary'), `Switch back so Bots work here instead of ${hostOf(conn.url)}.`) : ''
      );
    }

    // 5. Bots & backups
    if (TAURI || onThisComputer()) {
      st.backupsSlot.replaceChildren(
        section(
          'Bots & backups',
          card(
            isLocal
              ? row(
                  `Move Bots to ${thisDevice()}`,
                  pillBtn('Import Bots', () => openMigrationModal()),
                  savedComputer()
                    ? `Bring your Bots, chats, memories, routines, skills and Vault over from ${savedComputer()} or from a backup file.`
                    : 'Import Bots, chats, memories, routines, skills and Vault from an oBot backup file.'
                )
              : null,
            row(
              'Export backup',
              pillBtn('Download backup', () => exportBackupFile(isLocal)),
              isLocal
                ? 'Save a portable backup of your Bots, chats, memories, routines, skills and Vault.'
                : `Save a portable backup of your Bots, chats, memories, routines and skills. Vault passwords and logins stay on ${savedComputer() || 'that computer'}: download the backup in oBot there to include them.`
            )
          )
        )
      );
    } else {
      st.backupsSlot.textContent = '';
    }

    // 6. Status
    if (c) {
      const claude = c.claude || {};
      const memPct = c.mem_total ? clamp((c.mem_used / c.mem_total) * 100, 0, 100) : 0;
      st.statusSlot.replaceChildren(
        section(
          'Status',
          card(
            row('Status', h('span', { class: 'status-pill ' + (S.wsOk ? 'on' : 'off') }, h('i'), S.wsOk ? 'Online' : 'Offline'), conn.mode === 'remote' ? hostOf(S.apiBase) : ThisDevice()),
            row('Name', h('span', { class: 'val' }, c.hostname || '—')),
            row('System', h('span', { class: 'val' }, [c.os, c.os_version].filter(Boolean).join(' ') + (c.arch ? ` · ${c.arch}` : ''))),
            row('Up for', h('span', { class: 'val' }, fmtDuration(c.uptime_secs))),
            row('Processor', h('span', { class: 'val' }, c.cpu_count ? `${c.cpu_count} cores` : '—')),
            h(
              'div',
              { class: 'set-row' },
              h('div', { class: 'set-row-text' }, h('div', { class: 'set-row-title' }, 'Memory')),
              h('div', { class: 'set-row-ctl mem' }, h('div', { class: 'meter' }, h('div', { class: 'meter-fill', style: { width: memPct + '%' } })), h('span', { class: 'val small' }, `${fmtBytes(c.mem_used)} of ${fmtBytes(c.mem_total)}`))
            ),
            row(
              'Claude Code',
              h('span', { class: 'val' }, claude.installed ? `Version ${(claude.version || '').replace(/^v/, '').split(' ')[0] || '?'}` : 'Not installed'),
              claude.installed ? (claude.logged_in ? `Signed in as ${claude.email || 'your Claude account'}` : 'Not signed in. Open a terminal on that computer and run: claude') : 'Install Claude Code on that computer, then run: claude'
            ),
            row('Listening on', h('span', { class: 'val mono' }, c.listen || '—'), c.is_remote_capable ? 'Warning: any computer on the network can reach this. Safer: listen on 127.0.0.1 and use Tailscale Serve.' : 'Private: only this computer, plus devices you pair through Tailscale Serve or an SSH tunnel.'),
            row('Data folder', h('span', { class: 'val mono ellipsis', title: c.data_dir || '' }, c.data_dir || '—'))
          )
        )
      );
    } else {
      st.statusSlot.replaceChildren(section('Status', card(row('Status', h('span', { class: 'status-pill off' }, h('i'), 'Offline'), 'Not connected'))));
    }

    // 7. Paired devices
    st.devicesSlot.replaceChildren(renderPairedDevicesSection());

    // 8. Plugins (custom MCP servers)
    if (s) {
      const servers = s.mcp_servers || [];
      st.pluginsSlot.replaceChildren(
        h(
          'div',
          { class: 'set-section' },
          h('div', { class: 'set-head' }, h('div', { class: 'set-head-text' }, h('h3', { class: 'set-h3' }, 'Plugins'), h('div', { class: 'set-explain' }, 'Custom MCP servers every Bot can use')), pillBtn('Add plugin', () => openMcpForm())),
          servers.length
            ? card(
                servers.map((m) =>
                  row(
                    h('span', { class: 'mono' }, m.name),
                    h(
                      'button',
                      {
                        class: 'ghost-btn',
                        'aria-label': `Remove ${m.name}`,
                        'data-tip': 'Remove',
                        onclick: async () => {
                          const ok = await confirmDialog({ title: `Remove “${m.name}”?`, body: 'Bots can no longer use this plugin.', confirmText: 'Remove', danger: true });
                          if (!ok) return;
                          try {
                            S.settings = await api('/api/mcp-servers/' + encodeURIComponent(m.name), { method: 'DELETE' });
                          } catch (e) {
                            fail(e);
                          }
                          updateSettings();
                        },
                      },
                      icon('trash', 16)
                    ),
                    m.type === 'stdio' ? `Command · ${[m.command, ...(m.args || [])].join(' ')}` : `Remote HTTPS · ${m.url || ''}`
                  )
                )
              )
            : null
        )
      );
    } else {
      st.pluginsSlot.textContent = '';
    }

    // 9. Workspace
    st.wsSec.hidden = !s;
    if (s) {
      if (document.activeElement !== st.wsIn) st.wsIn.value = s.workspace_root || '';
      st.wsOpenBtn.hidden = S.conn.mode === 'remote';
    }
  },
};
