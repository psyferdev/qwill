// The toolbar popup: make or open the wallet, see balances, send, receive,
// and settings. Everything it does goes through background.ts.

import { short, type State } from './shared.ts';
import { ask, busy, formatCoins, h, logo } from './ui.ts';
import { COINS, TRANSFER_FEE, formatAmount } from '../../snap/src/qwill.ts';

const root = document.getElementById('root')!;
let state: State;

async function draw(): Promise<void> {
  state = await ask<State>('state');
  root.replaceChildren(!state.hasVault ? welcome() : !state.unlocked ? locked() : home());
}

function note(): HTMLParagraphElement {
  return h('p', { class: 'note', role: 'status' });
}

function brand(sub: string): HTMLElement {
  return h('header', { class: 'brand' }, logo(), h('div', {}, h('h1', {}, 'Qwill Wallet'), h('p', {}, sub)));
}

// ── No wallet yet ───────────────────────────────────────────────────────
function welcome(): HTMLElement {
  return h(
    'main',
    { class: 'screen center' },
    brand('Post-quantum keys for Qwill, kept in this browser.'),
    h('button', { class: 'primary', onclick: () => root.replaceChildren(makeForm(false)) }, 'Make a new wallet'),
    h('button', { onclick: () => root.replaceChildren(makeForm(true)) }, 'I have a backup key'),
  );
}

function makeForm(importing: boolean): HTMLElement {
  const backup = h('textarea', { rows: 2, placeholder: '64 hex characters', spellcheck: 'false', autocomplete: 'off' });
  const password = h('input', { type: 'password', autocomplete: 'new-password', minlength: 10 });
  const again = h('input', { type: 'password', autocomplete: 'new-password' });
  const go = h('button', { class: 'primary', type: 'submit' }, importing ? 'Restore the wallet' : 'Make the wallet');
  const status = note();
  return h(
    'form',
    {
      class: 'screen',
      onsubmit: (event: Event) => {
        event.preventDefault();
        void busy(go, status, async () => {
          if (password.value !== again.value) throw new Error('The passwords are not the same.');
          if (importing) {
            await ask('import', { password: password.value, backup: backup.value });
            await draw();
          } else {
            await ask('create', { password: password.value });
            const fresh = await ask<State>('state');
            const key = await ask<string>('exportBackup', { password: password.value, address: fresh.selected });
            root.replaceChildren(showBackup(key, true));
          }
        });
      },
    },
    brand(importing ? 'Restore from a backup key.' : 'A new account, made here.'),
    importing ? h('label', {}, 'Backup key', backup) : null,
    h('label', {}, 'Password (10 characters or more)', password),
    h('label', {}, 'The same password again', again),
    h('p', { class: 'muted' }, 'The password encrypts your keys in this browser. Nobody can reset it.'),
    go,
    status,
    h('button', { type: 'button', class: 'link', onclick: () => void draw() }, 'Back'),
  );
}

function showBackup(key: string, fresh: boolean): HTMLElement {
  return h(
    'main',
    { class: 'screen' },
    brand(fresh ? 'Your wallet is made.' : 'Backup key'),
    h('p', {}, 'This key is the account. Write it down and keep it somewhere safe and offline. Anyone with it can spend everything; without it, a lost browser means a lost account.'),
    h('code', { class: 'secret' }, key),
    h('button', { onclick: () => navigator.clipboard.writeText(key) }, 'Copy'),
    h('button', { class: 'primary', onclick: () => void draw() }, fresh ? 'I wrote it down' : 'Done'),
  );
}

// ── Locked ──────────────────────────────────────────────────────────────
function locked(): HTMLElement {
  const password = h('input', { type: 'password', autocomplete: 'current-password', autofocus: true });
  const go = h('button', { class: 'primary', type: 'submit' }, 'Unlock');
  const status = note();
  return h(
    'form',
    {
      class: 'screen center',
      onsubmit: (event: Event) => {
        event.preventDefault();
        void busy(go, status, async () => {
          await ask('unlock', { password: password.value });
          await draw();
        });
      },
    },
    brand(`${state.accounts.length} account${state.accounts.length === 1 ? '' : 's'} in this browser`),
    h('label', {}, 'Password', password),
    go,
    status,
  );
}

// ── Unlocked ────────────────────────────────────────────────────────────
function home(): HTMLElement {
  const current = state.accounts.find((a) => a.address === state.selected) ?? state.accounts[0]!;
  const picker = h(
    'select',
    {
      'aria-label': 'Account',
      onchange: async (event: Event) => {
        await ask('select', { address: (event.target as HTMLSelectElement).value });
        await draw();
      },
    },
    state.accounts.map((a) => h('option', { value: a.address, selected: a.address === current.address }, `${a.name} · ${short(a.address)}`)),
  );
  const balances = h('section', { class: 'balances' }, h('p', { class: 'muted' }, 'Reading the node…'));
  const panel = h('section', { class: 'panel' });
  const status = note();

  ask('account')
    .then((info) => {
      balances.replaceChildren(
        h('div', { class: 'coin' }, h('strong', {}, formatCoins(info.balance)), h('span', {}, COINS.native.symbol)),
        h('p', { class: 'muted small' }, `${info.network} · ${state.settings.node}`),
      );
      faucet.hidden = info.network !== 'testnet';
    })
    .catch((error) => {
      balances.replaceChildren(h('p', { class: 'bad small' }, (error as Error).message));
    });

  const faucet = h(
    'button',
    {
      hidden: true,
      onclick: () =>
        void busy(faucet, status, async () => {
          const reply = await ask('faucet');
          status.textContent = reply.message ?? 'The faucet is paying; it lands in the next block.';
        }),
    },
    'Faucet',
  );

  return h(
    'main',
    { class: 'screen' },
    h(
      'header',
      { class: 'bar' },
      logo(),
      picker,
      h('button', { class: 'icon', title: 'Settings', 'aria-label': 'Settings', onclick: () => root.replaceChildren(settings()) }, '⚙'),
      h('button', { class: 'icon', title: 'Lock', 'aria-label': 'Lock', onclick: async () => { await ask('lock'); await draw(); } }, '🔒'),
    ),
    h(
      'button',
      { class: 'address', title: 'Copy the address', onclick: () => { void navigator.clipboard.writeText(current.address); status.textContent = 'Address copied.'; } },
      current.address,
    ),
    balances,
    h(
      'div',
      { class: 'actions' },
      h('button', { class: 'primary', onclick: () => panel.replaceChildren(sendForm(status)) }, 'Send'),
      h('button', { onclick: () => panel.replaceChildren(h('p', { class: 'muted' }, 'Share this address to be paid:'), h('code', { class: 'secret' }, current.address)) }, 'Receive'),
      faucet,
    ),
    panel,
    status,
  );
}

function sendForm(status: HTMLElement): HTMLElement {
  const to = h('input', { placeholder: '0x…', spellcheck: 'false', autocomplete: 'off' });
  const amount = h('input', { inputmode: 'decimal', placeholder: '1.5' });
  const go = h('button', { class: 'primary', type: 'submit' }, 'Review');
  return h(
    'form',
    {
      class: 'stack',
      onsubmit: (event: Event) => {
        event.preventDefault();
        void busy(go, status, async () => {
          if (!/^0x[0-9a-fA-F]{40}$/.test(to.value.trim())) throw new Error('Send to a 0x address.');
          const { symbol, decimals } = COINS.native;
          const smallest = toSmallest(amount.value, decimals);
          const shown = `${amount.value.trim()} ${symbol}`;
          if (go.dataset.confirm !== 'yes') {
            go.dataset.confirm = 'yes';
            status.textContent = `Send ${shown} to ${short(to.value.trim())}? The fee is ${formatAmount(TRANSFER_FEE, decimals)} ${symbol}. Press Send to sign.`;
            go.textContent = 'Send';
            return;
          }
          const sent = await ask('send', { to: to.value.trim(), amount: smallest.toString() });
          status.textContent = `Sent ${shown}. It lands in the next block (tx ${sent.id.slice(0, 12)}…).`;
          go.dataset.confirm = '';
        });
      },
    },
    h('label', {}, 'To', to),
    h('label', {}, `Amount (${COINS.native.symbol})`, amount),
    go,
  );
}

function toSmallest(text: string, decimals: number): bigint {
  const clean = text.trim();
  if (!/^\d+(\.\d+)?$/.test(clean)) throw new Error('Write the amount like 1.5');
  const [whole, frac = ''] = clean.split('.');
  if (frac.length > decimals) throw new Error(decimals ? `At most ${decimals} decimals.` : 'This coin has no decimals.');
  const amount = BigInt(whole!) * 10n ** BigInt(decimals) + BigInt(frac.padEnd(decimals, '0') || '0');
  if (amount === 0n) throw new Error('Send more than nothing.');
  return amount;
}

// ── Settings ────────────────────────────────────────────────────────────
function settings(): HTMLElement {
  const node = h('input', { value: state.settings.node, spellcheck: 'false' });
  const save = h('button', { type: 'submit' }, 'Save');
  const status = note();
  const name = h('input', { placeholder: 'Savings' });
  const add = h('button', { type: 'submit' }, 'Add an account');
  const password = h('input', { type: 'password', autocomplete: 'current-password' });
  const reveal = h('button', { type: 'submit' }, 'Show the backup key');
  const sites = Object.keys(state.connections);
  return h(
    'main',
    { class: 'screen' },
    h('header', { class: 'bar' }, h('button', { class: 'icon', 'aria-label': 'Back', onclick: () => void draw() }, '←'), h('h2', {}, 'Settings')),
    h(
      'form',
      {
        class: 'stack',
        onsubmit: (e: Event) => {
          e.preventDefault();
          void busy(save, status, async () => {
            await ask('setNode', { node: node.value });
            status.textContent = 'Saved.';
            state = await ask<State>('state');
          });
        },
      },
      h('label', {}, 'Qwill node', node),
      h('p', { class: 'muted small' }, 'The node the wallet reads balances from and sends transactions to. A local devnet is http://127.0.0.1:7878.'),
      save,
    ),
    h('h3', {}, 'Connected sites'),
    sites.length
      ? h(
          'ul',
          { class: 'sites' },
          sites.map((origin) =>
            h('li', {}, h('span', {}, origin), h('button', { class: 'link', onclick: async () => { await ask('disconnect', { origin }); state = await ask<State>('state'); root.replaceChildren(settings()); } }, 'Disconnect')),
          ),
        )
      : h('p', { class: 'muted small' }, 'No site can see your accounts.'),
    h(
      'form',
      {
        class: 'stack',
        onsubmit: (e: Event) => {
          e.preventDefault();
          void busy(add, status, async () => {
            await ask('addAccount', { name: name.value });
            await draw();
          });
        },
      },
      h('h3', {}, 'Another account'),
      h('label', {}, 'Name', name),
      add,
    ),
    h(
      'form',
      {
        class: 'stack',
        onsubmit: (e: Event) => {
          e.preventDefault();
          void busy(reveal, status, async () => {
            const key = await ask<string>('exportBackup', { password: password.value, address: state.selected });
            root.replaceChildren(showBackup(key, false));
          });
        },
      },
      h('h3', {}, 'Back up this account'),
      h('label', {}, 'Password', password),
      reveal,
    ),
    h('p', { class: 'muted small' }, 'The wallet locks itself after 30 minutes without use.'),
    status,
  );
}

void draw();
