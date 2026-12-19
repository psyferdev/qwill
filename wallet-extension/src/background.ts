// Qwill Wallet's service worker: the only part that ever holds a key.
//
// Dev notes:
// - The vault (chrome.storage.local `vault`) is the accounts' 32-byte seeds,
//   encrypted with AES-GCM under a key from the password (PBKDF2-SHA256,
//   600,000 rounds). Addresses are kept beside it in the clear (they are
//   public), so a locked wallet can still say which accounts it has.
// - Unlocking puts the AES key in chrome.storage.session: memory only, gone
//   when the browser closes, and readable by extension pages only (never by
//   content scripts). Seeds are decrypted only for the moment of signing.
//   An alarm locks the wallet after AUTO_LOCK_MINUTES without use.
// - A page can never get bytes signed as they are: for every transaction the
//   wallet asks the node for a quote (which runs the call and refuses one
//   that would fail), builds the body itself, describes it (with the contract's
//   ABI when it has one) and signs only after a person approves it in a
//   window the page cannot touch.
// - Sites are connected per origin; a site only ever sees the selected
//   account's address, and only once connected.

import {
  COINS,
  TRANSFER_FEE,
  encodeCallWithBody,
  encodeDeployBody,
  encodeTransferBody,
  formatAmount,
  identityFromSeed,
  signBody,
  signContractMessage,
  txId,
  type Coin,
  type CoinAmount,
  type Network,
} from '../../snap/src/qwill.ts';
import { bytesToHex, hexToBytes } from '@noble/hashes/utils.js';
import {
  AUTO_LOCK_MINUTES,
  DEFAULT_NODE,
  ERRORS,
  PBKDF2_ROUNDS,
  nodeGet,
  nodePost,
  type Account,
  type Pending,
  type State,
  type Summary,
} from './shared.ts';
import { describeCall } from './abi.ts';

type Vault = { v: 1; salt: string; iv: string; data: string; accounts: Account[] };
type Secret = { seeds: Record<string, string> };

const AAD = new TextEncoder().encode('qwill-wallet/vault/v1');

// ── Storage ─────────────────────────────────────────────────────────────
async function local<T>(key: string): Promise<T | undefined> {
  return (await chrome.storage.local.get(key))[key] as T | undefined;
}

async function setLocal(values: Record<string, unknown>): Promise<void> {
  await chrome.storage.local.set(values);
}

async function settings(): Promise<{ node: string }> {
  return { node: (await local<string>('node')) || DEFAULT_NODE };
}

async function connections(): Promise<Record<string, number>> {
  return (await local<Record<string, number>>('connections')) || {};
}

// ── The vault ───────────────────────────────────────────────────────────
async function deriveKey(password: string, salt: Uint8Array): Promise<CryptoKey> {
  const base = await crypto.subtle.importKey('raw', new TextEncoder().encode(password), 'PBKDF2', false, ['deriveKey']);
  return crypto.subtle.deriveKey(
    { name: 'PBKDF2', hash: 'SHA-256', salt: salt as BufferSource, iterations: PBKDF2_ROUNDS },
    base,
    { name: 'AES-GCM', length: 256 },
    true,
    ['encrypt', 'decrypt'],
  );
}

async function seal(key: CryptoKey, salt: Uint8Array, secret: Secret, accounts: Account[]): Promise<Vault> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const data = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: iv as BufferSource, additionalData: AAD as BufferSource },
    key,
    new TextEncoder().encode(JSON.stringify(secret)),
  );
  return { v: 1, salt: bytesToHex(salt), iv: bytesToHex(iv), data: bytesToHex(new Uint8Array(data)), accounts };
}

async function open(key: CryptoKey, vault: Vault): Promise<Secret> {
  const plain = await crypto.subtle.decrypt(
    { name: 'AES-GCM', iv: hexToBytes(vault.iv) as BufferSource, additionalData: AAD as BufferSource },
    key,
    hexToBytes(vault.data) as BufferSource,
  );
  return JSON.parse(new TextDecoder().decode(plain)) as Secret;
}

/** The unlocked key, if the wallet is unlocked. */
async function sessionKey(): Promise<CryptoKey | null> {
  const raw = (await chrome.storage.session.get('key')).key as string | undefined;
  if (!raw) return null;
  return crypto.subtle.importKey('raw', hexToBytes(raw) as BufferSource, 'AES-GCM', true, ['encrypt', 'decrypt']);
}

async function remember(key: CryptoKey): Promise<void> {
  const raw = new Uint8Array(await crypto.subtle.exportKey('raw', key));
  await chrome.storage.session.set({ key: bytesToHex(raw) });
  touch();
}

function touch(): void {
  chrome.alarms.create('lock', { delayInMinutes: AUTO_LOCK_MINUTES });
}

async function lock(): Promise<void> {
  await chrome.storage.session.remove('key');
  chrome.alarms.clear('lock');
}

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === 'lock') void lock();
});

function newSeed(): string {
  return bytesToHex(crypto.getRandomValues(new Uint8Array(32)));
}

function accountFor(name: string, seed: string): Account {
  return { name, address: identityFromSeed(hexToBytes(seed)).address };
}

function checkPassword(password: string): void {
  if (typeof password !== 'string' || password.length < 10) {
    throw new Error('Use a password of at least 10 characters.');
  }
}

async function create(password: string, backup?: string): Promise<void> {
  checkPassword(password);
  if (await local<Vault>('vault')) throw new Error('This browser already has a Qwill wallet.');
  const seed = backup ? cleanBackup(backup) : newSeed();
  const account = accountFor('Main', seed);
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const key = await deriveKey(password, salt);
  await setLocal({ vault: await seal(key, salt, { seeds: { [account.address]: seed } }, [account]), selected: account.address });
  await remember(key);
}

function cleanBackup(text: string): string {
  const hex = text.trim().toLowerCase().replace(/^0x/, '').replace(/\s+/g, '');
  if (!/^[0-9a-f]{64}$/.test(hex)) throw new Error('A backup key is 64 hex characters.');
  return hex;
}

async function unlock(password: string): Promise<void> {
  const vault = await local<Vault>('vault');
  if (!vault) throw new Error('There is no wallet yet.');
  const key = await deriveKey(password, hexToBytes(vault.salt));
  try {
    await open(key, vault);
  } catch {
    throw new Error('That password does not open this wallet.');
  }
  await remember(key);
}

async function unlocked(): Promise<{ key: CryptoKey; vault: Vault; secret: Secret }> {
  const key = await sessionKey();
  const vault = await local<Vault>('vault');
  if (!key || !vault) throw Object.assign(new Error(ERRORS.locked.message), { code: ERRORS.locked.code });
  touch();
  return { key, vault, secret: await open(key, vault) };
}

async function addAccount(name: string): Promise<void> {
  const { key, vault, secret } = await unlocked();
  const seed = newSeed();
  const account = accountFor(name.trim().slice(0, 24) || `Account ${vault.accounts.length + 1}`, seed);
  secret.seeds[account.address] = seed;
  const next = await seal(key, hexToBytes(vault.salt), secret, [...vault.accounts, account]);
  await setLocal({ vault: next, selected: account.address });
}

async function exportBackup(password: string, address: string): Promise<string> {
  const vault = await local<Vault>('vault');
  if (!vault) throw new Error('There is no wallet.');
  const key = await deriveKey(password, hexToBytes(vault.salt));
  let secret: Secret;
  try {
    secret = await open(key, vault);
  } catch {
    throw new Error('That password does not open this wallet.');
  }
  const seed = secret.seeds[address];
  if (!seed) throw new Error('No such account.');
  return seed;
}

async function identity(address: string) {
  const { secret } = await unlocked();
  const seed = secret.seeds[address];
  if (!seed) throw new Error('This wallet does not hold that account.');
  return identityFromSeed(hexToBytes(seed));
}

async function selected(): Promise<string> {
  const vault = await local<Vault>('vault');
  const chosen = await local<string>('selected');
  const address = vault?.accounts.find((a) => a.address === chosen)?.address ?? vault?.accounts[0]?.address;
  if (!address) throw new Error('There is no wallet yet.');
  return address;
}

async function state(): Promise<State> {
  const vault = await local<Vault>('vault');
  const connected = await connections();
  return {
    hasVault: !!vault,
    unlocked: !!(await sessionKey()),
    accounts: vault?.accounts ?? [],
    selected: vault ? await selected() : null,
    settings: await settings(),
    connections: connected,
  };
}

// ── Building and sending ────────────────────────────────────────────────
type Account_ = { network: Network; chain: string; nonce: bigint; balance: bigint; baseFee: bigint };

async function accountInfo(node: string, address: string): Promise<Account_> {
  const info = await nodeGet(node, `/api/account?address=${address}`);
  if (typeof info.chain !== 'string' || !/^[0-9a-f]{64}$/.test(info.chain)) {
    throw new Error('the node did not say which chain it is (update the node)');
  }
  return {
    network: info.network,
    chain: info.chain,
    nonce: BigInt(info.nonce),
    balance: BigInt(info.balance),
    // Older nodes have no fee market: the floor price.
    baseFee: BigInt(info.base_fee ?? 10),
  };
}

/** `coin` in a request: left out, or "native" (the chain's one coin today). */
function coinOf(value: unknown): Coin {
  if (value === undefined || value === null || value === 'native') return 'native';
  throw new Error('coin must be "native" (or left out)');
}

type Prepared = { summary: Summary; body: Uint8Array };

function hexInput(value: unknown, what: string): Uint8Array {
  if (typeof value !== 'string') throw new Error(`${what} must be hex`);
  const hex = value.replace(/^0x/, '');
  if (!/^([0-9a-fA-F]{2})*$/.test(hex)) throw new Error(`${what} must be hex`);
  return hexToBytes(hex);
}

function address(value: unknown, what: string): string {
  if (typeof value !== 'string' || !/^0x[0-9a-fA-F]{40}$/.test(value)) throw new Error(`${what} must be a 0x address`);
  return value.toLowerCase();
}

const U64_MAX = (1n << 64n) - 1n;
const U128_MAX = (1n << 128n) - 1n;

/**
 * A whole number in `min..=max`, given as a bigint, a safe integer or a
 * string of decimal digits. Anything else is refused: `BigInt("")` is 0,
 * `BigInt("0x..")` is hex and negatives wrap when encoded (QW-05).
 */
function integer(value: unknown, what: string, min: bigint, max: bigint): bigint {
  let n: bigint;
  if (typeof value === 'bigint') n = value;
  else if (typeof value === 'number' && Number.isSafeInteger(value)) n = BigInt(value);
  else if (typeof value === 'string' && /^[0-9]{1,40}$/.test(value)) n = BigInt(value);
  else throw new Error(`${what} must be a whole number in smallest units, like "1500000"`);
  if (n < min || n > max) throw new Error(`${what} must be between ${min} and ${max}`);
  return n;
}

function coins(value: unknown): CoinAmount[] {
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value) || value.length > 1) throw new Error('value is a list like [{amount: "1500000"}] (smallest units)');
  return value.map((v) => {
    if (!v) throw new Error('value is a list like [{amount: "1500000"}] (smallest units)');
    const coin = coinOf(v.coin);
    const amount = integer(v.amount, 'amount', 0n, U128_MAX);
    return { coin, amount };
  });
}

function coinLines(value: CoinAmount[]): Summary['coins'] {
  // Every amount is shown, zero included: nothing that is signed is hidden.
  return value.map((v) => ({ coin: v.coin, amount: `${formatAmount(v.amount, COINS[v.coin].decimals)} ${COINS[v.coin].symbol}` }));
}

/** An amount of the native coin, as people write it: "0.001 QWL". */
const money = (amount: bigint) => `${formatAmount(amount, COINS.native.decimals)} ${COINS.native.symbol}`;

async function prepare(params: any, from: string): Promise<Prepared> {
  const { node } = await settings();
  const info = await accountInfo(node, from);
  switch (params?.kind) {
    case 'transfer': {
      const to = address(params.to, 'to');
      const coin = coinOf(params.coin);
      const amount = integer(params.amount, 'amount', 1n, U128_MAX);
      const body = encodeTransferBody({ network: info.network, genesis: info.chain, nonce: 0n, coin, to, amount });
      return {
        body,
        summary: {
          title: 'Send coins',
          details: [['to', to]],
          coins: coinLines([{ coin, amount }]),
          feeCap: money(TRANSFER_FEE),
          // The chain is shown too: a signature is only valid on it (QW-11).
          network: `${info.network}, chain ${info.chain.slice(0, 8)}`,
        },
      };
    }
    case 'call': {
      const contract = address(params.contract, 'contract');
      const input = hexInput(params.input, 'input');
      const value = coins(params.value);
      const quote = await nodePost(
        node,
        `/api/contract/quote?address=${contract}&from=${from}`,
        `input=${bytesToHex(input)}&value=${value.map((v) => `${v.coin}:${v.amount}`).join(',')}`,
      );
      const gas = BigInt(quote.gas_limit);
      const body = encodeCallWithBody(contract, gas, value, input);
      const described = await describeCall(node, contract, input);
      const details: [string, string][] = [['contract', described.contract], ...described.args];
      // The site's own words are kept apart from what the wallet read, and
      // labelled as unchecked (QW-31).
      const siteNote =
        typeof params.what === 'string' && params.what.trim() ? params.what.trim().slice(0, 140) : undefined;
      return {
        body,
        summary: {
          title: described.title,
          details,
          siteNote,
          coins: coinLines(value),
          feeCap: money(BigInt(quote.fee_cap)),
          // The chain is shown too: a signature is only valid on it (QW-11).
          network: `${info.network}, chain ${info.chain.slice(0, 8)}`,
          warning: described.known ? undefined : 'This contract does not describe itself: you are signing call data the wallet cannot read.',
        },
      };
    }
    case 'deploy': {
      const code = hexInput(params.code, 'code');
      const init = params.init ? hexInput(params.init, 'init') : new Uint8Array();
      const salt = integer(params.salt ?? 0, 'salt', 0n, U64_MAX);
      const gas = integer(params.gas ?? 1_000_000, 'gas', 1n, U64_MAX);
      const body = encodeDeployBody(salt, gas, code, init);
      // The node's price, from the runtime in force, not a fixed list (QW-41).
      const quote = await nodePost(node, `/api/deploy/quote?from=${from}&salt=${salt}&gas=${gas}`, bytesToHex(code));
      const fee = BigInt(quote.fee_cap);
      return {
        body,
        summary: {
          title: 'Deploy a contract',
          details: [
            ['code', `${code.length.toLocaleString('en')} bytes`],
            ['setup call', init.length ? `${init.length} bytes` : 'none'],
            ['salt', salt.toString()],
          ],
          coins: [],
          feeCap: money(fee),
          // The chain is shown too: a signature is only valid on it (QW-11).
          network: `${info.network}, chain ${info.chain.slice(0, 8)}`,
        },
      };
    }
    default:
      throw new Error('kind must be "transfer", "call" or "deploy"');
  }
}

/**
 * Signs `body` as `from` with its next number and hands it to the node. The
 * max fee is the base fee now, so the most it can cost is the fee cap the
 * person approved; if blocks fill up first it waits until the fee is back.
 */
async function signAndSend(from: string, body: Uint8Array): Promise<string> {
  const { node } = await settings();
  const info = await accountInfo(node, from);
  const fees = { maxFeePerGas: info.baseFee, tipPerGas: 0n };
  const signed = signBody(await identity(from), info.network, info.chain, info.nonce, body, { fees });
  await nodePost(node, '/api/submit', signed.tx);
  return txId(signed.tx);
}

// ── Approvals ───────────────────────────────────────────────────────────
type Waiting = { pending: Pending; resolve: (yes: boolean) => void; window?: number };
const waiting = new Map<string, Waiting>();

/** A `Pending` before it has an id (Omit spread over each kind). */
type Request = Pending extends infer P ? (P extends unknown ? Omit<P, 'id'> : never) : never;

async function ask(request: Request): Promise<boolean> {
  // One prompt per site at a time: a site cannot flood the screen with
  // windows, or time one to open under the cursor (QW-31).
  for (const entry of waiting.values()) {
    if (entry.pending.origin === request.origin) {
      throw new Error('a request from this site is already waiting for you');
    }
  }
  const id = bytesToHex(crypto.getRandomValues(new Uint8Array(8)));
  const pending = { ...request, id } as Pending;
  return new Promise((resolve) => {
    const entry: Waiting = { pending, resolve };
    waiting.set(id, entry);
    chrome.windows
      .create({ url: `approve.html?id=${id}`, type: 'popup', width: 380, height: 640, focused: true })
      .then((window) => {
        entry.window = window.id;
      })
      .catch(() => resolve(false));
  });
}

chrome.windows.onRemoved.addListener((windowId) => {
  for (const [id, entry] of waiting) {
    if (entry.window === windowId) {
      waiting.delete(id);
      entry.resolve(false);
    }
  }
});

function decide(id: string, yes: boolean): void {
  const entry = waiting.get(id);
  if (!entry) return;
  waiting.delete(id);
  entry.resolve(yes);
  if (entry.window !== undefined) void chrome.windows.remove(entry.window).catch(() => {});
}

// ── What pages may ask (window.qwill.request) ───────────────────────────
async function provider(origin: string, method: string, params: any): Promise<unknown> {
  const connected = await connections();
  const isConnected = origin in connected;
  switch (method) {
    case 'qwill_requestAccounts': {
      if (!isConnected) {
        if (!(await ask({ kind: 'connect', origin }))) throw ERRORS.rejected;
        await setLocal({ connections: { ...(await connections()), [origin]: Date.now() } });
      }
      return [await selected()];
    }
    case 'qwill_accounts':
      return isConnected && (await local<Vault>('vault')) ? [await selected()] : [];
    case 'qwill_network': {
      // Only for connected sites, and never the node's address, which may be
      // a private or local host (QW-31).
      if (!isConnected) throw ERRORS.unauthorized;
      const { node } = await settings();
      const info = await nodeGet(node, `/api/account?address=0x${'00'.repeat(20)}`);
      return { network: info.network, chain: info.chain };
    }
    case 'qwill_sendTransaction': {
      if (!isConnected) throw ERRORS.unauthorized;
      const from = await selected();
      const prepared = await prepare(params, from);
      const yes = await ask({ kind: 'transaction', origin, from, summary: prepared.summary });
      if (!yes) throw ERRORS.rejected;
      return { id: await signAndSend(from, prepared.body) };
    }
    case 'qwill_signMessage': {
      if (!isConnected) throw ERRORS.unauthorized;
      const from = await selected();
      // A message is signed for one contract on one chain (QW-23).
      const contract = address(params?.contract, 'contract');
      const { node } = await settings();
      const info = await accountInfo(node, from);
      const bytes =
        typeof params?.hex === 'string'
          ? hexInput(params.hex, 'hex')
          : new TextEncoder().encode(String(params?.message ?? ''));
      if (bytes.length === 0 || bytes.length > 4096) throw new Error('a message is 1 to 4096 bytes');
      const text = new TextDecoder('utf-8', { fatal: false }).decode(bytes);
      const yes = await ask({
        kind: 'message',
        origin,
        from,
        text,
        hex: bytesToHex(bytes),
        contract,
        network: `${info.network}, chain ${info.chain.slice(0, 8)}`,
      });
      if (!yes) throw ERRORS.rejected;
      const signature = signContractMessage(await identity(from), info.network, info.chain, contract, bytes);
      return { signature, address: from };
    }
    default:
      throw ERRORS.unsupported;
  }
}

// ── What the popup and the approval window may ask ──────────────────────
async function handle(message: any, sender: chrome.runtime.MessageSender): Promise<unknown> {
  // The extension's own pages (popup, approval window) have its URL; a
  // content script's sender has the web page's.
  const fromExtension =
    sender.id === chrome.runtime.id && (sender.url ?? '').startsWith(`chrome-extension://${chrome.runtime.id}/`);
  if (message?.type === 'provider') {
    if (fromExtension || !sender.tab || !sender.origin) throw ERRORS.unsupported;
    return provider(sender.origin, String(message.method), message.params);
  }
  if (!fromExtension) throw ERRORS.unsupported; // pages never reach these
  switch (message?.type) {
    case 'state':
      return state();
    case 'create':
      return create(message.password);
    case 'import':
      return create(message.password, message.backup);
    case 'unlock':
      return unlock(message.password);
    case 'lock':
      return lock();
    case 'addAccount':
      return addAccount(String(message.name || ''));
    case 'select': {
      const vault = await local<Vault>('vault');
      if (!vault?.accounts.some((a) => a.address === message.address)) throw new Error('No such account.');
      return setLocal({ selected: message.address });
    }
    case 'exportBackup':
      return exportBackup(message.password, message.address);
    case 'setNode': {
      const node = String(message.node || '').trim().replace(/\/+$/, '');
      if (!/^https?:\/\/[^\s/]+$/.test(node)) throw new Error('A node address looks like https://node.example or http://127.0.0.1:7878');
      return setLocal({ node });
    }
    case 'disconnect': {
      const all = await connections();
      delete all[message.origin];
      return setLocal({ connections: all });
    }
    case 'account': {
      const { node } = await settings();
      const info = await accountInfo(node, await selected());
      return { network: info.network, balance: info.balance.toString(), nonce: info.nonce.toString() };
    }
    case 'send': {
      const from = await selected();
      const prepared = await prepare({ kind: 'transfer', to: message.to, amount: message.amount }, from);
      return { id: await signAndSend(from, prepared.body) };
    }
    case 'faucet': {
      const { node } = await settings();
      return nodePost(node, `/api/faucet?to=${await selected()}`, '');
    }
    case 'pending': {
      const entry = waiting.get(message.id);
      return entry ? { pending: entry.pending, unlocked: !!(await sessionKey()) } : null;
    }
    case 'decide':
      return decide(String(message.id), message.approve === true);
    default:
      throw ERRORS.unsupported;
  }
}

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  handle(message, sender).then(
    (result) => reply({ ok: true, result }),
    (error) => reply({ ok: false, error: { code: error?.code ?? -32603, message: error?.message ?? String(error) } }),
  );
  return true; // answer later
});

// The approval window holds a port open, which keeps this worker alive
// while a person reads what they are about to sign.
chrome.runtime.onConnect.addListener((port) => {
  port.onMessage.addListener(() => {});
});

