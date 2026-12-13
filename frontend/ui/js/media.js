// Markdown block hydration (links, inline images, code copy buttons), file/image attachment tiles, and lightbox.

import { $, S, fmtBytes, h, icon } from './state.js';
import { openModal, toast } from './ui.js';
import { fileUrl } from './net.js';
import { mentionify } from './cards.js';

export function mdBlock(m) {
  const msgsEl = $('#messages');
  const md = h('div', { class: 'md' });
  if (m.html) md.innerHTML = m.html;
  else md.append(h('p', null, m.text || ''));
  for (const a of md.querySelectorAll('a[href]')) {
    a.target = '_blank';
    a.rel = 'noopener noreferrer';
  }
  const pics = [...md.querySelectorAll('img[src]')];
  const items = pics.map((img) => {
    const src = img.getAttribute('src');
    return { url: src.startsWith('/api/') ? fileUrl(src) : src, name: img.alt || 'Picture' };
  });
  pics.forEach((img, i) => {
    img.src = items[i].url;
    img.loading = 'lazy';
    img.classList.add('md-pic', 'loading');
    img.addEventListener('load', () => {
      img.classList.remove('loading');
      if (S.pinned) msgsEl.scrollTop = msgsEl.scrollHeight;
    });
    img.addEventListener('error', () => img.replaceWith(h('span', { class: 'md-pic-missing' }, icon('image', 13), img.alt || 'Picture')));
    img.addEventListener('click', () => openLightbox(items, i));
  });
  for (const pre of md.querySelectorAll('pre')) {
    const fig = h('div', { class: 'code-fig' });
    pre.replaceWith(fig);
    const copyBtn = h(
      'button',
      {
        class: 'code-copy',
        'aria-label': 'Copy code',
        'data-tip': 'Copy code',
        onclick: () => navigator.clipboard.writeText(pre.innerText).then(() => toast('Copied'), () => toast('Couldn’t copy', 'error')),
      },
      icon('copy', 14)
    );
    fig.append(pre, copyBtn);
  }
  mentionify(md);
  return md;
}

export function fillBotBubble(bubble, m) {
  if (bubble.classList.contains('emoji')) {
    bubble.textContent = m.text;
    return;
  }
  bubble.textContent = '';
  bubble.append(mdBlock(m));
}

export function isImage(a) {
  return (a.mime && a.mime.startsWith('image/')) || /\.(png|jpe?g|gif|webp|bmp|svg|heic|avif)$/i.test(a.name || a.path || '');
}

export function imageRow(imgs) {
  const msgsEl = $('#messages');
  const urls = imgs.map((a) => ({ url: a.localUrl || fileUrl(a.url), name: a.name || 'image' }));
  const showN = Math.min(3, urls.length);
  const rowEl = h('div', { class: 'img-row' });
  for (let i = 0; i < showN; i++) {
    const u = urls[i];
    const extra = i === showN - 1 ? urls.length - showN : 0;
    const img = h('img', {
      src: u.url,
      alt: u.name,
      loading: 'lazy',
      onload: () => {
        tile.classList.remove('loading');
        if (S.pinned) msgsEl.scrollTop = msgsEl.scrollHeight;
      },
      onerror: () => tile.classList.remove('loading'),
    });
    const tile = h(
      'button',
      { class: 'img-tile loading', 'aria-label': extra ? `Open the remaining ${extra} images full screen` : u.name, onclick: () => openLightbox(urls, extra ? showN : i) },
      img,
      extra ? h('span', { class: 'img-more' }, '+' + extra) : null
    );
    rowEl.append(tile);
  }
  return rowEl;
}

export function extOf(name) {
  const m = /\.([a-z0-9]{1,5})$/i.exec(name || '');
  return m ? m[1].toUpperCase() : 'FILE';
}

export async function saveFile(url, name, open) {
  const T = window.__TAURI_INTERNALS__;
  if (!T || !/^https?:/.test(url)) {
    const link = h('a', { href: url, download: name || '' });
    document.body.append(link);
    link.click();
    link.remove();
    return;
  }
  toast(`Downloading ${name || 'the file'}…`);
  try {
    const [saved, opened] = await T.invoke('save_file', { url, name: name || '', open });
    toast(opened ? `Saved ${saved} to Downloads and opened it` : `Saved ${saved} to Downloads`);
  } catch {
    toast('Couldn’t save the file. Check the connection to your computer and try again.', 'error');
  }
}

export function fileCard(a) {
  const url = a.localUrl || fileUrl(a.url);
  const name = a.name || (a.path || '').split(/[\\/]/).pop();
  const meta = [extOf(a.name || a.path), a.size ? fmtBytes(a.size) : ''].filter(Boolean).join(' · ');
  const desktop = window.__TAURI_INTERNALS__ && !a.localUrl;
  const openInApp = (e) => {
    e.preventDefault();
    saveFile(url, name, true);
  };
  return h(
    'a',
    { class: 'file-card', href: url, target: '_blank', rel: 'noopener', title: `Open ${a.name || a.path}`, onclick: desktop ? openInApp : null },
    h('span', { class: 'fc-icon' }, extOf(a.name || a.path).slice(0, 4)),
    h('span', { class: 'fc-text' }, h('span', { class: 'fc-name' }, a.name || a.path), h('span', { class: 'fc-meta' }, meta)),
    h(
      'span',
      {
        class: 'fc-save',
        role: 'button',
        'aria-label': `Save ${a.name || 'file'}`,
        'data-tip': 'Save',
        onclick: (e) => {
          e.preventDefault();
          e.stopPropagation();
          saveFile(url, name, false);
        },
      },
      icon('download', 16)
    )
  );
}

export function attachmentMsg(m) {
  const a = Object.assign({}, m.meta || {});
  if (!a.name && a.path) a.name = a.path.split(/[\\/]/).pop();
  if (isImage(a)) return [imageRow([a])];
  return [fileCard(a)];
}

export function openLightbox(items, start = 0) {
  let i = start;
  const img = h('img', { alt: '' });
  const name = h('div', { class: 'lightbox-name' });
  const paint = () => {
    img.src = items[i].url;
    img.alt = items[i].name;
    name.textContent = items.length > 1 ? `${items[i].name} · Image ${i + 1} of ${items.length}` : items[i].name;
  };
  const box = h('div', { class: 'lightbox', onclick: () => close() }, img, name);
  const onKey = (e) => {
    if (items.length < 2) return;
    if (e.key === 'ArrowRight') i = (i + 1) % items.length;
    else if (e.key === 'ArrowLeft') i = (i - 1 + items.length) % items.length;
    else return;
    paint();
  };
  document.addEventListener('keydown', onKey);
  const close = openModal(box, { cls: 'dark-overlay', onClose: () => document.removeEventListener('keydown', onKey) });
  paint();
}
