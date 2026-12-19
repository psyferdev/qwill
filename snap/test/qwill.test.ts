import { hexToBytes } from '@noble/hashes/utils.js';
import { ml_dsa44 } from '@noble/post-quantum/ml-dsa.js';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import {
  COINS,
  NETWORKS,
  formatAmount,
  identityFromSeed,
  parseAmount,
  parseTransferParams,
  signTransfer,
  signedBytes,
} from '../src/qwill.ts';
import {
  FIXTURES,
  SEED,
  makeCallVector,
  makeSnapVector,
  readVector,
  requestOf,
  writeCallVector,
  writeSnapVector,
} from './vectors.ts';

/** `spaces_address()` in crates/chain/src/contracts.rs; the Rust test checks this. */
const SPACES = '0xa4448bd9311191843f20ff2c27072ccb947b8dfc';

const CONTEXT = new TextEncoder().encode('pqchain/tx/v0');

test('the committed Snap vector is what this code makes (set UPDATE_VECTORS=1 to rewrite it)', () => {
  if (process.env.UPDATE_VECTORS === '1') {
    writeSnapVector();
  }
  const committed = readFileSync(new URL('snap-vector.txt', FIXTURES), 'utf8');
  assert.equal(committed, makeSnapVector());
});

test('a transaction the Rust chain signed verifies here, so both sides build the same bytes', () => {
  const vector = readVector('rust-vector.txt');
  const identity = identityFromSeed(hexToBytes(vector.seed ?? ''));
  assert.equal(identity.address, vector.address, 'the same seed must give the same address');

  const request = requestOf(vector);
  const tx = hexToBytes(vector.tx ?? '');
  // tag 0, nonce, body (kind 0 + coin + to + u128), then u32 length + wire.
  const bodyLen = 1 + 1 + 20 + 16;
  assert.equal(tx[0], 0);
  const wireLen = new DataView(tx.buffer, tx.byteOffset + 9 + bodyLen, 4).getUint32(0, true);
  const wire = tx.slice(9 + bodyLen + 4);
  assert.equal(wire.length, wireLen);
  assert.equal(wire[0], 2, 'ML-DSA scheme id');
  const publicKey = wire.slice(1, 1 + 1312);
  const signature = wire.slice(1 + 1312);
  assert.deepEqual(publicKey, identity.publicKey);
  assert.equal(
    ml_dsa44.verify(signature, signedBytes(request), publicKey, { context: CONTEXT }),
    true,
    'the Rust signature must verify over the bytes this code builds',
  );
  // And not over the other network's bytes, nor another chain's (QW-11).
  const other = { ...request, network: request.network === 'testnet' ? 'mainnet' : 'testnet' } as const;
  assert.equal(ml_dsa44.verify(signature, signedBytes(other), publicKey, { context: CONTEXT }), false);
  const reset = { ...request, genesis: 'c1'.repeat(32) };
  assert.equal(ml_dsa44.verify(signature, signedBytes(reset), publicKey, { context: CONTEXT }), false);
});

test('a hedged signature differs each time but both verify', () => {
  const identity = identityFromSeed(SEED);
  const request = requestOf({ network: 'testnet', genesis: 'c0'.repeat(32), nonce: '0', coin: 'native', to: `0x${'01'.repeat(20)}`, amount: '5' });
  const a = signTransfer(identity, request);
  const b = signTransfer(identity, request);
  assert.notEqual(a.tx, b.tx);
  assert.equal(a.sender, identity.address);
});

test('amounts are read and shown without floats', () => {
  assert.equal(parseAmount('0.25', 6), 250_000n);
  assert.equal(parseAmount('.5', 6), 500_000n);
  assert.equal(parseAmount('12', 6), 12_000_000n);
  assert.equal(parseAmount('40', 0), 40n);
  assert.equal(parseAmount('0.000001', 6), 1n);
  for (const bad of ['', '.', '0', '0.0', '1e3', '-1', ' 1', '1,5', '0.0000001', 'abc', '١٢']) {
    assert.throws(() => parseAmount(bad, 6), /./u, `"${bad}"`);
  }
  assert.throws(() => parseAmount('1.5', 0), /no decimal/);
  assert.throws(() => parseAmount('9'.repeat(40), 6), /too large/);
  assert.equal(formatAmount(250_000n, 6), '0.25');
  assert.equal(formatAmount(100_000_000n * 1_000_000n, 6), '100,000,000');
  assert.equal(formatAmount(1_000n, 6), '0.001');
  assert.equal(formatAmount(5n, 0), '5');
});

test('what a website sends is checked strictly', () => {
  const good = { network: 'testnet', genesis: 'C0'.repeat(32), nonce: 7, coin: 'native', to: `0x${'AB'.repeat(20)}`, amount: '1.5' };
  const parsed = parseTransferParams(good);
  assert.equal(parsed.nonce, 7n);
  assert.equal(parsed.to, `0x${'ab'.repeat(20)}`, 'addresses are lower-cased');
  assert.equal(parsed.amount, 1_500_000n);
  assert.equal(NETWORKS[parsed.network], 1);
  assert.equal(parsed.genesis, 'c0'.repeat(32), 'the genesis id is lower-cased');
  assert.equal(COINS[parsed.coin].symbol, 'QWL');
  // `coin` may be left out: the native coin is the default.
  const { coin: _, ...withoutCoin } = good;
  assert.equal(parseTransferParams(withoutCoin).coin, 'native');

  const bad: Array<[string, unknown]> = [
    ['not an object', 'x'],
    ['an array', []],
    ['null', null],
    ['unknown network', { ...good, network: 'devnet' }],
    ['unknown coin', { ...good, coin: 'eth' }],
    ['an unknown coin', { ...good, coin: 'gold' }],
    ['short address', { ...good, to: '0x1234' }],
    ['no 0x', { ...good, to: 'ab'.repeat(20) }],
    ['negative nonce', { ...good, nonce: -1 }],
    ['fractional nonce', { ...good, nonce: 1.5 }],
    ['text nonce', { ...good, nonce: 'abc' }],
    ['huge nonce', { ...good, nonce: '18446744073709551616' }],
    ['amount as a number', { ...good, amount: 1.5 }],
    ['extra field', { ...good, gas: 1 }],
    ['missing field', { network: 'testnet' }],
    ['no genesis', { ...good, genesis: undefined }],
    ['short genesis', { ...good, genesis: 'c0'.repeat(31) }],
  ];
  for (const [name, params] of bad) {
    assert.throws(() => parseTransferParams(params), /./u, name);
  }
  // The largest legal nonce is accepted.
  assert.equal(parseTransferParams({ ...good, nonce: '18446744073709551615' }).nonce, 2n ** 64n - 1n);
});

test('the committed call vector is what this code makes (UPDATE_VECTORS=1 rewrites it)', () => {
  if (process.env.UPDATE_VECTORS === '1') {
    writeCallVector(SPACES);
  }
  const committed = readFileSync(new URL('call-vector.txt', FIXTURES), 'utf8');
  assert.equal(committed, makeCallVector(SPACES));
});

test('a Media ADD call is laid out like crates/contracts/src/media.rs reads it', async () => {
  const { mediaAddInput } = await import('../src/qwill.ts');
  const cid = new Uint8Array(36);
  cid.set([0x01, 0x55, 0x12, 0x20]);
  cid.fill(0xab, 4);
  const hex = Buffer.from(mediaAddInput(cid, 3000n, 'image/webp')).toString('hex');
  assert.equal(
    hex,
    '01' + '00000024' + '01551220' + 'ab'.repeat(32) + '0000000000000bb8' + '0000000a' + Buffer.from('image/webp').toString('hex'),
  );
  assert.throws(() => mediaAddInput(cid.slice(1), 1n, 'image/png'), /36 bytes/);
});

test('QW-05: amounts that do not fit are refused, never wrapped', async () => {
  const { encodeTransferBody } = await import('../src/qwill.ts');
  const to = `0x${'11'.repeat(20)}`;
  const body = (amount: bigint) =>
    encodeTransferBody({ network: 'testnet', genesis: 'c0'.repeat(32), nonce: 0n, coin: 'native', to, amount } as never);
  assert.throws(() => body(-1n), /does not fit/);
  assert.throws(() => body(-(1n << 127n)), /does not fit/);
  assert.throws(() => body(1n << 128n), /does not fit/);
  assert.ok(body((1n << 128n) - 1n).length > 0);
  assert.ok(body(1n).length > 0);
});

test('the committed fee vector is what this code makes (UPDATE_VECTORS=1 rewrites it)', async () => {
  const { makeFeeVector, writeFeeVector } = await import('./vectors.ts');
  if (process.env.UPDATE_VECTORS === '1') {
    writeFeeVector();
  }
  const committed = readFileSync(new URL('fee-vector.txt', FIXTURES), 'utf8');
  assert.equal(committed, makeFeeVector());
});

test('fee caps are checked before signing', async () => {
  const { signBody, identityFromSeed } = await import('../src/qwill.ts');
  const identity = identityFromSeed(new Uint8Array(32));
  const body = Uint8Array.of(9);
  assert.throws(
    () => signBody(identity, 'testnet', 'c0'.repeat(32), 0n, body, { fees: { maxFeePerGas: 5n, tipPerGas: 6n } }),
    /tip cannot be above/u,
  );
  assert.throws(
    () => signBody(identity, 'testnet', 'c0'.repeat(32), 0n, body, { fees: { maxFeePerGas: -1n, tipPerGas: 0n } }),
    /fit in 128 bits/u,
  );
});
