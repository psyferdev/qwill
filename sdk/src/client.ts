// A client for a Qwill node's JSON-RPC (`POST /rpc`), and a wallet that
// signs with an ML-DSA key and sends through it.
//
// Dev notes:
// - Amounts in and out of this client are QWL smallest units (6 decimals),
//   as `bigint`. The node shows amounts x10^12 so Ethereum wallets display
//   them right; the client undoes that (`WEI_PER_UNIT`).
// - Signing needs the network and the genesis id (they are in the signed
//   bytes, so a transaction is good on one chain only): `chainInfo()` asks
//   the node once (`qwill_chainInfo`) and keeps the answer.
// - The nonce comes from the node (`pending`, so transactions waiting in
//   its pool count). Several sends at once from one wallet go one after the
//   other through `QwillWallet`'s queue, so they never take the same number.
// - Nothing here trusts the node with a key: it only ever sees signed
//   transactions.
// - Fees work like EIP-1559: every transaction is signed with fee caps
//   (`FeeCaps`). By default the max fee is twice the current base fee plus
//   the suggested tip, so a transaction still gets in if blocks fill up
//   while it waits; it only ever pays the base fee plus the tip.

import {
  type CoinAmount,
  type FeeCaps,
  type Identity,
  type Network,
  encodeCallWithBody,
  encodeDeployBody,
  encodeTransferBody,
  identityFromSeed,
  parseAmount,
  signBody,
} from '../../snap/src/qwill.ts';

/** The node's amounts are smallest units x this (see the notes). */
export const WEI_PER_UNIT = 1_000_000_000_000n;
/** QWL has 6 decimals. */
export const DECIMALS = 6;
/** Gas for a call when none is given. */
export const DEFAULT_CALL_GAS = 1_000_000n;
/** Gas for a deploy's setup call when none is given. */
export const DEFAULT_DEPLOY_GAS = 2_000_000n;

export type ChainInfo = {
  network: Network;
  /** `0x` and 64 hex digits. */
  genesis: string;
  /** The Ethereum-style chain id (7177 mainnet, 71770 testnet). */
  chainId: number;
};

export type Log = {
  address: string;
  topics: string[];
  data: string;
  blockNumber: bigint;
  blockHash: string;
  transactionHash: string;
  transactionIndex: number;
  logIndex: number;
};

export type Receipt = {
  transactionHash: string;
  blockNumber: bigint;
  blockHash: string;
  from: string;
  to: string | null;
  /** The new contract, for a deploy. */
  contractAddress: string | null;
  status: 'success' | 'failed';
  gasUsed: bigint;
  logs: Log[];
};

export type Block = {
  number: bigint;
  hash: string;
  parentHash: string;
  /** Seconds since 1970. */
  timestamp: bigint;
  proposer: string;
  stateRoot: string;
  gasUsed: bigint;
  /** Transaction ids (or full objects with `full`). */
  transactions: unknown[];
};

export type LogFilter = {
  fromBlock?: bigint | 'latest' | 'earliest';
  toBlock?: bigint | 'latest' | 'earliest';
  blockHash?: string;
  address?: string | string[];
  /** Per position: any (`null`), one topic, or one of several. */
  topics?: (string | string[] | null)[];
};

export class RpcError extends Error {
  readonly code: number;

  constructor(code: number, message: string) {
    super(message);
    this.code = code;
    this.name = 'RpcError';
  }
}

const hex = (n: bigint | number) => `0x${n.toString(16)}`;
const big = (q: string) => BigInt(q);
const tag = (b: bigint | string | undefined) =>
  b === undefined ? undefined : typeof b === 'bigint' ? hex(b) : b;

function toLog(raw: any): Log {
  return {
    address: raw.address,
    topics: raw.topics,
    data: raw.data,
    blockNumber: big(raw.blockNumber),
    blockHash: raw.blockHash,
    transactionHash: raw.transactionHash,
    transactionIndex: Number(raw.transactionIndex),
    logIndex: Number(raw.logIndex),
  };
}

function toBytes(text: string): Uint8Array {
  const h = text.startsWith('0x') ? text.slice(2) : text;
  if (h.length % 2 !== 0 || /[^0-9a-f]/i.test(h)) throw new Error('not hex');
  const out = new Uint8Array(h.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(h.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function toHex(bytes: Uint8Array): string {
  return `0x${Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')}`;
}

/** Reads `1.5` (QWL) into smallest units. */
export function parseQwl(text: string): bigint {
  return parseAmount(text, DECIMALS);
}

/** Talks JSON-RPC to one node. */
export class QwillClient {
  readonly url: string;
  private readonly fetcher: typeof fetch;
  private info?: Promise<ChainInfo>;
  private nextId = 1;

  /** `url` is the node (`https://node.example`) or its `/rpc` endpoint. */
  constructor(url: string, fetcher: typeof fetch = globalThis.fetch) {
    this.fetcher = fetcher;
    this.url = url.replace(/\/+$/, '').replace(/\/rpc$/, '') + '/rpc';
  }

  /** One raw JSON-RPC call. */
  async rpc<T = unknown>(method: string, params: unknown[] = []): Promise<T> {
    const response = await this.fetcher(this.url, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: this.nextId++, method, params }),
    });
    if (!response.ok) throw new RpcError(-32000, `the node answered HTTP ${response.status}`);
    const answer = (await response.json()) as { result?: T; error?: { code: number; message: string } };
    if (answer.error) throw new RpcError(answer.error.code, answer.error.message);
    return answer.result as T;
  }

  /** The chain's network and genesis id (asked once). */
  chainInfo(): Promise<ChainInfo> {
    this.info ??= this.rpc<ChainInfo>('qwill_chainInfo').catch((e) => {
      this.info = undefined;
      throw e;
    });
    return this.info;
  }

  async blockNumber(): Promise<bigint> {
    return big(await this.rpc<string>('eth_blockNumber'));
  }

  /** QWL held, in smallest units. */
  async getBalance(address: string): Promise<bigint> {
    return big(await this.rpc<string>('eth_getBalance', [address, 'latest'])) / WEI_PER_UNIT;
  }

  /** The next block's base fee per gas, in smallest units. */
  async getBaseFee(): Promise<bigint> {
    return big(await this.rpc<string>('eth_gasPrice')) / WEI_PER_UNIT;
  }

  /** A tip per gas that recent blocks were paid (0 while blocks have room). */
  async getSuggestedTip(): Promise<bigint> {
    return big(await this.rpc<string>('eth_maxPriorityFeePerGas')) / WEI_PER_UNIT;
  }

  /** Caps that get a transaction in now and for a while if fees rise. */
  async suggestFees(): Promise<FeeCaps> {
    const [base, tip] = await Promise.all([this.getBaseFee(), this.getSuggestedTip()]);
    return { maxFeePerGas: 2n * base + tip, tipPerGas: tip };
  }

  /** The next transaction number for `address` (counting waiting ones). */
  async getNonce(address: string): Promise<bigint> {
    return big(await this.rpc<string>('eth_getTransactionCount', [address, 'pending']));
  }

  async getBlock(block: bigint | 'latest' | 'earliest' = 'latest', full = false): Promise<Block | null> {
    const raw = await this.rpc<any>('eth_getBlockByNumber', [tag(block), full]);
    if (!raw) return null;
    return {
      number: big(raw.number),
      hash: raw.hash,
      parentHash: raw.parentHash,
      timestamp: big(raw.timestamp),
      proposer: raw.miner,
      stateRoot: raw.stateRoot,
      gasUsed: big(raw.gasUsed),
      transactions: raw.transactions,
    };
  }

  async getReceipt(hash: string): Promise<Receipt | null> {
    const raw = await this.rpc<any>('eth_getTransactionReceipt', [hash]);
    if (!raw) return null;
    return {
      transactionHash: raw.transactionHash,
      blockNumber: big(raw.blockNumber),
      blockHash: raw.blockHash,
      from: raw.from,
      to: raw.to,
      contractAddress: raw.contractAddress,
      status: raw.status === '0x1' ? 'success' : 'failed',
      gasUsed: big(raw.gasUsed),
      logs: (raw.logs as any[]).map(toLog),
    };
  }

  /** Waits for a transaction to be in a final block (every block is final). */
  async waitForReceipt(hash: string, { timeoutMs = 60_000, pollMs = 500 } = {}): Promise<Receipt> {
    const until = Date.now() + timeoutMs;
    for (;;) {
      const receipt = await this.getReceipt(hash);
      if (receipt) return receipt;
      if (Date.now() > until) throw new Error(`${hash} was not in a block after ${timeoutMs} ms`);
      await new Promise((r) => setTimeout(r, pollMs));
    }
  }

  /** A read-only contract call: what it would return, nothing changed. */
  async call(contract: string, input: Uint8Array, from?: string): Promise<Uint8Array> {
    const out = await this.rpc<string>('eth_call', [{ to: contract, from, data: toHex(input) }, 'latest']);
    return toBytes(out);
  }

  async estimateGas(contract: string, input: Uint8Array, from?: string): Promise<bigint> {
    return big(await this.rpc<string>('eth_estimateGas', [{ to: contract, from, data: toHex(input) }]));
  }

  async getLogs(filter: LogFilter = {}): Promise<Log[]> {
    const raw = await this.rpc<any[]>('eth_getLogs', [
      {
        fromBlock: tag(filter.fromBlock),
        toBlock: tag(filter.toBlock),
        blockHash: filter.blockHash,
        address: filter.address,
        topics: filter.topics,
      },
    ]);
    return raw.map(toLog);
  }

  /** Sends a signed transaction (hex from `signBody`); returns its id. */
  sendRaw(tx: string): Promise<string> {
    return this.rpc<string>('eth_sendRawTransaction', [tx.startsWith('0x') ? tx : `0x${tx}`]);
  }
}

export type Sent = { hash: string; receipt: Receipt };

/** A key that signs, and a node to send through. */
export class QwillWallet {
  readonly address: string;
  readonly client: QwillClient;
  private readonly identity: Identity;
  private queue: Promise<unknown> = Promise.resolve();

  constructor(identity: Identity, client: QwillClient) {
    this.identity = identity;
    this.client = client;
    this.address = identity.address;
  }

  /** The same seed gives the same key and address as Rust's `Wallet::new`. */
  static fromSeed(seed: Uint8Array, client: QwillClient): QwillWallet {
    return new QwillWallet(identityFromSeed(seed), client);
  }

  /** A new key from the platform's random numbers. Keep `seed` safe. */
  static random(client: QwillClient): { wallet: QwillWallet; seed: Uint8Array } {
    const seed = globalThis.crypto.getRandomValues(new Uint8Array(32));
    return { wallet: QwillWallet.fromSeed(seed, client), seed };
  }

  balance(): Promise<bigint> {
    return this.client.getBalance(this.address);
  }

  /** Sends QWL (smallest units, or text like `"1.5"`). */
  transfer(to: string, amount: bigint | string): Promise<Sent> {
    const value = typeof amount === 'string' ? parseQwl(amount) : amount;
    return this.send(encodeTransferBody({ coin: 'native', to: to.toLowerCase(), amount: value } as any));
  }

  /** Calls a contract, optionally with QWL attached. */
  callContract(
    contract: string,
    input: Uint8Array,
    { gasLimit = DEFAULT_CALL_GAS, value = [] as CoinAmount[] } = {},
  ): Promise<Sent> {
    return this.send(encodeCallWithBody(contract.toLowerCase(), gasLimit, value, input));
  }

  /** Deploys an RV64IM ELF; the receipt's `contractAddress` is where it lives. */
  deploy(
    code: Uint8Array,
    { init = new Uint8Array(), salt = 0n, gasLimit = DEFAULT_DEPLOY_GAS } = {},
  ): Promise<Sent> {
    return this.send(encodeDeployBody(salt, gasLimit, code, init));
  }

  /**
   * Signs `body` with the next nonce, sends it, waits for its block. Fee
   * caps come from `client.suggestFees()` unless given.
   */
  send(body: Uint8Array, { fees }: { fees?: FeeCaps } = {}): Promise<Sent> {
    const run = async () => {
      const info = await this.client.chainInfo();
      const nonce = await this.client.getNonce(this.address);
      const caps = fees ?? (await this.client.suggestFees());
      const { tx } = signBody(this.identity, info.network, info.genesis, nonce, body, { fees: caps });
      const hash = await this.client.sendRaw(tx);
      return { hash, receipt: await this.client.waitForReceipt(hash) };
    };
    const next = this.queue.then(run, run);
    this.queue = next.catch(() => undefined);
    return next;
  }
}

/** A chain definition for viem's `defineChain` (or wagmi), for reading. */
export function viemChain(info: ChainInfo, url: string) {
  const rpc = url.replace(/\/+$/, '').replace(/\/rpc$/, '') + '/rpc';
  return {
    id: info.chainId,
    name: info.network === 'mainnet' ? 'Qwill' : 'Qwill testnet',
    nativeCurrency: { name: 'Qwill', symbol: 'QWL', decimals: 18 },
    rpcUrls: { default: { http: [rpc] } },
  } as const;
}
