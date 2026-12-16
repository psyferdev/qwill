// The app's wallet: Qwill Wallet, the browser extension.
//
// This page holds no keys. Everything that needs a signature goes to the
// extension through `window.qwill` (wallet-extension/src/inpage.ts), which
// builds the transaction itself, shows the person what it does, and signs only
// if they approve. Without the extension, the app still reads the chain, and on
// a local devnet the node can sign for its own demo accounts.
//
// The surface the rest of the app uses (accounts, send, call, deploy,
// onChange) is the same as the old in-page wallet's, so callers did not change.

import * as core from "./vendor/qwill-core.js";

const listeners = new Set();
let connected = [];

const provider = () => (typeof window !== "undefined" && window.qwill?.isQwill ? window.qwill : null);

function notify() {
  for (const fn of listeners) fn();
}

/** Whether Qwill Wallet is installed in this browser. */
export const installed = () => Boolean(provider());
export const hasVault = installed;
/** "Locked" here means: not connected to this site yet. */
export const isLocked = () => connected.length === 0;
export const accounts = () => connected.map((address) => ({ label: "Qwill Wallet", address }));
export const owns = (address) => connected.includes(address);
export const label = (address) => (owns(address) ? "Qwill Wallet" : address);

export function onChange(fn) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

async function request(method, params) {
  const qwill = provider();
  if (!qwill) throw new Error("Install Qwill Wallet to sign: the app keeps no keys.");
  try {
    return await qwill.request({ method, params });
  } catch (error) {
    if (error?.code === 4001) throw new Error("You did not approve it.");
    throw error;
  }
}

/** Asks the extension to connect this site; returns the account. */
export async function connect() {
  connected = await request("qwill_requestAccounts");
  notify();
  return connected[0];
}

function start() {
  const qwill = provider();
  if (!qwill) return;
  qwill.request({ method: "qwill_accounts" }).then((list) => {
    connected = list;
    notify();
  }, () => {});
  qwill.on("accountsChanged", (list) => {
    connected = Array.isArray(list) ? list : [];
    notify();
  });
}
if (typeof window !== "undefined") {
  if (provider()) start();
  else window.addEventListener("qwill#initialized", start, { once: true });
}

const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");

function mine(from) {
  if (!owns(from)) throw new Error("Connect Qwill Wallet first (Accounts page).");
}

/** A transfer. `amount` is text in whole coins ("0.25"). */
export async function send({ from, to, amount }) {
  mine(from);
  const units = core.parseAmount(amount, core.COINS.native.decimals);
  if (units <= 0n) throw new Error("Send more than nothing.");
  return request("qwill_sendTransaction", { kind: "transfer", to: String(to).trim().toLowerCase(), amount: units.toString() });
}

/**
 * A contract call, built here from what the person typed. The extension quotes
 * it again, decodes it with the contract's ABI, and asks the person.
 */
export async function call({ from, contract, input, what, value }) {
  mine(from);
  return request("qwill_sendTransaction", {
    kind: "call",
    contract,
    input: hex(input),
    what,
    value: (value || []).map((v) => ({ coin: v.coin ?? "native", amount: String(v.amount) })),
  });
}

/** Puts a contract (an RV64IM program) on the chain. */
export async function deploy({ from, code, salt, gasLimit }) {
  mine(from);
  return request("qwill_sendTransaction", { kind: "deploy", code: hex(code), salt: String(salt), gas: String(gasLimit) });
}

/**
 * Signs a message for `contract` to check (`ctx.verify`). The signature is
 * valid for that one contract, on this node's chain.
 */
export async function signMessage({ contract, message }) {
  return request("qwill_signMessage", { contract, message });
}

export { core };
