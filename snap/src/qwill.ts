// Everything the Snap knows about Qwill: how an identity key is made, how an
// address is derived, and the exact bytes of a signed transfer.
//
// Dev notes:
// - **This file must match the Rust chain byte for byte.** Each constant and
//   each encoding below says which Rust file it mirrors. `test/qwill.test.ts`
//   pins an address and a signed transaction made here and
//   `crates/chain/tests/snap.rs` checks them with the real chain code, so a
//   drift on either side fails a test.
// - No Snap or MetaMask code lives here, so it can be tested in plain Node.
// - A signature is checked against our own public key before it is returned
//   (the same habit as `qwill sign`), so a bug here can never hand out a
//   transaction the chain would refuse.
// - The Snap signs only transfers: a transfer is the one transaction whose
//   meaning MetaMask can show in full. The browser wallet (crates/qwill/web)
//   also signs contract calls, but only calls it encoded itself from what the
//   person typed (`spaceCreateInput` and friends), so its confirmation
//   screen describes exactly what is signed. Never sign call bytes that came
//   from somewhere else.
// - The same file is bundled for the browser (`npm run build:web`, which
//   writes crates/qwill/web/vendor/qwill-core.js).

import { shake256 } from '@noble/hashes/sha3.js';
import { bytesToHex, concatBytes, hexToBytes, utf8ToBytes } from '@noble/hashes/utils.js';
import { ml_dsa44 } from '@noble/post-quantum/ml-dsa.js';

// ── Settings (each mirrors the Rust chain) ──────────────────────────────
/** `ids::ML_DSA` in crates/crypto/src/schemes/mod.rs */
const SCHEME_ID_ML_DSA = 2;
/** `CTX` in crates/crypto/src/lib.rs: the FIPS 204 context string. */
const SIGN_CONTEXT = utf8ToBytes('pqchain/tx/v0');
/** `ADDRESS_DOMAIN` in crates/chain/src/settings.rs */
const ADDRESS_DOMAIN = 'qwill/address/v0';
/** `TX_DOMAIN` in crates/chain/src/settings.rs */
const TX_DOMAIN = utf8ToBytes('qwill/tx/v1');
/** `TX_DOMAIN_V2` in crates/chain/src/settings.rs: transactions with fee caps. */
const TX_DOMAIN_V2 = utf8ToBytes('qwill/tx/v2');
/** `TX_ID_DOMAIN` in crates/chain/src/settings.rs */
const TX_ID_DOMAIN = 'qwill/tx-id/v0';
/** `ADDRESS_LEN` in crates/contracts/src/types.rs */
const ADDRESS_LEN = 20;
/** `Network::id` in crates/chain/src/network.rs */
export const NETWORKS = { testnet: 1, mainnet: 2 } as const;
export type Network = keyof typeof NETWORKS;
/**
 * `Coin::id`, symbol and decimals in crates/chain/src/ledger.rs and settings.rs.
 * One native coin today; the id byte stays in transactions so a chain can add
 * assets later without changing the format.
 */
export const COINS = {
  native: { id: 0, symbol: 'QWL', decimals: 6 },
} as const;
export type Coin = keyof typeof COINS;
/** `FEE_BASE` in crates/chain/src/settings.rs: what a transfer costs, in smallest units. */
export const TRANSFER_FEE = 1_000n;

const U64_MAX = (1n << 64n) - 1n;
const U128_MAX = (1n << 128n) - 1n;

// ── Identity ────────────────────────────────────────────────────────────
export type Identity = {
  publicKey: Uint8Array;
  secretKey: Uint8Array;
  /** `0x` and 40 hex digits. */
  address: string;
};

/** The same seed gives the same key as `Wallet::new` in Rust (FIPS 204 KeyGen). */
export function identityFromSeed(seed: Uint8Array): Identity {
  if (seed.length !== 32) {
    throw new Error('the seed must be 32 bytes');
  }
  const { publicKey, secretKey } = ml_dsa44.keygen(seed);
  return { publicKey, secretKey, address: addressOf(publicKey) };
}

/** `address_of` in crates/chain/src/address.rs, over `shake` in hash.rs. */
export function addressOf(publicKey: Uint8Array): string {
  return `0x${bytesToHex(shake(ADDRESS_DOMAIN, [Uint8Array.of(SCHEME_ID_ML_DSA), publicKey], ADDRESS_LEN))}`;
}

/** `shake` in crates/chain/src/hash.rs: domain length and label, then each part with a u32 length. */
function shake(domainLabel: string, parts: Uint8Array[], length: number): Uint8Array {
  const hasher = shake256.create({ dkLen: length });
  const domain = utf8ToBytes(domainLabel);
  hasher.update(Uint8Array.of(domain.length));
  hasher.update(domain);
  for (const part of parts) {
    hasher.update(u32(part.length));
    hasher.update(part);
  }
  return hasher.digest();
}

/** `Tx::id` in crates/chain/src/tx.rs: what the explorer shows for a transaction. */
export function txId(txHex: string): string {
  return `0x${bytesToHex(shake(TX_ID_DOMAIN, [hexToBytes(txHex)], 32))}`;
}

// ── Amounts ─────────────────────────────────────────────────────────────
/** Reads `12`, `0.25` or `.5` with at most `decimals` places. Never uses floats. */
export function parseAmount(text: string, decimals: number): bigint {
  const match = /^(\d*)(?:\.(\d*))?$/.exec(text);
  const whole = match?.[1] ?? '';
  const fraction = match?.[2] ?? '';
  if (!match || (whole === '' && fraction === '')) {
    throw new Error(`"${text}" is not an amount`);
  }
  if (fraction.length > decimals) {
    throw new Error(
      decimals === 0
        ? 'this coin has no decimal places'
        : `this coin has at most ${decimals} decimal places`,
    );
  }
  const amount = BigInt(`${whole || '0'}${fraction.padEnd(decimals, '0')}`);
  if (amount === 0n) {
    throw new Error('the amount must be more than zero');
  }
  if (amount > U128_MAX) {
    throw new Error('that amount is too large');
  }
  return amount;
}

/** `1500000` with 6 decimals becomes `1.5`; the inverse of `parseAmount`. */
export function formatAmount(amount: bigint, decimals: number): string {
  const unit = 10n ** BigInt(decimals);
  const whole = (amount / unit).toString().replace(/\B(?=(\d{3})+(?!\d))/gu, ',');
  const fraction = (amount % unit).toString().padStart(decimals, '0').replace(/0+$/u, '');
  return fraction ? `${whole}.${fraction}` : whole;
}

// ── A transfer ──────────────────────────────────────────────────────────
export type TransferRequest = {
  network: Network;
  /**
   * The chain's genesis id, 64 hex digits (`chain` in `/api/account`). With
   * the network, it is what the signature is for: a transaction signed for
   * one chain is refused by every other (QW-11).
   */
  genesis: string;
  /** The sender's next transaction number (`/api/account` says which). */
  nonce: bigint;
  /** Which coin; `native` (the default) is the only one today. */
  coin: Coin;
  /** `0x` and 40 hex digits. */
  to: string;
  /** In the coin's smallest unit. */
  amount: bigint;
};

const FIELDS = ['network', 'genesis', 'nonce', 'coin', 'to', 'amount'];

/** Checks a genesis id: 64 hex digits, lower-cased. */
export function parseGenesis(value: unknown): string {
  if (typeof value !== 'string' || !/^(0x)?[0-9a-fA-F]{64}$/u.test(value)) {
    throw new Error('genesis must be the chain\'s genesis id: 64 hex digits');
  }
  return value.replace(/^0x/u, '').toLowerCase();
}

/**
 * Turns what a website sent into a checked request. The website sends the
 * amount the way a person writes it (`0.25`), and what is shown on the
 * confirmation screen is exactly what is parsed here, so the screen and the
 * signature cannot disagree.
 */
export function parseTransferParams(params: unknown): TransferRequest {
  if (typeof params !== 'object' || params === null || Array.isArray(params)) {
    throw new Error('expected an object with network, genesis, nonce, to and amount (and optionally coin)');
  }
  const given = params as Record<string, unknown>;
  const extra = Object.keys(given).filter((key) => !FIELDS.includes(key));
  if (extra.length > 0) {
    throw new Error(`unexpected field: ${extra.join(', ')}`);
  }

  const { network, to } = given;
  const coin = given.coin ?? 'native';
  if (network !== 'testnet' && network !== 'mainnet') {
    throw new Error('network must be "testnet" or "mainnet"');
  }
  if (coin !== 'native') {
    throw new Error('coin must be "native" (or left out)');
  }
  if (typeof to !== 'string' || !/^0x[0-9a-fA-F]{40}$/u.test(to)) {
    throw new Error('to must be 0x followed by 40 hex digits');
  }
  const nonce = given.nonce;
  const nonceText =
    typeof nonce === 'number' && Number.isSafeInteger(nonce) && nonce >= 0
      ? nonce.toString()
      : nonce;
  if (typeof nonceText !== 'string' || !/^\d{1,20}$/u.test(nonceText)) {
    throw new Error('nonce must be a whole number');
  }
  const nonceValue = BigInt(nonceText);
  if (nonceValue > U64_MAX) {
    throw new Error('nonce is too large');
  }
  if (typeof given.amount !== 'string') {
    throw new Error('amount must be text such as "0.25"');
  }
  return {
    network,
    genesis: parseGenesis(given.genesis),
    nonce: nonceValue,
    coin,
    to: to.toLowerCase(),
    amount: parseAmount(given.amount, COINS[coin].decimals),
  };
}

/** `Body::Transfer` in crates/chain/src/tx.rs: kind 0, coin, recipient, u128 amount. */
export function encodeTransferBody(request: TransferRequest): Uint8Array {
  return concatBytes(
    Uint8Array.of(0, COINS[request.coin].id),
    hexToBytes(request.to.slice(2)),
    u128(request.amount),
  );
}

/** `Body::Call` in crates/chain/src/tx.rs: kind 1, contract, u64 gas limit, input with a u32 length. */
export function encodeCallBody(contract: string, gasLimit: bigint, input: Uint8Array): Uint8Array {
  checkAddress(contract, 'contract');
  if (gasLimit < 0n || gasLimit > U64_MAX) throw new Error('the gas limit does not fit');
  return concatBytes(Uint8Array.of(1), hexToBytes(contract.slice(2)), u64(gasLimit), u32(input.length), input);
}

/** `Body::Deploy` in crates/chain/src/tx.rs: kind 3, u64 salt, u64 gas limit, then the contract program (RV64IM ELF) and the setup input, each with a u32 length. */
export function encodeDeployBody(salt: bigint, gasLimit: bigint, code: Uint8Array, init: Uint8Array): Uint8Array {
  if (salt < 0n || salt > U64_MAX || gasLimit < 0n || gasLimit > U64_MAX) throw new Error('salt or gas does not fit');
  return concatBytes(Uint8Array.of(3), u64(salt), u64(gasLimit), u32(code.length), code, u32(init.length), init);
}

/** Coins carried by a call: which coin, how much (smallest unit). */
export type CoinAmount = { coin: Coin; amount: bigint };

/**
 * `Body::CallWith` in crates/chain/src/tx.rs: kind 4, contract, u64 gas limit,
 * a u8 count, then (coin id u8, amount u128) per coin in id order, then the
 * input with a u32 length. With no coins it is a plain `Body::Call` (kind 1):
 * every call has exactly one encoding.
 */
export function encodeCallWithBody(
  contract: string,
  gasLimit: bigint,
  value: CoinAmount[],
  input: Uint8Array,
): Uint8Array {
  const coins = value.filter((v) => v.amount > 0n).sort((a, b) => COINS[a.coin].id - COINS[b.coin].id);
  if (coins.length === 0) return encodeCallBody(contract, gasLimit, input);
  checkAddress(contract, 'contract');
  if (gasLimit < 0n || gasLimit > U64_MAX) throw new Error('the gas limit does not fit');
  coins.forEach((c, i) => {
    if (i > 0 && coins[i - 1]?.coin === c.coin) throw new Error(`${COINS[c.coin].symbol} is named twice`);
  });
  const parts = coins.flatMap((c) => [Uint8Array.of(COINS[c.coin].id), u128(c.amount)]);
  return concatBytes(
    Uint8Array.of(4),
    hexToBytes(contract.slice(2)),
    u64(gasLimit),
    Uint8Array.of(coins.length),
    ...parts,
    u32(input.length),
    input,
  );
}

/** `CONTRACT_MESSAGE_DOMAIN` in crates/chain/src/contracts.rs. */
const CONTRACT_MESSAGE_DOMAIN = utf8ToBytes('qwill/contract-message/v1\0');

/**
 * Signs `message` for `contract` to check with `ctx.verify`, as
 * `Wallet::sign_for_contract` does: the wire format over
 * `CONTRACT_MESSAGE_DOMAIN || network || genesis || contract || message`, so
 * it can never pass as a transaction, nor be checked by another contract or
 * on another chain (QW-23). Returns the signature in wire form, as hex.
 */
export function signContractMessage(
  identity: Identity,
  network: Network,
  genesis: string,
  contract: string,
  message: Uint8Array,
  options: { deterministic?: boolean } = {},
): string {
  checkAddress(contract.toLowerCase(), 'contract');
  const signed = concatBytes(
    CONTRACT_MESSAGE_DOMAIN,
    Uint8Array.of(NETWORKS[network]),
    hexToBytes(parseGenesis(genesis)),
    hexToBytes(contract.toLowerCase().slice(2)),
    message,
  );
  const signature = ml_dsa44.sign(signed, identity.secretKey, {
    context: SIGN_CONTEXT,
    ...(options.deterministic ? { extraEntropy: false as const } : {}),
  });
  return bytesToHex(concatBytes(Uint8Array.of(SCHEME_ID_ML_DSA), identity.publicKey, signature));
}

/**
 * What a transaction offers to pay per unit of gas (`FeeCaps` in
 * crates/chain/src/tx.rs), in smallest QWL units: it pays the block's base
 * fee plus `tipPerGas`, never more than `maxFeePerGas`. Without caps a
 * transaction pays the floor price and no tip, and waits while the base fee
 * is above the floor.
 */
export type FeeCaps = { maxFeePerGas: bigint; tipPerGas: bigint };

function checkCaps(fees: FeeCaps): void {
  if (fees.maxFeePerGas < 0n || fees.tipPerGas < 0n || fees.maxFeePerGas >= 1n << 128n) {
    throw new Error('fee caps must be whole numbers that fit in 128 bits');
  }
  if (fees.tipPerGas > fees.maxFeePerGas) throw new Error('the tip cannot be above the max fee');
}

/**
 * `signed_bytes` in crates/chain/src/tx.rs: domain, network, genesis id,
 * nonce, body; with fee caps, the v2 domain and both caps after the nonce.
 */
export function signedBytesOf(
  network: Network,
  genesis: string,
  nonce: bigint,
  body: Uint8Array,
  fees?: FeeCaps,
): Uint8Array {
  const chain = concatBytes(Uint8Array.of(NETWORKS[network]), hexToBytes(parseGenesis(genesis)));
  if (fees) {
    checkCaps(fees);
    return concatBytes(TX_DOMAIN_V2, chain, u64(nonce), u128(fees.maxFeePerGas), u128(fees.tipPerGas), body);
  }
  return concatBytes(TX_DOMAIN, chain, u64(nonce), body);
}

export function signedBytes(request: TransferRequest): Uint8Array {
  return signedBytesOf(request.network, request.genesis, request.nonce, encodeTransferBody(request));
}

export type SignedTransfer = {
  /** The whole transaction as hex: what `POST /api/submit` takes. */
  tx: string;
  sender: string;
};

/**
 * Signs a transfer and returns it as `Tx::Signed(..).encode()` would:
 * tag 0, nonce, body, then the signature in wire form
 * `[scheme id][public key][signature]` with a length in front.
 *
 * `deterministic` is for test vectors only; real signatures are hedged with
 * fresh randomness, as the Rust side does.
 */
export function signTransfer(
  identity: Identity,
  request: TransferRequest,
  options: { deterministic?: boolean; fees?: FeeCaps } = {},
): SignedTransfer {
  return signBody(
    identity,
    request.network,
    request.genesis,
    request.nonce,
    encodeTransferBody(request),
    options,
  );
}

/**
 * Signs any body (made by `encodeTransferBody` or `encodeCallBody`) and
 * returns the whole transaction as `Tx::Signed(..).encode()` would:
 * tag 0, nonce, body, then the signature in wire form
 * `[scheme id][public key][signature]` with a length in front. With
 * `options.fees`, tag 3 and the two caps after the nonce.
 */
export function signBody(
  identity: Identity,
  network: Network,
  genesis: string,
  nonce: bigint,
  body: Uint8Array,
  options: { deterministic?: boolean; fees?: FeeCaps } = {},
): SignedTransfer {
  if (nonce < 0n || nonce > U64_MAX) throw new Error('the transaction number does not fit');
  const fees = options.fees;
  const message = signedBytesOf(network, genesis, nonce, body, fees);
  const signature = ml_dsa44.sign(message, identity.secretKey, {
    context: SIGN_CONTEXT,
    ...(options.deterministic ? { extraEntropy: false as const } : {}),
  });
  if (!ml_dsa44.verify(signature, message, identity.publicKey, { context: SIGN_CONTEXT })) {
    throw new Error('internal error: the signature did not verify');
  }
  const wire = concatBytes(Uint8Array.of(SCHEME_ID_ML_DSA), identity.publicKey, signature);
  const head = fees
    ? concatBytes(Uint8Array.of(3), u64(nonce), u128(fees.maxFeePerGas), u128(fees.tipPerGas))
    : concatBytes(Uint8Array.of(0), u64(nonce));
  const tx = concatBytes(head, body, u32(wire.length), wire);
  return { tx: bytesToHex(tx), sender: identity.address };
}

// ── Contract call data (crates/contracts/src/abi.rs: big endian) ─────────────
/** Builds a contract's call data the way `abi::Writer` does. */
export class ContractInput {
  private parts: Uint8Array[] = [];

  byte(value: number): this {
    this.parts.push(Uint8Array.of(value));
    return this;
  }

  /** A u64, 8 bytes big endian. */
  number(value: bigint): this {
    if (value < 0n || value > U64_MAX) throw new Error('the number does not fit');
    const out = new Uint8Array(8);
    new DataView(out.buffer).setBigUint64(0, value);
    this.parts.push(out);
    return this;
  }

  /** A 4-byte big-endian length, then the bytes. */
  bytes(value: Uint8Array): this {
    const length = new Uint8Array(4);
    new DataView(length.buffer).setUint32(0, value.length);
    this.parts.push(length, value);
    return this;
  }

  address(value: string): this {
    checkAddress(value, 'address');
    this.parts.push(hexToBytes(value.slice(2)));
    return this;
  }

  finish(): Uint8Array {
    return concatBytes(...this.parts);
  }
}

/** `space_method` in crates/contracts/src/spaces.rs. Never renumber. */
export const SPACE_METHOD = { create: 1, update: 2, set: 3 } as const;

/** The Spaces contract's call data for making a space. */
export function spaceCreateInput(name: string, html: string, js: string, css: string): Uint8Array {
  return new ContractInput()
    .byte(SPACE_METHOD.create)
    .bytes(utf8ToBytes(name))
    .bytes(utf8ToBytes(html))
    .bytes(utf8ToBytes(js))
    .bytes(utf8ToBytes(css))
    .finish();
}

export function spaceUpdateInput(id: bigint, name: string, html: string, js: string, css: string): Uint8Array {
  return new ContractInput()
    .byte(SPACE_METHOD.update)
    .number(id)
    .bytes(utf8ToBytes(name))
    .bytes(utf8ToBytes(html))
    .bytes(utf8ToBytes(js))
    .bytes(utf8ToBytes(css))
    .finish();
}

export function spaceSetInput(id: bigint, key: string, value: string): Uint8Array {
  return new ContractInput()
    .byte(SPACE_METHOD.set)
    .number(id)
    .bytes(utf8ToBytes(key))
    .bytes(utf8ToBytes(value))
    .finish();
}

/** `stream_method` in crates/contracts/src/streams.rs. Never renumber. */
export const STREAM_METHOD = { name: 1, profile: 2, post: 3, like: 4, unlike: 5 } as const;

/** Take a name, for good (3 to 20 of a-z, 0-9, _; starts with a letter). */
export function streamNameInput(name: string): Uint8Array {
  return new ContractInput().byte(STREAM_METHOD.name).bytes(utf8ToBytes(name)).finish();
}

export function streamProfileInput(display: string, bio: string, link: string, avatar: string): Uint8Array {
  return new ContractInput()
    .byte(STREAM_METHOD.profile)
    .bytes(utf8ToBytes(display))
    .bytes(utf8ToBytes(bio))
    .bytes(utf8ToBytes(link))
    .bytes(utf8ToBytes(avatar))
    .finish();
}

/** A post; `replyTo` is 0n for a new thread. */
export function streamPostInput(text: string, replyTo: bigint, media: string): Uint8Array {
  return new ContractInput()
    .byte(STREAM_METHOD.post)
    .bytes(utf8ToBytes(text))
    .number(replyTo)
    .bytes(utf8ToBytes(media))
    .finish();
}

export function streamLikeInput(id: bigint, like: boolean): Uint8Array {
  return new ContractInput().byte(like ? STREAM_METHOD.like : STREAM_METHOD.unlike).number(id).finish();
}

/** `media_method` in crates/contracts/src/media.rs. Never renumber. */
export const MEDIA_METHOD = { add: 1 } as const;
/** How every Qwill media CID starts: v1, raw, sha2-256, 32 bytes. */
export const MEDIA_CID_PREFIX = Uint8Array.of(0x01, 0x55, 0x12, 0x20);

/** Pay for a file: its 36-byte CID, its size, and its type (`image/webp`). */
export function mediaAddInput(cid: Uint8Array, size: bigint, type: string): Uint8Array {
  if (cid.length !== 36 || !MEDIA_CID_PREFIX.every((b, i) => cid[i] === b)) {
    throw new Error('a media CID is 36 bytes: 01 55 12 20 and a SHA-256');
  }
  return new ContractInput().byte(MEDIA_METHOD.add).bytes(cid).number(size).bytes(utf8ToBytes(type)).finish();
}

function checkAddress(value: string, what: string): void {
  if (!/^0x[0-9a-f]{40}$/.test(value)) throw new Error(`the ${what} must be 0x and 40 lowercase hex digits`);
}

// ── Little-endian integers (`Put` in crates/chain/src/codec.rs) ─────────
function le(value: bigint, bytes: number): Uint8Array {
  // Never wrap: a negative or oversized value would encode a different,
  // attacker-chosen number (QW-05).
  if (value < 0n || value >= 1n << BigInt(bytes * 8)) {
    throw new Error(`${value} does not fit in ${bytes * 8} unsigned bits`);
  }
  const out = new Uint8Array(bytes);
  let rest = value;
  for (let i = 0; i < bytes; i += 1) {
    out[i] = Number(rest & 0xffn);
    rest >>= 8n;
  }
  return out;
}
const u32 = (value: number): Uint8Array => le(BigInt(value), 4);
const u64 = (value: bigint): Uint8Array => le(value, 8);
const u128 = (value: bigint): Uint8Array => le(value, 16);
