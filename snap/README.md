# Qwill Snap

A [MetaMask Snap](https://docs.metamask.io/snaps/) that lets MetaMask hold a
Qwill account and sign Qwill transfers.

## Why a Snap

MetaMask signs with secp256k1. A large quantum computer breaks that, and the
Qwill chain refuses accounts that are not post-quantum, so MetaMask cannot sign
a Qwill transaction by itself. The Snap holds an **ML-DSA-44** key instead. It
is made from your MetaMask secret recovery phrase (`snap_getEntropy`), so you
back it up the way you already back up MetaMask, and it never leaves MetaMask.

## What it does

| Request (from a connected site) | Result |
|---|---|
| `qwill_getAddress` | `{ address, publicKey, scheme }`: your Qwill address |
| `qwill_signTransfer { network, genesis, nonce, coin, to, amount }` | shows a confirmation, then `{ tx, sender }`: the signed transaction as hex |

The Snap does not send anything. The front end (`crates/qwill/web/snap.js`)
reads the nonce and genesis id from the node (`GET /api/account`), asks the Snap to sign, and
submits the result (`POST /api/submit`).

- **Every signature needs your approval.** The Snap builds the transaction
  itself from checked fields and shows all of it (network, amount, fee, nonce,
  recipient, the site that asked). It never signs bytes a site hands it.
- Only **transfers** of the native coin are supported. A contract call carries
  bytes a person cannot read on a confirmation screen, so it is not signed.
- `network` and `genesis` (the chain's genesis id, `chain` in the node's
  `/api/account` answer) are part of what is signed. A transaction is valid
  on that one chain only: not on the other network, and not on a testnet
  before or after a reset. The confirmation shows both.

## Run it (development)

Development uses **MetaMask Flask**, the developer build of MetaMask, which
allows `local:` Snaps. Do not use your main MetaMask for this.

```sh
cd snap
npm install
npm test                 # the Snap's logic, and a check against the Rust chain's output
npm run serve            # builds and serves the Snap at http://localhost:8081
# in another terminal, from the repository root:
cargo run --release -p qwill-cli -- devnet --serve
```

Open `http://127.0.0.1:7878/#/accounts`, press **Connect MetaMask**, ask the
faucet, and send. MetaMask asks you to approve the Snap, then each transfer.

## How it is checked

- `npm test` pins an address and two signed transfers made by this code
  (`../crates/chain/tests/fixtures/snap-vector.txt`) and verifies a transfer
  signed by the Rust chain (`rust-vector.txt`).
- `cargo test -p qwill-chain --test snap` decodes the Snap's transactions with
  the real chain code and checks them, including that they are refused on the
  other network.
- To regenerate the Rust-made vector:
  `cargo test -p qwill-chain --test snap -- --ignored make_the_rust_vector`.
  To regenerate the Snap-made one: `UPDATE_VECTORS=1 npm test`.
- **Not tested here:** a real MetaMask. The Snap bundle builds, evaluates in
  the Snaps sandbox, and its manifest validates, and the front end was driven
  with a stand-in MetaMask running this same Snap code. The confirmation
  screen and the install flow have not been seen in MetaMask itself.

## Things to know

- **The Snap id is part of the key.** MetaMask derives the key from your
  recovery phrase *and* the Snap's id. The `local:` development Snap and a
  published `npm:qwill-snap` give different addresses. Do not keep value on a
  development Snap.
- **MetaMask will not list your Qwill balance.** Its account list is for EVM
  and a few other chains; showing other chains needs its non-EVM account
  support (SIP-26, still a draft). Balances show on the Accounts page.
- **Stable MetaMask** only installs published Snaps (`npm:`), shown with a
  warning until the Snap is in MetaMask's directory. Publishing needs an npm
  package named in `snap.manifest.json` and a reviewed build.
- **Review before real value.** The ML-DSA code is `@noble/post-quantum`
  (one library, not audited by us). `npm audit --omit=dev` reports 8 moderate
  advisories, all tracing to `uuid < 11.1.1` pulled in by MetaMask's own SDK
  packages (`uuid` does not appear in the built `dist/bundle.js`), and
  `npm audit` reports more in the build tools. Nothing here has been audited.
- `ENTROPY_SALT` in `src/index.tsx` must never change: it would change every
  user's address.

## Files

| File | What |
|---|---|
| `src/qwill.ts` | keys, addresses, amounts and the exact transaction bytes (mirrors the Rust chain; each constant names its Rust source) |
| `src/index.tsx` | the two requests and the confirmation screen |
| `snap.manifest.json` | permissions: `snap_getEntropy`, `snap_dialog`, and `endowment:rpc` for websites |
| `test/` | tests and the shared fixtures' reader/writer |
