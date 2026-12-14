# Qwillscan

The Qwill explorer: blocks, transactions, accounts, holders and contracts, read
live from a Qwill node. Contract pages list the methods from the contract's ABI:
**Read** runs views through the node for free, **Write** sends calls through
Qwill Wallet, and **Events** shows the contract's logs decoded. Transaction pages
decode the call and its events the same way.

Qwillscan keeps no keys and has no server of its own: it is static files that
talk to the node from the visitor's browser.

## Build

```sh
QWILL_NODE_URL=https://your-node.example.org node build.mjs   # → dist/
```

`QWILL_NODE_URL` is the node the site reads by default. Visitors can pick
another under **Settings** or with `?node=https://…`.

The node must allow the site's origin:

```sh
qwill devnet --serve --public … --allow-origin https://qwillscan.example.org
```

(On Railway, set the node service's `ALLOW_ORIGIN` variable.)

## Deploy on Vercel

Import the repository, set **Root Directory** to `qwillscan`, and add the
environment variable `QWILL_NODE_URL`. `vercel.json` builds with
`node build.mjs`, serves `dist/`, and sends every path to `index.html` so links
like `/tx/0x…` work.

## Work on it

```sh
cd qwillscan && node build.mjs && npx serve -s dist
```

The source runs as plain ES modules with no bundler: `src/app.js` (shell and
router), `src/pages.js`, `src/contract.js` (ABI forms and decoding),
`src/abi.js` (the encoding, same as `crates/contracts/src/abi.rs`),
`src/node.js` and `src/wallet.js`.
