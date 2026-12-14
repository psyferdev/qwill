// Contracts: the programs that live on the chain. A contract is code that keeps its
// own stored values and runs when a transaction calls it. This page lists
// every contract deployed on the chain, with the address it lives at and whether
// it runs on the RISC-V VM or is compiled into the node.
//
// Dev notes:
// - A fresh devnet has no contracts. They arrive through a `Deploy` transaction
//   (`Body::Deploy` in the chain crate) carrying its RISC-V program. This page has no
//   upload button yet, so it only shows what is there.
// - The address of a contract is made from who deployed it and what the code is,
//   so the same deploy always lands at the same place.

import { h, fill } from "./dom.js";
import { group } from "./format.js";

export const title = "Contracts";

export function lede(state) {
  const count = state.chain.contracts.length;
  return count === 0
    ? "Contracts are programs that live on the chain. None have been deployed here yet."
    : `${group(count)} ${count === 1 ? "contract lives" : "contracts live"} on this chain, each at an address made from who deployed it and what it is.`;
}

let parts = null;

export function mount(root) {
  parts = {
    empty: h("p", { class: "muted" }),
    list: h("ul", { class: "roll" }),
  };
  root.append(h("section", { class: "sec" },
    h("header", {}, h("h2", {}, "Everything deployed")),
    parts.empty,
    parts.list));
}

export function update(state) {
  const contracts = state.chain.contracts;
  parts.empty.hidden = contracts.length > 0;
  parts.empty.textContent = "Nothing is deployed. A contract arrives in a Deploy transaction that carries its RISC-V program, and it is listed here as soon as the block lands.";
  fill(parts.list, contracts.map((contract) =>
    h("li", { class: "row" },
      h("div", { class: "who" }, h("div", {}, h("div", { class: "nm" }, contract.name), h("span", { class: "chip" }, contract.runs === "riscv" ? "RISC-V" : "native"))),
      h("div", { class: "mid" },
        h("div", { class: "addr" }, contract.address),
        h("div", { class: "figures" }, h("span", {}, "code ", h("b", {}, contract.code)), h("span", {}, h("b", {}, group(contract.entries)), " stored values"))),
      h("div"))));
}
