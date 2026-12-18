// The explorer: search the chain's blocks, transactions and accounts, like
// Etherscan, for Qwill.
//
//   #/explorer                       the latest blocks and transactions
//   #/explorer/block/<slot or hash>  one block, with its transactions and votes
//   #/explorer/tx/<id>               one transaction
//   #/explorer/address/<name or 0x…> an account: balances, seat, history
//   #/explorer/holders/<coin>        the biggest balances
//
// Dev notes:
// - The node answers `GET /api/explorer/*` (see `node/explorer.rs`). This file
//   asks, then draws; it decides nothing.
// - `navigate(parts)` is called by app.js whenever the hash changes. It only
//   records where we are; `update()` does the loading, so the first load
//   waits for the state (we need the coin names) and later loads follow the
//   chain: the live views reload when a new slot lands, at most once a second.
// - Answers can arrive out of order. Each load takes a ticket and a late
//   answer with an old ticket is thrown away.
// - Times are the node's own clock (see the note under the stats).

import { h, fill } from "./dom.js";
import { group, plural, short, tokens } from "./format.js";
import { mountStats, statsCaveat } from "./stats.js";
import { url } from "./endpoint.js";

export const title = "Explorer";

export function lede(state) {
  const s = state.stats;
  if (!s) return "";
  return `Every block, transaction and account on the chain: ${group(s.blocks_recorded)} blocks and ${group(s.txs_total)} transactions so far.`;
}

// ── Settings ───────────────────────────────────────────────────────────
const LATEST = 12;
const HOLDERS = 25;
const REFRESH_MS = 1000;
const LIVE = new Set(["home", "address", "holders"]);
const KINDS = new Set(["block", "tx", "address", "holders"]);

let parts = null;
let view = { kind: "home", arg: "" };
let dirty = true;
let retry = false;
let ticket = 0;
let loadedSlot = -1;
let loadedAt = 0;
let updateStats = null;

// ── Page lifecycle ─────────────────────────────────────────────────────
export function mount(root) {
  const input = h("input", {
    type: "search", name: "q", autocomplete: "off", spellcheck: "false",
    placeholder: "A slot, a name, an address, or a block or transaction id",
    "aria-label": "Search the chain",
  });
  const problem = h("p", { class: "error small", role: "alert" });
  const form = h("form", { class: "search", on: { submit: (event) => { event.preventDefault(); search(input.value, problem); } } },
    input, h("button", { class: "btn primary", type: "submit" }, "Search"));
  input.addEventListener("input", () => { problem.textContent = ""; });
  const stats = h("div", {});
  const caveat = h("p", { class: "muted small caveat" });
  const body = h("div", { class: "xview" });
  root.append(form, problem, stats, caveat, body);
  parts = { stats, caveat, body, problem };
  updateStats = mountStats(stats);
}

export function navigate(path) {
  const [kind = "", ...rest] = path;
  const next = { kind: KINDS.has(kind) ? kind : "home", arg: rest.join("/") };
  if (next.kind !== view.kind || next.arg !== view.arg) {
    view = next;
    dirty = true;
  }
}

export function update(state, ctx) {
  updateStats(state);
  const caveat = statsCaveat(state);
  if (parts.caveat.textContent !== caveat) parts.caveat.textContent = caveat;
  const due = (LIVE.has(view.kind) || retry) && state.slot !== loadedSlot && Date.now() - loadedAt > REFRESH_MS;
  if (dirty || due) load(state, ctx);
}

async function load(state, ctx) {
  const mine = ++ticket;
  dirty = false;
  loadedSlot = state.slot;
  loadedAt = Date.now();
  const { kind, arg } = view;
  try {
    const data = await VIEWS[kind].fetch(ctx, arg);
    if (mine !== ticket) return;
    retry = false;
    fill(parts.body, VIEWS[kind].draw(data, ctx.state(), arg));
  } catch (error) {
    if (mine !== ticket) return;
    retry = true;
    fill(parts.body, h("section", { class: "sec" }, crumbs(kind), h("p", { class: "error" }, error.message)));
  }
}

async function search(text, problem) {
  const q = text.trim();
  if (!q) return;
  try {
    const found = await fetch(url(`/api/explorer/search?q=${encodeURIComponent(q)}`));
    const body = await found.json();
    if (!found.ok || body.ok === false) throw new Error(body.error || "Nothing matched.");
    location.hash = `#/explorer/${body.kind}/${encodeURIComponent(body.id)}`;
  } catch (error) {
    problem.textContent = error.message;
  }
}

async function get(ctx, path, params = {}) {
  return ctx.api(`explorer/${path}`, params, "GET");
}

// ── Small pieces ───────────────────────────────────────────────────────
const link = (path, text, attrs = {}) => h("a", { href: `#/explorer${path ? `/${path}` : ""}`, ...attrs }, text);

function crumbs(kind, here) {
  const names = { block: "Block", tx: "Transaction", address: "Account", holders: "Richest accounts" };
  return h("p", { class: "crumbs" }, link("", "Explorer"), " / ", names[kind] || "", here ? ` ${here}` : "");
}

/** An account: its name if it has one, and its short address; links to its page. */
function party(account) {
  if (!account) return h("span", { class: "muted" }, "nobody");
  const label = account.name
    ? [h("b", {}, account.name), " ", h("span", { class: "addr" }, short(account.address))]
    : h("span", { class: "addr" }, short(account.address));
  return link(`address/${encodeURIComponent(account.address)}`, label, { class: "party", title: account.address });
}

function ago(ms) {
  const seconds = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (seconds < 2) return "just now";
  if (seconds < 60) return `${seconds} s ago`;
  if (seconds < 3600) return `${Math.round(seconds / 60)} min ago`;
  return `${Math.round(seconds / 3600)} h ago`;
}

const clock = (ms) => `${new Date(ms).toLocaleTimeString()} (${ago(ms)})`;

/** An amount of a coin by its symbol. Only the chain's own coin exists today,
 * so the decimals are always its. */
function money(state, symbol, amount) {
  return `${tokens(amount, state.coin.decimals, state.coin.decimals)} ${symbol}`;
}

const fee = (state, amount) => money(state, state.coin.symbol, amount);
const amountOnly = (state, amount) => tokens(amount, state.coin.decimals, state.coin.decimals);

const STATUS = {
  ok: ["Done", "chip ok"],
  failed: ["Failed", "chip bad"],
  rejected: ["Refused", "chip bad"],
};
const status = (tx) => h("span", { class: STATUS[tx.status][1] }, STATUS[tx.status][0]);

/** One sentence about a transaction, as nodes. */
function sentence(tx, state) {
  const from = tx.from ? party(tx.from) : "Someone";
  switch (tx.kind) {
    case "transfer": return [from, " sent ", h("b", {}, money(state, tx.coin, tx.amount)), " to ", party(tx.to)];
    case "call": return [from, " called ", party(tx.to)];
    case "deploy": return [from, ` deployed a contract (${group(tx.bytes)} bytes)`];
    case "announcement": return [from, " asked for a seat"];
    case "leave": return [from, " asked to leave the validator set"];
    default: return [from, ` sent a ${tx.kind}`];
  }
}

const shortId = (id) => `${id.slice(0, 10)}…${id.slice(-6)}`;

function facts(rows) {
  return h("dl", { class: "facts" }, rows.filter(Boolean).map(([name, value, mono]) =>
    h("div", {}, h("dt", {}, name), h("dd", { class: mono ? "addr" : "" }, value))));
}

function section(heading, note, ...body) {
  return h("section", { class: "sec" }, h("header", {}, h("h2", {}, heading), note ? h("p", {}, note) : null), ...body);
}

function empty(text) {
  return h("p", { class: "muted empty" }, text);
}

function blockRow(block) {
  return h("li", { class: "xrow" },
    h("div", { class: "lead" }, link(`block/${block.slot}`, `Block ${group(block.slot)}`), h("span", { class: "muted small" }, ago((block.time_ms ?? block.seen_ms)))),
    h("div", { class: "mid" }, "Proposed by ", party(block.proposer)),
    h("div", { class: "end" }, plural(block.txs, "transaction"), h("span", { class: "muted small" }, `${block.voters} of ${block.validators} voted`)));
}

function txRow(tx, state) {
  return h("li", { class: "xrow" },
    h("div", { class: "lead" }, link(`tx/${tx.id}`, shortId(tx.id), { class: "addr" }), h("span", { class: "muted small" }, ago((tx.time_ms ?? tx.seen_ms)))),
    h("div", { class: "mid" }, sentence(tx, state)),
    h("div", { class: "end" }, status(tx), h("span", { class: "muted small" }, `block ${group(tx.slot)}`)));
}

function txTable(txs, state) {
  if (!txs.length) return empty("No transactions recorded yet.");
  return h("ol", { class: "xlist" }, txs.map((tx) => txRow(tx, state)));
}

// ── The views ──────────────────────────────────────────────────────────
const VIEWS = {
  home: {
    async fetch(ctx) {
      const [blocks, txs] = await Promise.all([
        get(ctx, "blocks", { limit: LATEST }),
        get(ctx, "txs", { limit: LATEST }),
      ]);
      return { blocks: blocks.blocks, txs: txs.txs };
    },
    draw(data, state) {
      return h("div", { class: "cols two" },
        section("Latest blocks", "newest first",
          data.blocks.length ? h("ol", { class: "xlist" }, data.blocks.map(blockRow)) : empty("Waiting for the first block.")),
        section("Latest transactions", "newest first", txTable(data.txs, state),
          h("p", { class: "more" }, link("holders", "Richest accounts"))));
    },
  },

  block: {
    fetch(ctx, arg) {
      return get(ctx, "block", /^0x/i.test(arg) ? { hash: arg } : { slot: arg });
    },
    draw({ block }, state) {
      const missing = block.absent;
      return h("div", {},
        section(`Block ${group(block.slot)}`, `epoch ${group(block.epoch)}`,
          crumbs("block", group(block.slot)),
          facts([
            ["Block id", block.hash, true],
            ["Parent", link(`block/${block.parent}`, shortId(block.parent), { class: "addr" })],
            ["Proposed by", party(block.proposer)],
            ["Votes", `${block.voters} of ${block.validators} (${block.quorum} needed)`],
            missing ? ["Silent", plural(missing, "validator")] : null,
            block.bad_votes ? ["Votes thrown out", String(block.bad_votes)] : null,
            ["Gas used", group(block.gas)],
            ["Fees", fee(state, block.fees)],
            ["Time", clock((block.time_ms ?? block.seen_ms))],
          ]),
          h("p", { class: "pager" },
            block.prev_slot !== undefined ? link(`block/${block.prev_slot}`, "Older block") : null,
            block.next_slot !== undefined ? link(`block/${block.next_slot}`, "Newer block") : null)),
        section("Transactions", plural(block.txs, "transaction"), txTable(block.txs_list, state)),
        section("Votes", `${block.voters_list.length} validators voted`,
          h("p", { class: "party-list" }, block.voters_list.map(party)),
          block.absent_list.length ? h("p", { class: "muted small" }, "Silent: ", h("span", { class: "party-list" }, block.absent_list.map(party))) : null),
        block.rewards.length ? section("Rewards", "paid for this block", rewardTable(block.rewards, state)) : null,
        block.released.length ? section("Bonds returned", "unbonding finished",
          h("ul", { class: "plain" }, block.released.map((r) =>
            h("li", {}, party(r.who), ` got back ${group(r.amount)} ${state.coin.symbol}`)))) : null);
    },
  },

  tx: {
    fetch(ctx, arg) {
      return get(ctx, "tx", { id: arg });
    },
    draw({ tx, block }, state) {
      return section("Transaction", sentenceText(tx),
        crumbs("tx", shortId(tx.id)),
        facts([
          ["Transaction id", tx.id, true],
          ["Result", status(tx)],
          tx.reason ? ["Why", tx.reason] : null,
          ["Kind", tx.kind],
          ["Block", link(`block/${tx.slot}`, `${group(tx.slot)}, number ${tx.index + 1}`)],
          tx.from ? ["From", party(tx.from)] : null,
          tx.to ? ["To", party(tx.to)] : null,
          tx.amount !== undefined ? ["Amount", money(state, tx.coin, tx.amount)] : null,
          ["Fee", fee(state, tx.fee)],
          tx.gas !== undefined ? ["Gas used", group(tx.gas)] : null,
          tx.contract ? ["New contract", party(tx.contract)] : null,
          tx.first_slot !== undefined ? ["Seat from slot", group(tx.first_slot)] : null,
          tx.leaves_at !== undefined ? ["Leaves at slot", group(tx.leaves_at)] : null,
          tx.events ? ["Events", String(tx.events)] : null,
          block ? ["Time", clock((block.time_ms ?? block.seen_ms))] : null,
        ]));
    },
  },

  address: {
    fetch(ctx, arg) {
      return get(ctx, "address", { address: arg });
    },
    draw(a, state) {
      const { account } = a;
      const total = plural(a.tx_count, "transaction");
      return h("div", {},
        section(account.name || short(account.address), a.kind,
          crumbs("address", account.name || short(account.address)),
          facts([
            ["Address", account.address, true],
            ["Kind", a.kind],
            ["Balance", money(state, state.coin.symbol, a.balance)],
            ["Sent", plural(a.nonce, "transaction")],
          ])),
        a.seat ? section("Seat", a.seat.voting ? "voting now" : "not voting yet",
          facts([
            ["Bond", money(state, state.coin.symbol, a.seat.bond)],
            a.release_at !== undefined ? ["Bond comes back at slot", group(a.release_at)] : null,
          ])) : null,
        a.utility ? section("Work done", "what rewards are paid for", utility(a.utility, state)) : null,
        a.contract ? section("Contract", `runs as ${a.contract.runs} code`,
          facts([["Code id", a.contract.code, true], ["Entry points", String(a.contract.entries)]])) : null,
        section("Transactions", `${total} recorded`, txTable(a.txs, state)));
    },
  },

  holders: {
    fetch(ctx, arg) {
      return get(ctx, "holders", { limit: HOLDERS });
    },
    draw(data, state) {
      const shown = (amount) => amountOnly(state, amount);
      return section("Richest accounts", `${plural(data.holders, "account")} hold ${data.coin}`,
        crumbs("holders"),
        data.top.length
          ? h("table", { class: "data left" },
              h("thead", {}, h("tr", {}, ["#", "Account", `Balance (${data.coin})`, "Share"].map((c) => h("th", {}, c)))),
              h("tbody", {}, data.top.map((row, i) => h("tr", {},
                h("td", {}, String(i + 1)),
                h("td", {}, party(row.account)),
                h("td", {}, shown(row.balance)),
                h("td", {}, `${(row.share_x100 / 100).toFixed(2)}%`)))))
          : empty(`Nobody holds any ${data.coin} yet.`),
        h("p", { class: "muted small" }, `${shown(data.issued)} ${data.coin} exist.`));
    },
  },
};

function sentenceText(tx) {
  return { transfer: "A transfer", call: "A contract call", deploy: "A new contract", announcement: "A request for a seat", leave: "A request to leave" }[tx.kind] || "A transaction";
}

function rewardTable(rewards, state) {
  return h("table", { class: "data left" },
    h("thead", {}, h("tr", {}, ["Validator", "Points", `Reward (${state.coin.symbol})`, `Fees (${state.coin.symbol})`].map((c) => h("th", {}, c)))),
    h("tbody", {}, rewards.map((r) => h("tr", {},
      h("td", {}, party(r.who)),
      h("td", {}, group(r.points)),
      h("td", {}, amountOnly(state, r.amount)),
      h("td", {}, amountOnly(state, r.fees))))));
}

function utility(u, state) {
  return facts([
    ["Votes cast", group(u.votes)],
    ["Blocks proposed", group(u.proposals)],
    ["Transactions served", group(u.txs_served)],
    ["Votes missed", group(u.missed_votes)],
    ["Turns missed", group(u.missed_turns)],
    ["Points", group(u.points)],
    ["Earned", fee(state, u.earned)],
    ["Fees earned", fee(state, u.earned_fees)],
  ]);
}
