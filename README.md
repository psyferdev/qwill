# Qwill

A prototype post-quantum blockchain toolkit in Rust: signature layer, fast
verification engine, forward-secure vote keys, a CLI, and smart contracts
("contracts"). Not audited. Do not use with real funds.

## Commands

Short names for the long ones. Run them as `cargo qwill <command>`, or install
once with `cargo install --path crates/qwill` and type `qwill <command>`.

| Command                          | What it does                                  | Replaces                            |
|----------------------------------|-----------------------------------------------|-------------------------------------|
| `qwill test [FILTER]`            | run every test                                | `cargo test --release --workspace`  |
| `qwill bench [--blake3]`         | run the benchmarks                            | `cargo run --release -p qwill-bench`   |
| `qwill sign MESSAGE [--slot N]`  | sign with your vote key, using up one slot     | (no cargo equivalent)               |
| `qwill rotate [--height N]`      | rotate: new vote key, old one retired + shredded | (no cargo equivalent)            |
| `qwill devnet [--slots N]`       | start a devnet and watch it (`--help` for options) | (no cargo equivalent)          |
| `qwill devnet --serve [--port N]` | the same devnet, with the web front end        | (no cargo equivalent)               |
| `qwill devnet --network mainnet` | rehearse the mainnet rules on this machine (100,000,000 QWL at genesis, no faucet) | (no cargo equivalent) |
| `qwill wallet new\|balance\|faucet\|send` | a real wallet: random key on your machine, signs locally | (no cargo equivalent) |
| `qwill validator new\|show`      | make a validator's keys and its announcement   | (no cargo equivalent)               |
| `qwill genesis check FILE`       | check a genesis file without starting a chain  | (no cargo equivalent)               |
| `qwill runtime info\|propose\|approve` | see the on-chain runtime and vote on upgrades | (no cargo equivalent)          |
| `qwill contract new\|build\|deploy\|call\|…` | write, build, deploy and use contracts (`--help` for all) | (no cargo equivalent) |
| `qwill contract publish CONTRACT [DIR]` | put a contract's source on the chain, after checking it rebuilds to the deployed code | (no cargo equivalent) |
| `qwill contract verify CONTRACT [--attest]` | rebuild a published source here; `--attest` records the result on chain | (no cargo equivalent) |

`qwill devnet` is the quickest way to see everything working: validators vote
with one-time keys, rotate them on-chain, run a demo token contract, and are paid
by how useful they were. Try `qwill devnet --slots 0` to let it run until you
press Ctrl-C.

`qwill devnet --serve` runs the same devnet and serves a web front end on
`http://127.0.0.1:7878` (it prints the address; `--port 0` picks a free port;
`--pace MS` sets the slot speed). It has pages for the live validator set, earnings, accounts and
wallets (with a faucet on the testnet), a MetaMask connection (via the Snap in `snap/`), the demo token contract, vote-key lanes, and an epoch bar showing where the chain is in its current epoch.
By default it binds to localhost only, and the devnet keys are public, so treat it as a
toy (see *Running a public node* below for the other mode). Everything is plain HTML, CSS and JavaScript in `crates/qwill/web/`, with
no build step and no CDN; the files are baked into the binary, so rebuild after
editing them.

Keys live in `$QWILL_HOME` (default `~/.qwill`). Add `--data DIR` to keep the
chain between restarts (see below). Lint check:
`cargo clippy --release --workspace --all-targets -- -D warnings`.

## Running a public node

```sh
qwill devnet --serve --public --data ./qwill-data --host 0.0.0.0 \
  --allow-origin https://your-site.example --public-url https://node.example
```

- `--data DIR` keeps a journal (`DIR/journal.log`) of every input the node
  accepted, so the chain survives a restart. Every 1,000 slots
  (`--snapshot-every N`) the node also saves its whole state
  (`DIR/snapshot.bin`, with a copy of the explorer index) and starts from the
  newest save plus the journal lines after it, so start-up time no longer
  grows with the chain. A save is used only if the journal still begins with
  the lines it covers; otherwise the whole journal is replayed, as before.
  Node-signed transactions are signed deterministically, so a replay gives
  every block and transaction the id it had.
- **Snapshots for anyone:** `GET /api/snapshot` serves the chain's state at
  the last save (public: no keys in it), `GET /api/snapshot/info` says which
  slot and root. `qwill snapshot fetch --node URL` downloads one, rebuilds the
  chain from it, checks that it adds up to its state root and that the block
  at that slot names that root, and saves it; `qwill snapshot verify FILE
  --root HASH` checks one against a root you trust.
- `--public` (needs `--data`) makes the validator and faucet keys from a secret
  in `DIR/secret.key` instead of public names, refuses every endpoint where the
  node would sign for someone, limits the faucet to one tap per IP every 30
  minutes (`--trust-proxy` reads the last `X-Forwarded-For` entry), and
  defaults to 4 s slots. People sign in their browser instead.
- `--allow-origin` lets a separate website (such as Qwillscan) call the API.
  `--public-url` is the address Spaces use in their CSP.

## Running validators on separate machines

`qwill node` runs one validator (or a follower) per machine, over Qwill's own post-quantum network (`crates/net`): an ML-KEM-768 key exchange and ML-DSA node identities, then ChaCha20-Poly1305 frames with fresh keys per connection.

```bash
# on each machine: make its keys; note the node id and the founder line
qwill node init --home ~/qwill-node --name alice

# one shared genesis file (chain.genesis): every founder line, and when slot 0 starts
#   network testnet
#   founder 01000000...   one per validator, from `qwill node init`
#   start 1797800000000   milliseconds since 1970: the same for everyone
grep -v ^start chain.genesis > check.genesis && qwill genesis check check.genesis

# on each machine (port 7880 open), all pointing at one known node
qwill node run --home ~/qwill-node --genesis chain.genesis \
  --listen 0.0.0.0:7880 --advertise THIS-HOST:7880 \
  --peer 0xNODEID@first-host:7880
```

Nodes learn each other's addresses from the first one (peer exchange), so one `--peer` is enough. A `--peer` with an id must prove it is that node. Each prints one line per final block. A restarted node checks its stored blocks again, moves its vote key past the current slot (so it never votes twice) and catches up from its peers. `--follower` follows without voting.

How it agrees (`crates/net/src/engine.rs`): each slot's leader proposes on the last final block, validators check it (place, state root, time) and vote, and a quorum makes it final on every node that sees the votes. A block carries the votes that made its parent final (`last_commit`), and the parent's slot is paid to exactly those voters, so every node reaches the same state whichever quorum it saw first. A vote key signs once per slot, so a slot has one round: a validator that voted for a block not yet final votes for nothing that skips it for 4 slots, which is safe as long as votes reach everyone within that time. Not yet in `qwill node`: the HTTP API and explorer (`qwill devnet --serve` has them) and snapshots.

## Ethereum JSON-RPC

A serving node answers Ethereum-style JSON-RPC at `POST /rpc`, from any site, so viem, ethers, cast and indexers can read the chain:

```js
import { createPublicClient, http, defineChain } from 'viem'
const qwill = defineChain({ id: 71770, name: 'Qwill testnet',
  nativeCurrency: { name: 'Qwill', symbol: 'QWL', decimals: 18 },
  rpcUrls: { default: { http: ['https://YOUR-NODE/rpc'] } } })
const client = createPublicClient({ chain: qwill, transport: http() })
await client.getBlock({ includeTransactions: true })
```

Supported: `eth_chainId` (7177 mainnet, 71770 testnet), `eth_blockNumber`, `eth_getBlockByNumber`/`ByHash`, transaction counts, `eth_getTransactionByHash`, `eth_getTransactionReceipt`, `eth_getBalance`, `eth_getTransactionCount`, `eth_getCode`, `eth_getStorageAt`, `eth_call`, `eth_estimateGas`, `eth_getLogs`, `eth_gasPrice`, `eth_maxPriorityFeePerGas`, `eth_feeHistory`, `eth_sendRawTransaction`, and the usual `net_`/`web3_` calls. Batches work. Where it differs (`crates/qwill/src/node/rpc.rs`):

- Block numbers are slots; a skipped slot has no block (`null`). Every block is final.
- Amounts are shown ×10¹² so wallets, which assume 18 decimals, display QWL correctly (QWL has 6).
- State is current only: an older block number in `eth_getBalance` and friends is refused (`qwill proof` proves current values).
- No EVM, no RLP, no secp256k1: `eth_getCode` returns a RISC-V ELF (`0xfe` for built-ins), `eth_call`'s `data` is a Qwill call input, and `eth_sendRawTransaction` takes a signed Qwill transaction. Only `Log` events appear in logs.
- On a public node, `eth_call` and `eth_estimateGas` share the per-visitor simulation budget.
- Fees are EIP-1559-shaped: blocks carry a real `baseFeePerGas`, `eth_gasPrice` is the next block's base fee, `eth_feeHistory` has real base fees and tips. A transaction's `gas` and its receipt's `gasUsed` count the units it paid for, so `gasUsed × effectiveGasPrice` is the fee.

To sign and send from JavaScript, use the SDK in `sdk/` (`@qwill/sdk`): `QwillWallet.fromSeed(seed, new QwillClient(url)).transfer(to, '1.5')`, contract calls and deploys, logs, receipts. It signs ML-DSA locally with fee caps (twice the base fee plus the suggested tip, unless you pass `fees`) and talks to `/rpc` (`qwill_chainInfo` gives it the network and genesis it signs for).

## Docs and the explorer

`docs/decisions/` holds the design records: why execution is RV64IM with a
STARK prover (`0001`), and why the runtime lives on chain (`0002`). Each crate
also has dev notes at the top of its files (see *Layout*).

`qwillscan/` is the block explorer: a static site that reads any public node
(`cd qwillscan && node build.mjs` writes `qwillscan/dist`; see its README).
It covers blocks, transactions (with their events and internal calls),
accounts, tokens (with a create-a-token page for the built-in `Tokens`
factory), NFT collections, their tokens and owners (with a create-a-collection
page for the built-in `Collections` factory), validators, epochs, skipped
slots, charts, a fee tracker, pending transactions, and contracts with their
published source.

**Verified contracts.** The chain never builds anything. `qwill contract
publish` stores a contract's source in the built-in `Sources` contract (only
after a local rebuild gives the deployed code hash); anyone can then run
`qwill contract verify CONTRACT --attest` to rebuild it on their own machine
with the pinned toolchain and record what their build hashed to. The explorer
shows the source and who reproduced it. A Rust build runs the crate's build
scripts and macros, so rebuild sources you don't trust in a container. A
published crate must depend on things others can fetch: a crates.io version,
or a git dependency pinned to a commit (`qwill contract new` points at the
local SDK; `publish` says how to switch).

## Showcase

- **[Coven](https://github.com/psyferdev/coven)**: a live post-quantum chain
  built from the same building blocks (ML-DSA identity keys, hash-based
  one-time vote keys, bonded seats, a wallet extension and a MetaMask Snap),
  with its own explorer at [covenscan.vercel.app](https://covenscan.vercel.app).

## Layout

```text
crates/
├── crypto/        qwill-crypto    signature schemes, wire format, verification engine
├── votes/         qwill-votes     forward-secure, one-signature-per-slot vote keys
├── contracts/        qwill-contracts smart contracts + OpenZeppelin-style library
├── rv/            qwill-rv     the RV64IM interpreter: deterministic, gas-metered, no unsafe
├── runtime-api/   qwill-runtime-api  the node ↔ runtime interface (calls, methods, messages; no_std)
├── vm/            qwill-vm     runs contracts compiled to RISC-V (on qwill-rv), with gas
├── chain/         qwill-chain  addresses, contract registry, vote-key registry, blocks, rewards, devnet
│   └── runtime/   qwill-runtime.elf, the genesis runtime (built from runtime/)
├── qwill/         qwill-cli    the `qwill` command
│   ├── src/node/  the web server (std only; one thread owns the chain)
│   └── web/       the front end (ES modules, shaders, fonts)
└── bench/         qwill-bench     benchmarks (`qwill bench`)
runtime/                        the chain's runtime: fees, transfers, rewards (RV64IM, own workspace)
guests/
├── managed-token/              ManagedToken compiled for the VM (its own workspace)
└── tip-jar/                    a #[contract] example; the `qwill contract new` template
```

Each crate has dev notes at the top of its files. Start with:

| To understand...        | Read                                              |
|-------------------------|---------------------------------------------------|
| smart contracts         | `crates/contracts/src/lib.rs`, then `managed_token.rs` |
| the VM                  | `crates/vm/src/lib.rs` (the interface), then `host.rs` |
| the chain               | `crates/chain/src/lib.rs` (a reading map), then `chain.rs` |
| how validators get paid | `crates/chain/src/rewards.rs`                     |
| the devnet and its log  | `crates/chain/src/devnet.rs`, `crates/qwill/src/log.rs` |
| seats and bonds         | `crates/chain/src/seats.rs`                       |
| the two networks, supply and halving | `crates/chain/src/network.rs`, then `settings.rs` |
| fees                    | `crates/chain/src/fees.rs`                        |
| the runtime and upgrades | `docs/decisions/0002-runtime.md`, then `crates/chain/src/runtime.rs` and `runtime/src/main.rs` |
| genesis files           | `crates/chain/src/genesis.rs`, `crates/qwill/src/genesis.rs` |
| a wallet you hold yourself | `crates/qwill/src/wallet.rs`, and `Tx::decode` / `Devnet::submit_raw` in the chain |
| MetaMask                | `snap/` (`snap/README.md`), `crates/qwill/web/snap.js` |
| epochs (time)           | `crates/chain/src/seats.rs` (`epoch_of`, `is_epoch_start`), `settings.rs` |
| the web server          | `crates/qwill/src/node/mod.rs`, then `state.rs` (what the page sees) and `actions.rs` (what it can do) |
| the front end           | `crates/qwill/web/app.js` (pages and routing), then one file per page |
| vote keys               | `crates/votes/src/lib.rs`                         |
| the CLI                 | `crates/qwill/src/main.rs`                        |
| signature schemes       | `crates/crypto/src/scheme.rs`                     |

## Common edits

| I want to...                         | Edit                                                        |
|--------------------------------------|-------------------------------------------------------------|
| Add a CLI command                    | New file in `crates/qwill/src/`, one line in `main.rs` (steps in its header) |
| Write a contract                        | Copy `crates/contracts/src/managed_token.rs`; the `Counter` in `lib.rs` is the smallest one |
| Add a reusable contract module          | New file next to `pausable.rs`, a storage label of its own, `_unchecked` suffix on anything that skips permission checks |
| Change gas prices                    | Constants in `crates/contracts/src/gas.rs`                     |
| Change VM limits (memory, sizes)     | `crates/vm/src/settings.rs`                                 |
| Run a contract in the VM                | Copy `guests/managed-token`, change the one line in `src/lib.rs`, build it (below) |
| Add a VM import                      | `IMPORTS` and `linker` in `crates/vm/src/host.rs`, `guest.rs` in contracts, the table in `crates/vm/src/lib.rs` |
| Change address length                | `ADDRESS_LEN` in `crates/contracts/src/types.rs`               |
| Rename the reward coin               | `COIN_NAME` / `COIN_SYMBOL` in `crates/chain/src/settings.rs` (display only) |
| Change what a validator earns for    | The runtime (`runtime/src/main.rs`): a live chain changes it by upgrade vote. Keep `POINTS_*`, `REWARD_PER_SEAT`, `MAINNET_*` in `settings.rs` in step (clients and a test read them) |
| Change what a transaction costs      | The runtime (`runtime/src/main.rs`), then `runtime/build.sh`. Keep `FEE_*` in `settings.rs` and `fees.rs` in step (`tests/runtime.rs` checks) |
| Upgrade a running chain's rules      | Raise `SPEC_VERSION` in `runtime/src/main.rs`, build, `qwill runtime propose FILE`, validators run `qwill runtime approve HASH` |
| Change the mainnet supply or split   | `MAINNET_SUPPLY` and `MAINNET_ALLOCATION` in `settings.rs` (a genesis file must still total the supply exactly) |
| Change finality, rotation timing     | `QUORUM_*`, `MIN_ACTIVATION_DELAY`, `MAX_KEYS_KEPT` in `crates/chain/src/settings.rs` |
| Change the demo traffic or flaky validator | Settings at the top of `crates/chain/src/devnet.rs`   |
| Change how the log looks             | `crates/qwill/src/log.rs` (formatting only; the chain never prints) |
| Change the length of an epoch      | `SLOTS_PER_EPOCH` in `crates/chain/src/settings.rs` (it is also how often the validator set can change, and when upgrades land) |
| Change the seat bond, seat count, or unbonding time | `SEAT_BOND` (testnet) and `MAINNET_SEAT_BOND` (it follows the reward), `MIN_SEATS`, `MAX_SEATS`, `UNBOND_DAYS`, `SLOT_SECONDS` in `crates/chain/src/settings.rs` |
| Add or change a front-end page       | One file in `crates/qwill/web/` exporting `title`, `lede`, `mount`, `update`; add it to the `PAGES` list in `app.js` (the sidebar is built from that list) |
| Change colours, fonts, spacing       | The variables at the top of `crates/qwill/web/style.css`    |
| Change the faucet or wallet limits   | `FAUCET_*` constants at the top of `crates/chain/src/devnet.rs` (the faucet is a wallet with its own stock; it is testnet only) |
| Change vote-key size or default      | `DEFAULT_HEIGHT` in `crates/qwill/src/rotate.rs`              |
| Hash vote keys with BLAKE3           | `--features blake3` on `qwill-votes`; `qwill bench --blake3` benchmarks it |
| Add a signature scheme               | Copy `schemes/slh_dsa.rs`, add an id in `schemes/mod.rs`, add one line to `SCHEMES` in `lib.rs` |
| Switch the ML-DSA backend            | `DEFAULT_BACKEND` in `schemes/ml_dsa/mod.rs`                |
| Resize the verification caches       | `Config` in `crates/crypto/src/verifier.rs`                 |
| Change benchmark size or schemes     | Settings at the top of `crates/bench/src/main.rs`           |

New signature schemes are picked up automatically by the tests and the benchmark.

## Things to know

- **Naming:** the command and chain are Qwill. The crates.io name `qwill` is already taken (an unrelated Claude Code tool), and several crypto projects already use the name Qwill. Nothing here is published (`publish = false`), so only a future release or trademark question is affected. The CLI package is `qwill-cli` so it never clashes; the binary is still `qwill`.
- **Contracts run two ways.** Natively (Rust compiled into the node) and in the VM (the same Rust compiled to RISC-V, RV64IM, and uploaded). Contract code is identical; `Context` is the boundary. See the end of `crates/contracts/src/lib.rs` for what is still missing (contract-to-contract calls). The registry and real addresses now live in `qwill-chain`.
- **The runtime is on chain.** Fees, nonces, transfers and block rewards are decided by an RV64IM program kept in chain state (`runtime/`, 18.5 KB), run by the node on `qwill-rv` for every transaction and every final block. The node keeps signatures, consensus, seats, the contract VM and the upgrade vote. A validator with a live vote key proposes a new runtime (`ProposeRuntime`); it must pass a smoke test on throwaway state first. When more than two thirds of the validators with live vote keys approve, it takes over at the first epoch start at least one full epoch later, with no node upgrade and no fork. An unapproved proposal lapses after two epochs. The node undoes a runtime's writes if it crashes and refuses any call that creates coins without raising total issuance. Details and trade-offs: `docs/decisions/0002-runtime.md`.
- **The chain layer** (`qwill-chain`) is a state machine plus a devnet that runs entirely in one process, and `qwill node` runs it across machines (see "Running validators on separate machines"). Real: every signature, vote check, rotation, contract call and reward. Not built: leader selection by randomness, vesting, and governance beyond runtime upgrades. One native coin, QWL (6 decimals; name and symbol in `settings.rs`): it pays fees, rewards validators and backs seat bonds. Mainnet starts with exactly 100,000,000 at genesis; after that only validator rewards create coins. Voting is one account, one vote, however many nodes it runs: a vote names its voter, and a vote key can belong to only one account. The numbers are in `settings.rs` and are placeholders.
- **Epochs** are the chain's calendar: one epoch is `SLOTS_PER_EPOCH` (2,664) slots, about three hours at 4 s slots, counted from slot 0 (slots 0 to 2,663 are epoch 1). It is plain integer arithmetic on the slot number, so every node agrees. Two rules depend on it: the validator set changes only at an epoch start (see seats), and an approved runtime takes over at one. The log prints an `EPOCH` line at each start, and the front end shows a progress bar.
- **The front end** is dark only. In the default mode the server accepts only localhost `Host` and `Origin` headers and has no login: anyone who can reach the port can use the faucet and send as any devnet account. In `--public` mode it signs for nobody. Validators past the eighth share one neutral colour.
- **Seats and bonds** (`crates/chain/src/seats.rs`): a seat is one account's vote and costs a fixed bond (`SEAT_BOND` = 200 QWL, locked, not spent). The validator set changes only at an epoch start: a new seat's first vote key must go live on one, and a seat that asks to leave stops voting at the next one. After that its bond stays locked for `UNBOND_DAYS` (3), the window in which evidence of misbehaviour can still take part of it (see slashing, below). Days become epochs through `SLOT_SECONDS` (a target of 4 s, never read by the chain at run time), so 3 days is 25 epochs (`UNBOND_EPOCHS`). A devnet can use a shorter one so a leave can be watched: `qwill devnet --serve --unbond-epochs 1` (0 = instant). The validator set holds `MIN_SEATS` (4) to `MAX_SEATS` (100) seats; a seat that has stopped voting no longer counts against the cap, but its account cannot apply again until the bond is released. Nobody can leave a default 4-validator devnet until someone joins. On the testnet, genesis validators get their bond minted at genesis; on mainnet it is locked out of their own allocation, so the supply is exactly what genesis says. The bond is 200 QWL on the testnet and 47,304 QWL on mainnet (one year of the first reward, so the first year's yield is 100% and halves every two years; see below). Weaknesses: the chain enforces one vote per ACCOUNT, not per person; nothing on-chain says who anyone is, so one party can hold many accounts, each with its own seat and bond (in practice one bond, one vote). On the testnet the reward (1 QWL per seat per slot) pays back a bond quickly on purpose, so seats are cheap to try; mainnet's is in proportion.
- **Slashing** (`crates/chain/src/slashing.rs`): two votes from one seat for two different blocks in one slot are evidence anyone can send (`POST /api/submit`, as a transaction; it needs no signature of its own and pays no fee). The seat loses 10% of its bond and stops voting at the next epoch start; 10% of what is taken goes to the proposer of the block that carries the evidence (unsigned evidence can be copied, so naming a finder would only reward the fastest copier) and the rest is burned. If more than a third of the seats are caught within one unbonding window, which is the only way to break finality, each of them loses the rest of its bond, all burned. A slashed bond stays locked at least one epoch, even on a devnet with no unbonding, so correlated evidence can still reach it. Being down is never slashed, it just earns less. The numbers are in `settings.rs`. To watch one on a local devnet: `POST /api/double-vote?validator=bob` (a public node refuses it), then open Qwillscan's Slashes page.
- **Two networks** (`network.rs`). The testnet is play money with a faucet. Mainnet has no faucet and a genesis with exactly 100,000,000 QWL (6 decimals) split 45% community, 25% treasury, 15% founders, 15% ecosystem (`MAINNET_ALLOCATION`). **Allocations are liquid at genesis: vesting is not built.** Transactions and vote-key announcements are signed for one chain: the network id and the genesis id are in the signed bytes, so nothing signed on the testnet, a rehearsal or a reset chain is valid on another. Founder announcements in a genesis file name the network only (the genesis id does not exist yet), and a running chain refuses them. `qwill devnet --network mainnet` is a rehearsal on one machine with public keys, not a live chain.
- **NFTs** (`crates/contracts/src/nft.rs`, `editions.rs`, `collections.rs`): two built-in collection codes and a factory. `Nft` is one-of-a-kind tokens like ERC-721 (owner, per-token approval, operators, burn, a URI per token); `Editions` is tokens in copies like ERC-1155 (create an edition with its URI, mint copies, batch transfers, operators). `Collections` at `collections_address()` makes either in one call, with the caller as admin and first minter. Tokens are numbered from 1 and URIs never change once set. Unlike Ethereum there are no "safe" transfers with receiver callbacks: check a contract can send a token on before sending it one. The explorer finds collections by their events (`NftTransfer`, `EditionTransfer`, `UriSet`) and lists factory-made ones from the moment they exist. JSON-RPC logs don't carry these events yet (they are not `Log` events); read them from the explorer API (`/api/explorer/nfts`, `collection`, `nft`, `nft_transfers`).
- **Fees** (`fees.rs`) work like EIP-1559. A transaction pays for *units*: 100 for being a transaction, plus the gas it used, plus one per byte of deployed code (`Leave` and key announcements are free). Each block has a base fee per unit, at least 10 smallest units (the floor: a transfer then costs 0.001 QWL). It moves by up to an eighth each block toward keeping blocks half full (by gas or by count, whichever is fuller), up to 10,000 times the floor. A transaction signs a max fee and a tip per unit (tag 3, `FeeCaps`) and pays `min(max fee, base fee + tip)`: the floor part goes to the validators, split by utility points like the reward; the part of the base fee above the floor is burned; the tip goes to the block's proposer. A sender must hold the most a transaction could cost (gas LIMIT at the max fee) or it is refused before using its transaction number; the unused part is refunded. A transaction whose max fee is below the base fee waits in the pool until the fee comes down. Older transactions without caps (tag 0) still work: they pay the floor with no tip. Proposers take higher tips first. The base fee is in the state root and in snapshots.
- **Real wallets** (`qwill wallet`): the key is a random seed in `$QWILL_HOME/wallets/NAME/seed.bin` (0600, **not encrypted, no recovery phrase yet**), the transaction is signed in the CLI, and the node only checks it (`POST /api/submit`, `Devnet::submit_raw`). You name the network (`--network`, testnet by default) and the node must agree, so a node cannot get you to sign for the other one. The front end also has a real **browser wallet**: an ML-DSA key made in the browser, stored encrypted (PBKDF2 600k + AES-GCM) in localStorage, unlocked into memory, locked after 30 idle minutes, and every signature shown in a confirm dialog first. Its code is the Snap's (`snap/src/qwill.ts`, bundled by `npm run build:web` into `web/vendor/qwill-core.js`), checked against the chain by shared test vectors. The node-signed devnet accounts are still there on a local node: never put value behind them.

- **Streams** (built-in contract, `crates/contracts/src/streams.rs`): permanent `@names` (3–20 characters; shorter costs more gas: 500k/200k/80k/20k), editable profiles, posts up to 500 bytes with replies and likes. **Posts are permanent.**
- **Media** (built-in contract, `crates/contracts/src/media.rs`; node store in `crates/qwill/src/node/media.rs`): pictures, video and sound are shrunk in the browser (WebP; AV1/VP9 + Opus in WebM via WebCodecs and the vendored Mediabunny, MPL-2.0), paid for by CID (CIDv1 raw sha2-256; 25 gas per KiB, 32 MiB max) and uploaded beside the chain. With `--ipfs URL` files up to 1 MiB are pinned to an IPFS daemon and not kept by the node; `--ipfs-gateway` lets pages fall back to a public gateway. The IPFS client is tested against a stand-in for Kubo, not a real daemon. See `docs/devs/07-media-and-ipfs.md`.
- **Spaces** (built-in contract, `crates/contracts/src/spaces.rs`): small websites (HTML + JS + CSS, up to 128 KB) served from the chain in a sandbox, with a live preview editor, templates, `window.qwill` for reading the chain, paying (each payment confirmed by the visitor) and calling a linked contract. See `docs/devs/02-build-a-space.md`.
- **MetaMask** (`snap/`): MetaMask signs secp256k1, which a quantum computer breaks and which Qwill refuses, so it cannot sign Qwill transactions by itself. The Snap holds an ML-DSA key derived from your MetaMask recovery phrase and signs transfers you approve in MetaMask; the front end submits them. MetaMask does not show Qwill balances in its own UI (that needs MetaMask's non-EVM account support, a draft proposal), so balances show on the Accounts page. Tested here: the Snap's code against the real chain (`crates/chain/tests/snap.rs`) and the front end against a stand-in MetaMask. **Not tested in a real MetaMask.** See `snap/README.md`.

- **Rewards by utility:** each final slot creates `reward per seat x seats that could vote` new coins and splits it by points (vote 10, propose 20, +2 per transaction carried), plus the floor part of the slot's fees. A validator that is absent earns nothing that slot. On mainnet the per-seat reward starts at 0.006 QWL (about 4.7% of supply a year with 100 seats) and halves every two years. Only other accounts' fee-paying transactions earn points, at most 10 per block, so padding a block is worth little. One validator is one vote (decided).
- **Devnet keys come from names** (`alice` always gets the same keys) so addresses are stable between runs. Those keys are public knowledge; never put value behind them.
- **Addresses are 20 bytes.** Finding a second key for an existing address takes about 2^80 steps with Grover's search, below the 128-bit target of the signature schemes. Set `ADDRESS_LEN` to 32 for the full margin before anything real depends on it (see `crates/chain/src/address.rs`).
- **`qwill rotate` does not announce keys on-chain yet.** The chain side exists and `qwill devnet` shows validators rotating through it, but the CLI key files and the devnet validators are separate.
- **The VM** (`qwill-vm`) runs RV64IM programs on `qwill-rv`, our own interpreter (no dependencies, no `unsafe`, passes the official riscv-tests rv64ui/rv64um suites). One gas pool is shared by instructions and storage. Programs that ask for compressed instructions, floats, or writable code are refused at load; code is never writable and data never executable; the stack has a guard page. Every call gets a fresh machine. Contracts talk to the chain with 23 numbered `ecall`s (`crates/contracts/src/syscall.rs`). Gas prices and limits are placeholders until benchmarked. Why RISC-V: `docs/decisions/0001-execution-and-proofs.md`.
- **Building a contract** targets `riscv64im-unknown-none-elf`. Stable Rust ships no prebuilt core library for it, so each contract crate pins a nightly toolchain (`rust-toolchain.toml`, with `rust-src`) and builds `core`/`alloc` from source (`.cargo/config.toml`). `qwill contract new NAME` writes all of that; `qwill contract build` (or plain `cargo build --release` in the contract's folder) produces the ELF. Builds are reproducible: the same source gives the same bytes, so anyone can check a deployed code hash. The main workspace stays on stable Rust: the test contracts are committed as built ELF files (`crates/vm/tests/fixtures`, rebuilt by `crates/vm/fixtures/build.sh`).

- **The compiled guest runs.** `ManagedToken` built for RV64IM is about 16 KB and passes the parity tests (same results, events and state as the native contract after every call). `crates/chain/tests/deploy.rs` deploys it by transaction and transfers through it; `composable_vm.rs` has a RISC-V contract calling a native one and another RISC-V one, with coins. A contract is put on the chain by a `Deploy` transaction (`Body::Deploy`); it pays a fee (base plus gas plus code size).

- **Vote keys:** a custom instantiation of FIPS 205-style hash-based signatures with no official test vectors. It needs review by a cryptographer before it guards anything. The seal/burn CLI uses a file lock so two processes cannot sign the same slot, but a vote key copied to a second machine can still double-sign. Run each key in one place.
- **Shredding** a retired secret is best effort on SSDs and copy-on-write filesystems. The real protection is the chain no longer accepting the old public key.
- **FN-DSA (Falcon):** FIPS 206 is not final, so keys and signatures may not match the finished standard.
- **libcrux:** keep `libcrux-ml-dsa` at 0.0.9 or newer (earlier AVX2 code had RUSTSEC-2026-0126).
- **Verified cache:** assumes `CTX` never changes while a node runs. Bump `CTX` only with a restart.
- **Benchmarks:** wall-clock means on a shared 2-vCPU cloud box. Compare runs on the same machine, and rerun on yours.
