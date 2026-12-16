// MetaMask, through the Qwill Snap.
//
// The Snap holds a post-quantum (ML-DSA) Qwill key made from the user's
// MetaMask recovery phrase, shows every transfer for approval, and returns it
// signed. This page then hands the signed bytes to the node. The node never
// sees a key, and neither does this page.
//
// Dev notes:
// - **MetaMask cannot sign Qwill transactions by itself.** It signs
//   secp256k1; Qwill accounts are ML-DSA (a quantum computer would break
//   secp256k1, and the chain refuses such accounts). The Snap is what makes
//   MetaMask able to hold a Qwill key at all.
// - **Where the account shows up:** on this page, not in MetaMask's own
//   account list or balances. Showing non-EVM accounts there needs MetaMask's
//   non-EVM account support (SIP-26), which is still a draft.
// - The Snap id is `local:http://localhost:8081` while developing (MetaMask
//   Flask only; run `npm run serve` in `snap/`). A published Snap is
//   `npm:qwill-snap`. The two give DIFFERENT addresses: MetaMask derives the
//   key from the recovery phrase AND the Snap id. Set another id with
//   `localStorage.qwillSnapId` in the browser console.
// - Amounts go to the Snap the way a person writes them (`0.25`), and the
//   Snap parses them itself, so the approval screen and the signature agree.

import { url } from "./endpoint.js";

const DEFAULT_SNAP_ID = "local:http://localhost:8081";
const KEY = "qwillSnapId";

export function snapId() {
  try {
    return localStorage.getItem(KEY) || DEFAULT_SNAP_ID;
  } catch {
    return DEFAULT_SNAP_ID; // storage can be blocked; the default still works
  }
}

export const hasMetaMask = () => typeof window.ethereum?.request === "function";

function invoke(method, params) {
  return window.ethereum.request({
    method: "wallet_invokeSnap",
    params: { snapId: snapId(), request: { method, params } },
  });
}

/** Asks MetaMask to connect this site to the Snap (installing it if needed). Returns the address. */
export async function connect() {
  if (!hasMetaMask()) throw new Error("MetaMask was not found in this browser.");
  await window.ethereum.request({ method: "wallet_requestSnaps", params: { [snapId()]: {} } });
  return (await invoke("qwill_getAddress")).address;
}

/** The address, if this site is already connected (no prompt on a connected site). */
export async function connectedAddress() {
  if (!hasMetaMask()) return null;
  try {
    const installed = await window.ethereum.request({ method: "wallet_getSnaps" });
    if (!installed || !installed[snapId()]) return null;
    return (await invoke("qwill_getAddress")).address;
  } catch {
    return null;
  }
}

async function getJson(path) {
  const response = await fetch(url(path));
  const body = await response.json().catch(() => ({}));
  if (!response.ok || body.ok === false) throw new Error(body.error || `The node answered ${response.status}`);
  return body;
}

/** Balances, the next transaction number and the network, from the node. */
export const account = (address) => getJson(`/api/account?address=${encodeURIComponent(address)}`);

/**
 * Asks the Snap to sign a transfer (the user approves in MetaMask), then
 * submits it. `amount` is text in whole coins, such as "0.25".
 */
export async function send({ address, to, amount }) {
  const info = await account(address);
  const signed = await invoke("qwill_signTransfer", {
    network: info.network,
    genesis: info.chain,
    nonce: String(info.nonce),
    to,
    amount,
  });
  const response = await fetch(url("/api/submit"), { method: "POST", body: signed.tx });
  const body = await response.json().catch(() => ({}));
  if (!response.ok || body.ok === false) throw new Error(body.error || `The node answered ${response.status}`);
  return body;
}

/** The testnet faucet, for any address. */
export async function faucet(address) {
  const response = await fetch(url(`/api/faucet?to=${encodeURIComponent(address)}`), { method: "POST" });
  const body = await response.json().catch(() => ({}));
  if (!response.ok || body.ok === false) throw new Error(body.error || `The node answered ${response.status}`);
  return body;
}
