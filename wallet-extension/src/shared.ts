// What the extension's parts say to each other, and the node client.
//
//   page ──window.qwill──► inpage.ts ──postMessage──► content.ts ──runtime──► background.ts
//   popup.ts / approve.ts ─────────────────── runtime.sendMessage ──────────► background.ts
//
// Dev notes:
// - Only background.ts ever sees a key. The popup and the approval window
//   ask it to do things and show what it says.
// - The node is a plain HTTP API (crates/qwill/src/node); the extension talks
//   to it from the service worker, with host permissions, so a page's own
//   origin never matters to the node.

export const DEFAULT_NODE = 'http://127.0.0.1:7878';
/** Lock after this long without use. */
export const AUTO_LOCK_MINUTES = 30;
/** PBKDF2 rounds for the vault password (as the old browser wallet). */
export const PBKDF2_ROUNDS = 600_000;

export type Account = { name: string; address: string };

export type Settings = { node: string };

/** What the popup draws from. */
export type State = {
  hasVault: boolean;
  unlocked: boolean;
  accounts: Account[];
  selected: string | null;
  settings: Settings;
  /** Connected sites, and when each was connected (ms). */
  connections: Record<string, number>;
};

/** A request waiting for a person to approve it. */
export type Pending =
  | { id: string; kind: 'connect'; origin: string }
  | {
      id: string;
      kind: 'transaction';
      origin: string;
      from: string;
      summary: Summary;
    }
  | {
      id: string;
      kind: 'message';
      origin: string;
      from: string;
      text: string;
      hex: string;
      /** The one contract that can check the signature, and the chain. */
      contract: string;
      network: string;
    };

/** What a transaction does, said for a person. */
export type Summary = {
  title: string;
  /** Lines like ['to', '0x…'] or ['note', '"hello"']. */
  details: [string, string][];
  /** Coins sent with it, already written for people ("1.5 QWL"). */
  coins: { coin: 'native'; amount: string }[];
  /** The most it can cost in fees, written for people. */
  feeCap: string;
  network: string;
  warning?: string;
  /** Free text from the site: shown apart, as unchecked. */
  siteNote?: string;
};

export type ProviderError = { code: number; message: string };

/** EIP-1193's codes, so dapp authors see what they know. */
export const ERRORS = {
  rejected: { code: 4001, message: 'The person said no.' },
  unauthorized: { code: 4100, message: 'Connect first: qwill_requestAccounts.' },
  unsupported: { code: 4200, message: 'Qwill Wallet does not do that.' },
  locked: { code: 4100, message: 'The wallet is locked.' },
} as const;

// ── The node ────────────────────────────────────────────────────────────
export async function nodeGet(node: string, path: string): Promise<any> {
  return answer(await fetch(`${node}${path}`).catch(() => down(node)));
}

export async function nodePost(node: string, path: string, body: string): Promise<any> {
  return answer(await fetch(`${node}${path}`, { method: 'POST', body }).catch(() => down(node)));
}

function down(node: string): never {
  throw new Error(`No Qwill node answers at ${node}. Check the node address in Settings.`);
}

async function answer(response: Response): Promise<any> {
  const text = await response.text();
  let json: any;
  try {
    json = JSON.parse(text);
  } catch {
    throw new Error(`The node answered ${response.status}: ${text.slice(0, 120)}`);
  }
  if (!response.ok || json.ok === false) throw new Error(json.error || `The node answered ${response.status}`);
  return json;
}

export function short(address: string): string {
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}
