// The little library every space gets, as `window.qwill`.
//
// A space is somebody's page, run in a sandbox (see `node/spaces.rs`). It can
// read the chain; it cannot sign, send or touch your wallets. To save
// something it asks the Spaces page that is showing it, and a person says yes.
//
//   await qwill.info()                       this space and the chain head
//   await qwill.head()                       the slot and the stats (block time, finality, ...)
//   await qwill.blocks({ limit: 10 })        recent blocks, newest first
//   await qwill.block(slot)                  one block, with its transactions
//   await qwill.txs({ limit, address })      recent transactions
//   await qwill.tx(id)                       one transaction
//   await qwill.address(nameOrAddress)       balances, seat and history of an account
//   await qwill.holders(limit)             the biggest balances
//
//   await qwill.account()                    who is visiting: { name, address }, or null
//   await qwill.kv.get(key, who)             what `who` saved under `key` (default: the owner), or null
//   await qwill.kv.set(key, value)           save a value on the visitor's own shelf (the visitor approves;
//                                            an empty value deletes it; at most 64 bytes)
//
//   await qwill.pay({ to, amount, coin, memo })   ask the visitor to pay (they approve in their wallet);
//                                            -> { id }: check it landed with qwill.tx(id)
//   await qwill.contract.address()              the contract this space's owner linked, or null
//   await qwill.contract.read(input, { as })    run it without keeping anything: { success, output, gas }
//   await qwill.contract.call(input, { gas })   run it for real, as the visitor (they approve): { id }
//   await qwill.streams.feed() / .profile("@name") / .post(id) / .name("sky")
//   qwill.media.url(cid)                     the address of a picture or video kept on the chain
//   await qwill.media.info(cid)              its type, size and who paid for it
//   qwill.media.show(cid, { alt })           an <img>, <video> or <audio> for it, ready to append
//   qwill.onSlot((chain) => …)               called each new slot; returns a function that stops it
//   qwill.hex.from("text" | bytes) / qwill.hex.text(hex) / qwill.hex.bytes(hex)
//
// A contract's `input` is bytes (Uint8Array), "0x…" hex, or else text (sent as UTF-8).
//
// Dev notes:
// - Reads are plain `fetch` calls to `api/…` under this space's own address.
//   Writes and `account()` are messages to the page that frames us; nothing
//   else can sign. A space opened on its own in a tab has no such page, so
//   those calls fail with a message that says so.
// - Every value that comes back is a plain object straight from the node.

(() => {
  const ASK_MS = 120_000; // a person has to read the question
  const SLOT_POLL_MS = 1000;

  /** Bytes, or text (as UTF-8), as hex. */
  function toHex(value) {
    const bytes = value instanceof Uint8Array ? value : new TextEncoder().encode(String(value ?? ""));
    return [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");
  }

  /** A contract's input: bytes, "0x…" hex, or else text. */
  function toInput(value) {
    if (typeof value === "string" && value.startsWith("0x")) {
      if (!/^0x([0-9a-fA-F]{2})*$/.test(value)) throw new Error("That 0x… is not hex.");
      return value.slice(2).toLowerCase();
    }
    return toHex(value);
  }

  function fromHex(hex) {
    const clean = String(hex || "").replace(/^0x/, "");
    const out = new Uint8Array(clean.length / 2);
    for (let i = 0; i < out.length; i += 1) out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
    return out;
  }
  const base = location.pathname.replace(/[^/]*$/, ""); // "/spaces/12/"
  const host = window.parent !== window ? window.parent : null;

  async function get(path, params = {}) {
    const clean = Object.fromEntries(Object.entries(params).filter(([, value]) => value !== undefined && value !== null));
    const query = new URLSearchParams(clean).toString();
    const response = await fetch(`${base}api/${path}${query ? `?${query}` : ""}`);
    const body = await response.json().catch(() => ({ ok: false, error: `The node answered ${response.status}` }));
    if (!response.ok || body.ok === false) throw new Error(body.error || "Something went wrong");
    return body;
  }

  let nextId = 1;
  const waiting = new Map();
  window.addEventListener("message", (event) => {
    if (!host || event.source !== host) return;
    const reply = event.data;
    if (!reply || reply.qwill !== "reply") return;
    const entry = waiting.get(reply.id);
    if (!entry) return;
    waiting.delete(reply.id);
    clearTimeout(entry.timer);
    if (reply.ok) entry.resolve(reply);
    else entry.reject(new Error(reply.error || "The request was refused"));
  });

  function ask(type, data = {}) {
    return new Promise((resolve, reject) => {
      if (!host) {
        reject(new Error("Open this space from the Spaces page to use an account or save data."));
        return;
      }
      const id = nextId++;
      const timer = setTimeout(() => {
        waiting.delete(id);
        reject(new Error("Nobody answered."));
      }, ASK_MS);
      waiting.set(id, { resolve, reject, timer });
      host.postMessage({ qwill: type, id, ...data }, "*");
    });
  }

  window.qwill = Object.freeze({
    info: () => get("info"),
    head: () => get("head"),
    blocks: ({ limit, before } = {}) => get("explorer/blocks", { limit, before }),
    block: (slotOrHash) => get("explorer/block", /^0x/i.test(String(slotOrHash)) ? { hash: slotOrHash } : { slot: slotOrHash }),
    txs: ({ limit, before, address } = {}) => get("explorer/txs", { limit, before, address }),
    tx: (id) => get("explorer/tx", { id }),
    address: (address) => get("explorer/address", { address }),
    holders: (limit) => get("explorer/holders", { limit }),

    pay: async ({ to, amount, memo = "" } = {}) => {
      const reply = await ask("pay", { to: String(to || ""), amount: String(amount), memo: String(memo).slice(0, 120) });
      return { id: reply.tx };
    },
    contract: Object.freeze({
      address: async () => (await get("info")).space.contract || null,
      read: (input, { as } = {}) => get("contract", { input: toInput(input), as }),
      call: async (input, { gas } = {}) => {
        const reply = await ask("contract_call", { input: toInput(input), gas: gas ? String(gas) : "" });
        return { id: reply.tx };
      },
    }),
    media: Object.freeze({
      url: (cid) => new URL(`/media/${encodeURIComponent(cid)}`, location.href).href,
      info: (cid) => get("media/info", { cid }),
      show(cid, { alt = "" } = {}) {
        const box = document.createElement("span");
        get("media/info", { cid }).then((meta) => {
          if (!meta.known) return;
          const tag = meta.type.startsWith("video/") ? "video" : meta.type.startsWith("audio/") ? "audio" : "img";
          const el = document.createElement(tag);
          if (tag === "img") el.alt = alt;
          else el.controls = true;
          el.src = new URL(`/media/${encodeURIComponent(cid)}`, location.href).href;
          box.replaceWith(el);
        });
        return box;
      },
    }),
    streams: Object.freeze({
      feed: ({ limit, before } = {}) => get("streams/feed", { limit, before }),
      profile: (who) => get("streams/profile", { who }),
      post: (id) => get("streams/post", { id }),
      name: (name) => get("streams/name", { name }),
    }),
    onSlot: (callback) => {
      let last = -1;
      let stopped = false;
      const tick = async () => {
        if (stopped) return;
        try {
          const { chain } = await get("head");
          if (chain.slot !== last) {
            last = chain.slot;
            callback(chain);
          }
        } catch {
          // the node is busy; try again on the next tick
        }
        if (!stopped) setTimeout(tick, SLOT_POLL_MS);
      };
      tick();
      return () => {
        stopped = true;
      };
    },
    hex: Object.freeze({ from: toHex, text: (hex) => new TextDecoder().decode(fromHex(hex)), bytes: fromHex }),

    account: async () => (await ask("hello")).account || null,
    kv: Object.freeze({
      get: async (key, who) => {
        const found = await get("kv", { key, who });
        return found.exists ? found.value : null;
      },
      set: async (key, value) => {
        await ask("kv_set", { key: String(key), value: String(value) });
      },
    }),
  });
})();
