// Charts, the fee tracker and pending transactions: how the chain is doing
// over time and right now.

import { h, fill } from "./dom.js";
import * as api from "./node.js";
import { chart } from "./charts.js";
import { group, coins, money, COIN, percent, plural, KINDS } from "./format.js";
import { party, section, table, head, facts, every } from "./pages.js";

const qwl = (units) => Number(units) / 10 ** COIN.decimals;

function labeller(bucketMs) {
  const hourly = bucketMs < 86_400_000;
  return (ms, long = false) => {
    const d = new Date(ms);
    if (hourly) {
      const hm = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
      const day = d.toLocaleDateString([], { month: "short", day: "numeric" });
      return long ? `${day}, ${hm}, for an hour` : `${day} ${hm}`;
    }
    const day = d.toLocaleDateString([], { month: "short", day: "numeric", timeZone: "UTC" });
    return long ? `${day} (UTC), for a day` : day;
  };
}

// ── Charts ───────────────────────────────────────────────────────────────

export async function charts(q) {
  const daily = q.get("by") === "day";
  const data = await api.get(daily ? "/api/explorer/series?bucket=day&points=30" : "/api/explorer/series?bucket=hour&points=48");
  const label = labeller(data.bucket_ms);
  const pts = data.points;
  const count = (key) => (p) => Number(p[key]);
  const whole = (v) => Math.round(v).toLocaleString("en-US");
  const pct = (v) => `${(+v).toFixed(1)}%`;
  const amount = (v) => `${v.toLocaleString("en-US", { maximumFractionDigits: 4 })} ${COIN.symbol}`;
  const span = daily ? "the last 30 days (UTC)" : "the last 48 hours";

  const grid = h(
    "div",
    { class: "charts" },
    chart({ title: "Transactions", points: pts, value: count("txs"), format: whole, label }),
    chart({ title: "Active accounts", points: pts, value: count("active"), format: whole, label, note: "Accounts a transaction was about: sent, received, or a contract it called." }),
    chart({ title: "New accounts", points: pts, value: count("new_accounts"), format: whole, label, note: "Accounts seen for the first time." }),
    chart({ title: "Token transfers", points: pts, value: count("token_transfers"), format: whole, label }),
    chart({ title: "New tokens", points: pts, value: count("new_tokens"), format: whole, label }),
    chart({ title: "Fees paid", points: pts, value: (p) => qwl(p.fees), format: amount, label }),
    chart({ title: `${COIN.symbol} supply`, points: pts, value: (p) => qwl(p.supply), format: amount, kind: "line", headline: "latest", label, note: `New ${COIN.symbol} is minted every block as validator rewards; the base fee above the floor is burned.` }),
    chart({ title: "Block fill", points: pts, value: (p) => Number(p.fill_permille) / 10, format: pct, kind: "line", headline: "latest", label, floor: 10, note: "Transactions per block, as a share of the most a block holds." }),
    chart({ title: "Finalized slots", points: pts, value: (p) => (p.blocks + p.skipped ? Number(p.finality_permille) / 10 : 0), format: pct, kind: "line", headline: "latest", label, floor: 100, note: "Share of slots that became a block." }),
  );

  return {
    title: "Charts",
    el: h(
      "div",
      {},
      head(
        "Charts",
        h("p", { class: "muted" }, `The chain over ${span}. Hover a chart for each ${daily ? "day" : "hour"}, or open its table.`),
        h(
          "p",
          { class: "tabs", role: "tablist" },
          h("a", { href: "/charts", role: "tab", "aria-selected": String(!daily) }, "By hour"),
          h("a", { href: "/charts?by=day", role: "tab", "aria-selected": String(daily) }, "By day"),
        ),
      ),
      h("p", {}, h("a", { href: "/fees" }, "Fee tracker"), " · ", h("a", { href: "/pending" }, "Pending transactions"), " · ", h("a", { href: "/epochs" }, "Epochs")),
      grid,
    ),
  };
}

// ── Fees ─────────────────────────────────────────────────────────────────

function fillMeter(permille, label) {
  return h(
    "span",
    { class: "meter", role: "meter", "aria-label": label, "aria-valuemin": "0", "aria-valuemax": "1000", "aria-valuenow": String(permille) },
    h("span", { class: "meter-bar", vars: { "--fill": `${Math.min(100, permille / 10)}%` } }),
    h("span", { class: "num" }, percent(permille)),
  );
}

export async function fees() {
  const f = await api.get("/api/explorer/fees");
  const s = f.schedule;
  const busy = f.recent_fill_permille >= 800 || f.pending > f.pending_max / 2;
  return {
    title: "Fee tracker",
    el: h(
      "div",
      {},
      head(
        "Fee tracker",
        h("p", { class: "muted" }, "Fees follow demand, as on Ethereum: each block has a base fee that rises when blocks are more than half full and falls when they are less. A tip on top goes to the block's proposer."),
      ),
      section(
        "Right now",
        facts([
          ["Blocks", h("span", { class: "stack" }, fillMeter(f.recent_fill_permille, "Block fill"), h("span", { class: "muted" }, ` full, over the last ${plural(f.recent_slots, "slot")}`))],
          ["Gas", h("span", { class: "stack" }, fillMeter(f.recent_gas_fill_permille, "Gas fill"), h("span", { class: "muted" }, " of the block gas limit"))],
          ["Waiting", h("span", {}, h("a", { href: "/pending" }, plural(f.pending, "transaction")), h("span", { class: "muted" }, ` (room for ${group(f.pending_max)})`))],
          ["Base fee", s.base_fee === undefined ? null : h("span", {}, `${money(s.base_fee)} per gas`, h("span", { class: "muted" }, BigInt(s.base_fee) > BigInt(s.base_fee_floor) ? ` (the floor is ${money(s.base_fee_floor)}; the part above it is burned)` : " (the floor: nothing is burned)"))],
          ["Outlook", busy ? "Busy: the base fee is rising, and a transaction may wait a slot or two for room in a block." : "Quiet: a transaction lands in the next block at the floor price."],
        ]),
      ),
      section(
        "What things cost",
        table(
          ["Transaction", `Fee (${COIN.symbol})`, "How we know"],
          f.examples.map((e) => [e.what, h("span", { class: "num" }, coins(e.fee)), h("span", { class: "muted" }, e.how)]),
        ),
        h(
          "p",
          { class: "muted" },
          `At the floor price a fee is ${money(s.base)}, plus ${money(s.per_gas)} for each unit of gas a call uses, plus ${money(s.per_deploy_byte)} for each byte of code a deploy leaves on the chain; the base fee scales all of it, and the examples above are at today's. `,
          `Your wallet reserves the most a transaction could use (its gas limit) and gets back what it didn't. A block holds ${group(s.max_txs_per_block)} transactions and ${group(s.block_gas_limit)} gas.`,
        ),
      ),
      section(
        `What the last ${plural(f.sampled, "transaction")} paid`,
        table(
          ["Kind", "Count", "Median", "Average", "Lowest", "Highest"],
          f.paid.map((p) => [
            KINDS[p.kind] || p.kind,
            h("span", { class: "num" }, group(p.count)),
            h("span", { class: "num" }, coins(p.median)),
            h("span", { class: "num" }, coins(p.average)),
            h("span", { class: "num muted" }, coins(p.lowest)),
            h("span", { class: "num muted" }, coins(p.highest)),
          ]),
          "Nothing has paid a fee yet.",
        ),
        h("p", { class: "muted" }, "Vote-key announcements and leaving a seat are free, so they aren't counted."),
      ),
    ),
  };
}

// ── Pending ──────────────────────────────────────────────────────────────

export async function pending() {
  const body = h("div");
  const draw = (p) =>
    fill(
      body,
      h("p", { class: "muted" }, `${plural(p.count, "transaction")} waiting (room for ${group(p.max)}). The next block is slot ${group(p.next_slot)}; it takes them in this order.`),
      table(
        ["#", "Transaction", "Kind", "From", "To", "Amount", `Most it pays (${COIN.symbol})`],
        p.txs.map((t, i) => [
          h("span", { class: "num muted" }, String(i + 1)),
          h("span", { class: "mono", title: t.id }, `${t.id.slice(0, 12)}…`),
          h("span", { class: "kind" }, KINDS[t.kind] || t.kind),
          t.from ? party(t.from) : h("span", { class: "muted" }, "—"),
          t.to ? party(t.to) : h("span", { class: "muted" }, "—"),
          h("span", { class: "num" }, t.amount ? money(t.amount) : ""),
          h("span", { class: "num muted" }, t.fee_cap ? coins(t.fee_cap) : "—"),
        ]),
        "Nothing is waiting: everything sent so far is in a block.",
      ),
    );
  draw(await api.get("/api/explorer/pending?limit=100"));
  const stop = every(2000, async () => draw(await api.get("/api/explorer/pending?limit=100")));
  return {
    title: "Pending transactions",
    el: h("div", {}, head("Pending transactions", h("p", { class: "muted" }, "Sent, checked, and waiting for a block. This page follows along.")), section(null, body)),
    stop,
  };
}
