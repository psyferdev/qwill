// Offline tests with a pretend node, and (with QWILL_NODE set to a local
// `qwill devnet --serve`) a real transfer end to end.

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { QwillClient, QwillWallet, RpcError, parseQwl, viemChain } from '../src/index.ts';

/** A fetch that answers JSON-RPC from a table, and counts the calls. */
function fakeNode(answers: Record<string, (params: any[]) => unknown>) {
  const calls: string[] = [];
  const fetcher = (async (_url: string, init: { body: string }) => {
    const { id, method, params } = JSON.parse(init.body);
    calls.push(method);
    const answer = answers[method];
    const body = answer
      ? { jsonrpc: '2.0', id, result: answer(params) }
      : { jsonrpc: '2.0', id, error: { code: -32601, message: `no ${method}` } };
    return new Response(JSON.stringify(body), { status: 200 });
  }) as unknown as typeof fetch;
  return { fetcher, calls };
}

test('amounts come back in QWL units and chain info is asked once', async () => {
  const { fetcher, calls } = fakeNode({
    eth_getBalance: () => `0x${(1_500_000n * 1_000_000_000_000n).toString(16)}`,
    qwill_chainInfo: () => ({ network: 'testnet', genesis: `0x${'ab'.repeat(32)}`, chainId: 71770 }),
  });
  const client = new QwillClient('http://node.test/', fetcher);
  assert.equal(client.url, 'http://node.test/rpc');
  assert.equal(await client.getBalance('0x' + '11'.repeat(20)), 1_500_000n);
  await client.chainInfo();
  const info = await client.chainInfo();
  assert.equal(calls.filter((m) => m === 'qwill_chainInfo').length, 1);
  assert.equal(viemChain(info, 'http://node.test').id, 71770);
  assert.equal(parseQwl('1.5'), 1_500_000n);
});

test('node errors become RpcError with their code', async () => {
  const { fetcher } = fakeNode({});
  const client = new QwillClient('http://node.test/rpc', fetcher);
  await assert.rejects(client.blockNumber(), (e: unknown) => e instanceof RpcError && e.code === -32601);
});

test('a wallet signs with the network, genesis and pending nonce the node gives', async () => {
  let sent = '';
  const { fetcher } = fakeNode({
    qwill_chainInfo: () => ({ network: 'testnet', genesis: `0x${'cd'.repeat(32)}`, chainId: 71770 }),
    eth_getTransactionCount: (p) => {
      assert.equal(p[1], 'pending');
      return '0x7';
    },
    // Base fee 12 and tip 3, in "wei" (x10^12).
    eth_gasPrice: () => `0x${(12n * 1_000_000_000_000n).toString(16)}`,
    eth_maxPriorityFeePerGas: () => `0x${(3n * 1_000_000_000_000n).toString(16)}`,
    eth_sendRawTransaction: (p) => {
      sent = p[0];
      return `0x${'ee'.repeat(32)}`;
    },
    eth_getTransactionReceipt: () => ({
      transactionHash: `0x${'ee'.repeat(32)}`,
      blockNumber: '0x9',
      blockHash: `0x${'01'.repeat(32)}`,
      from: '0x',
      to: null,
      contractAddress: null,
      status: '0x1',
      gasUsed: '0x0',
      logs: [],
    }),
  });
  const wallet = QwillWallet.fromSeed(new Uint8Array(32).fill(3), new QwillClient('http://n', fetcher));
  const { receipt } = await wallet.transfer('0x' + '22'.repeat(20), '0.25');
  assert.equal(receipt.status, 'success');
  // Tag 3 (priced), nonce 7, then max fee 2 x 12 + 3 = 27 and tip 3, all
  // little-endian (`Put::u64`, `Put::u128`).
  const le = (n: number, bytes: number) =>
    Array.from({ length: bytes }, (_, i) => (i === 0 ? n : 0).toString(16).padStart(2, '0')).join('');
  assert.equal(sent.slice(0, 2 + 2 + 16 + 64), `0x03${le(7, 8)}${le(27, 16)}${le(3, 16)}`);
});

const NODE = process.env.QWILL_NODE;

test('end to end: fund a new wallet, send, read it back', { skip: !NODE }, async () => {
  const client = new QwillClient(NODE!);
  const { wallet } = QwillWallet.random(client);
  const tap = await fetch(`${NODE}/api/faucet?to=${wallet.address}`, { method: 'POST' });
  assert.equal(tap.status, 200, await tap.text());
  for (let i = 0; i < 100 && (await wallet.balance()) === 0n; i++) {
    await new Promise((r) => setTimeout(r, 200));
  }
  const before = await wallet.balance();
  assert.ok(before > 0n, 'the faucet paid');
  const to = QwillWallet.random(client).wallet.address;
  const { receipt } = await wallet.transfer(to, '1');
  assert.equal(receipt.status, 'success');
  assert.equal(await client.getBalance(to), 1_000_000n);
  const block = await client.getBlock(receipt.blockNumber);
  assert.ok(block?.transactions.includes(receipt.transactionHash));
});
