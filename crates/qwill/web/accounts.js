// Accounts: everyone who can hold and send things on this devnet.
//
// Validators are accounts too (they earn the reward coin). Wallets are plain
// accounts you make here: they can hold and send, but never vote or earn.
//
// Dev notes:
// - The devnet holds every account's key, so "Send" signs for you. A real
//   wallet keeps the key on your own device. Never put real value behind a
//   devnet wallet: its key is made from its name.
// - The testnet faucet has its own stock and a cooldown per address; the
//   mainnet rehearsal has no faucet. "chain" accounts (the faucet, the
//   rehearsal's allocation pools) belong to the chain: they are shown, but
//   nobody sends from them by hand.
// - Two kinds of account keep their key away from the node: Qwill Wallet's
//   (the browser extension; wallet.js, wallet-panel.js) and MetaMask's (the
//   Qwill Snap signs, this page submits; see snap.js). Those are the only
//   kinds a public node accepts. This page itself never holds a key.
// - Amounts are shown with the coin's decimals (`money` in format.js).

import { h, fill } from "./dom.js";
import { group, money, short } from "./format.js";
import * as snap from "./snap.js";
import { mountWalletPanel } from "./wallet-panel.js";

export const title = "Accounts";

export function lede(state) {
  if (state.public) return "Your account lives in Qwill Wallet, the browser extension: connect it here to send and sign. Everyone else on the chain is listed below.";
  const wallets = state.wallets.length;
  return `${state.validators.length} validators and ${wallets} ${wallets === 1 ? "wallet" : "wallets"}. Pick one to send from, or make a wallet of your own.`;
}

let parts = null;
let mm = { address: null, info: null, busy: false, slot: -1 };
let updateWallet = null;

export function mount(root, ctx) {
  parts = {
    list: h("ul", { class: "roll" }),
    mmNote: h("p", { class: "muted small" }),
    mmAddress: h("div", { class: "addr" }),
    mmBalance: h("div", { class: "figures" }),
    mmConnect: h("button", { class: "btn primary", type: "button" }, "Connect MetaMask"),
    mmPanel: h("div", { hidden: true }),
    mmTo: h("input", { id: "mm-to", spellcheck: "false", placeholder: "0x and 40 hex digits", autocomplete: "off" }),
    mmAmount: h("input", { id: "mm-amount", inputmode: "decimal", spellcheck: "false", placeholder: "0", autocomplete: "off" }),
    mmFaucet: h("button", { class: "btn small", type: "button" }, "Ask the faucet"),
    name: h("input", { id: "wallet-name", maxlength: 16, spellcheck: "false", placeholder: "for example, mina", autocomplete: "off" }),
    note: h("p", { class: "muted small" }),
  };
  const make = async (event) => {
    event.preventDefault();
    const reply = await ctx.act("wallet", { name: parts.name.value.trim() });
    if (reply) parts.name.value = "";
  };
  parts.mmConnect.addEventListener("click", () => connectMetaMask(ctx));
  parts.mmFaucet.addEventListener("click", () => run(ctx, async () => {
    await snap.faucet(mm.address);
    ctx.toast("The faucet is sending to your MetaMask address.");
  }));
  const sendWithMetaMask = (event) => {
    event.preventDefault();
    run(ctx, async () => {
      await snap.send({ address: mm.address, to: parts.mmTo.value.trim(), amount: parts.mmAmount.value.trim() });
      parts.mmAmount.value = "";
      ctx.toast("Signed in MetaMask and sent. It arrives in the next block.");
    });
  };
  parts.mmPanel.append(
    parts.mmAddress,
    parts.mmBalance,
    h("form", { class: "form", on: { submit: sendWithMetaMask } },
      h("div", { class: "field" }, h("label", { for: "mm-to" }, "To"), parts.mmTo),
      h("div", { class: "field" }, h("label", { for: "mm-amount" }, "Amount"), parts.mmAmount),
      h("button", { class: "btn primary", type: "submit" }, "Send with MetaMask")),
    parts.mmFaucet,
  );
  snap.connectedAddress().then((address) => {
    if (address) {
      mm.address = address;
      refreshMetaMask(ctx);
    }
  });
  updateWallet = mountWalletPanel(root, ctx);
  root.append(
    h("section", { class: "sec" },
      h("header", {}, h("h2", {}, "MetaMask")),
      parts.mmNote, parts.mmConnect, parts.mmPanel),
    h("section", { class: "sec devnet-only" },
      h("header", {}, h("h2", {}, "Make a devnet wallet"), h("p", {}, "held by this node, for trying things")),
      h("form", { class: "form", on: { submit: make } },
        h("div", { class: "field" }, h("label", { for: "wallet-name" }, "Name"), parts.name),
        h("button", { class: "btn primary", type: "submit" }, "Make wallet")),
      parts.note),
    h("section", { class: "sec" }, h("header", {}, h("h2", {}, "Everyone on this devnet")), parts.list),
  );
}

/** Runs one MetaMask step and shows what went wrong in words, not stack traces. */
async function run(ctx, step) {
  if (mm.busy) return;
  mm.busy = true;
  try {
    await step();
    await refreshMetaMask(ctx);
  } catch (error) {
    ctx.toast(error?.message || "MetaMask did not complete that.", true);
  } finally {
    mm.busy = false;
  }
}

async function connectMetaMask(ctx) {
  await run(ctx, async () => {
    mm.address = await snap.connect();
  });
}

async function refreshMetaMask() {
  if (!mm.address) return;
  try {
    mm.info = await snap.account(mm.address);
  } catch {
    mm.info = null; // the node is busy or gone; the next update tries again
  }
}

function showMetaMask(state) {
  const available = snap.hasMetaMask();
  parts.mmConnect.hidden = !available || Boolean(mm.address);
  parts.mmPanel.hidden = !mm.address;
  parts.mmNote.textContent = !available
    ? "MetaMask was not found in this browser. Install MetaMask (MetaMask Flask while the Snap is in development) and reload."
    : mm.address
      ? "Your key is made by the Qwill Snap from your MetaMask recovery phrase and never leaves MetaMask. You approve each transfer there. MetaMask itself does not list Qwill balances, so they show here."
      : "Use a MetaMask account on Qwill. MetaMask cannot sign Qwill transactions by itself (Qwill keys are post-quantum), so a small Snap does the signing.";
  if (!mm.address) return;
  parts.mmAddress.textContent = mm.address;
  const info = mm.info;
  parts.mmBalance.textContent = info
    ? `${money(state, info.balance)}, ${info.nonce} transactions sent`
    : "Reading balances…";
  parts.mmFaucet.hidden = !state.params.faucet;
}

export function update(state, ctx) {
  updateWallet(state);
  showMetaMask(state);
  if (mm.address && mm.slot !== state.slot) {
    mm.slot = state.slot; // balances only change when a slot lands
    refreshMetaMask().then(() => showMetaMask(state));
  }
  const p = state.params;
  const faucet = p.faucet
    ? `The faucet gives ${money(state, p.faucet_amount)} once every ${group(p.faucet_cooldown)} slots per address.`
    : `There is no faucet on the mainnet: ${state.coin.symbol} comes from the genesis allocation and from rewards.`;
  parts.note.textContent = `Names are 1 to 16 letters, digits, - or _. A wallet starts empty. ${faucet} You can make up to ${p.max_wallets}.`;
  const everyone = [...state.validators, ...state.wallets];
  fill(parts.list, everyone.map((a) => row(a, state, ctx)));
}

function row(account, state, ctx) {
  const isWallet = account.kind === "wallet";
  const isChain = account.kind === "chain";
  return h("li", { class: "row", vars: { "--c": ctx.colorOf(account.name) } },
    h("div", { class: "who" },
      h("span", { class: "swatch" }),
      h("div", {}, h("div", { class: "nm" }, account.name), h("span", { class: "chip" }, account.kind), " ",
        statusChip(account, state))),
    h("div", { class: "mid" },
      h("div", { class: "figures" },
        h("span", { class: "gold" }, h("b", { class: "gold" }, money(state, account.coins))),
        h("span", {}, h("b", {}, account.nonce), account.nonce === 1 ? " transaction sent" : " transactions sent")),
      h("div", { class: "addr", title: account.address }, short(account.address), " ",
        h("button", { class: "tablelink", type: "button", on: { click: () => copy(account.address, ctx) } }, "Copy address"),
        h("a", { class: "tablelink", href: `#/explorer/address/${encodeURIComponent(account.address)}` }, "History"))),
    h("div", { style: "display:flex;gap:.4rem;flex-wrap:wrap;justify-content:flex-end" },
      isChain ? null : h("button", { class: "btn small devnet-only", type: "button", on: { click: () => ctx.openSend({ from: account.name }) } }, "Send"),
      isWallet ? faucetButton(account, state, ctx) : null,
      isWallet ? seatButton(account, state, ctx) : null));
}

/** Greyed out on the mainnet rehearsal, and while this address is cooling down. */
function faucetButton(account, state, ctx) {
  const wait = account.faucet_ready_at ? account.faucet_ready_at - state.slot : 0;
  const off = !state.params.faucet;
  const label = wait > 0 ? `Faucet in ${wait} slots` : "Ask the faucet";
  return h("button", { class: "btn small devnet-only", type: "button", disabled: off || wait > 0, title: off ? "The mainnet has no faucet" : "", on: { click: () => ctx.act("faucet", { to: account.name }) } }, label);
}

/** A wallet can apply once it holds the bond; the chain then locks it. */
function seatButton(account, state, ctx) {
  const bond = state.seats.bond;
  const short = BigInt(account.coins) < BigInt(bond);
  const busy = applying(account, state);
  return h("button", { class: "btn small devnet-only", type: "button", disabled: short || busy, title: short ? `A seat needs ${money(state, bond)}` : "", on: { click: () => ctx.act("join", { name: account.name }) } },
    busy ? "Applying" : "Take a seat");
}

const applying = (account, state) => state.seats.waiting.some((w) => w.name === account.name);

function statusChip(account, state) {
  if (applying(account, state)) return h("span", { class: "chip warn" }, "applying for a seat");
  if (account.status === "left") return h("span", { class: "chip" }, "left the set");
  if (account.status === "leaving") {
    return h("span", { class: "chip warn" }, account.leaves_at > state.slot ? `leaves at slot ${account.leaves_at}` : `bond back at slot ${account.release_at}`);
  }
  return null;
}

async function copy(address, ctx) {
  try {
    await navigator.clipboard.writeText(address);
    ctx.toast("Address copied.");
  } catch {
    ctx.toast(address); // no clipboard access: show it so it can be selected
  }
}
