// The approval window: a site asked to connect, to send a transaction, or to
// sign a message. The page that asked cannot see or touch this window.

import { short, type Pending } from './shared.ts';
import { ask, busy, h, logo } from './ui.ts';

const root = document.getElementById('root')!;
const id = new URLSearchParams(location.search).get('id') ?? '';
// Keeps the background worker alive while a person reads.
chrome.runtime.connect({ name: 'approval' });

async function draw(): Promise<void> {
  const found = await ask<{ pending: Pending; unlocked: boolean } | null>('pending', { id });
  if (!found) {
    root.replaceChildren(h('main', { class: 'screen center' }, logo(), h('p', {}, 'This request is gone (it was answered or the site gave up).')));
    return;
  }
  root.replaceChildren(found.unlocked ? request(found.pending) : unlock());
}

function unlock(): HTMLElement {
  const password = h('input', { type: 'password', autocomplete: 'current-password', autofocus: true });
  const go = h('button', { class: 'primary', type: 'submit' }, 'Unlock');
  const status = h('p', { class: 'note' });
  return h(
    'form',
    {
      class: 'screen center',
      onsubmit: (e: Event) => {
        e.preventDefault();
        void busy(go, status, async () => {
          await ask('unlock', { password: password.value });
          await draw();
        });
      },
    },
    h('header', { class: 'brand' }, logo(), h('div', {}, h('h1', {}, 'Qwill Wallet'), h('p', {}, 'Unlock to answer the site.'))),
    h('label', {}, 'Password', password),
    go,
    status,
  );
}

function site(origin: string): HTMLElement {
  return h('p', { class: 'site' }, h('span', { class: 'muted' }, 'From '), h('strong', {}, origin));
}

function buttons(yes: string): HTMLElement {
  const status = h('p', { class: 'note' });
  const approve = h('button', { class: 'primary' }, yes) as HTMLButtonElement;
  // Not clickable for a moment after the window opens, so a click meant for
  // the page underneath cannot approve (QW-31).
  approve.disabled = true;
  setTimeout(() => {
    approve.disabled = false;
  }, 600);
  approve.addEventListener('click', () => void busy(approve, status, () => ask('decide', { id, approve: true })));
  return h(
    'div',
    { class: 'decide' },
    h('button', { onclick: () => void ask('decide', { id, approve: false }) }, 'Reject'),
    approve,
    status,
  );
}

function request(p: Pending): HTMLElement {
  if (p.kind === 'connect') {
    return h(
      'main',
      { class: 'screen' },
      h('h1', {}, 'Connect this site?'),
      site(p.origin),
      h('p', {}, 'It will see the address of your selected account, and may ask you to approve transactions. It can never sign anything without you.'),
      buttons('Connect'),
    );
  }
  if (p.kind === 'message') {
    return h(
      'main',
      { class: 'screen' },
      h('h1', {}, 'Sign a message?'),
      site(p.origin),
      h('p', { class: 'muted small' }, `As ${short(p.from)}. Only the contract below can check this signature, on ${p.network}; it can never be used as a transaction.`),
      h('dl', { class: 'details' }, h('div', {}, h('dt', {}, 'contract'), h('dd', {}, p.contract))),
      h('pre', { class: 'message' }, p.text),
      h('details', {}, h('summary', {}, 'As bytes'), h('code', { class: 'secret' }, `0x${p.hex}`)),
      buttons('Sign'),
    );
  }
  const s = p.summary;
  return h(
    'main',
    { class: 'screen' },
    h('h1', {}, s.title),
    site(p.origin),
    s.warning ? h('p', { class: 'warning' }, s.warning) : null,
    s.siteNote
      ? h('blockquote', { class: 'site-note' }, h('span', { class: 'muted small' }, 'The site wrote this; the wallet did not check it:'), h('p', {}, s.siteNote))
      : null,
    h(
      'div',
      { class: 'paying' },
      h('span', { class: 'muted' }, 'You send'),
      s.coins.length ? s.coins.map((c) => h('strong', {}, c.amount)) : h('strong', {}, 'no coins'),
    ),
    h(
      'dl',
      { class: 'details' },
      [['from', short(p.from)], ...s.details, ['network', s.network], ['fees, at most', s.feeCap]].map(([k, v]) =>
        h('div', {}, h('dt', {}, k!), h('dd', {}, v!)),
      ),
    ),
    buttons('Approve and send'),
  );
}

void draw();
