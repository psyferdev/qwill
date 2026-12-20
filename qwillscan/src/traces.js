// What a transaction did inside: every event it emitted, and every call
// between contracts ("internal transactions").

import { h } from "./dom.js";
import * as api from "./node.js";
import { group, money, ago, when } from "./format.js";
import { party, txLink, blockLink, facts, table } from "./pages.js";
import { contractInfo, logsTable } from "./contract.js";
import { tokenAmount } from "./chain.js";

/** A party field, or the right word for the zero address. */
function who(p, zeroWord = "nobody") {
  return /^0x0{40}$/.test(p?.address || "") ? h("span", { class: "kind" }, zeroWord) : party(p);
}

/** An NFT event's token, as a link to its page. */
function nftLink(e) {
  const address = e.collection?.address || e.contract?.address;
  const name = e.collection?.name ? `${e.collection.name} ` : "";
  return h("a", { href: `/nft/${address}/${e.id}` }, `${name}#${group(e.id)}`);
}

/** One typed event's fields, as label → value rows. */
function fields(e) {
  switch (e.name) {
    case "Transfer":
      return [["From", who(e.from, "minted")], ["To", who(e.to, "burned")], ["Amount", tokenAmount(e.amount, e.token)]];
    case "Approval":
      return [["Owner", party(e.owner)], ["Spender", party(e.spender)], ["Allowance", tokenAmount(e.amount, e.token)]];
    case "RoleGranted":
    case "RoleRevoked":
      return [["Role", h("code", {}, e.role)], ["Account", party(e.account)], ["By", party(e.sender)]];
    case "OwnershipTransferred":
      return [["From", who(e.previous)], ["To", who(e.new)]];
    case "Paused":
    case "Unpaused":
      return [["By", party(e.account)]];
    case "SpaceCreated":
      return [["Space", group(e.space)], ["Owner", party(e.owner)]];
    case "NameClaimed":
      return [["Owner", party(e.owner)]];
    case "Posted":
      return [["Post", group(e.post)], ["Author", party(e.author)], ["Reply to", e.reply_to ? group(e.reply_to) : null]];
    case "MediaAdded":
      return [["Owner", party(e.owner)], ["Size", `${group(e.size)} bytes`]];
    case "NftTransfer":
      return [["Token", nftLink(e)], ["From", who(e.from, "minted")], ["To", who(e.to, "burned")]];
    case "EditionTransfer":
      return [["Edition", nftLink(e)], ["From", who(e.from, "minted")], ["To", who(e.to, "burned")], ["Copies", group(e.amount)], ["By", party(e.operator)]];
    case "NftApproval":
      return [["Token", nftLink(e)], ["Owner", party(e.owner)], ["May move it", who(e.approved, "nobody (cleared)")]];
    case "ApprovalForAll":
      return [["Owner", party(e.owner)], ["Operator", party(e.operator)], ["Allowed", e.approved ? "yes" : "no"]];
    case "UriSet":
      return [["Token", nftLink(e)]];
    default:
      return [];
  }
}

/** Every event, in order; `Log` events decoded with their contract's ABI. */
export async function eventsList(events) {
  const items = await Promise.all(
    events.map(async (e) => {
      if (e.name === "Log") {
        const decoded = await logsTable([{ contract: e.contract, topics: e.topics, data: e.data }]);
        return h("li", { class: "event" }, decoded);
      }
      return h(
        "li",
        { class: "event log" },
        h("p", { class: "log-head" }, h("strong", { class: "mono" }, e.name), h("span", { class: "muted" }, " from "), party(e.contract)),
        facts(fields(e)),
      );
    }),
  );
  return h("ol", { class: "logs" }, items);
}

/** A frame's method, by name when the called contract has an ABI that knows it. */
async function methodOf(frame) {
  if (frame.kind === "create") return h("span", { class: "kind" }, "create");
  if (frame.method === undefined) return h("span", { class: "muted" }, "no data");
  const info = await contractInfo(frame.to.address).catch(() => null);
  const named = info?.abi?.methods?.find((m) => m.id === frame.method);
  return named ? h("code", {}, named.name) : h("code", { class: "muted" }, `method ${frame.method}`);
}

/** The calls, as an indented tree in the order they started. */
export async function callsTree(calls) {
  const methods = await Promise.all(calls.map(methodOf));
  const rows = calls.map((c, i) => [
    h(
      "span",
      { class: "call-depth", vars: { "--depth": String(c.depth) } },
      c.depth ? h("span", { class: "muted", "aria-hidden": "true" }, "↳ ") : null,
      party(c.from),
      h("span", { class: "muted" }, " → "),
      party(c.to),
    ),
    methods[i],
    h("span", { class: "num" }, c.value?.length ? c.value.map((v) => money(v.amount)).join(" + ") : ""),
    h("span", { class: "num muted" }, group(c.gas)),
    c.ok ? h("span", { class: "badge badge-ok" }, "OK") : h("span", { class: "badge badge-failed", title: "Undone, with everything it did" }, c.error || "failed"),
  ]);
  return h(
    "div",
    {},
    table(["Call", "Method", "Value", "Gas", "Result"], rows),
    calls.some((c) => !c.ok) ? h("p", { class: "muted" }, "A failed call is undone together with everything it did; the call that made it may still succeed.") : null,
  );
}

/** Calls contracts made to or from `address` (an address page's tab). */
export async function internalOf(address, count) {
  const data = await api.get(`/api/explorer/internal?address=${address}&limit=50`);
  const methods = await Promise.all(data.calls.map((c) => methodOf(c.frame)));
  return h(
    "div",
    {},
    count > data.calls.length ? h("p", { class: "muted" }, `The latest ${data.calls.length} of ${group(count)}.`) : null,
    table(
      ["Transaction", "Block", "From", "To", "Method", "Value", "Result", "Age"],
      data.calls.map((c, i) => [
        txLink(c.tx),
        blockLink(c.slot),
        party(c.frame.from),
        party(c.frame.to),
        methods[i],
        h("span", { class: "num" }, c.frame.value?.length ? c.frame.value.map((v) => money(v.amount)).join(" + ") : ""),
        c.frame.ok ? h("span", { class: "badge badge-ok" }, "OK") : h("span", { class: "badge badge-failed" }, c.frame.error || "failed"),
        h("span", { class: "muted", title: when(c.time_ms) }, ago(c.time_ms)),
      ]),
      "No calls between contracts involve this account.",
    ),
  );
}
