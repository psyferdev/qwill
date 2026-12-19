# @qwill/sdk

Qwill from JavaScript and TypeScript: post-quantum (ML-DSA-44) keys,
transactions signed byte for byte as the Rust chain expects, contract calls
and deploys, and a client for a node's Ethereum-style JSON-RPC.

```ts
import { QwillClient, QwillWallet, ContractInput } from '@qwill/sdk'

const client = new QwillClient('https://your-node.example')
const wallet = QwillWallet.fromSeed(seed, client)     // 32-byte seed

await wallet.balance()                                // QWL smallest units (6 decimals)
const { receipt } = await wallet.transfer('0x…', '1.5')

// Contracts: build the input with ContractInput, read with call, write with callContract
const input = new ContractInput().byte(1).bytes(new TextEncoder().encode('hi')).finish()
await client.call('0xcontract…', input)
await wallet.callContract('0xcontract…', input, { value: [{ coin: 'native', amount: 2_500n }] })

const { receipt: made } = await wallet.deploy(elfBytes) // made.contractAddress
await client.getLogs({ address: '0xcontract…', fromBlock: 0n })
```

- Every send asks the node for the chain (`qwill_chainInfo`: network and genesis are in the
  signed bytes) and the pending nonce, signs locally, sends, and waits for the final block.
  The node never sees a key.
- Amounts in this SDK are QWL smallest units as `bigint` (or text like `"1.5"`). The node's
  JSON-RPC shows amounts x10^12 for 18-decimal wallets; the client undoes that.
- For viem or wagmi (reading only: they cannot sign ML-DSA), `viemChain(await client.chainInfo(), url)`
  gives a chain definition.
- The encodings live in `snap/src/qwill.ts`, shared with the MetaMask Snap and the browser
  wallet, and pinned against the Rust chain by `crates/chain/tests/snap.rs`.

```bash
npm install && npm test                          # offline tests
QWILL_NODE=http://127.0.0.1:7878 npm test        # plus a real transfer on a local devnet
npm run build                                    # dist/index.js and type declarations
```
