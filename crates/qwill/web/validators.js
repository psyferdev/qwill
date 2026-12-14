// Validators: who is doing the work, and what they earn for it.
//
// Pay follows *utility*: every finalized slot creates a fixed amount of the
// reward coin, shared in proportion to the points each validator earned in
// that slot (votes, proposals, transactions carried). Someone who is absent
// earns nothing, and the chart below makes that visible.
//
// Dev notes:
// - The earnings chart is built from the node's last ~120 slots, so it is a
//   recent-history chart, not an all-time one.
// - Colours come from `ctx.colorOf` (fixed order, never cycled). A legend is
//   always shown, and names are written at the line ends when there are four
//   or fewer, so colour is never the only clue to who is who.

import { h, svg, fill } from "./dom.js";
import { group, money, percent, plural, span, tokens } from "./format.js";

export const title = "Validators";

export function lede(state) {
  const p = state.params;
  const halving = p.halving_slots ? ` That halves every ${group(p.halving_slots)} slots (2 years).` : "";
  return `Each slot creates ${money(state, p.reward_per_slot)} (${money(state, p.reward_per_seat)} per seat), shared by points: ${p.points_vote} for a vote, ${p.points_propose} for proposing, ${p.points_per_tx} per transaction carried.${halving} Fees are shared by the same points.`;
}

// ── Settings ───────────────────────────────────────────────────────────
const W = 720, H = 280;
const M = { left: 52, right: 70, top: 14, bottom: 28 };
const LABEL_MAX_SERIES = 4;
const LABEL_GAP = 14; // least space between two line-end names, in chart units

let parts = null;
let hover = null;
let latest = null;
let ctxRef = null;

export function mount(root, ctx) {
  ctxRef = ctx;
  parts = {
    seats: h("dl", { class: "facts" }),
    seatsNote: h("p", { class: "muted small" }),
    list: h("ul", { class: "roll" }),
    chart: h("div", { class: "chart" }),
    svg: svg("svg", { viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": "Rewards earned by each validator over recent slots" }),
    legend: h("div", { class: "legend" }),
    table: h("div", { hidden: true }),
    tip: h("div", { class: "tip", hidden: true }),
    toggle: h("button", { class: "tablelink", type: "button" }, "Show as a table"),
  };
  parts.toggle.addEventListener("click", () => {
    parts.table.hidden = !parts.table.hidden;
    parts.svg.parentElement.hidden = !parts.table.hidden;
    parts.toggle.textContent = parts.table.hidden ? "Show as a table" : "Show as a chart";
  });
  const figure = h("div", {}, parts.svg);
  parts.chart.append(figure, parts.legend, parts.tip, parts.table);
  root.append(
    h("section", { class: "sec" }, h("header", {}, h("h2", {}, "The validator set")), parts.seats, parts.seatsNote),
    h("section", { class: "sec" }, h("header", {}, h("h2", {}, "The roll"), h("p", {}, "earnings since the node started")), parts.list),
    h("section", { class: "sec" },
      h("header", {}, h("h2", {}, "Earnings over the last slots"), parts.toggle),
      parts.chart),
  );
  parts.svg.addEventListener("pointermove", onMove);
  parts.svg.addEventListener("pointerleave", () => { hover = null; drawCursor(); });
}

export function update(state, ctx) {
  latest = state;
  drawSeats(state);
  drawRoll(state, ctx);
  drawChart(state, ctx);
}

// ── The roll ───────────────────────────────────────────────────────────
function drawRoll(state, ctx) {
  const total = state.validators.reduce((sum, v) => sum + BigInt(v.earned), 0n);
  fill(parts.list, state.validators.map((v) => {
    const share = total ? Number((BigInt(v.earned) * 1000n) / total) / 10 : 0;
    const life = v.key.capacity ? v.key.left / v.key.capacity : 0;
    const missed = v.missed_votes + v.missed_turns;
    return h("li", { class: "row", vars: { "--c": ctx.colorOf(v.name) } },
      h("div", { class: "who" },
        h("span", { class: "swatch" }),
        h("div", {},
          h("div", { class: "nm" }, v.name),
          h("div", {},
            v.flaky ? h("span", { class: "chip warn" }, "flaky") : null, " ",
            seatChip(v, state)))),
      h("div", { class: "mid" },
        h("div", { class: "bar", role: "img", "aria-label": `${share}% of all earnings` }, h("i", { style: `width:${share}%` })),
        h("div", { class: "figures" },
          h("span", {}, h("b", {}, share.toFixed(1), "%"), " of pay"),
          h("span", {}, h("b", {}, group(v.points)), " points"),
          h("span", {}, h("b", {}, v.votes), " votes"),
          h("span", {}, h("b", {}, v.proposals), " blocks proposed"),
          h("span", {}, h("b", {}, v.txs_served), " transactions carried"),
          h("span", { class: missed ? "bad" : "" }, h("b", {}, missed), " missed"),
          v.status === "left" ? null : h("span", {}, h("b", {}, money(state, v.bond)), " bonded"),
          h("span", { title: `${plural(v.key.left, "slot")} left on this vote key` },
            "key ", h("b", {}, `${Math.round(life * 100)}%`), " left"))),
      h("div", {},
        h("div", { class: "earn" }, money(state, v.earned)),
        BigInt(v.earned_fees) > 0n ? h("div", { class: "muted small" }, "+ ", money(state, v.earned_fees), " in fees") : null,
        h("div", { class: "row-actions" },
          h("button", { class: "btn small devnet-only", type: "button", disabled: v.rotating || v.status === "left", on: { click: () => ctx.act("rotate", { validator: v.name }) } },
            v.rotating ? "Key on its way" : "Rotate key"),
          seatButton(v, state, ctx))));
  }));
}

// ── The validator set ───────────────────────────────────────────────────────
function drawSeats(state) {
  const s = state.seats;
  const waiting = s.waiting.map((w) => w.name).join(", ");
  fill(parts.seats,
    fact("Seats voting", `${s.voting} of ${s.max}` + (s.held > s.voting ? `, ${s.held - s.voting} unbonding` : "")),
    fact("Bond per seat", `${group(s.bond)} ${state.coin.symbol}`),
    fact("Next change", `slot ${s.next_change}`),
    fact("Applying", waiting || "nobody"));
  const wait = s.unbond_epochs * state.epoch.length * s.slot_seconds;
  const back = s.unbond_epochs === 0
    ? "in the same slot it stops voting"
    : `about ${span(wait)} after it stops voting (${plural(s.unbond_epochs, "epoch")}, at ${s.slot_seconds} seconds a slot)`;
  parts.seatsNote.textContent = `One account is one seat and one seat is one vote, whatever the bond and however many nodes it runs. The validator set changes only at an epoch start: a new seat starts voting then, and a seat that leaves stops then. The bond comes back ${back}. The set never drops below ${s.min} seats.`;
}

const fact = (term, text) => h("div", {}, h("dt", {}, term), h("dd", {}, text));

function seatChip(v, state) {
  if (v.status === "left") return h("span", { class: "chip" }, "left the set");
  if (v.status === "leaving") {
    return h("span", { class: "chip warn" }, v.leaves_at > state.slot ? `leaves at slot ${v.leaves_at}` : `bond back at slot ${v.release_at}`);
  }
  if (v.active) return null;
  const starts = Math.max(v.next_key_slot ?? 0, v.key.first_slot);
  return h("span", { class: "chip" }, starts > state.slot ? `votes from slot ${starts}` : "no live key");
}

function seatButton(v, state, ctx) {
  const s = state.seats;
  if (v.status === "left") {
    const short = BigInt(v.coins) < BigInt(s.bond);
    return h("button", { class: "btn small devnet-only", type: "button", disabled: short, title: short ? `A seat needs ${group(s.bond)} ${state.coin.symbol}` : "", on: { click: () => ctx.act("join", { name: v.name }) } }, "Take a seat");
  }
  if (v.status === "leaving") return h("button", { class: "btn small", type: "button", disabled: true }, v.leaves_at > state.slot ? "Leaving" : "Unbonding");
  const last = s.staying <= s.min;
  return h("button", { class: "btn small danger devnet-only", type: "button", disabled: last, title: last ? `The validator set cannot drop below ${s.min} seats` : "", on: { click: () => ctx.act("leave", { name: v.name }) } }, "Leave the set");
}

// ── The chart ──────────────────────────────────────────────────────────
/** A chart value (whole coins, maybe fractional) with up to 3 decimals. */
const coinsShown = (v) => v.toLocaleString("en-US", { maximumFractionDigits: 3 });

function series(state) {
  const slots = state.slots;
  return state.validators.map((v) => {
    let running = 0;
    const values = slots.map((slot) => {
      const reward = slot.result === "final" ? slot.rewards.find((r) => r.who === v.name) : null;
      // In whole coins, so the axis reads like the rest of the page.
      if (reward) running += Number(reward.amount) / 10 ** state.coin.decimals;
      return running;
    });
    return { name: v.name, color: ctxRef.colorOf(v.name), values };
  });
}

function drawChart(state) {
  const slots = state.slots;
  if (slots.length < 2) {
    fill(parts.svg, svg("text", { x: W / 2, y: H / 2, class: "axis", "text-anchor": "middle" }, "The chart appears after a few slots."));
    fill(parts.legend);
    return;
  }
  const lines = series(state);
  const top = Math.max(1, ...lines.map((l) => l.values[l.values.length - 1]));
  const niceTop = niceCeil(top);
  const x = (i) => M.left + (i / (slots.length - 1)) * (W - M.left - M.right);
  const y = (v) => H - M.bottom - (v / niceTop) * (H - M.top - M.bottom);
  parts.scale = { x, y, count: slots.length };

  const grid = [0, 1, 2, 3, 4].map((k) => {
    const v = (niceTop / 4) * k;
    return [
      svg("line", { class: "grid", x1: M.left, x2: W - M.right, y1: y(v), y2: y(v) }),
      svg("text", { class: "axis", x: M.left - 8, y: y(v) + 4, "text-anchor": "end" }, coinsShown(v)),
    ];
  });
  const every = Math.max(1, Math.ceil(slots.length / 6));
  const ticks = slots.map((slot, i) => (i % every === 0 ? svg("text", { class: "axis", x: x(i), y: H - 8, "text-anchor": "middle" }, slot.slot) : null));
  const paths = lines.map((line) =>
    svg("path", { class: "series", stroke: line.color, d: line.values.map((v, i) => `${i ? "L" : "M"} ${x(i).toFixed(1)} ${y(v).toFixed(1)}`).join(" ") }));
  const labelled = lines.length <= LABEL_MAX_SERIES
    ? spread(lines.map((line) => ({ name: line.name, y: y(line.values[line.values.length - 1]) + 4 })))
        .map((label) => svg("text", { class: "axis", x: W - M.right + 8, y: label.y, style: "fill:var(--text)" }, label.name))
    : [];
  fill(parts.svg, grid, ticks, paths, labelled, svg("g", { id: "cursor" }));

  fill(parts.legend, lines.map((line) => h("span", {}, h("i", { class: "swatch", style: `background:${line.color}` }), line.name)));
  drawTable(state, lines);
  drawCursor();
}

/** Nudges labels apart so lines that end close together stay readable. */
function spread(labels) {
  const sorted = [...labels].sort((a, b) => a.y - b.y);
  for (let i = 1; i < sorted.length; i++) sorted[i].y = Math.max(sorted[i].y, sorted[i - 1].y + LABEL_GAP);
  return sorted;
}

function niceCeil(value) {
  const power = 10 ** Math.floor(Math.log10(value));
  for (const step of [1, 2, 2.5, 5, 10]) if (step * power >= value) return step * power;
  return 10 * power;
}

function onMove(event) {
  if (!parts.scale) return;
  const box = parts.svg.getBoundingClientRect();
  const px = ((event.clientX - box.left) / box.width) * W;
  const { x, count } = parts.scale;
  let best = 0;
  for (let i = 1; i < count; i++) if (Math.abs(x(i) - px) < Math.abs(x(best) - px)) best = i;
  hover = { index: best, left: event.clientX - box.left, top: event.clientY - box.top };
  drawCursor();
}

function drawCursor() {
  const layer = parts.svg.querySelector("#cursor");
  if (!layer || !latest) return;
  if (!hover || !parts.scale || hover.index >= latest.slots.length) { fill(layer); parts.tip.hidden = true; return; }
  const { x, y } = parts.scale;
  const lines = series(latest);
  const at = x(hover.index);
  fill(layer,
    svg("line", { class: "cursor", x1: at, x2: at, y1: M.top, y2: H - M.bottom }),
    lines.map((line) => svg("circle", { class: "pt", cx: at, cy: y(line.values[hover.index]), r: 4, fill: line.color })));
  const ranked = [...lines].sort((a, b) => b.values[hover.index] - a.values[hover.index]);
  fill(parts.tip,
    h("div", { class: "when" }, `By slot ${latest.slots[hover.index].slot}`),
    ranked.map((line) => h("div", {}, h("span", {}, h("i", { class: "sw", style: `background:${line.color}` }), line.name), h("b", {}, coinsShown(line.values[hover.index])))));
  parts.tip.hidden = false;
  const width = parts.tip.offsetWidth;
  const flip = hover.left + width + 24 > parts.chart.clientWidth;
  parts.tip.style.left = `${flip ? hover.left - width - 14 : hover.left + 14}px`;
  parts.tip.style.top = `${Math.max(0, hover.top - 20)}px`;
}

function drawTable(state, lines) {
  const total = lines.reduce((sum, l) => sum + l.values[l.values.length - 1], 0);
  fill(parts.table, h("table", { class: "data" },
    h("thead", {}, h("tr", {}, h("th", {}, "Validator"), h("th", {}, `${state.coin.symbol} earned in these slots`), h("th", {}, "Share"))),
    h("tbody", {}, lines.map((l) => {
      const earned = l.values[l.values.length - 1];
      return h("tr", {}, h("td", {}, l.name), h("td", {}, coinsShown(earned)), h("td", {}, percent(earned, total)));
    }))));
}
