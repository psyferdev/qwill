// The two fixture files shared with the Rust chain tests
// (crates/chain/tests/snap.rs). Each side signs a transfer and the other
// side must accept it, byte for byte.
//
//   snap-vector.txt   made HERE, checked by Rust
//   rust-vector.txt   made by Rust (`cargo test -p qwill-chain --test snap
//                     -- --ignored make_the_rust_vector`), checked HERE

import { bytesToHex, hexToBytes } from '@noble/hashes/utils.js';
import { readFileSync, writeFileSync } from 'node:fs';

import {
  COINS,
  encodeCallBody,
  encodeDeployBody,
  encodeTransferBody,
  signBody,
  spaceCreateInput,
  spaceSetInput,
  txId,
  identityFromSeed,
  parseTransferParams,
  signTransfer,
  type TransferRequest,
  encodeCallWithBody,
  signContractMessage,
} from '../src/qwill.ts';

export const FIXTURES = new URL('../../crates/chain/tests/fixtures/', import.meta.url);

/** The genesis id every vector signs for (the Rust side uses the same). */
export const VECTOR_GENESIS = 'c0'.repeat(32);

/** The seed every vector uses: bytes 0, 1, 2, ... 31. */
export const SEED = Uint8Array.from({ length: 32 }, (_, i) => i);

/** Plain `key=value` lines, in the order given. */
export function readVector(name: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of readFileSync(new URL(name, FIXTURES), 'utf8').split('\n')) {
    const at = line.indexOf('=');
    if (at > 0) {
      out[line.slice(0, at)] = line.slice(at + 1).trim();
    }
  }
  return out;
}

export function requestOf(vector: Record<string, string>): TransferRequest {
  return parseTransferParams({
    network: vector.network,
    genesis: vector.genesis,
    nonce: vector.nonce,
    coin: vector.coin,
    to: vector.to,
    amount: vector.amount,
  });
}

/** What `snap-vector.txt` must contain: deterministic, so a change shows up in review. */
export function makeSnapVector(): string {
  const identity = identityFromSeed(SEED);
  const fields = {
    network: 'testnet',
    genesis: VECTOR_GENESIS,
    nonce: '3',
    coin: 'native',
    to: `0x${'ab'.repeat(20)}`,
    amount: '0.25',
  };
  const request = requestOf(fields);
  const { tx } = signTransfer(identity, request, { deterministic: true });
  const mainnet = requestOf({ ...fields, network: 'mainnet', amount: '40', nonce: '0' });
  const other = signTransfer(identity, mainnet, { deterministic: true });
  return [
    `seed=${bytesToHex(SEED)}`,
    `address=${identity.address}`,
    `network=${fields.network}`,
    `genesis=${fields.genesis}`,
    `nonce=${fields.nonce}`,
    `coin=${fields.coin}`,
    `to=${fields.to}`,
    `amount_units=${request.amount}`,
    `tx=${tx}`,
    `mainnet_tx=${other.tx}`,
    `mainnet_units=${mainnet.amount}`,
    '',
  ].join('\n');
}

export function writeSnapVector(): void {
  writeFileSync(new URL('snap-vector.txt', FIXTURES), makeSnapVector());
}

export { COINS, encodeTransferBody, hexToBytes };

/**
 * What `call-vector.txt` must contain: two contract calls signed by the browser
 * wallet's code (a space, and a value saved in it), for the Rust chain to
 * decode and check (crates/chain/tests/snap.rs).
 */
export function makeCallVector(spaces: string): string {
  const identity = identityFromSeed(SEED);
  const create = spaceCreateInput('tree house', '<p>hello there</p>', 'console.log(1)', 'p{color:teal}');
  const set = spaceSetInput(7n, 'note', 'hello');
  const one = signBody(identity, 'testnet', VECTOR_GENESIS, 4n, encodeCallBody(spaces, 150_000n, create), { deterministic: true });
  const two = signBody(identity, 'mainnet', VECTOR_GENESIS, 5n, encodeCallBody(spaces, 20_000n, set), { deterministic: true });
  return [
    `address=${identity.address}`,
    `contract=${spaces}`,
    `create_input=${bytesToHex(create)}`,
    `create_tx=${one.tx}`,
    `create_id=${txId(one.tx)}`,
    `set_input=${bytesToHex(set)}`,
    `set_tx=${two.tx}`,
    `set_id=${txId(two.tx)}`,
    `deploy_tx=${signBody(identity, 'testnet', VECTOR_GENESIS, 6n, encodeDeployBody(9n, 50_000n, DEPLOY_CODE, Uint8Array.of(7, 7)), { deterministic: true }).tx}`,
    `callwith_tx=${signBody(identity, 'testnet', VECTOR_GENESIS, 7n, encodeCallWithBody(spaces, 30_000n, [{ coin: 'native', amount: 2_500_000n }], Uint8Array.of(1, 2)), { deterministic: true }).tx}`,
    `contract_message=${bytesToHex(CONTRACT_MESSAGE)}`,
    `contract_signature=${signContractMessage(identity, 'testnet', VECTOR_GENESIS, spaces, CONTRACT_MESSAGE, { deterministic: true })}`,
    '',
  ].join('\n');
}

/** A message a contract would check: an order signed off the chain. */
export const CONTRACT_MESSAGE = new TextEncoder().encode('sell 10 for 100 by slot 900');

/** Code for the deploy vector. Any bytes do: the vector checks how a Deploy is encoded and signed, not whether the program runs. */
export const DEPLOY_CODE = Uint8Array.of(0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00);

export function writeCallVector(spaces: string): void {
  writeFileSync(new URL('call-vector.txt', FIXTURES), makeCallVector(spaces));
}

/**
 * What `fee-vector.txt` must contain: a transfer signed with fee caps (tag 3,
 * domain `qwill/tx/v2`), for the chain to decode and verify
 * (crates/chain/tests/snap.rs).
 */
export function makeFeeVector(): string {
  const identity = identityFromSeed(SEED);
  const request = requestOf({
    network: 'testnet',
    genesis: VECTOR_GENESIS,
    nonce: '9',
    coin: 'native',
    to: `0x${'cd'.repeat(20)}`,
    amount: '1.5',
  });
  const fees = { maxFeePerGas: 250n, tipPerGas: 7n };
  const { tx } = signTransfer(identity, request, { deterministic: true, fees });
  return [
    `address=${identity.address}`,
    `max_fee_per_gas=${fees.maxFeePerGas}`,
    `tip_per_gas=${fees.tipPerGas}`,
    `amount_units=${request.amount}`,
    `tx=${tx}`,
    `id=${txId(tx)}`,
    '',
  ].join('\n');
}

export function writeFeeVector(): void {
  writeFileSync(new URL('fee-vector.txt', FIXTURES), makeFeeVector());
}
