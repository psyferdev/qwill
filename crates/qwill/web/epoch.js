// The epoch: the chain's slow clock, shown as a plain progress bar.
//
// An epoch is a fixed number of slots (the node says how many). The set of
// validators changes only at an epoch start, and an approved runtime upgrade
// takes over at one, so "how far through the epoch are we" is worth a glance.
//
// Dev notes:
// - Everything comes from `state.epoch` (see `epoch_json` in the node's
//   state.rs): number, age, length, next_start, until_next.
// - `epochBar` is the header bar; `fractionOf` is for anything else that
//   wants to draw progress (the hub on the Live page).

import { h } from "./dom.js";
import { group } from "./format.js";

/** How far through its epoch the chain is, 0 up to (not including) 1. */
export function fractionOf(epoch) {
  return epoch.length ? epoch.age / epoch.length : 0;
}

/** "Epoch 3, 41% through", as a labelled progress bar. */
export function epochBar(epoch) {
  const percent = Math.floor(fractionOf(epoch) * 100);
  return h("div", {
    class: "epoch-bar",
    role: "progressbar",
    "aria-label": `Epoch ${epoch.number}`,
    "aria-valuemin": "0",
    "aria-valuemax": String(epoch.length),
    "aria-valuenow": String(epoch.age),
    "aria-valuetext": `${percent}% through epoch ${epoch.number}`,
  },
    h("div", { class: "epoch-label" },
      h("span", {}, `Epoch ${group(epoch.number)}`),
      h("span", { class: "muted" }, `${percent}% · the next begins in ${group(epoch.until_next)} slots`)),
    h("div", { class: "epoch-track" }, h("div", { class: "epoch-fill", style: `width:${percent}%` })));
}
