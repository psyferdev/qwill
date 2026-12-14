// Qwill Wallet, the browser extension, as Qwillscan uses it: to know who is
// looking (for "your account" links) and to send contract calls from the Write tab.
// Qwillscan never holds a key; the extension decodes, shows and signs.

const listeners = new Set();
let accounts = [];

const provider = () => (window.qwill?.isQwill ? window.qwill : null);

export const installed = () => Boolean(provider());
export const account = () => accounts[0] || null;

export function onChange(fn) {
  listeners.add(fn);
}

function set(list) {
  accounts = Array.isArray(list) ? list : [];
  for (const fn of listeners) fn();
}

function start() {
  const qwill = provider();
  if (!qwill) return;
  qwill.request({ method: "qwill_accounts" }).then(set, () => {});
  qwill.on("accountsChanged", set);
  for (const fn of listeners) fn();
}

if (provider()) start();
else window.addEventListener("qwill#initialized", start, { once: true });

async function request(method, params) {
  const qwill = provider();
  if (!qwill) throw new Error("Install Qwill Wallet to send from Qwillscan.");
  try {
    return await qwill.request({ method, params });
  } catch (error) {
    if (error?.code === 4001) throw new Error("You didn't approve it in the wallet.");
    throw error;
  }
}

export async function connect() {
  set(await request("qwill_requestAccounts"));
  return account();
}

/** Sends a contract call; the wallet quotes it, shows it decoded and asks. Returns `{ id }`. */
export function call({ contract, input, value, what }) {
  return request("qwill_sendTransaction", { kind: "call", contract, input, value, what });
}
