// NFTs: collections (one-of-a-kind tokens like ERC-721, or editions like
// ERC-1155), their tokens, owners and transfers, and a form to make one.
//
// What a token is (its URI, usually a link to JSON with a name and an
// image) lives off the chain. This page never loads it by itself: opening a
// third party's link tells that party who is looking, so the visitor clicks
// "Load what it links to" first, and only https links are fetched.

import { h, fill } from "./dom.js";
import * as api from "./node.js";
import * as wallet from "./wallet.js";
import { encodeCall, hex } from "./abi.js";
import { group, short, ago, when, plural } from "./format.js";
import { party, txLink, blockLink, copyable, facts, section, table, head } from "./pages.js";

const KIND = { nft: "One of a kind", editions: "Editions" };
const KIND_HINT = {
  nft: "Each token is unique, with one owner (like ERC-721).",
  editions: "Each token comes in copies that many people can hold (like ERC-1155).",
};

/** A collection as a link to its page: its name, or its address. */
export function collectionLink(c, { withSymbol = false } = {}) {
  const address = c?.address;
  if (!address) return h("span", { class: "muted" }, "—");
  const label = c.name ? (withSymbol && c.symbol ? `${c.name} (${c.symbol})` : c.name) : short(address);
  return h("a", { class: c.name ? "addr" : "addr mono", href: `/collection/${address}`, title: address }, label);
}

const itemPath = (collection, id) => `/nft/${collection}/${id}`;

/** One side of a transfer; the zero address is a mint (from) or a burn (to). */
function side(p, zeroWord) {
  return /^0x0{40}$/.test(p?.address || "") ? h("span", { class: "kind" }, zeroWord) : party(p);
}

function transferRow(x, { showCollection = true, showItem = true } = {}) {
  return [
    txLink(x.tx),
    blockLink(x.slot),
    showCollection ? collectionLink(x.collection) : null,
    showItem ? h("a", { class: "num", href: itemPath(x.collection.address, x.id) }, `#${group(x.id)}`) : null,
    side(x.from, "Minted"),
    side(x.to, "Burned"),
    x.collection.kind === "editions" ? h("span", { class: "num" }, group(x.amount)) : null,
    h("span", { class: "muted", title: when(x.time_ms) }, ago(x.time_ms)),
  ].filter((c) => c !== null);
}

function transferHeaders({ showCollection = true, showItem = true, copies = false } = {}) {
  return ["Transaction", "Block", showCollection ? "Collection" : null, showItem ? "Token" : null, "From", "To", copies ? "Copies" : null, "Age"].filter(Boolean);
}

/** A token as a tile: its number, set on a swatch drawn from the collection and number. */
function tile(collection, item) {
  const seed = parseInt(collection.slice(2, 8), 16) ^ (item.id * 2654435761);
  const hue = Math.abs(seed) % 360;
  return h(
    "a",
    { class: "nft-tile", href: itemPath(collection, item.id), vars: { "--hue": String(hue) } },
    h("span", { class: "nft-number" }, `#${group(item.id)}`),
    h(
      "span",
      { class: "nft-meta" },
      item.owner ? h("span", {}, item.owner.handle ? `@${item.owner.handle}` : item.owner.name || short(item.owner.address)) : h("span", { class: "muted" }, item.supply === "0" ? "Burned" : "—"),
      item.supply !== "1" && item.supply !== "0" ? h("span", { class: "muted" }, `${group(item.supply)} copies`) : null,
    ),
  );
}

// ── Collections ──────────────────────────────────────────────────────────

export async function collections(q) {
  const page = Math.max(0, Number(q.get("page")) || 0);
  const data = await api.get(`/api/explorer/nfts?limit=50&page=${page}`);
  const rows = data.collections.map((c, i) => [
    h("span", { class: "num muted" }, String(page * 50 + i + 1)),
    collectionLink(c, { withSymbol: true }),
    KIND[c.kind] || c.kind,
    h("span", { class: "num" }, group(c.items)),
    h("span", { class: "num" }, group(c.holders)),
    h("span", { class: "num" }, group(c.transfers)),
    c.creator ? party(c.creator) : h("span", { class: "muted" }, "—"),
  ]);
  return {
    title: "NFTs",
    el: h(
      "div",
      {},
      head(
        "NFTs",
        h("p", { class: "muted" }, `${plural(data.total, "collection")} on Qwill, busiest first. Any contract that emits NFT events shows up here.`),
        h("p", {}, h("a", { class: "btn", href: "/nfts/new" }, "Create a collection")),
      ),
      section(null, table(["#", "Collection", "Kind", "Tokens", "Holders", "Transfers", "Made by"], rows, "No collections yet. Be the first: create one.")),
      h(
        "p",
        { class: "pager" },
        page > 0 ? h("a", { class: "btn quiet", href: page === 1 ? "/nfts" : `/nfts?page=${page - 1}` }, "Previous") : null,
        data.more ? h("a", { class: "btn", href: `/nfts?page=${page + 1}` }, "Next") : null,
      ),
    ),
  };
}

export async function collection(address, q) {
  const page = Math.max(0, Number(q.get("page")) || 0);
  const data = await api.get(`/api/explorer/collection?address=${address}&limit=48&page=${page}`);
  const c = data.collection;
  const named = c.name ? `${c.name} (${c.symbol})` : "Unnamed collection";
  const editions = c.kind === "editions";
  return {
    title: c.name || short(address),
    el: h(
      "div",
      {},
      head(named, h("p", { class: "stack" }, h("span", { class: "kind" }, KIND[c.kind] || "Collection"))),
      section(
        null,
        facts([
          ["Contract", copyable(c.address)],
          ["Kind", KIND_HINT[c.kind] || null],
          [editions ? "Editions" : "Tokens minted", group(c.items)],
          ["Holders", group(c.holders)],
          ["Transfers", group(c.transfers)],
          ["Made by", c.creator ? party(c.creator, { full: true }) : null],
          ["Contract page", h("a", { href: `/address/${c.address}` }, editions ? "Create editions, mint and send from the Write tab" : "Mint and send from the Write tab")],
        ]),
      ),
      section(
        editions ? "Editions" : "Tokens",
        data.items.length ? h("div", { class: "nft-grid" }, data.items.map((item) => tile(c.address, item))) : h("p", { class: "muted" }, "Nothing minted yet."),
        h(
          "p",
          { class: "pager" },
          page > 0 ? h("a", { class: "btn quiet", href: page === 1 ? `/collection/${address}` : `/collection/${address}?page=${page - 1}` }, "Previous") : null,
          data.more ? h("a", { class: "btn", href: `/collection/${address}?page=${page + 1}` }, "Next") : null,
        ),
      ),
      section(
        "Latest transfers",
        table(transferHeaders({ showCollection: false, copies: editions }), data.transfers.map((x) => transferRow(x, { showCollection: false })), "No transfers yet."),
      ),
    ),
  };
}

// ── One token ────────────────────────────────────────────────────────────

/** Fetches what an https URI points to, on request: JSON metadata or an image. */
function metadataPanel(uri) {
  const out = h("div", { class: "nft-media" });
  if (!/^https:\/\//.test(uri)) {
    return h("p", { class: "muted" }, "Only https links can be loaded here. Open it with a tool you trust.");
  }
  const button = h(
    "button",
    {
      class: "btn quiet",
      type: "button",
      on: {
        async click() {
          button.disabled = true;
          fill(out, h("p", { class: "muted" }, "Loading…"));
          try {
            const reply = await fetch(uri, { credentials: "omit", referrerPolicy: "no-referrer" });
            const type = reply.headers.get("content-type") || "";
            if (type.startsWith("image/")) {
              return fill(out, h("img", { src: uri, alt: "The token's image", referrerpolicy: "no-referrer" }));
            }
            const meta = await reply.json();
            const image = typeof meta.image === "string" && /^(https:|data:image\/(png|jpeg|gif|webp);)/.test(meta.image) ? meta.image : null;
            fill(
              out,
              image ? h("img", { src: image, alt: meta.name ? String(meta.name) : "The token's image", referrerpolicy: "no-referrer" }) : null,
              facts([
                ["Name", meta.name ? String(meta.name) : null],
                ["Description", meta.description ? String(meta.description) : null],
              ]),
            );
          } catch {
            fill(out, h("p", { class: "error" }, "That link didn't answer with JSON or an image this page can read."));
            button.disabled = false;
          }
        },
      },
    },
    "Load what it links to",
  );
  return h("div", {}, h("p", {}, button, h("small", { class: "muted" }, " The site behind the link will see your visit.")), out);
}

export async function item(address, id) {
  const data = await api.get(`/api/explorer/nft?address=${address}&id=${id}`);
  const c = data.collection;
  const t = data.item;
  const editions = c.kind === "editions";
  const title = `${c.name || short(address)} #${group(t.id)}`;
  const owners = editions
    ? table(["Holder", "Copies"], data.owners.map((o) => [party(o.account), h("span", { class: "num" }, group(o.amount))]), "Nobody holds a copy.")
    : null;
  return {
    title,
    el: h(
      "div",
      {},
      head(title, h("p", { class: "stack" }, h("span", { class: "kind" }, KIND[c.kind] || "Token"), h("span", {}, "in ", collectionLink(c, { withSymbol: true })))),
      section(
        null,
        facts([
          ["Collection", collectionLink(c, { withSymbol: true })],
          ["Number", group(t.id)],
          editions ? ["Copies", group(t.supply)] : ["Owner", t.owner ? party(t.owner, { full: true }) : h("span", { class: "muted" }, "Burned")],
          ["URI", t.uri ? (t.linkable ? h("a", { href: t.uri, rel: "noopener noreferrer nofollow", target: "_blank", class: "mono" }, t.uri) : h("span", { class: "mono" }, t.uri)) : h("span", { class: "muted" }, "The contract didn't give one.")],
          ["Contract", copyable(c.address)],
        ]),
        t.uri ? metadataPanel(t.uri) : null,
      ),
      owners ? section("Holders", owners) : null,
      section("History", table(transferHeaders({ showCollection: false, showItem: false, copies: editions }), data.transfers.map((x) => transferRow(x, { showCollection: false, showItem: false })), "No transfers yet.")),
    ),
  };
}

// ── An address's NFTs ────────────────────────────────────────────────────

/** The NFTs an address holds, as a section (for the address page). */
export function nftsOf(list) {
  if (!list?.length) return null;
  return section(
    "NFTs held",
    table(
      ["Collection", "Token", "Copies"],
      list.map((n) => [collectionLink(n.collection, { withSymbol: true }), h("a", { class: "num", href: itemPath(n.collection.address, n.id) }, `#${group(n.id)}`), h("span", { class: "num" }, group(n.amount))]),
    ),
  );
}

/** NFT transfers to or from `who` (an address page's tab). */
export async function transfersOf(who) {
  const data = await api.get(`/api/explorer/nft_transfers?address=${who}&limit=50`);
  return table(transferHeaders({ copies: true }), data.transfers.map((x) => {
    const row = transferRow(x);
    if (x.collection.kind !== "editions") row.splice(row.length - 1, 0, h("span", { class: "num muted" }, "1"));
    return row;
  }), "No NFT transfers.");
}

// ── Making a collection ──────────────────────────────────────────────────

const CREATE = {
  nft: { id: 1, name: "create_nft", args: [{ name: "name", type: "string" }, { name: "symbol", type: "string" }] },
  editions: { id: 2, name: "create_editions", args: [{ name: "name", type: "string" }, { name: "symbol", type: "string" }] },
};

/** The rules the chain applies (Metadata::check), so a form never sends what will fail. */
function checkNames(name, symbol) {
  const bytes = new TextEncoder().encode(name).length;
  if (!name || bytes > 32) return "The name needs 1 to 32 bytes.";
  if (name.trim() !== name) return "The name can't start or end with a space.";
  if (/\p{Cc}/u.test(name)) return "The name can't contain control characters.";
  if (!/^[A-Za-z0-9]{1,12}$/.test(symbol)) return "The symbol is 1 to 12 letters (A to Z) and digits.";
  return null;
}

export async function createCollection() {
  const listed = await api.get("/api/explorer/nfts?limit=1");
  const factory = listed.factory;
  const field = (label, input, hint) => h("label", { class: "field" }, h("span", {}, label), input, hint ? h("small", { class: "muted" }, hint) : null);
  const name = h("input", { name: "name", required: true, maxlength: "32", placeholder: "Moon Cats", autocomplete: "off" });
  const symbol = h("input", { name: "symbol", required: true, maxlength: "12", placeholder: "MOON", autocomplete: "off", spellcheck: "false" });
  const kindChoice = (value, label, checked) =>
    h("label", { class: "choice" }, h("input", { type: "radio", name: "kind", value, checked }), h("span", {}, h("strong", {}, label), h("small", { class: "muted" }, KIND_HINT[value])));
  const kinds = h("fieldset", { class: "field" }, h("legend", {}, "Kind"), kindChoice("nft", KIND.nft, true), kindChoice("editions", KIND.editions, false));
  const out = h("div", { role: "status" });

  const form = h(
    "form",
    {
      class: "token-form",
      on: {
        async submit(event) {
          event.preventDefault();
          const problem = checkNames(name.value, symbol.value.trim());
          if (problem) return fill(out, h("p", { class: "error" }, problem));
          if (!wallet.installed()) {
            return fill(out, h("p", { class: "error" }, "Making a collection is a transaction you sign: install Qwill Wallet. ", h("a", { href: "/settings" }, "How")));
          }
          const kind = form.querySelector("input[name=kind]:checked")?.value || "nft";
          const input = encodeCall(CREATE[kind], [name.value, symbol.value.trim()]);
          fill(out, h("p", { class: "muted" }, "Approve it in Qwill Wallet…"));
          try {
            if (!wallet.account()) await wallet.connect();
            const sent = await wallet.call({ contract: factory, input: hex(input), value: [], what: `Create collection ${symbol.value.trim()} on Qwillscan` });
            const id = sent?.id || sent;
            fill(out, h("p", {}, "Sent. ", txLink(id), h("span", { class: "muted" }, " lands in the next block.")));
            follow(id, out);
          } catch (error) {
            fill(out, h("p", { class: "error" }, error.message));
          }
        },
      },
    },
    field("Name", name, "What wallets and this explorer show, like Moon Cats. Up to 32 bytes."),
    field("Symbol", symbol, "Letters and digits, up to 12, like MOON."),
    kinds,
    h("button", { class: "btn", type: "submit" }, "Create collection"),
  );

  return {
    title: "Create a collection",
    el: h(
      "div",
      {},
      head("Create a collection", h("p", { class: "muted" }, "One transaction, no code. You get your own NFT contract at its own address.")),
      section(null, form, out),
      section(
        "What you get",
        h(
          "ul",
          { class: "plain" },
          h("li", {}, "A standard collection contract: transfer, approve, operators for marketplaces, burn."),
          h("li", {}, "You're its admin and its first minter. Mint from the contract's Write tab, and let others mint with set_minter."),
          h("li", {}, "Each token gets a number and a URI that never changes, usually a link to JSON with its name and image."),
          h("li", {}, "Editions: create an edition (its URI), then mint as many copies of it as you like."),
        ),
        factory ? h("p", { class: "muted" }, "Made by the built-in Collections contract, ", party({ address: factory, name: "collections" }), ".") : null,
      ),
    ),
  };
}

/** Waits for the create transaction, then links the new collection. */
async function follow(id, out) {
  for (let i = 0; i < 30; i++) {
    await new Promise((r) => setTimeout(r, 1500));
    let data;
    try {
      data = await api.get(`/api/explorer/tx?id=${id}`);
    } catch {
      continue; // not in a block yet
    }
    const t = data.tx;
    if (t.status !== "ok") {
      fill(out, h("p", { class: "error" }, "It landed but didn't succeed: ", txLink(id), t.reason ? ` (${t.reason})` : ""));
      return;
    }
    // The factory's own list names the newest collection.
    const list = await api.get("/api/explorer/nfts?limit=100");
    const mine = list.collections.filter((c) => c.creator?.address === t.from?.address).sort((a, b) => b.first_seq - a.first_seq)[0];
    fill(out, h("p", {}, "Done. ", mine ? h("a", { href: `/collection/${mine.address}` }, "See your collection") : txLink(id), h("span", { class: "muted" }, mine ? " Mint the first token from its contract page." : " It appears in the list once its first token is minted.")));
    return;
  }
}
