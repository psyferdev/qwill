// Saying what a contract call does, from the contract's ABI manifest (the JSON
// `#[contract]` writes and the node serves at /api/contract). The same encoding as
// crates/contracts/src/abi.rs: big-endian numbers, u32-length bytes.

import { nodeGet, short } from './shared.ts';
import { COINS, formatAmount } from '../../snap/src/qwill.ts';

type Method = { id: number; name: string; kind: string; payable: boolean; args: { name: string; type: string }[] };

export type Described = {
  /** The contract, as a person would name it. */
  contract: string;
  /** `Streams · post`, or `Call a contract`. */
  title: string;
  args: [string, string][];
  /** Whether the manifest explained the call. */
  known: boolean;
};

class Reader {
  at = 0;
  constructor(private bytes: Uint8Array) {}
  take(n: number): Uint8Array {
    if (this.at + n > this.bytes.length) throw new Error('short');
    const out = this.bytes.subarray(this.at, this.at + n);
    this.at += n;
    return out;
  }
  big(n: number): bigint {
    return this.take(n).reduce((acc, b) => (acc << 8n) | BigInt(b), 0n);
  }
  done(): boolean {
    return this.at === this.bytes.length;
  }
}

const hex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');

/** One value of an ABI type, as text a person reads. */
function read(r: Reader, type: string): string {
  switch (type) {
    case 'u8':
      return String(r.big(1));
    case 'bool':
      return r.big(1) === 0n ? 'false' : 'true';
    case 'u64':
      return r.big(8).toString();
    case 'amount': {
      const v = r.big(16);
      return `${v} (${formatAmount(v, COINS.native.decimals)} ${COINS.native.symbol})`;
    }
    case 'address':
      return `0x${hex(r.take(20))}`;
    case 'string': {
      const len = Number(r.big(4));
      const text = new TextDecoder().decode(r.take(len));
      return JSON.stringify(text.length > 300 ? `${text.slice(0, 300)}…` : text);
    }
    default: {
      const len = Number(r.big(4));
      const bytes = r.take(len);
      return bytes.length > 64 ? `0x${hex(bytes.subarray(0, 64))}… (${len} bytes)` : `0x${hex(bytes)}`;
    }
  }
}

function label(party: any): string {
  if (!party) return '';
  if (party.handle) return `@${party.handle} (${short(party.address)})`;
  if (party.name) return `${party.name} (${short(party.address)})`;
  return party.address;
}

export async function describeCall(node: string, contract: string, input: Uint8Array): Promise<Described> {
  let info: any = null;
  try {
    info = await nodeGet(node, `/api/contract?address=${contract}`);
  } catch {
    // An unknown contract: the quote already refused calls that would fail.
  }
  // Trust the node's description only if it is about the address the wallet
  // itself encodes, and always show that full address (QW-06).
  if (typeof info?.contract?.address !== 'string' || info.contract.address.toLowerCase() !== contract.toLowerCase()) {
    info = null;
  }
  const name = info ? label(info.contract) : '';
  const contractLabel = name && name !== info.contract.address ? `${name.replace(/ \(.*\)$/, '')} (${contract})` : contract;
  const fallback: Described = {
    contract: contractLabel,
    title: 'Call a contract',
    args: [['call data', input.length > 64 ? `0x${hex(input.subarray(0, 64))}… (${input.length} bytes)` : `0x${hex(input)}`]],
    known: false,
  };
  const abi = info?.abi;
  if (!abi || abi.qwill_abi !== 1 || !Array.isArray(abi.methods) || input.length === 0) return fallback;
  const method = (abi.methods as Method[]).find((m) => m.id === input[0]);
  if (!method) return fallback;
  try {
    const r = new Reader(input.subarray(1));
    const args = method.args.map((a): [string, string] => [a.name, read(r, a.type)]);
    if (!r.done()) return fallback;
    return { contract: contractLabel, title: `${abi.name} · ${method.name}`, args, known: true };
  } catch {
    return fallback;
  }
}
