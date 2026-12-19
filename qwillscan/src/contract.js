// A contract's page panel (Read, Write, Events, Interface), and decoding a call's
// input and a transaction's events with the contracts' ABIs.

import { h, fill } from "./dom.js";
import * as api from "./node.js";
import * as wallet from "./wallet.js";
import { decodeCall, decodeLog, decodeValues, encodeCall, hex, unhex } from "./abi.js";
import { group, coins, money, COIN, short, ago } from "./format.js";
import { party, txLink, blockLink } from "./pages.js";

const abis = new Map(); // contract address -> its /api/contract answer (or null)

export async function contractInfo(address) {
  if (!abis.has(address)) {
    abis.set(address, api.get(`/api/contract?address=${address}`).catch(() => null));
  }
  return abis.get(address);
}

const TYPE_HINT = {
  u8: "0 to 255",
  u64: "a whole number",
  bool: "true or false",
  amount: "smallest units (1 coin = 1000000)",
  units: "a whole number, in the token's smallest units",
  address: "0x and 40 hex digits",
  hash: "0x and 64 hex digits",
  string: "text",
  bytes: "hex, like 0x1234",
};

/** A decoded value as an element: addresses become links. */
function valueEl(v) {
  if (v.type === "address") return party({ address: v.value }, { full: true });
  if (v.type === "amount") return h("span", {}, `${group(v.value)} `, h("span", { class: "muted" }, `(${money(v.value)})`));
  if (v.type === "string") return h("q", { class: "said" }, v.value);
  if (v.type === "u64" || v.type === "u8" || v.type === "units") return h("span", { class: "num" }, group(v.value));
  return h("code", { class: "mono wrap" }, v.text ?? String(v.value));
}

function argsTable(args) {
  if (!args.length) return h("p", { class: "muted" }, "No arguments.");
  return h(
    "dl",
    { class: "facts args" },
    args.map((a) =>
      h("div", { class: "fact" }, h("dt", {}, a.name, h("span", { class: "type" }, a.type)), h("dd", {}, valueEl(a))),
    ),
  );
}

/** "What it called" on a transaction page. */
export async function describeInput(contract, inputHex) {
  const info = await contractInfo(contract);
  let input;
  try {
    input = unhex(inputHex);
  } catch {
    input = new Uint8Array();
  }
  const decoded = decodeCall(info?.abi, input);
  const raw = h("details", { class: "raw" }, h("summary", {}, `Call data (${group(input.length)} bytes)`), h("code", { class: "mono wrap" }, inputHex));
  if (!decoded) {
    return h(
      "div",
      {},
      h("p", { class: "muted" }, info?.abi ? "This call doesn't match the contract's published interface." : "This contract publishes no interface, so the call can't be decoded."),
      raw,
    );
  }
  return h(
    "div",
    {},
    h("p", { class: "call-title" }, h("span", { class: "muted" }, `${info.abi.name} · `), h("strong", { class: "mono" }, decoded.method.name)),
    argsTable(decoded.args),
    raw,
  );
}

/** A transaction's (or a contract's) events, decoded where an ABI knows them. */
export async function logsTable(logs, { showTx = false } = {}) {
  const items = await Promise.all(
    logs.map(async (log) => {
      const info = await contractInfo(log.contract.address);
      const decoded = decodeLog(info?.abi, log.topics, log.data);
      return h(
        "li",
        { class: "log" },
        h(
          "p",
          { class: "log-head" },
          decoded ? h("strong", { class: "mono" }, decoded.event.name) : h("span", { class: "muted" }, "Unknown event"),
          h("span", { class: "muted" }, " from "),
          party(log.contract),
          showTx ? h("span", { class: "muted" }, " in ", txLink(log.tx), " · slot ", blockLink(log.slot)) : null,
        ),
        decoded
          ? argsTable(decoded.fields)
          : h(
              "dl",
              { class: "facts args" },
              log.topics.map((t, i) => h("div", { class: "fact" }, h("dt", {}, `topic ${i}`), h("dd", {}, h("code", { class: "mono wrap" }, t)))),
              h("div", { class: "fact" }, h("dt", {}, "data"), h("dd", {}, h("code", { class: "mono wrap" }, log.data ? `0x${String(log.data).replace(/^0x/, "")}` : "empty"))),
            ),
      );
    }),
  );
  return h("ol", { class: "logs" }, items);
}

// ── The contract panel on an address page ───────────────────────────────────

export async function contractPanel(address) {
  const info = await contractInfo(address);
  const abi = info?.abi;
  const methods = abi?.methods || [];
  const views = methods.filter((m) => m.kind === "view");
  const calls = methods.filter((m) => m.kind === "call");

  const tabs = [
    ["read", `Read (${views.length})`],
    ["write", `Write (${calls.length})`],
    ["events", "Events"],
    ["interface", "Interface"],
  ];
  const body = h("div", { class: "tab-body", role: "tabpanel" });
  const buttons = tabs.map(([id, label]) =>
    h("button", { type: "button", role: "tab", "aria-selected": "false", "data-tab": id, on: { click: () => show(id) } }, label),
  );

  async function show(id) {
    for (const b of buttons) b.setAttribute("aria-selected", String(b.dataset.tab === id));
    if (id === "read") fill(body, views.length ? views.map((m) => methodForm(address, abi, m, "read")) : h("p", { class: "empty" }, "This contract has no read-only methods."));
    if (id === "write") fill(body, writeIntro(), calls.length ? calls.map((m) => methodForm(address, abi, m, "write")) : h("p", { class: "empty" }, "This contract has no methods to call."));
    if (id === "events") {
      fill(body, h("p", { class: "muted" }, "Reading events…"));
      try {
        const data = await api.get(`/api/logs?contract=${address}&limit=25`);
        fill(body, data.logs.length ? await logsTable(data.logs, { showTx: true }) : h("p", { class: "empty" }, "No events yet."));
      } catch (error) {
        fill(body, h("p", { class: "error" }, error.message));
      }
    }
    if (id === "interface") {
      fill(
        body,
        facts2([
          ["Runs as", info?.kind === "riscv" ? "RISC-V VM" : "Built into the node"],
          ["Code hash", h("code", { class: "mono wrap" }, info?.code || "")],
          ["Holds", info ? money(info.balance) : ""],
          ["Stored values", info ? group(info.values) : ""],
        ]),
        abi
          ? h("details", { class: "raw", open: true }, h("summary", {}, "ABI manifest"), h("pre", { class: "mono" }, JSON.stringify(abi, null, 2)))
          : h("p", { class: "muted" }, "This contract publishes no ABI manifest."),
      );
    }
  }

  const panel = h(
    "section",
    { class: "panel contract" },
    h("h2", {}, abi?.name ? `${abi.name} contract` : "Contract"),
    abi ? null : h("p", { class: "muted" }, "This contract has no published interface. Its methods can't be listed."),
    h("div", { class: "tabs", role: "tablist" }, buttons),
    body,
  );
  show(views.length || !calls.length ? "read" : "write");
  return panel;
}

function facts2(rows) {
  return h(
    "dl",
    { class: "facts" },
    rows.filter(([, v]) => v).map(([k, v]) => h("div", { class: "fact" }, h("dt", {}, k), h("dd", {}, v))),
  );
}

function writeIntro() {
  const note = h("p", { class: "muted wallet-note" });
  const draw = () => {
    if (!wallet.installed()) {
      fill(note, "Sending needs Qwill Wallet. ", h("a", { href: "/settings" }, "How to install it"), ".");
    } else if (!wallet.account()) {
      fill(
        note,
        "Qwill Wallet will ask before anything is sent. ",
        h("button", { class: "btn quiet", type: "button", on: { click: () => wallet.connect().catch((e) => (note.textContent = e.message)) } }, "Connect wallet"),
      );
    } else {
      fill(note, "Sending from ", party({ address: wallet.account() }), ". The wallet shows the call decoded and the most it can cost before you approve.");
    }
  };
  wallet.onChange(draw);
  draw();
  return note;
}

/** One method as a small form: Query (views) or Send (calls). */
function methodForm(address, abi, method, mode) {
  const fields = method.args.map((arg) =>
    h("input", { name: arg.name, placeholder: TYPE_HINT[arg.type] || arg.type, autocomplete: "off", spellcheck: "false" }),
  );
  const value = mode === "write" && method.payable
    ? [h("input", { name: "send-coins", placeholder: "0", inputmode: "decimal" })]
    : [];
  const out = h("div", { class: "result", role: "status", "aria-live": "polite" });
  const button = h("button", { class: "btn", type: "submit" }, mode === "read" ? "Query" : "Send");

  const form = h(
    "form",
    {
      class: "method",
      on: {
        async submit(event) {
          event.preventDefault();
          let input;
          try {
            input = encodeCall(method, fields.map((f) => f.value));
          } catch (error) {
            fill(out, h("p", { class: "error" }, error.message));
            return;
          }
          button.disabled = true;
          try {
            if (mode === "read") await query(address, method, input, out);
            else await send(address, abi, method, input, value, out);
          } finally {
            button.disabled = false;
          }
        },
      },
    },
    h("p", { class: "method-name" }, h("strong", { class: "mono" }, method.name), method.payable ? h("span", { class: "kind" }, "takes coins") : null,
      method.returns?.length ? h("span", { class: "muted" }, ` → ${method.returns.join(", ")}`) : null),
    method.args.map((arg, i) => h("label", {}, h("span", {}, arg.name, h("span", { class: "type" }, arg.type)), fields[i])),
    value.length
      ? h("label", {}, h("span", {}, `Send ${COIN.symbol}`, h("span", { class: "type" }, "coins")), value[0])
      : null,
    button,
    out,
  );
  return form;
}

async function query(address, method, input, out) {
  fill(out, h("p", { class: "muted" }, "Asking the node…"));
  try {
    const from = wallet.account();
    const data = await api.post(`/api/contract/read?address=${address}${from ? `&from=${from}` : ""}`, hex(input));
    const bytes = unhex(data.output);
    let shown;
    try {
      const values = decodeValues(method.returns || [], bytes);
      shown = values.length
        ? h("dl", { class: "facts args" }, values.map((v, i) => h("div", { class: "fact" }, h("dt", {}, method.returns.length > 1 ? `#${i + 1}` : "result", h("span", { class: "type" }, v.type)), h("dd", {}, valueEl(v)))))
        : h("p", { class: "muted" }, "It returned nothing.");
    } catch {
      shown = h("p", {}, "Returned ", h("code", { class: "mono wrap" }, `0x${data.output}`));
    }
    fill(out, shown, h("p", { class: "muted small" }, `${group(data.gas)} gas, not charged: reads are free.`));
  } catch (error) {
    fill(out, h("p", { class: "error" }, error.message));
  }
}

function units(text, decimals, what) {
  const t = String(text || "").trim();
  if (!t) return 0n;
  const [whole, fraction = ""] = t.split(".");
  if (!/^\d*$/.test(whole) || !/^\d*$/.test(fraction) || fraction.length > decimals) {
    throw new Error(decimals ? `${what}: write an amount like 1.5` : `${what}: write a whole number`);
  }
  return BigInt(whole || "0") * 10n ** BigInt(decimals) + BigInt((fraction || "").padEnd(decimals, "0") || "0");
}

async function send(address, abi, method, input, valueFields, out) {
  let value = [];
  try {
    if (valueFields.length) {
      const amount = units(valueFields[0].value, COIN.decimals, COIN.symbol);
      if (amount) value.push({ coin: "native", amount: amount.toString() });
    }
  } catch (error) {
    fill(out, h("p", { class: "error" }, error.message));
    return;
  }
  if (!wallet.installed()) {
    fill(out, h("p", { class: "error" }, "Install Qwill Wallet to send. ", h("a", { href: "/settings" }, "How")));
    return;
  }
  fill(out, h("p", { class: "muted" }, "Approve it in Qwill Wallet…"));
  try {
    if (!wallet.account()) await wallet.connect();
    const sent = await wallet.call({ contract: address, input: hex(input), value, what: `${abi?.name || "Contract"} · ${method.name} on Qwillscan` });
    const id = sent?.id || sent;
    fill(out, h("p", {}, "Sent. ", txLink(id), h("span", { class: "muted" }, " lands in the next block.")));
    watch(id, out);
  } catch (error) {
    fill(out, h("p", { class: "error" }, error.message));
  }
}

/** Follows a sent transaction until the explorer records it. */
async function watch(id, out) {
  for (let i = 0; i < 30; i++) {
    await new Promise((r) => setTimeout(r, 1500));
    try {
      const { tx } = await api.get(`/api/explorer/tx?id=${id}`);
      const ok = tx.status === "ok";
      fill(
        out,
        h("p", {}, ok ? "Done: " : "It landed but didn't succeed: ", txLink(id), h("span", { class: "muted" }, ` in slot ${group(tx.slot)} · ${ago((tx.time_ms ?? tx.seen_ms))}`)),
        tx.reason ? h("p", { class: "error" }, tx.reason) : null,
      );
      return;
    } catch {
      // Not in a block yet.
    }
  }
}

export { short };
