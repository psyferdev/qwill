// Qwillscan's pages. Each returns an element, or `{ el, title, stop }` when it
// keeps itself up to date (`stop` ends its polling when the visitor leaves).

import { h, fill } from "./dom.js";
import * as api from "./node.js";
import * as wallet from "./wallet.js";
import { go, searchForm, setNetwork, refreshFooter } from "./app.js";
import { group, coins, money, COIN, short, ago, when, percent, plural, KINDS } from "./format.js";
import { contractPanel, describeInput, logsTable, contractInfo } from "./contract.js";
import { holdingsOf, transfersOf, tokenAmount } from "./chain.js";
import { nftsOf, transfersOf as nftTransfersOf } from "./nfts.js";
import { eventsList, callsTree, internalOf } from "./traces.js";
import { sourcePanel, sourceBadge } from "./sources.js";

const SLOT_MS_FALLBACK = 4000;

// ── Small pieces ─────────────────────────────────────────────────────────

/** An account as a link: its @handle, its name, or its address. */
export function party(p, { full = false } = {}) {
  if (!p?.address) return h("span", { class: "muted" }, "—");
  if (p.collection && !p.token && !p.handle && !p.name) {
    // A collection goes to its collection page, named by its symbol.
    return h("a", { class: "addr", href: `/collection/${p.address}`, title: p.address }, full ? `${p.collection} · ${p.address}` : p.collection);
  }
  if (p.token && !p.handle && !p.name) {
    // A token goes to its token page, named by its symbol.
    return h("a", { class: "addr", href: `/token/${p.address}`, title: p.address }, full ? `${p.token} · ${p.address}` : p.token);
  }
  const label = p.handle ? `@${p.handle}` : p.name || (full ? p.address : short(p.address));
  const mono = !p.handle && !p.name;
  return h("a", { class: mono ? "addr mono" : "addr", href: `/address/${p.address}`, title: p.address }, label);
}

export const txLink = (id, full = false) => h("a", { class: "mono", href: `/tx/${id}`, title: id }, full ? id : short(id, 10, 6));
export const blockLink = (slot) => h("a", { class: "mono", href: `/block/${slot}` }, group(slot));

export function copyable(text) {
  const button = h("button", { class: "copy", type: "button", "aria-label": "Copy" }, "Copy");
  button.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(text);
      button.textContent = "Copied";
      setTimeout(() => (button.textContent = "Copy"), 1400);
    } catch {
      button.textContent = "Select it";
    }
  });
  return h("span", { class: "copyable" }, h("code", { class: "mono wrap" }, text), button);
}

function statusBadge(status) {
  const text = { ok: "Succeeded", failed: "Failed", rejected: "Rejected" }[status] || status;
  return h("span", { class: `badge badge-${status}` }, text);
}

function kindBadge(kind) {
  return h("span", { class: `kind kind-${kind}` }, KINDS[kind] || kind);
}

/** A definition list from [label, value] rows; rows with no value are left out. */
export function facts(rows) {
  return h(
    "dl",
    { class: "facts" },
    rows
      .filter(([, value]) => value !== undefined && value !== null && value !== false && value !== "")
      .map(([label, value]) => h("div", { class: "fact" }, h("dt", {}, label), h("dd", {}, value))),
  );
}

export function section(title, ...kids) {
  return h("section", { class: "panel" }, title ? h("h2", {}, title) : null, ...kids);
}

export function table(headers, rows, empty = "Nothing yet.") {
  if (!rows.length) return h("p", { class: "empty" }, empty);
  return h(
    "div",
    { class: "table-wrap" },
    h(
      "table",
      {},
      h("thead", {}, h("tr", {}, headers.map((t) => h("th", { scope: "col" }, t)))),
      h("tbody", {}, rows.map((cells) => h("tr", {}, cells.map((c) => h("td", {}, c))))),
    ),
  );
}

export function head(title, ...extra) {
  return h("div", { class: "page-head" }, h("h1", {}, title), ...extra);
}

function amountOf(tx) {
  if (tx.kind === "transfer") return money(tx.amount);
  if (tx.kind === "call" && tx.value?.length) {
    return tx.value.map((v) => money(v.amount)).join(" + ");
  }
  return "";
}

function txRow(tx) {
  return [
    txLink(tx.id),
    h("span", { class: "stack" }, kindBadge(tx.kind), tx.status !== "ok" ? statusBadge(tx.status) : null),
    blockLink(tx.slot),
    party(tx.from),
    tx.to ? party(tx.to) : tx.contract ? party(tx.contract) : h("span", { class: "muted" }, "—"),
    h("span", { class: "num" }, amountOf(tx)),
    h("span", { class: "num muted" }, tx.fee === "0" ? "—" : coins(tx.fee)),
    h("span", { class: "muted", title: when((tx.time_ms ?? tx.seen_ms)) }, ago((tx.time_ms ?? tx.seen_ms))),
  ];
}
const TX_HEADERS = () => ["Transaction", "Kind", "Block", "From", "To", "Value", `Fee (${COIN.symbol})`, "Age"];

function blockRow(b) {
  return [
    blockLink(b.slot),
    party(b.proposer),
    h("span", { class: "num" }, group(b.txs)),
    h("span", { class: "num" }, `${b.voters} of ${b.validators}`),
    h("span", { class: "num muted" }, b.fees === "0" ? "—" : coins(b.fees)),
    h("span", { class: "num muted" }, group(b.epoch)),
    h("span", { class: "muted", title: when((b.time_ms ?? b.seen_ms)) }, ago((b.time_ms ?? b.seen_ms))),
  ];
}
const BLOCK_HEADERS = () => ["Slot", "Proposer", "Txs", "Votes", `Fees (${COIN.symbol})`, "Epoch", "Age"];

function olderLink(path, before, label) {
  return h("p", { class: "pager" }, h("a", { class: "btn", href: `${path}?before=${before}` }, label));
}

/** Runs `tick` now and every slot until the page is left. */
export function every(ms, tick) {
  let timer = null;
  let stopped = false;
  const loop = async () => {
    if (stopped) return;
    try {
      await tick();
    } catch {
      // Keep the last good view; the next tick may reach the node.
    }
    if (!stopped) timer = setTimeout(loop, ms);
  };
  timer = setTimeout(loop, ms);
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}

// ── Home ─────────────────────────────────────────────────────────────────

/** The slot ribbon: one cell per recent slot, its height the block's load. */
function ribbon(blocks, maxTxs) {
  const cells = [...blocks].reverse().map((b) => {
    const load = maxTxs ? Math.min(1, b.txs / Math.max(4, maxTxs / 8)) : 0;
    const missing = b.voters < b.quorum;
    return h(
      "a",
      {
        class: `cell${missing ? " cell-weak" : ""}${b.txs ? " cell-busy" : ""}`,
        href: `/block/${b.slot}`,
        vars: { "--load": String(0.3 + load * 0.7) },
        title: `Slot ${group(b.slot)}: ${plural(b.txs, "transaction")}, ${b.voters} of ${b.validators} votes, epoch ${group(b.epoch)}`,
        "aria-label": `Slot ${b.slot}`,
      },
      h("span", { class: "bar" }),
    );
  });
  return h("div", { class: "ribbon", role: "list", "aria-label": "Recent slots, oldest first" }, cells);
}

export async function home() {
  const state = await api.get("/api/state");
  setNetwork(state.network);
  const [blocks, txs] = await Promise.all([
    api.get("/api/explorer/blocks?limit=60"),
    api.get("/api/explorer/txs?limit=10"),
  ]);

  const epochEl = h("div", { class: "epoch" });
  const ribbonEl = h("div", { class: "ribbon-wrap" });
  const vitals = h("div", { class: "vitals" });
  const latestBlocks = h("div");
  const latestTxs = h("div");

  const draw = (s, b, t) => {
    const st = s.stats;
    fill(
      epochEl,
      h(
        "div",
        { class: "epoch-words" },
        h("strong", {}, `Epoch ${group(s.epoch.number)}`),
        h("span", { class: "muted" }, `slot ${group(s.slot)} · next epoch in ${plural(s.epoch.until_next, "slot")}`),
      ),
      h(
        "div",
        {
          class: "epoch-track",
          role: "progressbar",
          "aria-label": `Epoch ${s.epoch.number}`,
          "aria-valuemin": "0",
          "aria-valuemax": String(s.epoch.length),
          "aria-valuenow": String(s.epoch.age),
        },
        h("div", { class: "epoch-fill", style: `width:${Math.floor((s.epoch.age / s.epoch.length) * 100)}%` }),
      ),
    );
    fill(
      ribbonEl,
      ribbon(b.blocks, st.max_txs_per_block),
      h(
        "p",
        { class: "ribbon-key muted" },
        "Recent slots, oldest on the left. Gold cells carried transactions, and taller means more; a red cell missed its quorum.",
      ),
    );
    fill(
      vitals,
      facts([
        ["Finalized", `${percent(st.recent_finality_permille)} of the last ${st.window} slots`],
        ["Validators", `${group(st.validators)} voting, ${percent(st.participation_permille)} took part`],
        ["Throughput", `${(Number(st.tps_chain_x100) / 100).toFixed(2)} tx/s`],
        ["Transactions", `${group(st.txs_total)} (${group(st.txs_failed)} failed)`],
        ["Accounts", group(st.accounts)],
        ["Contracts", group(st.contracts)],
        ["Tokens", st.tokens !== undefined ? h("a", { href: "/tokens" }, group(st.tokens)) : null],
        ["Fees paid", h("span", {}, money(st.fees_total), " · ", h("a", { href: "/fees" }, "fee tracker"))],
        ["Supply", h("span", {}, money(s.chain.issued), " · ", h("a", { href: "/holders" }, "holders"))],
      ]),
    );
    fill(
      latestBlocks,
      table(
        ["Slot", "Proposer", "Txs", "Votes", "Age"],
        b.blocks.slice(0, 10).map((x) => {
          const r = blockRow(x);
          return [r[0], r[1], r[2], r[3], r[6]];
        }),
      ),
    );
    fill(
      latestTxs,
      table(
        ["Transaction", "Kind", "From", "To", "Age"],
        t.txs.map((x) => {
          const r = txRow(x);
          return [r[0], r[1], r[3], r[4], r[7]];
        }),
        "No transactions yet. The faucet's first payment will show here.",
      ),
    );
  };
  draw(state, blocks, txs);

  const el = h(
    "div",
    { class: "home" },
    h(
      "section",
      { class: "hero" },
      h("h1", { class: "visually-hidden" }, "Qwillscan"),
      h("p", { class: "lede" }, "Every block, transaction, account and contract on Qwill."),
      searchForm(true),
      epochEl,
      ribbonEl,
    ),
    section("The chain now", vitals, h("p", { class: "more" }, h("a", { href: "/charts" }, "Charts"), " · ", h("a", { href: "/pending" }, "Pending transactions"), " · ", h("a", { href: "/validators" }, "Validators"))),
    h(
      "div",
      { class: "two" },
      section("Latest blocks", latestBlocks, h("p", { class: "more" }, h("a", { href: "/blocks" }, "All blocks"))),
      section("Latest transactions", latestTxs, h("p", { class: "more" }, h("a", { href: "/txs" }, "All transactions"))),
    ),
  );

  const slotMs = Number(state.params?.slot_ms) || Number(state.stats.slot_seconds) * 1000 || SLOT_MS_FALLBACK;
  const stop = every(Math.max(1500, Math.min(slotMs, 4000)), async () => {
    const [s, b, t] = await Promise.all([
      api.get("/api/state"),
      api.get("/api/explorer/blocks?limit=60"),
      api.get("/api/explorer/txs?limit=10"),
    ]);
    draw(s, b, t);
  });
  return { el, stop };
}

// ── Lists ────────────────────────────────────────────────────────────────

export async function blocks(q) {
  const before = q.get("before");
  const data = await api.get(`/api/explorer/blocks?limit=50${before ? `&before=${before}` : ""}`);
  const last = data.blocks.at(-1);
  return {
    title: "Blocks",
    el: h(
      "div",
      {},
      head("Blocks", before ? h("p", { class: "muted" }, `Before slot ${group(before)}`) : null),
      section(null, table(BLOCK_HEADERS(), data.blocks.map(blockRow))),
      data.more && last ? olderLink("/blocks", last.slot, "Older blocks") : null,
    ),
  };
}

export async function txs(q) {
  const before = q.get("before");
  const data = await api.get(`/api/explorer/txs?limit=50${before ? `&before=${before}` : ""}`);
  const last = data.txs.at(-1);
  return {
    title: "Transactions",
    el: h(
      "div",
      {},
      head("Transactions"),
      section(null, table(TX_HEADERS(), data.txs.map(txRow), "No transactions yet.")),
      data.more && last ? olderLink("/txs", last.seq, "Older transactions") : null,
    ),
  };
}

// ── One block ────────────────────────────────────────────────────────────

export async function block({ slot, hash }) {
  const { block: b } = await api.get(slot ? `/api/explorer/block?slot=${slot}` : `/api/explorer/block?hash=${hash}`);
  const nav = h(
    "p",
    { class: "steps" },
    b.slot > 0 ? h("a", { href: `/block/${b.slot - 1}` }, "Previous slot") : null,
    h("a", { href: `/block/${b.slot + 1}` }, "Next slot"),
  );
  return {
    title: `Block ${group(b.slot)}`,
    el: h(
      "div",
      {},
      head(`Block ${group(b.slot)}`, nav),
      section(
        null,
        facts([
          ["Slot", group(b.slot)],
          ["Time", `${when((b.time_ms ?? b.seen_ms))} (${ago((b.time_ms ?? b.seen_ms))})`],
          ["Hash", copyable(b.hash)],
          ["Parent", h("a", { class: "mono wrap", href: `/block/${b.parent}` }, b.parent)],
          ["State root", b.state_root ? h("span", { title: "The chain's state before this block: every balance, seat and contract, as one hash. Validators refuse a block that names another." }, copyable(b.state_root)) : null],
          ["Proposer", party(b.proposer, { full: true })],
          ["Votes", `${b.voters} of ${b.validators} (quorum ${b.quorum})${b.bad_votes ? `, ${b.bad_votes} bad` : ""}`],
          ["Absent", b.absent_list?.length ? h("span", { class: "list" }, b.absent_list.map((p) => party(p))) : null],
          ["Transactions", group(b.txs)],
          ["Gas", group(b.gas)],
          ["Fees", money(b.fees)],
          ["Base fee", b.base_fee !== undefined ? `${money(b.base_fee)} per gas` : null],
          ["Epoch", group(b.epoch)],
        ]),
      ),
      section("Transactions", table(TX_HEADERS(), (b.txs_list || []).map(txRow), "This block carried no transactions.")),
      b.rewards?.length
        ? section(
            "Rewards",
            table(
              ["Validator", "Points", `Reward (${COIN.symbol})`, `Fees (${COIN.symbol})`],
              b.rewards.map((r) => [
                party(r.who),
                h("span", { class: "num" }, group(r.points)),
                h("span", { class: "num" }, coins(r.amount)),
                h("span", { class: "num" }, coins(r.fees)),
              ]),
            ),
          )
        : null,
    ),
  };
}

// ── One transaction ──────────────────────────────────────────────────────

export async function tx(id) {
  const data = await api.get(`/api/explorer/tx?id=${id}`);
  const t = data.tx;
  const rows = [
    ["Transaction", copyable(t.id)],
    ["Status", h("span", { class: "stack" }, statusBadge(t.status), t.reason ? h("span", { class: "reason" }, t.reason) : null)],
    ["Kind", kindBadge(t.kind)],
    ["Block", h("span", {}, blockLink(t.slot), h("span", { class: "muted" }, ` · position ${t.index}`))],
    ["Time", `${when((t.time_ms ?? t.seen_ms))} (${ago((t.time_ms ?? t.seen_ms))})`],
    ["From", party(t.from, { full: true })],
    ["To", t.to ? party(t.to, { full: true }) : null],
    ["Amount", t.kind === "transfer" ? amountOf(t) : null],
    ["Coins sent", t.kind === "call" && t.value?.length ? amountOf(t) : null],
    ["Deployed contract", t.kind === "deploy" && t.contract ? party(t.contract, { full: true }) : null],
    ["Code size", t.bytes ? `${group(t.bytes)} bytes` : null],
    ["Gas used", t.gas !== undefined ? group(t.gas) : null],
    ["Fee", t.fee !== undefined ? money(t.fee) : null],
    ["Burned", t.fee_burned && t.fee_burned !== "0" ? money(t.fee_burned) : null],
    ["Tip to proposer", t.tip && t.tip !== "0" ? money(t.tip) : null],
    ["First slot", t.first_slot !== undefined ? group(t.first_slot) : null],
    ["Leaves at", t.leaves_at !== undefined ? group(t.leaves_at) : null],
    ["Against", t.offender ? h("a", { class: "addr", href: `/validator/${t.offender.address}` }, t.offender.name || t.offender.address) : null],
    ["Voted twice in", t.offense_slot !== undefined ? `slot ${group(t.offense_slot)}` : null],
    ["Taken from the bond", t.taken !== undefined ? money(t.taken) : null],
    ["To the proposer", t.paid !== undefined ? money(t.paid) : null],
    ["Burned", t.taken !== undefined && t.burned !== undefined ? money(t.burned) : null],
    [
      "Also lost everything",
      t.correlated?.length
        ? h("span", { class: "stack" }, ...t.correlated.map((c) => h("span", {}, party(c.seat), ` ${money(c.amount)}`)))
        : null,
    ],
  ];
  const parts = [head("Transaction"), section(null, facts(rows))];
  if (t.kind === "call" && t.input !== undefined) parts.push(section("What it called", await describeInput(t.to.address, t.input)));
  if (data.calls?.length > 1 || data.calls?.some((c) => !c.ok)) {
    parts.push(section("Internal calls", await callsTree(data.calls)));
  }
  if (data.events?.length) parts.push(section("Events", await eventsList(data.events)));
  else if (data.logs?.length) parts.push(section("Events", await logsTable(data.logs)));
  return { title: `Transaction ${short(t.id, 10, 6)}`, el: h("div", {}, parts) };
}

// ── One account ──────────────────────────────────────────────────────────

const KIND_WORDS = {
  validator: "Validator",
  wallet: "Devnet wallet",
  chain: "Chain account",
  contract: "Contract",
  account: "Account",
};

export async function address(who, q = new URLSearchParams()) {
  const a = await api.get(`/api/explorer/address?address=${encodeURIComponent(who)}`);
  const addr = a.account.address;
  const contractName = a.kind === "contract" ? (await contractInfo(addr))?.abi?.name : null;
  const tokenName = a.token?.symbol ? `${a.token.name} (${a.token.symbol})` : null;
  const name = a.account.handle ? `@${a.account.handle}` : a.name || a.account.name || tokenName || contractName;
  const mine = wallet.account() === addr;
  const rows = [
    ["Address", copyable(addr)],
    ["Balance", money(a.balance)],
    ["Check it yourself", h("span", { title: "Proves the balance against a block's state root, on your computer" }, copyable(`qwill proof ${addr}`))],
    ["Transactions sent", group(a.nonce)],
  ];
  if (a.seat) {
    rows.push(["Seat", `${a.seat.voting ? "Voting" : "Seated, not voting yet"} · bond ${money(a.seat.bond)}`]);
    if (a.release_at) rows.push(["Bond released at", `slot ${group(a.release_at)}`]);
  }
  if (a.utility) {
    const u = a.utility;
    rows.push(
      ["Work", `${group(u.votes)} votes, ${group(u.proposals)} blocks, ${group(u.txs_served)} transactions carried`],
      ["Missed", `${group(u.missed_votes)} votes, ${group(u.missed_turns)} turns`],
      ["Earned", `${money(u.earned)} · ${money(u.earned_fees)} in fees`],
    );
  }
  if (a.token) {
    rows.push(["Token", h("a", { href: `/token/${addr}` }, a.token.symbol ? `${a.token.name} (${a.token.symbol}) · ${tokenAmount(a.token.supply, a.token)} supply` : "Token page")]);
  }
  if (a.collection) {
    const c = a.collection;
    rows.push(["NFT collection", h("a", { href: `/collection/${addr}` }, c.name ? `${c.name} (${c.symbol}) · ${group(c.items)} tokens` : "Collection page")]);
  }
  if (a.seat || a.utility) rows.push(["Validator page", h("a", { href: `/validator/${addr}` }, "Blocks, missed turns and rewards")]);
  const parts = [
    head(
      name || "Account",
      h("p", { class: "stack" }, h("span", { class: "kind" }, KIND_WORDS[a.kind] || a.kind), mine ? h("span", { class: "badge badge-ok" }, "Your wallet") : null),
    ),
    section(null, facts(rows)),
  ];
  if (a.kind === "contract") {
    parts.push(await contractPanel(addr));
    const source = await sourcePanel(addr);
    if (source) parts.push(source);
  }
  const holdings = holdingsOf(a.tokens);
  if (holdings) parts.push(holdings);
  const nftHoldings = nftsOf(a.nfts);
  if (nftHoldings) parts.push(nftHoldings);
  // Transactions, token transfers and internal calls, one tab at a time (as on Etherscan).
  const tab = q.get("tab");
  const tabList = [
    ["", `Transactions (${group(a.tx_count)})`, true],
    ["tokens", `Token transfers (${group(a.token_transfer_count || 0)})`, a.token_transfer_count > 0],
    ["nfts", "NFT transfers", Boolean(a.nfts?.length || a.collection)],
    ["internal", `Internal calls (${group(a.internal_count || 0)})`, a.internal_count > 0],
  ].filter(([, , shown]) => shown);
  const current = tabList.some(([key]) => key === tab) ? tab : "";
  const tabs =
    tabList.length > 1
      ? h(
          "p",
          { class: "tabs", role: "tablist" },
          tabList.map(([key, text]) =>
            h("a", { href: key ? `/address/${addr}?tab=${key}` : `/address/${addr}`, role: "tab", "aria-selected": String(key === current) }, text),
          ),
        )
      : null;
  if (current === "tokens") {
    parts.push(section(null, tabs, await transfersOf(addr, a.token_transfer_count)));
  } else if (current === "nfts") {
    parts.push(section(null, tabs, await nftTransfersOf(addr)));
  } else if (current === "internal") {
    parts.push(section(null, tabs, await internalOf(addr, a.internal_count)));
  } else {
    parts.push(
      section(
        tabs ? null : "Transactions",
        tabs,
        a.tx_count > a.txs.length ? h("p", { class: "muted" }, `The latest ${a.txs.length} of ${group(a.tx_count)}.`) : null,
        table(TX_HEADERS(), a.txs.map(txRow), "This account has no transactions yet."),
      ),
    );
  }
  return { title: name || short(addr), el: h("div", {}, parts) };
}

// ── Contracts and holders ───────────────────────────────────────────────────

export async function contracts() {
  const state = await api.get("/api/state");
  setNetwork(state.network);
  const list = state.chain.contracts || [];
  const described = await Promise.all(
    list.map((s) => api.get(`/api/contract?address=${s.address}`).catch(() => null)),
  );
  const sources = await Promise.all(
    list.map((s) => (s.runs === "riscv" ? api.get(`/api/explorer/source?address=${s.address}`).catch(() => null) : null)),
  );
  const rows = list.map((s, i) => {
    const d = described[i];
    const methods = d?.abi?.methods?.length;
    return [
      party(d?.contract || { address: s.address }),
      h("span", {}, d?.abi?.name || h("span", { class: "muted" }, "no ABI")),
      h("span", { class: "kind" }, s.runs === "riscv" ? "RISC-V" : "Built in"),
      s.runs === "riscv" ? sourceBadge(sources[i]) ?? h("span", { class: "muted" }, "not published") : h("span", { class: "muted" }, "in Qwill"),
      h("span", { class: "num" }, methods ? group(methods) : "—"),
      h("span", { class: "num" }, group(s.entries)),
      h("span", { class: "num muted" }, d ? coins(d.balance) : ""),
    ];
  });
  return {
    title: "Contracts",
    el: h(
      "div",
      {},
      head("Contracts", h("p", { class: "muted" }, "Smart contracts on Qwill. Built-in contracts run in the node; RISC-V contracts were deployed by people.")),
      section(null, table(["Contract", "Interface", "Runs as", "Source", "Methods", "Stored values", `Holds (${COIN.symbol})`], rows, "No contracts yet.")),
    ),
  };
}

export async function holders(q) {
  const data = await api.get("/api/explorer/holders?limit=100");
  const fmt = (v) => coins(v);
  const rows = data.top.map((r, i) => [
    h("span", { class: "num muted" }, String(i + 1)),
    party(r.account),
    h("span", { class: "num" }, fmt(r.balance)),
    h(
      "span",
      { class: "share" },
      h("span", { class: "share-bar", vars: { "--share": `${Math.max(0.5, r.share_x100 / 100)}%` } }),
      h("span", { class: "num" }, `${(r.share_x100 / 100).toFixed(2)}%`),
    ),
  ]);
  return {
    title: "Holders",
    el: h(
      "div",
      {},
      head("Holders"),
      section(
        null,
        facts([
          ["Issued", `${fmt(data.issued)} ${data.coin}`],
          ["Holders", group(data.holders)],
        ]),
        table(["Rank", "Account", `Balance (${data.coin})`, "Share"], rows),
      ),
    ),
  };
}

// ── Search ───────────────────────────────────────────────────────────────

export async function search(q) {
  const text = q.trim();
  if (/^0x[0-9a-fA-F]{40}$/.test(text)) {
    go(`/address/${text.toLowerCase()}`, { replace: true });
    return h("div");
  }
  let found;
  try {
    found = await api.get(`/api/explorer/search?q=${encodeURIComponent(text)}`);
  } catch (error) {
    if (error.kind && error.kind !== "error") throw error;
    return {
      title: "Not found",
      el: h(
        "div",
        { class: "missing" },
        head("Nothing matches"),
        h("p", {}, error.message),
        h("p", { class: "muted" }, "Search takes an address (0x and 40 hex digits), an @name, a token symbol, a collection name, a transaction id, a block hash or a slot number."),
        searchForm(true),
      ),
    };
  }
  const path = { block: `/block/${found.id}`, tx: `/tx/${found.id}`, address: `/address/${found.id}`, token: `/token/${found.id}`, collection: `/collection/${found.id}` }[found.kind];
  go(path || "/", { replace: true });
  return h("div");
}

// ── Settings ─────────────────────────────────────────────────────────────

export function settings() {
  const input = h("input", { type: "url", value: api.node(), placeholder: "https://node.example.org", required: true, "aria-label": "Node URL" });
  const note = h("p", { class: "muted", role: "status" });
  const form = h(
    "form",
    {
      class: "node-form",
      on: {
        async submit(event) {
          event.preventDefault();
          const before = api.node();
          try {
            api.setNode(input.value);
          } catch (error) {
            note.textContent = error.message;
            return;
          }
          note.textContent = "Checking the node…";
          try {
            const state = await api.get("/api/state");
            setNetwork(state.network);
            note.textContent = `Connected: ${state.network}, slot ${group(state.slot)}.`;
            refreshFooter();
          } catch (error) {
            api.setNode(before);
            note.textContent = `${error.message} Keeping ${before || "the old node"}.`;
          }
        },
      },
    },
    h("label", {}, "Qwill node", input),
    h("button", { class: "btn", type: "submit" }, "Use this node"),
  );
  const reset = api.isDefault() || !api.defaultNode()
    ? null
    : h("button", {
        class: "btn quiet",
        type: "button",
        on: {
          click() {
            api.setNode("");
            input.value = api.node();
            refreshFooter();
            note.textContent = "Back to the default node.";
          },
        },
      }, "Use the default node");

  const walletState = wallet.installed()
    ? wallet.account()
      ? h("p", {}, "Qwill Wallet is connected: ", party({ address: wallet.account() }, { full: true }))
      : h("p", {}, "Qwill Wallet is installed but not connected to Qwillscan. Use the button at the top.")
    : h(
        "div",
        {},
        h("p", {}, "Qwill Wallet isn't installed in this browser. Qwillscan reads without it; you need it to call contracts from the Write tab."),
        h(
          "ol",
          { class: "steps-list" },
          h("li", {}, "Build it: in the Qwill repository, run ", h("code", {}, "npm install && npm run build"), " in ", h("code", {}, "wallet-extension/"), "."),
          h("li", {}, "Open ", h("code", {}, "chrome://extensions"), ", turn on Developer mode, choose Load unpacked and pick ", h("code", {}, "wallet-extension/dist"), "."),
          h("li", {}, "Reload this page."),
        ),
      );

  return {
    title: "Settings",
    el: h(
      "div",
      {},
      head("Settings"),
      section("Node", h("p", {}, "Qwillscan reads the chain from one Qwill node. Point it at another to explore a different network, or your own devnet."), form, reset, note),
      section("Wallet", walletState),
    ),
  };
}

// ── Problems ─────────────────────────────────────────────────────────────

export function notFound(path) {
  return {
    title: "Not found",
    el: h("div", { class: "missing" }, head("No such page"), h("p", {}, `Nothing lives at ${path}.`), searchForm(true)),
  };
}

export function problem(error) {
  const down = error?.kind === "down" || error?.kind === "unset" || error?.kind === "refused";
  return {
    title: down ? "Waiting for the node" : "Couldn't load this",
    el: h(
      "div",
      { class: "missing" },
      head(down ? "Waiting for the node" : "Couldn't load this"),
      h("p", {}, error?.message || String(error)),
      down
        ? h("p", { class: "muted" }, "If the node was just deployed, it may still be starting. ", h("a", { href: "/settings" }, "Choose another node"), ".")
        : null,
      h("p", {}, h("button", { class: "btn", type: "button", on: { click: () => location.reload() } }, "Try again")),
    ),
  };
}
