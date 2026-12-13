// Interactive chat cards: question widgets, secure forms, sandboxed visualizations, approvals, calendar, relays, events, and tool rows.

import { $, $$, S, clamp, fmtTime, h, icon, ownerOf, realBots, spinner } from './state.js';
import { inkOf, lookOf, toast } from './ui.js';
import { api, fail, home } from './net.js';
import { mdBlock, scheduleRender, selectBot, upsertMessage } from './messages.js';
import { renderAttachRow, updateComposer } from './composer.js';
import { openScreen } from './screen.js';
import { sharesThisComputer } from './settings-computer.js';

export const approvalAnswers = new Map(); // approval_id → 'allow' | 'always' | 'deny' | 'expired'

// A widget or secure form is "open" when it has no answer yet.
export function openWidget(list) {
  for (let i = list.length - 1; i >= 0; i--) {
    const m = list[i];
    if (m.role === 'widget') return m.meta && m.meta.answer == null && m.status === 'done' ? m : null;
    if (m.role === 'form') return m.status === 'pending' ? m : null;
    if (m.role === 'user') return null;
  }
  return null;
}

export function closedNote(m) {
  const meta = m.meta || {};
  const who = S.bots.get(meta.speaker) || S.bots.get(m.bot_id);
  const by = `Closed by ${who ? who.name : 'the Bot'}`;
  return meta.close_note ? `${by}: ${meta.close_note}` : `${by}.`;
}

// ───────────────────────────── widget (question with quick replies) ─────────────────────────────
export function widgetCard(m) {
  const meta = m.meta || {};
  const opts = Array.isArray(meta.options) ? meta.options : [];
  const shut = meta.answer == null && (m.status === 'skipped' || m.status === 'closed');
  const answered = meta.answer != null || shut;
  const card = h('div', { class: 'card widget' + (answered ? ' answered' : ''), role: 'group', 'aria-label': meta.question || 'Question' });
  const ask = mdBlock({ html: m.html, text: meta.question || m.text || 'Question' });
  card.append(h('div', { class: 'card-title' + (ask.children.length > 1 ? ' long' : '') }, ask));
  if (meta.screen) {
    card.classList.add('bs-ask');
    card.append(
      h('div', { class: 'card-sub' }, answered ? 'You took over the Bot’s screen.' : 'The Bot needs you to do this on its screen. Open it, take control, then choose I’m done.'),
      h('button', { class: 'btn' + (answered ? '' : ' primary') + ' bs-open', onclick: () => openScreen(m.bot_id, { control: !answered }) }, icon('monitor', 15), answered ? 'View screen' : 'Open screen')
    );
  }
  const list = h('div', { class: 'opts' });
  const buttons = [];
  let busy = false;
  const answer = async (value) => {
    if (busy || answered) return;
    busy = true;
    buttons.forEach((x) => (x.disabled = true));
    try {
      const um = await api(`/api/messages/${encodeURIComponent(m.id)}/answer`, { method: 'POST', body: { value } });
      const nm = Object.assign({}, m, { meta: Object.assign({}, meta, { answer: value }) });
      upsertMessage(nm);
      if (um && um.id) upsertMessage(um);
      S.newDiv = null;
    } catch (e) {
      busy = false;
      buttons.forEach((x) => (x.disabled = false));
      fail(e);
    }
  };
  opts.forEach((o, i) => {
    const chosen = answered && String(meta.answer) === String(o);
    const b = h(
      'button',
      { class: 'opt' + (chosen ? ' chosen' : ''), disabled: answered, onclick: () => answer(o), 'data-opt': String(i) },
      h('span', { class: 'opt-key' }, chosen ? icon('check', 13, '', 2.4) : String.fromCharCode(65 + i)),
      h('span', null, o)
    );
    buttons.push(b);
    list.append(b);
  });
  if (meta.allow_custom && !answered) {
    const other = h(
      'button',
      {
        class: 'opt',
        onclick: () => {
          other.hidden = true;
          customRow.hidden = false;
          field.focus();
        },
      },
      h('span', { class: 'opt-key' }, icon('pencil', 12, '', 2)),
      h('span', null, 'Something else')
    );
    buttons.push(other);
    const field = h('input', { placeholder: 'Type your answer', 'aria-label': 'Your answer', maxlength: '500' });
    const go = h('button', { class: 'c-send', 'data-mode': 'send', type: 'button', 'aria-label': 'Send answer' }, icon('arrowUp', 16, 'g-send', 2.2));
    const submit = () => {
      const v = field.value.trim();
      if (v) answer(v);
    };
    go.addEventListener('click', submit);
    field.addEventListener('keydown', (e) => {
      e.stopPropagation();
      if (e.key === 'Enter') submit();
      if (e.key === 'Escape') {
        customRow.hidden = true;
        other.hidden = false;
      }
    });
    const customRow = h('div', { class: 'custom-row', hidden: true }, field, go);
    buttons.push(go);
    list.append(other, customRow);
  }
  card.append(list);
  if (shut) card.append(h('div', { class: 'answer-note' }, m.status === 'skipped' ? 'You moved on without answering.' : closedNote(m)));
  else if (answered && !opts.some((o) => String(o) === String(meta.answer))) card.append(h('div', { class: 'answer-note' }, `You answered: ${meta.answer}`));
  card._answer = answer;
  card._opts = opts;
  return card;
}

// ───────────────────────────── secure form (secure_form.rs) ─────────────────────────────
export function formCard(m) {
  const meta = m.meta || {};
  const pending = m.status === 'pending';
  const card = h('div', { class: 'card widget sform' + (pending ? '' : ' answered'), role: 'group', 'aria-label': meta.title || 'Secure form' });
  card.append(h('div', { class: 'card-title sform-title' }, icon('lock', 15), h('span', null, meta.title || 'Secure form')));
  if (meta.reason) card.append(h('div', { class: 'card-sub' }, meta.reason));
  if (!pending) {
    let done;
    if (m.status === 'dismissed') done = 'You closed this form.';
    else if (m.status === 'closed') done = closedNote(m);
    else if (m.status === 'replaced') done = 'The Bot asked again with a newer form.';
    else {
      done = `Filled in ${(meta.filled || []).join(', ')} on ${meta.host}.`;
      if (meta.saved === 'added') done += ' Saved to the Vault.';
      else if (meta.saved === 'updated') done += ' Updated the login in the Vault.';
      else if (typeof meta.saved === 'string') done += ` Couldn’t save it to the Vault (${meta.saved.replace(/^not saved: /, '')}).`;
    }
    card.append(h('div', { class: 'answer-note' }, done));
    return card;
  }
  card.append(h('div', { class: 'card-sub sform-site' }, icon('globe', 13), h('span', null, `Fills on ${meta.host}. The Bot never sees what you type.`)));
  const inputs = {};
  const body = h('div', { class: 'sform-fields' });
  for (const f of meta.fields || []) {
    const type = f.type === 'password' ? 'password' : f.type === 'email' ? 'email' : f.type === 'tel' ? 'tel' : 'text';
    const inp = h('input', { class: 'field' + (f.type === 'password' ? ' mono' : ''), type, autocomplete: f.type === 'code' ? 'one-time-code' : 'off', inputmode: f.type === 'code' ? 'numeric' : null, spellcheck: 'false', 'aria-label': f.label });
    inp.addEventListener('keydown', (e) => {
      e.stopPropagation();
      if (e.key === 'Enter') submit();
    });
    inputs[f.id] = inp;
    body.append(h('label', { class: 'f-label' }, f.label), inp);
  }
  card.append(body);
  let save = null;
  if (meta.save_available) {
    save = h('input', { type: 'checkbox', checked: true });
    card.append(h('label', { class: 'sform-save' }, save, h('span', null, 'Securely save to the Vault')));
  }
  const err = h('div', { class: 'f-err', role: 'alert', hidden: true });
  const fillBtn = h('button', { class: 'btn primary' }, 'Fill in');
  const closeBtn = h('button', { class: 'btn' }, 'Not now');
  card.append(err, h('div', { class: 'sform-actions' }, closeBtn, fillBtn));
  let busy = false;
  const send = async (body) => {
    if (busy) return;
    busy = true;
    fillBtn.disabled = closeBtn.disabled = true;
    err.hidden = true;
    try {
      const nm = await api(`/api/messages/${encodeURIComponent(m.id)}/form`, { method: 'POST', body });
      Object.values(inputs).forEach((i) => (i.value = ''));
      upsertMessage(nm);
    } catch (e) {
      busy = false;
      fillBtn.disabled = closeBtn.disabled = false;
      err.textContent = e.message;
      err.hidden = false;
    }
  };
  const submit = () => {
    const values = {};
    for (const [id, inp] of Object.entries(inputs)) if (inp.value) values[id] = inp.value;
    if (!Object.keys(values).length) {
      err.textContent = 'Fill in at least one box';
      err.hidden = false;
      return;
    }
    send({ values, save: !!(save && save.checked) });
  };
  fillBtn.addEventListener('click', submit);
  closeBtn.addEventListener('click', () => send({ dismiss: true }));
  return card;
}

// ───────────────────────────── visualization (sandboxed page) ─────────────────────────────
export function vizCard(m) {
  const meta = m.meta || {};
  const src = meta.url ? (/^https?:/.test(meta.url) ? meta.url : S.apiBase + meta.url) : '';
  const frame = h('iframe', { class: 'viz-frame', src, sandbox: 'allow-scripts allow-popups', loading: 'lazy', title: meta.title || 'Visualization', referrerpolicy: 'no-referrer' });
  return h(
    'div',
    { class: 'card viz' },
    h(
      'div',
      { class: 'viz-head' },
      icon('chart', 16, '', 1.8),
      h('span', { class: 'viz-title' }, meta.title || m.text || 'Page'),
      h('button', { class: 'ghost-btn', 'aria-label': 'Open in a new window', 'data-tip': 'Open in a new window', onclick: () => window.open(src, '_blank', 'noopener') }, icon('external', 16))
    ),
    frame
  );
}

export function bindVizResize() {
  window.addEventListener('message', (e) => {
    const d = e.data;
    if (!d || typeof d !== 'object' || !(d.type === 'obot:height' || d.type === 'resize') || typeof d.height !== 'number') return;
    const msgsEl = $('#messages');
    for (const f of $$('.viz-frame')) {
      if (f.contentWindow === e.source) {
        const pin = S.pinned;
        f.style.height = clamp(Math.ceil(d.height), 120, 600) + 'px';
        if (pin) msgsEl.scrollTop = msgsEl.scrollHeight;
      }
    }
  });
}

// ───────────────────────────── approval & calendar cards ─────────────────────────────
const APPROVAL_VERB = {
  Bash: ['terminal', 'Terminal', 'run a command'],
  PowerShell: ['terminal', 'Terminal', 'run a command'],
  Write: ['file', 'Files', 'create a file'],
  Edit: ['pencil', 'Files', 'edit a file'],
  MultiEdit: ['pencil', 'Files', 'edit a file'],
  NotebookEdit: ['pencil', 'Files', 'edit a notebook'],
  Read: ['file', 'Files', 'read a file'],
  WebFetch: ['globe', 'Web', 'open a web page'],
  WebSearch: ['globe', 'Web', 'search the web'],
  mcp__obot__my_computer_run: ['terminal', 'Your computer', 'run a command'],
  mcp__obot__my_computer_read: ['file', 'Your computer', 'read a file'],
  mcp__obot__my_computer_write: ['file', 'Your computer', 'write a file'],
  mcp__obot__my_computer_copy: ['file', 'Your computer', 'copy a file'],
  mcp__obot__delete_bot: ['trash', 'Bots', 'delete a Bot'],
  mcp__obot__permission_rules: ['shield', 'Permissions', 'change a permission rule'],
  mcp__obot__email_send: ['mail', 'Email', 'send an email'],
  mcp__obot__email_update: ['trash', 'Email', 'move email to the trash'],
  mcp__obot__calendar_create: ['calendar', 'Calendar', 'add an event and invite people'],
  mcp__obot__calendar_update: ['calendar', 'Calendar', 'change an event'],
  mcp__obot__calendar_delete: ['calendar', 'Calendar', 'delete an event'],
  mcp__obot__calendar_respond: ['calendar', 'Calendar', 'reply to an invitation'],
};

let thisComputerAsked = null;
function isThisComputer(name, m) {
  if (!sharesThisComputer()) return false;
  if (!S.thisComputer && !thisComputerAsked) {
    thisComputerAsked = home('/api/this-computer')
      .then((t) => (S.thisComputer = t))
      .catch(() => null)
      .then(() => upsertMessage(Object.assign({}, m)));
  }
  return !!S.thisComputer && S.thisComputer.name === name;
}

function cutMiddle(text, max = 340) {
  if (text.length <= max) return text;
  const keep = Math.floor((max - 30) / 2);
  const omitted = text.length - keep * 2;
  return text.slice(0, keep) + `...[${omitted} chars omitted]...` + text.slice(text.length - keep);
}

function approvalPreview(x) {
  const line = (k, v) => (v && (!Array.isArray(v) || v.length) ? h('div', { class: 'mail-line' }, h('span', { class: 'mail-k' }, k), h('span', { class: 'mail-v' }, Array.isArray(v) ? v.join(', ') : v)) : null);
  if (x.kind === 'email')
    return h(
      'div',
      { class: 'card-well mail' },
      line('From', x.account),
      line('To', x.to),
      line('Cc', x.cc),
      line('Bcc', x.bcc),
      line('Subject', x.subject),
      line('Files', x.attachments),
      h('div', { class: 'mail-body' }, x.body || '')
    );
  if (x.kind === 'email-trash') return h('div', { class: 'card-well mail' }, line('Account', x.account), ...(x.subjects || []).map((t) => h('div', { class: 'mail-line' }, h('span', { class: 'mail-v' }, t))));
  if (x.kind === 'event')
    return h('div', { class: 'card-well mail' }, line('Calendar', x.account), line('Event', x.title), line('When', x.when), line('Where', x.location), line('Guests', x.attendees), x.description ? h('div', { class: 'mail-body' }, x.description) : null);
  return null;
}

const CAL_ACTION = {
  create: { allow: 'Send invite', deny: 'Don’t send', done: 'Invite sent', added: 'Added to your calendar' },
  update: { allow: 'Send update', deny: 'Don’t send', done: 'Update sent', added: 'Updated in your calendar' },
  delete: { allow: 'Delete event', deny: 'Keep it', done: 'Deleted' },
  respond: { allow: 'Send reply', deny: 'Don’t send', done: 'Reply sent' },
};
const REPLY_WORD = { yes: 'Yes', no: 'No', maybe: 'Maybe', waiting: 'Waiting' };
const dayOf = (iso) => {
  const [y, mo, d] = String(iso || '').split('-').map(Number);
  return y ? new Date(y, mo - 1, d) : null;
};
const calDate = (d) => d.toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric' });
const calTime = (d) => d.toLocaleTimeString(undefined, d.getMinutes() ? { hour: 'numeric', minute: '2-digit' } : { hour: 'numeric' });

function calWhen(x) {
  if (x.all_day) {
    const a = dayOf(x.first_day);
    const b = dayOf(x.last_day);
    if (!a) return [x.when || ''];
    return !b || +a === +b ? [calDate(a), 'All day'] : [`${calDate(a)} – ${calDate(b)}`, 'All day'];
  }
  const a = new Date(x.start);
  const b = new Date(x.end);
  const sameDay = a.toDateString() === b.toDateString();
  return sameDay ? [calDate(a), `${calTime(a)} – ${calTime(b)}`] : [`${calDate(a)}, ${calTime(a)}`, `${calDate(b)}, ${calTime(b)}`];
}

function calTimeline(x) {
  const HOUR = 3600000;
  const ROW = 30;
  const day = x.all_day ? dayOf(x.first_day) || new Date(x.start) : new Date(x.start);
  const midnight = new Date(day.getFullYear(), day.getMonth(), day.getDate()).getTime();
  const firstHour = x.all_day ? 8 : Math.min(20, Math.max(0, new Date(x.start).getHours() - 1));
  const from = midnight + firstHour * HOUR;
  const to = from + 4 * HOUR;
  const timed = (x.day_events || []).filter((e) => !e.all_day && e.end > from && e.start < to).map((e) => ({ ...e }));
  const allDay = (x.day_events || []).filter((e) => e.all_day);
  if (!x.all_day) timed.push({ title: x.title || '(No title)', start: x.start, end: x.end, proposed: true });
  timed.sort((a, b) => a.start - b.start || b.end - a.end);
  const lanes = [];
  for (const e of timed) {
    let i = lanes.findIndex((end) => end <= e.start);
    if (i < 0) i = lanes.push(0) - 1;
    lanes[i] = e.end;
    e.lane = i;
  }
  const n = Math.max(1, lanes.length);
  const grid = h('div', { class: 'cal-grid', style: { height: ROW * 4 + 'px' } });
  for (let i = 0; i < 4; i++) {
    grid.append(h('div', { class: 'cal-hour', style: { top: i * ROW + 'px' } }, h('span', null, calTime(new Date(from + i * HOUR)))));
  }
  for (const e of timed) {
    const top = Math.max(0, ((e.start - from) / HOUR) * ROW);
    const bottom = Math.min(ROW * 4, ((e.end - from) / HOUR) * ROW);
    const height = Math.max(ROW / 2, bottom - top);
    grid.append(
      h(
        'div',
        { class: 'cal-block' + (e.proposed ? ' proposed' : ''), style: { top: top + 'px', height: height + 'px', left: `calc(52px + (100% - 52px) * ${e.lane / n})`, width: `calc((100% - 52px) / ${n} - 3px)` }, title: e.title },
        h('span', null, e.title || '(No title)')
      )
    );
  }
  const wrap = h('div', { class: 'cal-day' });
  const strip = [...allDay.map((e) => e.title || '(No title)'), ...(x.all_day ? [x.title || '(No title)'] : [])];
  if (strip.length) wrap.append(h('div', { class: 'cal-allday' }, ...strip.map((t, i) => h('span', { class: 'cal-chip' + (x.all_day && i === strip.length - 1 ? ' proposed' : '') }, t))));
  wrap.append(grid);
  return wrap;
}

function calBody(x, open) {
  const guests = (x.guests || []).filter((g) => !g.organizer || !g.self);
  const counts = {};
  for (const g of guests) counts[g.response] = (counts[g.response] || 0) + 1;
  const summary = ['yes', 'no', 'maybe', 'waiting'].filter((k) => counts[k]).map((k) => `${counts[k]} ${REPLY_WORD[k]}`).join(', ');
  const [d1, d2] = calWhen(x);
  const body = h('div', { class: 'cal-body' });
  const row = (label, ...v) => h('div', { class: 'cal-row' }, h('span', { class: 'cal-k' }, label), h('div', { class: 'cal-v' }, ...v));
  const details = h('div', { class: 'cal-details', hidden: !open });
  const toggle = h(
    'button',
    {
      class: 'cal-toggle',
      'aria-expanded': open ? 'true' : 'false',
      onclick: () => {
        details.hidden = !details.hidden;
        toggle.setAttribute('aria-expanded', details.hidden ? 'false' : 'true');
        toggle.classList.toggle('open', !details.hidden);
      },
    },
    'Details',
    icon('chevronDown', 12, '', 2)
  );
  if (open) toggle.classList.add('open');
  body.append(row('When', h('span', { class: 'cal-chip' }, d1), d2 ? h('span', { class: 'cal-chip' }, d2) : null, toggle));
  if (x.repeat) body.append(row('Repeats', h('span', null, x.repeat.charAt(0).toUpperCase() + x.repeat.slice(1))));
  details.append(calTimeline(x));
  body.append(details);
  if (guests.length) {
    const list = h(
      'div',
      { class: 'cal-guests' },
      ...guests.map((g) =>
        h(
          'div',
          { class: 'cal-guest' },
          h('span', { class: 'cal-gname' }, g.name || g.email, g.self ? h('span', { class: 'cal-note' }, ' (You)') : null, g.optional ? h('span', { class: 'cal-note' }, ' · Optional') : null),
          h('span', { class: 'cal-reply ' + g.response }, REPLY_WORD[g.response] || g.response)
        )
      )
    );
    body.append(row('Guests', h('div', null, h('div', { class: 'cal-sum' }, summary), list)));
  }
  if (x.removed && x.removed.length) body.append(row('Removed', h('span', null, x.removed.join(', '))));
  if (x.location) body.append(row('Location', h('span', null, x.location)));
  if (x.video) body.append(row('Video call', h('a', { href: x.video, target: '_blank', rel: 'noopener noreferrer' }, x.video.replace(/^https?:\/\//, ''))));
  if (x.organizer) body.append(row('Organizer', h('span', null, x.organizer === x.account ? `${x.organizer} (You)` : x.organizer)));
  if (x.action === 'respond') body.append(row('Your reply', h('span', { class: 'cal-reply ' + x.response }, REPLY_WORD[x.response] || x.response), x.comment ? h('span', { class: 'cal-note' }, ` “${x.comment}”`) : null));
  if (x.description && open) body.append(h('div', { class: 'cal-desc' }, x.description));
  return body;
}

function calHead(x) {
  const src = x.calendar ? `Calendar · ${x.calendar}` : 'Calendar';
  return [h('div', { class: 'card-src' }, icon('calendar', 14), h('span', null, src)), h('div', { class: 'card-title' }, x.title || '(No title)')];
}

export function calendarCard(m) {
  const x = m.meta || {};
  const act = CAL_ACTION[x.action] || CAL_ACTION.create;
  const openIn = x.link ? h('a', { class: 'cal-open', href: x.link, target: '_blank', rel: 'noopener noreferrer' }, x.provider === 'microsoft' ? 'Open in Outlook' : 'Open in Google Calendar', icon('external', 12, '', 2)) : null;
  return h('div', { class: 'card cal' }, ...calHead(x), calBody(x, false), h('div', { class: 'card-settled ok' }, icon('check', 13, '', 2.2), h('span', null, act.added || act.done), openIn));
}

export function approvalCard(m) {
  const meta = m.meta || {};
  const b = ownerOf(m);
  const botName = b ? b.name : 'Your Bot';
  const tool = (meta.tool_name || '').replace(/^mcp__openbot__/, 'mcp__obot__');
  const shell = tool === 'Bash' || tool === 'PowerShell';
  const mcp = /^mcp__([^_]+(?:_[^_]+)*)__(.+)$/.exec(tool);
  const [ic, , verb] = APPROVAL_VERB[tool] || (mcp ? ['bolt', '', `use ${mcp[2].replace(/_/g, ' ')}`] : ['bolt', '', `use ${tool || 'a tool'}`]);
  const there = meta.where && meta.where.name ? meta.where : null;
  const opens = there && there.open ? there.open : '';
  const yours = there ? (/^(Mac|Windows PC|Linux PC)$/.test(there.kind || '') ? `your ${there.kind}` : 'your computer') : '';
  const source = there ? `On ${there.name} (${yours})` : shell ? 'Terminal' : APPROVAL_VERB[tool] ? APPROVAL_VERB[tool][1] : mcp ? mcp[1].replace(/[_-]/g, ' ') : 'Auto-review';
  const input = meta.input && typeof meta.input === 'object' ? meta.input : null;
  const rule = (meta.proposed_rule || '').trim();
  let well = null;
  let full = '';
  if (input) {
    const v = input.command || input.file_path || input.notebook_path || input.url || input.query || input.pattern || (there && (input.path || input.destination)) || null;
    if (typeof v === 'string') well = h('div', { class: 'card-well mono' }, v.length > 340 ? cutMiddle(v) : v);
    full = typeof v === 'string' && Object.keys(input).length === 1 ? v : JSON.stringify(input, null, 2);
  }
  const cal = input && input.kind === 'event' && input.start != null ? input : null;
  if (input && input.kind) {
    well = cal ? calBody(cal, m.status === 'pending') : approvalPreview(input);
    full = '';
  }
  if (!well && (meta.summary || m.text)) well = h('div', { class: 'card-well' }, meta.summary || m.text);
  const reason = (meta.reason || '').trim();
  const local = approvalAnswers.get(meta.approval_id);
  let status = m.status;
  if (status === 'pending' && local === 'expired') status = 'expired';
  const decided = meta.decision || (status === 'allowed' ? local || 'allow' : status === 'denied' ? 'deny' : null);
  const card = h(
    'div',
    { class: 'card approval ' + status },
    h('div', { class: 'card-src' }, icon(shell ? 'terminal' : ic, 14), h('span', null, source)),
    h('div', { class: 'card-title' }, cal ? cal.title || '(No title)' : `${botName} wants to ${verb}${there ? ` on ${there.name}` : ''}`),
    cal && h('div', { class: 'card-desc' }, `${botName} wants to ${verb}`),
    reason && h('div', { class: 'card-caution' }, icon('alert', 14), h('span', null, reason)),
    well,
    full && full !== (well && well.textContent) ? h('details', { class: 'card-full' }, h('summary', null, 'Show everything it asked for'), h('pre', null, full)) : null
  );
  if (status === 'pending') {
    const buttons = [];
    const errLine = h('div', { class: 'card-error', role: 'alert', hidden: true }, 'Your answer didn’t go through. Make sure you’re online, then retry.');
    const decide = async (decision) => {
      buttons.forEach((x) => (x.disabled = true));
      errLine.hidden = true;
      try {
        await api(`/api/approvals/${encodeURIComponent(meta.approval_id)}`, { method: 'POST', body: { decision } });
        approvalAnswers.set(meta.approval_id, decision);
        upsertMessage(Object.assign({}, m, { status: decision === 'deny' ? 'denied' : 'allowed' }));
      } catch (e) {
        if (e && e.status === 404) {
          approvalAnswers.set(meta.approval_id, 'expired');
          upsertMessage(Object.assign({}, m));
          return;
        }
        buttons.forEach((x) => (x.disabled = false));
        errLine.textContent = 'Your answer didn’t go through. Make sure you’re online, then retry.';
        errLine.hidden = false;
      }
    };
    if (rule) card.append(h('div', { class: 'rule-notice' }, h('div', { class: 'rule-notice-title' }, 'This will be added to your auto-approve rules'), h('div', { class: 'rule-notice-text' }, rule)));
    if (opens) {
      if (isThisComputer(there.name, m)) {
        const openAndAllow = async () => {
          buttons.forEach((x) => (x.disabled = true));
          errLine.hidden = true;
          try {
            S.thisComputer = await home('/api/this-computer', { method: 'PUT', body: { add_folder: opens } });
          } catch (e) {
            buttons.forEach((x) => (x.disabled = false));
            errLine.textContent = `Couldn’t open the folder: ${(e && e.message) || 'unknown error'}`;
            errLine.hidden = false;
            return;
          }
          decide('allow');
        };
        buttons.push(h('button', { class: 'btn primary', onclick: openAndAllow }, 'Open folder and allow'));
      } else {
        card.append(h('div', { class: 'card-desc' }, `Answer this in the oBot app on ${there.name}: only it can open its folders.`));
      }
      buttons.push(h('button', { class: 'btn ghost', onclick: () => decide('deny') }, 'Deny'));
      card.append(h('div', { class: 'card-actions' }, buttons), errLine);
      return card;
    }
    const calAct = cal && CAL_ACTION[cal.action];
    const ruleChange = tool === 'mcp__obot__permission_rules';
    buttons.push(h('button', { class: 'btn primary', onclick: () => decide('allow') }, calAct ? calAct.allow : ruleChange ? 'Save rule' : rule ? 'Allow once' : 'Allow'));
    if (rule) buttons.push(h('button', { class: 'btn', onclick: () => decide('always') }, 'Always allow'));
    buttons.push(h('button', { class: 'btn ghost', onclick: () => decide('deny') }, calAct ? calAct.deny : ruleChange ? 'Don’t save' : shell ? 'Skip' : 'Deny'));
    card.append(h('div', { class: 'card-actions' }, buttons), errLine);
  } else {
    const calAct = cal && CAL_ACTION[cal.action];
    const label = status === 'skipped' ? 'Skipped' : status === 'expired' ? 'Expired' : decided === 'always' ? 'Always allowed' : decided === 'deny' ? (calAct ? 'Not sent' : 'Denied') : status === 'allowed' ? (calAct ? calAct.done : 'Allowed once') : 'No status';
    const ok = status === 'allowed';
    card.append(
      h(
        'div',
        { class: 'card-settled' },
        h('span', { class: 'settled-pill ' + (ok ? 'ok' : status === 'denied' ? 'no' : '') }, ok ? icon('check', 13, '', 2.2) : status === 'denied' ? icon('x', 13, '', 2.2) : null, label),
        status === 'skipped' ? h('span', { class: 'settled-note' }, 'You moved on without answering') : ok && opens ? h('span', { class: 'settled-note' }, `Opened ${opens} to Bots`) : decided === 'always' && rule ? h('span', { class: 'settled-note' }, `Allowed from now on: ${rule}`) : decided === 'deny' ? h('span', { class: 'settled-note' }, `${botName} won’t do this`) : null
      )
    );
  }
  return card;
}

// ───────────────────────────── queued, errors, relays, mentions, events, tools ─────────────────────────────
export function queuedRow(m) {
  const meta = m.meta || {};
  if (meta.not_sent) return h('div', { class: 'q-row' }, h('span', { class: 'q-label' }, 'Not sent. The Bot was stopped first.'));
  if (!meta.queued) return null;
  const btn = h('button', { class: 'q-send' }, 'Send now');
  btn.onclick = async () => {
    btn.disabled = true;
    try {
      await api(`/api/bots/${m.bot_id}/steer`, { method: 'POST', body: { message_id: m.id } });
    } catch (e) {
      btn.disabled = false;
      fail(e);
    }
  };
  return h('div', { class: 'q-row' }, h('span', { class: 'q-label' }, 'Queued. The Bot will read this when it’s done.'), btn);
}

export function isLastError(m) {
  const list = S.msgs.get(m.bot_id) || [];
  for (let i = list.length - 1; i >= 0; i--) {
    const x = list[i];
    if (x.role === 'error') return x.id === m.id;
    if (x.role === 'user' || x.role === 'bot') return false;
  }
  return false;
}

export function errorActions(m) {
  const row = h('div', { class: 'err-actions' });
  const busy = (on) => row.querySelectorAll('button').forEach((b) => (b.disabled = on));
  const act = (label, fn) =>
    h(
      'button',
      {
        class: 'err-btn',
        onclick: async () => {
          busy(true);
          try {
            await fn();
          } catch (e) {
            busy(false);
            fail(e);
          }
        },
      },
      label
    );
  for (const a of m.meta.actions) {
    if (a === 'retry') row.append(act('Try again', () => api(`/api/bots/${m.bot_id}/retry`, { method: 'POST' })));
    if (a === 'new_conversation')
      row.append(
        act('Start a fresh chat', async () => {
          await api(`/api/bots/${m.bot_id}/new-conversation`, { method: 'POST' });
          toast('New conversation started. Memory, files and routines are kept');
        })
      );
    if (a === 'edit')
      row.append(
        act('Edit and resend', async () => {
          const r = await api(`/api/bots/${m.bot_id}/rollback`, { method: 'POST' });
          if (S.current !== m.bot_id) return;
          const input = $('#input');
          input.value = r.text || '';
          S.pending = (r.attachments || []).map((x) => Object.assign({}, x));
          renderAttachRow();
          updateComposer();
          input.focus();
        })
      );
  }
  return row;
}

export function relayRow(m) {
  const x = m.meta || {};
  const other = S.bots.get(x.bot_id);
  const name = (other && other.name) || x.name || 'another Bot';
  const incoming = x.direction === 'from';
  const open = incoming ? !S.expanded.has(m.id) : S.expanded.has(m.id);
  const toggle = () => {
    if (S.expanded.has(m.id)) S.expanded.delete(m.id);
    else S.expanded.add(m.id);
    scheduleRender();
  };
  const dot = h('span', { class: 'relay-dot', style: { background: other ? inkOf(lookOf(other).color) : 'var(--icon-3)' } });
  const head = h(
    'div',
    { class: 'event-line relay-head', title: m.created_at ? fmtTime(m.created_at) : null },
    h('button', { class: 'relay-toggle', 'aria-expanded': open ? 'true' : 'false', onclick: toggle }, dot, h('span', null, incoming ? `Message from ${name}` : `Messaged ${name}`), icon('chevronDown', 12, open ? 'flip' : '', 2.2)),
    other ? h('button', { class: 'event-open', onclick: () => selectBot(other.id) }, 'Open ' + other.name) : null
  );
  const box = h('div', { class: 'relay' }, head);
  if (open) box.append(h('div', { class: 'relay-text' }, m.text || ''));
  return box;
}

export function mentionify(root) {
  const bots = realBots().filter((b) => b.name).sort((a, b) => b.name.length - a.name.length);
  if (!bots.length || !root.textContent.includes('@')) return;
  const re = new RegExp('@(' + bots.map((b) => b.name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|') + ')(?![\\w])', 'gi');
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, { acceptNode: (n) => (n.parentElement.closest('code, pre, a') ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT) });
  const nodes = [];
  while (walker.nextNode()) nodes.push(walker.currentNode);
  for (const n of nodes) {
    const t = n.nodeValue;
    const frag = document.createDocumentFragment();
    let last = 0;
    let mm;
    re.lastIndex = 0;
    while ((mm = re.exec(t))) {
      const b = bots.find((x) => x.name.toLowerCase() === mm[1].toLowerCase());
      frag.append(t.slice(last, mm.index), h('button', { class: 'mention', onclick: () => selectBot(b.id) }, '@' + b.name));
      last = mm.index + mm[0].length;
    }
    if (!last) continue;
    frag.append(t.slice(last));
    n.replaceWith(frag);
  }
}

export function eventLine(m) {
  const meta = m.meta || {};
  const kind = meta.kind || '';
  const ic = /routine/.test(kind) ? 'clock' : kind === 'bot-deleted' ? 'trash' : /^bot-/.test(kind) ? 'sparkle' : 'bolt';
  const el = h('div', { class: 'event-line', title: m.created_at ? fmtTime(m.created_at) : null }, icon(ic, 13), h('span', null, m.text || (kind || 'Event').replace(/-/g, ' ')));
  const other = meta.bot_id && meta.bot_id !== m.bot_id ? S.bots.get(meta.bot_id) : null;
  if (other) el.append(h('button', { class: 'event-open', onclick: () => (S.bots.has(other.id) ? selectBot(other.id) : toast('That Bot was deleted')) }, 'Open ' + other.name));
  return el;
}

function toolIconName(name = '') {
  const n = name.toLowerCase();
  if (n === 'bash' || n.includes('shell') || n.includes('powershell') || n.includes('terminal')) return 'terminal';
  if (['read', 'glob', 'grep', 'ls', 'notebookread'].includes(n)) return 'file';
  if (['edit', 'write', 'multiedit', 'notebookedit'].includes(n)) return 'pencil';
  if (n.startsWith('web')) return 'globe';
  return 'bolt';
}

export function toolView(m) {
  const meta = m.meta || {};
  const open = S.expanded.has(m.id);
  const hasOut = !!(meta.output && String(meta.output).trim());
  const box = h('div', { class: 'tool-row' + (open ? ' open' : '') + (m.status === 'failed' ? ' failed' : '') + (m.status === 'stopped' || m.status === 'declined' ? ' stopped' : '') });
  box.append(
    h(
      'button',
      {
        class: 'tool-line',
        disabled: !hasOut,
        onclick: () => {
          if (S.expanded.has(m.id)) S.expanded.delete(m.id);
          else S.expanded.add(m.id);
          box.classList.toggle('open');
        },
      },
      m.status === 'running' ? spinner('xs') : icon(toolIconName(meta.name), 14),
      h('span', { class: 'tool-sum' }, meta.summary || m.text || meta.name || 'Tool'),
      m.status === 'stopped' ? h('span', { class: 'tool-note' }, 'stopped') : null,
      m.status === 'declined' ? h('span', { class: 'tool-note' }, 'not done') : null,
      hasOut ? icon('chevronRight', 12, 'chev', 2.2) : null
    )
  );
  if (hasOut) box.append(h('pre', { class: 'tool-out' }, String(meta.output)));
  return box;
}
