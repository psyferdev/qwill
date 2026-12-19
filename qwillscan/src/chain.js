// Tokens, validators and epochs: the pages about what runs on Qwill and who
// runs it. Shares its small pieces with pages.js.

import { h, fill } from "./dom.js";
import * as api from "./node.js";
import * as wallet from "./wallet.js";
import { encodeCall, hex } from "./abi.js";
import { group, coins, money, COIN, short, ago, when, percent, plural } from "./format.js";
import { party, txLink, blockLink, copyable, facts, section, table, head } from "./pages.js";

// ── Token amounts ────────────────────────────────────────────────────────

/** A token amount with its own decimals and symbol; raw units when the token never said. */
export function tokenAmount(value, token) {
  if (token?.decimals === undefined || token?.decimals === null) return `${group(value)} units`;
  return `${coins(value, token.decimals)} ${token.symbol}`;
}

/** A token as a link to its page: its symbol (and name), or its address. */
export function tokenLink(token, { withName = false } = {}) {
  const address = token?.token?.address ?? token?.address;
  if (!address) return h("span", { class: "muted" }, "—");
  const label = token.symbol ? (withName && token.name ? `${token.name} (${token.symbol})` : token.symbol) : short(address);
  return h("a", { class: token.symbol ? "addr" : "addr mono", href: `/token/${address}`, title: address }, label);
}

function share(x100) {
  return h(
    "span",
    { class: "share" },
    h("span", { class: "share-bar", vars: { "--share": `${Math.max(0.5, x100 / 100)}%` } }),
    h("span", { class: "num" }, `${(x100 / 100).toFixed(2)}%`),
  );
}

/** One side of a transfer; the zero address is a mint (from) or a burn (to). */
function side(p, zeroWord) {
  return /^0x0{40}$/.test(p?.address || "") ? h("span", { class: "kind" }, zeroWord) : party(p);
}

function transferRow(x, { showToken = true } = {}) {
  return [
    txLink(x.tx),
    blockLink(x.slot),
    side(x.from, "Minted"),
    side(x.to, "Burned"),
    h("span", { class: "num" }, tokenAmount(x.amount, x.token)),
    showToken ? tokenLink(x.token) : null,
    h("span", { class: "muted", title: when(x.time_ms) }, ago(x.time_ms)),
  ].filter((c) => c !== null);
}
const TRANSFER_HEADERS = (showToken = true) =>
  ["Transaction", "Block", "From", "To", "Amount", showToken ? "Token" : null, "Age"].filter(Boolean);

/** Token transfers to or from `who` (for an address page's tab). */
export async function transfersOf(who, count) {
  const data = await api.get(`/api/explorer/token_transfers?address=${who}&limit=50`);
  return h(
    "div",
    {},
    count > data.transfers.length ? h("p", { class: "muted" }, `The latest ${data.transfers.length} of ${group(count)}.`) : null,
    table(TRANSFER_HEADERS(), data.transfers.map((x) => transferRow(x)), "No token transfers."),
  );
}

/** The tokens an address holds, as a section. */
export function holdingsOf(list) {
  if (!list?.length) return null;
  return section(
    "Tokens held",
    table(
      ["Token", "Balance"],
      list.map((t) => [tokenLink(t.token, { withName: true }), h("span", { class: "num" }, tokenAmount(t.balance, t.token))]),
    ),
  );
}

// ── Tokens ───────────────────────────────────────────────────────────────

export async function tokens(q) {
  const page = Math.max(0, Number(q.get("page")) || 0);
  const data = await api.get(`/api/explorer/tokens?limit=50&page=${page}`);
  const rows = data.tokens.map((t, i) => [
    h("span", { class: "num muted" }, String(page * 50 + i + 1)),
    tokenLink(t, { withName: true }),
    h("span", { class: "num" }, tokenAmount(t.supply, t)),
    h("span", { class: "num" }, group(t.holders)),
    h("span", { class: "num" }, group(t.transfers)),
    t.creator ? party(t.creator) : h("span", { class: "muted" }, "—"),
  ]);
  return {
    title: "Tokens",
    el: h(
      "div",
      {},
      head(
        "Tokens",
        h("p", { class: "muted" }, `${plural(data.total, "token")} on Qwill, most holders first. Any contract that moves tokens shows up here.`),
        h("p", {}, h("a", { class: "btn", href: "/tokens/new" }, "Create a token")),
      ),
      section(null, table(["#", "Token", "Supply", "Holders", "Transfers", "Made by"], rows, "No tokens yet. Be the first: create one.")),
      h(
        "p",
        { class: "pager" },
        page > 0 ? h("a", { class: "btn quiet", href: page === 1 ? "/tokens" : `/tokens?page=${page - 1}` }, "Previous") : null,
        data.more ? h("a", { class: "btn", href: `/tokens?page=${page + 1}` }, "Next") : null,
      ),
    ),
  };
}

export async function token(address, q) {
  const tab = q.get("tab") === "holders" ? "holders" : "transfers";
  const data = await api.get(`/api/explorer/token?address=${address}`);
  const t = data.token;
  const named = t.symbol ? `${t.name} (${t.symbol})` : "Unnamed token";
  const panel = h("div");

  const showTransfers = () =>
    fill(panel, table(TRANSFER_HEADERS(false), data.transfers.map((x) => transferRow(x, { showToken: false })), "No transfers yet."));
  const showHolders = async () => {
    const page = Math.max(0, Number(q.get("page")) || 0);
    const list = page ? await api.get(`/api/explorer/token_holders?address=${address}&page=${page}&limit=50`) : { holders: data.holders, more: t.holders > data.holders.length };
    fill(
      panel,
      table(
        ["Rank", "Holder", "Balance", "Share"],
        list.holders.map((r, i) => [h("span", { class: "num muted" }, String(page * 50 + i + 1)), party(r.account), h("span", { class: "num" }, tokenAmount(r.balance, t)), share(r.share_x100)]),
        "Nobody holds it.",
      ),
      h(
        "p",
        { class: "pager" },
        page > 0 ? h("a", { class: "btn quiet", href: `/token/${address}?tab=holders&page=${page - 1}` }, "Previous") : null,
        list.more ? h("a", { class: "btn", href: `/token/${address}?tab=holders&page=${page + 1}` }, "Next") : null,
      ),
    );
  };

  const tabs = h(
    "p",
    { class: "tabs", role: "tablist" },
    h("a", { href: `/token/${address}`, role: "tab", "aria-selected": String(tab === "transfers") }, `Transfers (${group(t.transfers)})`),
    h("a", { href: `/token/${address}?tab=holders`, role: "tab", "aria-selected": String(tab === "holders") }, `Holders (${group(t.holders)})`),
  );
  if (tab === "holders") await showHolders();
  else showTransfers();

  return {
    title: t.symbol || short(address),
    el: h(
      "div",
      {},
      head(named, h("p", { class: "stack" }, h("span", { class: "kind" }, "Token"))),
      section(
        null,
        facts([
          ["Contract", copyable(t.token.address)],
          ["Total supply", tokenAmount(t.supply, t)],
          ["Decimals", t.decimals ?? h("span", { class: "muted" }, "not given by the contract")],
          ["Holders", group(t.holders)],
          ["Transfers", group(t.transfers)],
          ["Made by", t.creator ? party(t.creator, { full: true }) : null],
          ["Contract page", h("a", { href: `/address/${t.token.address}` }, "Read and write the contract")],
        ]),
        t.symbol
          ? null
          : h("p", { class: "muted" }, "This contract moves tokens but doesn't answer name, symbol and decimals, so amounts are shown in raw units."),
      ),
      section(null, tabs, panel),
    ),
  };
}

// ── Making a token ───────────────────────────────────────────────────────

const CREATE = { id: 1, name: "create", args: [
  { name: "name", type: "string" },
  { name: "symbol", type: "string" },
  { name: "decimals", type: "u8" },
  { name: "supply", type: "units" },
] };

/** The same rules the chain applies (Metadata::check), so a form never sends what will fail. */
function checkToken(name, symbol, decimals, supplyText) {
  const nameBytes = new TextEncoder().encode(name).length;
  if (!name || nameBytes > 32) return "The name needs 1 to 32 bytes.";
  if (name.trim() !== name) return "The name can't start or end with a space.";
  if (/\p{Cc}/u.test(name)) return "The name can't contain control characters.";
  if (!/^[A-Za-z0-9]{1,12}$/.test(symbol)) return "The symbol is 1 to 12 letters (A to Z) and digits.";
  if (!Number.isInteger(decimals) || decimals < 0 || decimals > 24) return "Decimals go from 0 to 24.";
  const [whole, fraction = ""] = supplyText.split(".");
  if (!/^\d+$/.test(whole || "0") || !/^\d*$/.test(fraction) || fraction.length > decimals) {
    return decimals ? `Write the supply like 1000000 or 1000.5, with at most ${decimals} decimals.` : "Write the supply as a whole number.";
  }
  const units = BigInt(whole || "0") * 10n ** BigInt(decimals) + BigInt(fraction.padEnd(decimals, "0") || "0");
  if (units >= 1n << 128n) return "That supply is too big.";
  return units;
}

export async function createToken() {
  const listed = await api.get("/api/explorer/tokens?limit=1");
  const factory = listed.factory;
  const field = (label, input, hint) => h("label", { class: "field" }, h("span", {}, label), input, hint ? h("small", { class: "muted" }, hint) : null);
  const name = h("input", { name: "name", required: true, maxlength: "32", placeholder: "Moon Coin", autocomplete: "off" });
  const symbol = h("input", { name: "symbol", required: true, maxlength: "12", placeholder: "MOON", autocomplete: "off", spellcheck: "false" });
  const decimals = h("input", { name: "decimals", type: "number", min: "0", max: "24", value: "6", required: true });
  const supply = h("input", { name: "supply", required: true, inputmode: "decimal", placeholder: "1000000", autocomplete: "off" });
  const out = h("div", { role: "status" });

  const form = h(
    "form",
    {
      class: "token-form",
      on: {
        async submit(event) {
          event.preventDefault();
          const checked = checkToken(name.value, symbol.value.trim(), Number(decimals.value), supply.value.trim() || "0");
          if (typeof checked === "string") return fill(out, h("p", { class: "error" }, checked));
          if (!wallet.installed()) {
            return fill(out, h("p", { class: "error" }, "Making a token is a transaction you sign: install Qwill Wallet. ", h("a", { href: "/settings" }, "How")));
          }
          let input;
          try {
            input = encodeCall(CREATE, [name.value, symbol.value.trim(), decimals.value, checked.toString()]);
          } catch (error) {
            return fill(out, h("p", { class: "error" }, error.message));
          }
          fill(out, h("p", { class: "muted" }, "Approve it in Qwill Wallet…"));
          try {
            if (!wallet.account()) await wallet.connect();
            const sent = await wallet.call({ contract: factory, input: hex(input), value: [], what: `Create token ${symbol.value.trim()} on Qwillscan` });
            const id = sent?.id || sent;
            fill(out, h("p", {}, "Sent. ", txLink(id), h("span", { class: "muted" }, " lands in the next block.")));
            follow(id, out);
          } catch (error) {
            fill(out, h("p", { class: "error" }, error.message));
          }
        },
      },
    },
    field("Name", name, "What wallets show, like Moon Coin. Up to 32 bytes."),
    field("Symbol", symbol, "Letters and digits, up to 12, like MOON."),
    field("Decimals", decimals, `How finely it divides. ${COIN.symbol} uses ${COIN.decimals}.`),
    field("Supply", supply, "In whole tokens. All of it starts in your account."),
    h("button", { class: "btn", type: "submit" }, "Create token"),
  );

  return {
    title: "Create a token",
    el: h(
      "div",
      {},
      head("Create a token", h("p", { class: "muted" }, "One transaction, no code. You get your own token contract at its own address.")),
      section(null, form, out),
      section(
        "What you get",
        h(
          "ul",
          { class: "plain" },
          h("li", {}, "A standard token contract (the chain's ManagedToken): transfer, approve, transfer from, burn."),
          h("li", {}, "You're its admin: you can mint more, pause transfers, and hand those roles to others from the contract's Write tab."),
          h("li", {}, "The supply starts in your account. Two tokens can share a name or symbol; the address is what identifies a token."),
          h("li", {}, "It costs an ordinary transaction fee, paid in ", COIN.symbol, ". Your wallet shows the most it can cost before you approve."),
        ),
        factory ? h("p", { class: "muted" }, "Made by the built-in Tokens contract, ", party({ address: factory, name: "tokens" }), ".") : null,
      ),
    ),
  };
}

/** Waits for the create transaction, then links the new token. */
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
    // The new token is the contract that emitted events in it (the factory emits none).
    const made = (t.contracts || []).find((c) => c.address !== t.to?.address);
    fill(
      out,
      h("p", {}, "Done. ", made ? h("a", { href: `/token/${made.address}` }, "See your token") : txLink(id), made ? h("span", { class: "muted" }, ` at ${made.address}`) : null),
    );
    return;
  }
}

// ── Validators ───────────────────────────────────────────────────────────

function seatWords(v) {
  if (!v.seat) return h("span", { class: "muted" }, "No seat");
  if (v.seat.slashed_at !== undefined) {
    return h("span", { class: "badge badge-failed", title: `Caught voting twice in slot ${group(v.seat.slashed_at)}` }, v.seat.voting ? "Slashed, leaving" : "Slashed");
  }
  if (v.seat.voting) return h("span", { class: "badge badge-ok" }, "Voting");
  if (v.seat.leaves_at !== undefined) return h("span", { class: "badge" }, `Left at slot ${group(v.seat.leaves_at)}`);
  return h("span", { class: "badge" }, `Starts at slot ${group(v.seat.joins_at)}`);
}

function uptime(v) {
  if (v.uptime_permille === undefined) return h("span", { class: "muted" }, "—");
  const low = v.uptime_permille < 900;
  return h("span", { class: `num${low ? " warn" : ""}`, title: `${group(v.votes)} votes, ${group(v.missed_votes)} missed` }, percent(v.uptime_permille));
}

export async function validators() {
  const data = await api.get("/api/explorer/validators");
  const rows = data.validators.map((v) => [
    h("a", { class: "addr", href: `/validator/${v.account.address}` }, v.account.handle ? `@${v.account.handle}` : v.account.name || short(v.account.address)),
    seatWords(v),
    h("span", { class: "num" }, v.seat ? coins(v.seat.bond) : "—"),
    uptime(v),
    h("span", { class: "num" }, group(v.proposals ?? 0)),
    h("span", { class: `num${v.missed_turns ? " warn" : " muted"}` }, group(v.missed_turns ?? 0)),
    h("span", { class: "num" }, v.earned !== undefined ? coins(v.earned) : "—"),
    v.last_block !== undefined ? blockLink(v.last_block) : h("span", { class: "muted" }, "—"),
  ]);
  return {
    title: "Validators",
    el: h(
      "div",
      {},
      head(
        "Validators",
        h("p", { class: "muted" }, `${plural(data.voting, "seat")} voting in epoch ${group(data.epoch)}. Slot ${group(data.slot)} is led by `, party(data.leader), "."),
        h("p", {}, h("a", { href: "/epochs" }, "Epochs"), " · ", h("a", { href: "/skipped" }, "Skipped slots"), " · ", h("a", { href: "/slashes" }, "Slashes")),
      ),
      section(
        null,
        table(
          ["Validator", "Seat", `Bond (${COIN.symbol})`, "Uptime", "Blocks", "Missed turns", `Earned (${COIN.symbol})`, "Last block"],
          rows,
          "No validators.",
        ),
        h("p", { class: "muted" }, "Uptime is votes that counted out of the votes expected. A missed turn is a slot it led where no block became final."),
      ),
    ),
  };
}

export async function validator(who) {
  const data = await api.get(`/api/explorer/validator?address=${encodeURIComponent(who)}`);
  const v = data.validator;
  const addr = v.account.address;
  const name = v.account.handle ? `@${v.account.handle}` : v.account.name || short(addr);
  const turns = (v.proposals ?? 0) + (v.missed_turns ?? 0);
  return {
    title: `Validator ${name}`,
    el: h(
      "div",
      {},
      head(name, h("p", { class: "stack" }, h("span", { class: "kind" }, "Validator"), seatWords(v))),
      section(
        null,
        facts([
          ["Account", h("span", {}, copyable(addr), " ", h("a", { href: `/address/${addr}` }, "Account page"))],
          ["Bond", v.seat ? money(v.seat.bond) : null],
          ["Votes from slot", v.seat ? group(v.seat.joins_at) : null],
          ["Bond back at", v.seat?.release_at !== undefined ? `slot ${group(v.seat.release_at)}` : null],
          ["Slashed", v.seat?.slashed_at !== undefined ? `for voting twice in slot ${group(v.seat.slashed_at)}` : null],
          ["Uptime", v.uptime_permille !== undefined ? `${percent(v.uptime_permille)} (${group(v.votes)} votes, ${group(v.missed_votes)} missed)` : null],
          ["Blocks", turns ? `${group(v.proposals)} of ${plural(turns, "turn")} (${percent(v.proposal_permille)})` : null],
          ["Transactions carried", v.txs_served !== undefined ? group(v.txs_served) : null],
          ["Utility points", v.points !== undefined ? group(v.points) : null],
          ["Earned", v.earned !== undefined ? `${money(v.earned)}, of which ${money(v.earned_fees)} from fees` : null],
        ]),
      ),
      data.slashes?.length ? section("Slashes", slashTable(data.slashes, false)) : null,
      section(
        "Latest blocks",
        table(
          ["Slot", "Txs", "Votes", `Fees (${COIN.symbol})`, "Age"],
          data.blocks.map((b) => [
            blockLink(b.slot),
            h("span", { class: "num" }, group(b.txs)),
            h("span", { class: "num" }, `${b.voters} of ${b.validators}`),
            h("span", { class: "num muted" }, b.fees === "0" ? "—" : coins(b.fees)),
            h("span", { class: "muted", title: when(b.time_ms ?? b.seen_ms) }, ago(b.time_ms ?? b.seen_ms)),
          ]),
          "No blocks yet.",
        ),
      ),
      section(
        "Missed turns",
        table(
          ["Slot", "Epoch", "Why", "When"],
          data.missed.map((s) => [
            h("span", { class: "mono" }, group(s.slot)),
            h("span", { class: "num" }, group(s.epoch)),
            h("span", {}, s.reason),
            h("span", { class: "muted", title: when(s.seen_ms) }, ago(s.seen_ms)),
          ]),
          "None: every slot it led became a block.",
        ),
      ),
      section(
        "Rewards",
        table(
          ["Slot", "Points", `Reward (${COIN.symbol})`, `Fees (${COIN.symbol})`],
          data.rewards.map((r) => [
            blockLink(r.slot),
            h("span", { class: "num" }, group(r.points)),
            h("span", { class: "num" }, coins(r.amount)),
            h("span", { class: "num muted" }, r.fees === "0" ? "—" : coins(r.fees)),
          ]),
          "No rewards yet.",
        ),
      ),
    ),
  };
}

// ── Slashes ──────────────────────────────────────────────────────────────

const SLASH_WHY = {
  double_vote: "Voted twice in one slot",
  correlated: "Caught with more than a third of the seats",
};

function slashTable(slashes, withSeat = true) {
  return table(
    [withSeat ? "Seat" : null, "Why", "Offense slot", "Slashed in", `Lost (${COIN.symbol})`, `To proposer (${COIN.symbol})`, `Burned (${COIN.symbol})`, "Evidence"].filter(Boolean),
    slashes.map((s) =>
      [
        withSeat ? h("a", { class: "addr", href: `/validator/${s.seat.address}` }, s.seat.handle ? `@${s.seat.handle}` : s.seat.name || short(s.seat.address)) : null,
        h("span", {}, SLASH_WHY[s.reason] ?? s.reason),
        h("span", { class: "mono" }, group(s.offense_slot)),
        blockLink(s.slot),
        h("span", { class: "num" }, coins(s.amount)),
        h("span", { class: "num muted" }, s.paid === "0" ? "—" : coins(s.paid)),
        h("span", { class: "num" }, coins(s.burned)),
        txLink(s.tx),
      ].filter((cell) => cell !== null),
    ),
    "No seat has been slashed.",
  );
}

export async function slashes(q) {
  const before = q.get("before");
  const data = await api.get(`/api/explorer/slashes?limit=50${before ? `&before=${before}` : ""}`);
  const last = data.slashes.at(-1);
  return {
    title: "Slashes",
    el: h(
      "div",
      {},
      head(
        "Slashes",
        h(
          "p",
          { class: "muted" },
          "A seat caught voting for two blocks in one slot loses a tenth of its bond and leaves the set at the next epoch. A tenth of that goes to the proposer that carried the evidence; the rest is burned. If more than a third of the seats are caught within one unbonding window, they lose everything. Being offline is never slashed.",
        ),
      ),
      section(null, slashTable(data.slashes)),
      data.more && last ? h("p", { class: "pager" }, h("a", { class: "btn", href: `/slashes?before=${last.seq}` }, "Older slashes")) : null,
    ),
  };
}

// ── Epochs and skipped slots ─────────────────────────────────────────────

export async function epochs(q) {
  const before = q.get("before");
  const data = await api.get(`/api/explorer/epochs?limit=25${before ? `&before=${before}` : ""}`);
  const rows = data.epochs.map((e) => {
    const played = e.blocks + e.skipped;
    return [
      h("span", { class: "stack" }, h("span", { class: "num" }, group(e.epoch)), e.current ? h("span", { class: "badge badge-ok" }, "now") : null),
      blockLink(e.first_slot),
      h("span", { class: "num" }, group(e.blocks)),
      h("span", { class: `num${e.skipped ? " warn" : " muted"}` }, group(e.skipped)),
      h("span", { class: "num" }, played ? percent(Math.floor((e.blocks * 1000) / played)) : "—"),
      h("span", { class: "num" }, group(e.txs)),
      h("span", { class: "num" }, coins(e.minted)),
      h("span", { class: "num muted" }, e.fees === "0" ? "—" : coins(e.fees)),
      h("span", { class: "muted", title: `${when(e.first_ms)} to ${when(e.last_ms)}` }, e.current ? "under way" : ago(e.last_ms)),
    ];
  });
  const last = data.epochs.at(-1);
  return {
    title: "Epochs",
    el: h(
      "div",
      {},
      head("Epochs", h("p", { class: "muted" }, `An epoch is ${group(data.slots_per_epoch)} slots. Seats join and leave at epoch starts.`)),
      section(
        null,
        table(["Epoch", "First slot", "Blocks", "Skipped", "Finalized", "Transactions", `New ${COIN.symbol}`, `Fees (${COIN.symbol})`, "Ended"], rows, "No epochs yet."),
      ),
      data.more && last ? h("p", { class: "pager" }, h("a", { class: "btn", href: `/epochs?before=${last.epoch}` }, "Older epochs")) : null,
    ),
  };
}

export async function skipped(q) {
  const before = q.get("before");
  const data = await api.get(`/api/explorer/skips?limit=50${before ? `&before=${before}` : ""}`);
  const last = data.skips.at(-1);
  return {
    title: "Skipped slots",
    el: h(
      "div",
      {},
      head("Skipped slots", h("p", { class: "muted" }, "Slots where no block became final: the leader was silent, or too few validators voted.")),
      section(
        null,
        table(
          ["Slot", "Epoch", "Leader", "Why", "When"],
          data.skips.map((s) => [
            h("span", { class: "mono" }, group(s.slot)),
            h("span", { class: "num" }, group(s.epoch)),
            s.leader ? h("a", { class: "addr", href: `/validator/${s.leader.address}` }, s.leader.name || short(s.leader.address)) : h("span", { class: "muted" }, "nobody"),
            h("span", {}, s.reason),
            h("span", { class: "muted", title: when(s.seen_ms) }, ago(s.seen_ms)),
          ]),
          "None: every slot became a block.",
        ),
      ),
      data.more && last ? h("p", { class: "pager" }, h("a", { class: "btn", href: `/skipped?before=${last.slot}` }, "Older")) : null,
    ),
  };
}
