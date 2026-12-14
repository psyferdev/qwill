// Live: the validators seated around a table, slot by slot.
//
// Each slot, the validator whose turn it is (the leader) proposes a block and
// the others vote. Here that looks like: the leader's seat glows, a line runs
// from each voter to the middle, and a ring pulses as the slot is finalized.
// A seat that goes quiet fades; a skipped slot flashes the leader's seat in
// red. The arc around the middle is how far through its epoch the chain is.
//
// Dev notes:
// - Seats are laid out evenly, in the node's order, starting at the top.
// - Nothing here decides anything; it draws what the state says. The only
//   thing it remembers is the last slot it animated, so a slot animates once.

import { h, svg, fill } from "./dom.js";
import { group, money, plural, tokens } from "./format.js";
import { fractionOf } from "./epoch.js";
import { mountStats } from "./stats.js";

export const title = "Live";

export function lede(state) {
  const { played, finalized, issued, bonded, mempool } = state.chain;
  if (played === 0) return "Waiting for the first slot.";
  const waiting = mempool ? `, ${plural(mempool, "transaction")} waiting for a block` : "";
  return `${finalized} of ${plural(played, "slot")} finalized. ${money(state, issued)} exist (${money(state, bonded)} locked in seats)${waiting}.`;
}

// ── Settings ───────────────────────────────────────────────────────────
const CENTER = 300;
const RING = 215;
const SEAT = 28;
const HALO = 37;
const BOOK_LENGTH = 14;
const ARC = 132; // radius of the epoch arc around the hub

let parts = null;
let seatKey = "";
let animated = -1;
let updateStats = null;

export function mount(root) {
  const seats = svg("g");
  const votes = svg("g");
  const pulse = svg("circle", { class: "pulse", cx: CENTER, cy: CENTER, r: ARC });
  const hubSlot = svg("text", { class: "hub-slot", x: CENTER, y: CENTER + 18 });
  const hubNote = svg("text", { class: "hub-note", x: CENTER, y: CENTER + 52 });
  // Starts at the top and runs clockwise, like the seats.
  const hubArc = svg("circle", {
    class: "hub-arc", cx: CENTER, cy: CENTER, r: ARC,
    transform: `rotate(-90 ${CENTER} ${CENTER})`,
    "stroke-dasharray": String(2 * Math.PI * ARC),
  });
  const picture = svg(
    "svg",
    { class: "table", viewBox: "6 6 588 588", role: "img", "aria-label": "The validators seated around a table" },
    svg("circle", { class: "ring", cx: CENTER, cy: CENTER, r: RING }),
    svg("circle", { class: "ring inner", cx: CENTER, cy: CENTER, r: 160 }),
    svg("circle", { class: "hub-track", cx: CENTER, cy: CENTER, r: ARC }),
    votes, pulse, hubArc, seats, hubSlot, hubNote,
  );
  const book = h("ol", { class: "book" });
  const strip = h("div", { class: "strip" });
  updateStats = mountStats(strip, { compact: true });
  root.append(
    strip,
    h("div", { class: "cols two" },
      h("div", { class: "table-wrap" }, picture),
      h("section", { class: "sec" }, h("header", {}, h("h2", {}, "Recent slots"), h("p", {}, "latest first")), book)),
  );
  parts = { seats, votes, pulse, hubSlot, hubNote, hubArc, book };
}

export function update(state, ctx) {
  updateStats(state);
  const last = state.slots[state.slots.length - 1];
  drawSeats(state, ctx, last);
  drawHub(state);
  if (last && last.slot > animated) {
    if (animated >= 0) celebrate(state, last);
    animated = last.slot;
  }
  drawBook(state, ctx);
}

// ── Seats ──────────────────────────────────────────────────────────────
function seatAt(index, count) {
  const angle = -Math.PI / 2 + (index / count) * 2 * Math.PI;
  return { x: CENTER + RING * Math.cos(angle), y: CENTER + RING * Math.sin(angle), angle };
}

function drawSeats(state, ctx, last) {
  const names = state.validators.map((v) => v.name);
  const key = names.join(",");
  if (key !== seatKey) { // the table changed: rebuild the seats
    seatKey = key;
    fill(parts.seats, state.validators.map((validator, i) => {
      const at = seatAt(i, names.length);
      const label = { x: CENTER + (RING + 54) * Math.cos(at.angle), y: CENTER + (RING + 54) * Math.sin(at.angle) };
      return svg("g", { class: "seat", "data-name": validator.name, style: `--c:${ctx.colorOf(validator.name)}` },
        svg("circle", { class: "halo", cx: at.x, cy: at.y, r: HALO }),
        svg("circle", { class: "body", cx: at.x, cy: at.y, r: SEAT, style: "fill:var(--c)" }),
        svg("text", { class: "initial", x: at.x, y: at.y }, validator.name[0].toUpperCase()),
        svg("text", { class: "name", x: label.x, y: label.y }, validator.name),
        svg("text", { class: "note", x: label.x, y: label.y + 20 }));
    }));
  }
  const absent = new Set(last && last.result === "final" ? last.absent : []);
  const proposer = last && last.result === "final" ? last.proposer : null;
  const failed = last && last.result === "skip" ? last.leader : null;
  for (const seat of parts.seats.children) {
    const name = seat.dataset.name;
    const validator = state.validators.find((v) => v.name === name);
    const silent = absent.has(name) || (validator && !validator.active);
    seat.classList.toggle("leader", name === proposer);
    seat.classList.toggle("skipped", name === failed);
    seat.classList.toggle("next", name === state.next_leader && name !== proposer);
    seat.classList.toggle("out", silent);
    seat.querySelector(".note").textContent = name === state.next_leader ? "up next" : silent ? "silent" : "";
  }
}

function drawHub(state) {
  parts.hubSlot.textContent = group(state.slot);
  const done = fractionOf(state.epoch);
  parts.hubNote.textContent = `epoch ${group(state.epoch.number)}, ${Math.floor(done * 100)}% through`;
  parts.hubArc.setAttribute("stroke-dashoffset", String(2 * Math.PI * ARC * (1 - done)));
}

// ── One slot, as motion ────────────────────────────────────────────────
function celebrate(state, slot) {
  if (slot.result !== "final") return;
  const count = state.validators.length;
  const lines = [];
  state.validators.forEach((validator, i) => {
    if (slot.absent.includes(validator.name) || !validator.active) return;
    const from = seatAt(i, count);
    const bend = 40; // curve each line a little so they do not pile up
    const mx = (from.x + CENTER) / 2 + bend * Math.sin(from.angle);
    const my = (from.y + CENTER) / 2 - bend * Math.cos(from.angle);
    const path = svg("path", {
      class: "vote", d: `M ${from.x.toFixed(1)} ${from.y.toFixed(1)} Q ${mx.toFixed(1)} ${my.toFixed(1)} ${CENTER} ${CENTER}`,
      style: `stroke:${getComputedStyle(parts.seats.children[i].querySelector(".body")).fill}`,
    });
    const length = 260;
    path.style.strokeDasharray = String(length);
    path.style.setProperty("--len", String(length));
    lines.push(path);
  });
  fill(parts.votes, lines);
  requestAnimationFrame(() => lines.forEach((line) => line.classList.add("go")));
  parts.pulse.classList.remove("go");
  void parts.pulse.getBoundingClientRect(); // restart the animation
  parts.pulse.classList.add("go");
}

// ── Recent slots ───────────────────────────────────────────────────────
function drawBook(state, ctx) {
  const entries = state.slots.slice(-BOOK_LENGTH).reverse();
  if (!entries.length) {
    fill(parts.book, h("li", { class: "empty" }, "Nothing has happened yet."));
    return;
  }
  fill(parts.book, entries.map((slot) => entry(slot, state, ctx)));
}

function entry(slot, state, ctx) {
  if (slot.result === "skip") {
    return h("li", { class: "entry skip" },
      h("span", { class: "slotno" }, slot.slot),
      h("div", { class: "what" },
        `${slot.leader || "Nobody"} was due to propose, and the slot was skipped.`,
        h("div", { class: "sub bad" }, slot.reason)));
  }
  const quorum = `${slot.voters} of ${slot.validators} voted`;
  const subs = [
    ...slot.activated.map((name) => h("div", { class: "sub" }, `${name}'s new vote key went live.`)),
    ...slot.txs.map((tx) => h("div", { class: tx.ok ? "sub" : "sub bad" }, tx.text)),
    slot.rewards.length
      ? h("div", { class: "pay" }, `Paid ${slot.rewards.map((r) => `${r.who} ${tokens(r.amount, state.coin.decimals, state.coin.decimals)}`).join(", ")} ${state.coin.symbol}${BigInt(slot.fees) > 0n ? `, and ${money(state, slot.fees)} in fees` : ""}`)
      : null,
  ];
  return h("li", { class: "entry" },
    h("span", { class: "slotno" }, slot.slot),
    h("div", { class: "what" },
      h("span", { style: `color:${ctx.colorOf(slot.proposer)}` }, slot.proposer), " proposed it. ",
      h("span", { class: slot.absent.length ? "bad" : "muted" }, slot.absent.length ? `${quorum}; ${slot.absent.join(", ")} stayed silent.` : `${quorum}.`),
      subs));
}
