// The chain's vital signs: block speed, finality, throughput and so on.
//
// `mountStats(parent, { compact })` builds the tiles once and returns an
// `update(state)` function. The numbers come from `state.stats`, which the node
// builds (see `node/explorer.rs`); this file only formats them.
//
// Dev notes:
// - The node sends whole numbers (parts per thousand, hundredths), never
//   floats, so the same figures read the same everywhere. Formatting is here.
// - "Block time" is what *this node's clock* saw between slots. The chain has
//   no clock of its own: its rules count slots of `slot_seconds` each. Both are
//   shown so a fast devnet is not mistaken for a fast chain.
// - A tile with nothing to say yet shows a dash, not zero.

import { h, fill } from "./dom.js";
import { group, plural, span, tokens } from "./format.js";

const DASH = "–";

/** 998 -> "99.8%" */
const pct = (permille) => `${(permille / 10).toFixed(1)}%`;
/** 235 -> "2.35" */
const hundredths = (n) => (n / 100).toFixed(2);
/** 300 -> "0.30 s" */
const seconds = (ms) => `${(ms / 1000).toFixed(2)} s`;

/** Every tile: how to read the stats, in the order shown. `compact` ones also go on the Live page. */
const TILES = [
  {
    id: "block-time",
    label: "Block time",
    compact: true,
    value: (s) => (s.observed_slot_ms ? seconds(s.observed_slot_ms) : DASH),
    note: (s) => `chain rule: ${s.slot_seconds} s per slot`,
  },
  {
    id: "finality",
    label: "Finalized",
    compact: true,
    value: (s) => (s.played ? pct(s.finality_permille) : DASH),
    note: (s) => `${group(s.finalized)} of ${plural(s.played, "slot")}`,
  },
  {
    id: "per-block",
    label: "Transactions per block",
    compact: true,
    value: (s) => (s.window ? hundredths(s.txs_per_block_x100) : DASH),
    note: (s) => `room for ${s.max_txs_per_block}`,
  },
  {
    id: "rate",
    label: "Speed",
    value: (s) => (s.tps_observed_x100 ? `${hundredths(s.tps_observed_x100)} tx/s` : DASH),
    note: (s) => `${hundredths(s.tps_chain_x100)} tx/s at the chain's own pace`,
  },
  {
    id: "fill",
    label: "Block fill",
    value: (s) => (s.window ? pct(s.block_fill_permille) : DASH),
    note: (s) => `${group(s.gas_per_block)} contract gas per block`,
  },
  {
    id: "participation",
    label: "Voting",
    compact: true,
    value: (s) => (s.window ? pct(s.participation_permille) : DASH),
    note: (s) => plural(s.validators, "validator"),
  },
  {
    id: "txs",
    label: "Transactions",
    value: (s) => group(s.txs_total),
    note: (s) => (s.txs_failed ? `${group(s.txs_failed)} did not go through` : "all went through"),
  },
  {
    id: "fees",
    label: "Fees paid",
    value: (s, state) => `${tokens(s.fees_total, state.coin.decimals)} ${state.coin.symbol}`,
    note: (s) => `${group(s.gas_total)} contract gas used`,
  },
  {
    id: "age",
    label: "Chain age",
    value: (s) => span(s.chain_seconds),
    note: (s) => `slot ${group(s.slot)}`,
  },
  {
    id: "accounts",
    label: "Accounts",
    value: (s) => group(s.accounts),
    note: (s) => plural(s.contracts, "contract"),
  },
];

export function mountStats(parent, { compact = false } = {}) {
  const tiles = TILES.filter((tile) => !compact || tile.compact).map((tile) => {
    const value = h("dd", {});
    const note = h("p", { class: "note" });
    const el = h("div", { class: "stat", "data-stat": tile.id }, h("dt", {}, tile.label), value, note);
    return { tile, value, note, el };
  });
  const list = h("dl", { class: compact ? "stats compact" : "stats", "aria-label": "Chain statistics" }, tiles.map((t) => t.el));
  parent.append(list);
  return function update(state) {
    const stats = state.stats;
    if (!stats) return;
    for (const { tile, value, note } of tiles) {
      const text = tile.value(stats, state);
      if (value.textContent !== text) value.textContent = text;
      const line = tile.note(stats, state);
      if (note.textContent !== line) note.textContent = line;
    }
  };
}

/** The sentence that says what "speed" means; shown under the full stats. */
export function statsCaveat(state) {
  const s = state.stats;
  if (!s) return "";
  return `Speeds are measured on this node's own clock over the last ${plural(s.window, "slot")}; the chain itself only counts slots of ${s.slot_seconds} seconds. The explorer remembers ${group(s.blocks_recorded)} blocks, since slot ${group(s.oldest_recorded_slot)}, and starts over when the node restarts.`;
}
