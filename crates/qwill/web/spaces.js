// Spaces: small websites stored on the chain. Each is one HTML, one
// JavaScript and one CSS file. The node serves it at /spaces/<id>/ and gives
// it a read-only API (see `node/spaces.rs` and `spaces-sdk.js`).
//
//   #/spaces              every space, newest first
//   #/spaces/new          make one
//   #/spaces/<id>         open one
//   #/spaces/<id>/edit    change one (its owner only)
//
// Dev notes:
// - **A space is a stranger's code.** It runs in an <iframe sandbox> and the
//   node also sends it a sandbox policy, so it has no access to this page,
//   your wallets or the node's write API. Two things go through this page and
//   only on a person's say-so:
//     "hello"   which account is visiting. Answered only once you pick one in
//               "Visit as"; the default is nobody.
//     "kv_set"  save a value. Shows a dialog with the key, the value, the
//               account and the fee; nothing is sent until you approve.
//   Messages are only taken from the frame this page made, and answered only
//   to it.
// - Costs are quoted by the node from a dry run of the very transaction it
//   would send, so they are exact (`/api/space/quote`).
// - Making a space takes a block. The page goes to the new space's address
//   at once and shows "waiting for the next block" until it exists.

import { h, fill } from "./dom.js";
import { group, plural, short, tokens } from "./format.js";
import { url } from "./endpoint.js";
import * as wallet from "./wallet.js";
import { TEMPLATES, SDK_HELP } from "./space-templates.js";
import { backendPanel } from "./space-backend.js";

export const title = "Spaces";

export function lede(state) {
  return "Small websites that live on the chain. Each one is an HTML, a JavaScript and a CSS file, and can read the chain while it runs.";
}

// ── Settings ───────────────────────────────────────────────────────────
const QUOTE_DELAY_MS = 400;
const PREVIEW_DELAY_MS = 700;
const REFRESH_MS = 2000;
const NOBODY = "";

let parts = null;
let view = { kind: "list", id: 0 };
let dirty = true;
let ticket = 0;
let loadedAt = 0;
let ctxRef = null;

// The open space and the bridge to it.
let frame = null;
let openSpace = null;
let visitor = NOBODY;
let pending = null; // the save request waiting for a yes or no
let visitPicker = null;

// ── Page lifecycle ─────────────────────────────────────────────────────
export function mount(root, ctx) {
  ctxRef = ctx;
  const body = h("div", { class: "spaces" });
  const dialog = approvalDialog();
  root.append(body, dialog.el);
  parts = { body, dialog };
  window.addEventListener("message", onMessage);
}

export function navigate(path) {
  const [first = "", second = ""] = path;
  let next = { kind: "list", id: 0 };
  if (first === "new") next = { kind: "edit", id: 0 };
  else if (/^\d+$/.test(first)) next = { kind: second === "edit" ? "edit" : "open", id: Number(first) };
  if (next.kind !== view.kind || next.id !== view.id) {
    view = next;
    dirty = true;
    // Leaving a space closes its bridge: answer nothing it still asks.
    frame = null;
    openSpace = null;
    visitPicker = null;
    if (pending) answer(false);
  }
}

export function update(state, ctx) {
  ctxRef = ctx;
  // The list and a space still waiting for its block follow the chain.
  const live = view.kind === "list" || (view.kind === "open" && !openSpace);
  if (dirty || (live && Date.now() - loadedAt > REFRESH_MS)) load(state, ctx);
  if (view.kind === "open") refreshVisitors(state);
}

async function load(state, ctx) {
  const mine = ++ticket;
  const first = dirty;
  dirty = false;
  loadedAt = Date.now();
  try {
    if (view.kind === "list") {
      const data = await ctx.api("spaces", { limit: 48 }, "GET");
      if (mine === ticket) fill(parts.body, drawList(data, state));
    } else if (view.kind === "edit") {
      // Only built once per visit, so typing is never thrown away.
      if (!first) return;
      const files = view.id ? await ctx.api("space/files", { id: view.id }, "GET") : null;
      if (mine === ticket) fill(parts.body, drawEditor(files, state, ctx));
    } else {
      const data = await ctx.api("space", { id: view.id }, "GET").catch((error) => ({ missing: error.message }));
      if (mine !== ticket) return;
      if (data.missing) {
        openSpace = null;
        if (first || !frame) fill(parts.body, drawWaiting(view.id, data.missing));
        return;
      }
      const fresh = !openSpace || openSpace.id !== data.space.id || first;
      openSpace = data.space;
      if (fresh) fill(parts.body, drawSpace(data.space, state));
    }
  } catch (error) {
    if (mine === ticket) fill(parts.body, h("p", { class: "error" }, error.message));
  }
}

// ── Small pieces ───────────────────────────────────────────────────────
const bytes = (text) => new TextEncoder().encode(text).length;

function size(n) {
  return n < 1024 ? plural(n, "byte") : `${(n / 1024).toFixed(1)} KB`;
}

const fee = (state, amount) => `${tokens(amount, state.coin.decimals, state.coin.decimals)} ${state.coin.symbol}`;

/**
 * The accounts you can act as, each `{ address, label, name?, browser }`:
 * Qwill Wallet's account first (the extension signs, once connected), then the ones
 * the node holds (signed by the node, by `name`). Chain accounts (the
 * faucet) are run by the node and cannot be used.
 */
function signers(state) {
  const mine = wallet.isLocked()
    ? []
    : wallet.accounts().map((a) => ({ address: a.address, label: `${a.label} (Qwill Wallet)`, browser: true }));
  // A public node signs for nobody, so only Qwill Wallet's account can act.
  const node = state.public
    ? []
    : [...state.wallets.filter((w) => w.kind !== "chain"), ...state.validators]
      .map((a) => ({ address: a.address, label: a.name, name: a.name, browser: false }));
  return [...mine, ...node];
}

const signerAt = (state, address) => signers(state).find((a) => a.address === address);

/** What `from=` says to the node: a name it signs for, or an address it only quotes for. */
const fromParam = (signer) => (signer.browser ? signer.address : signer.name);

function owner(account) {
  return account.name ? [h("b", {}, account.name), " ", h("span", { class: "addr muted" }, short(account.address))] : h("span", { class: "addr" }, short(account.address));
}

/** The account that owns a space, if this node can sign for it. */
function localOwner(space, state) {
  return signers(state).find((a) => a.address === space.owner.address);
}

// ── The list ───────────────────────────────────────────────────────────
function drawList(data, state) {
  const intro = h("div", { class: "spaces-head" },
    h("p", { class: "muted" }, `${plural(data.count, "space")} so far. A space holds up to ${data.limits.max_bytes / 1024} KB, and you pay for every byte you store.`),
    h("a", { class: "btn primary", href: "#/spaces/new" }, "Make a space"));
  if (!data.spaces.length) {
    return h("div", {}, intro, h("p", { class: "empty muted" }, "Nobody has made a space yet. Yours could be the first."));
  }
  return h("div", {}, intro,
    h("ol", { class: "xlist" }, data.spaces.map((space) => h("li", { class: "xrow" },
      h("div", { class: "lead" }, h("a", { href: `#/spaces/${space.id}` }, space.name), h("span", { class: "muted small" }, `space ${space.id}`)),
      h("div", { class: "mid" }, "Made by ", owner(space.owner)),
      h("div", { class: "end" }, size(space.bytes), h("span", { class: "muted small" }, `changed at slot ${group(space.updated)}`))))));
}

// ── Making and changing a space ────────────────────────────────────────

function drawEditor(files, state, ctx) {
  const editing = view.id > 0;
  const limits = { max_bytes: 128 * 1024, max_name: 32 };
  const start = files || TEMPLATES[0];
  const accounts = signers(state);
  const ownerAccount = editing ? accounts.find((a) => a.address === files.owner.address) : null;

  const name = h("input", { id: "space-name", maxlength: String(limits.max_name), value: start.name, required: true, spellcheck: "false" });
  const from = h("select", { id: "space-from" }, accounts.map((a) => h("option", { value: a.address }, a.label)));
  // The owner when changing a space; otherwise Qwill Wallet's account if it is
  // unlocked, then a devnet wallet, then the first validator.
  if (ownerAccount) from.value = ownerAccount.address;
  else if (accounts.length) from.value = accounts[0].address;
  if (editing) from.disabled = true;

  const areas = {};
  const fileFields = [["html", "HTML", ".html,.htm,text/html"], ["js", "JavaScript", ".js,.mjs,text/javascript"], ["css", "CSS", ".css,text/css"]].map(([key, label, accept]) => {
    const area = h("textarea", { id: `space-${key}`, spellcheck: "false", rows: key === "html" ? "12" : "9" });
    area.value = start[key];
    areas[key] = area;
    const picker = h("input", { type: "file", accept, class: "visually-hidden", id: `space-${key}-file` });
    picker.addEventListener("change", async () => {
      const file = picker.files[0];
      if (file) {
        area.value = await file.text();
        changed();
      }
      picker.value = "";
    });
    return h("div", { class: "field code" },
      h("div", { class: "code-head" }, h("label", { for: `space-${key}` }, label),
        h("label", { class: "btn small", for: `space-${key}-file` }, "Load a file"), picker),
      area);
  });

  // Start from a template (new spaces only).
  let pristine = true;
  const template = editing ? null : h("select", { id: "space-template", "aria-label": "Start from" },
    TEMPLATES.map((t) => h("option", { value: t.id }, `${t.label}: ${t.note}`)));
  if (template) {
    template.addEventListener("change", () => {
      const t = TEMPLATES.find((x) => x.id === template.value);
      if (!pristine && !window.confirm("Replace what you have written with this template?")) return;
      name.value = t.name;
      for (const key of ["html", "js", "css"]) areas[key].value = t[key];
      pristine = true;
      changed();
    });
  }

  // The live preview: the node keeps the draft for a few minutes and serves
  // it like a real space, sandbox, SDK and all (see node/spaces.rs).
  const frame = h("iframe", { class: "space-frame preview", title: "Live preview", sandbox: "allow-scripts allow-forms allow-modals", referrerpolicy: "no-referrer" });
  const previewNote = h("span", { class: "muted small" }, "Updates as you type.");
  let previewTimer = null;
  let previewAsked = 0;
  async function refreshPreview() {
    const mine = ++previewAsked;
    try {
      const owner = payer();
      const reply = await post(`space/preview${owner ? `?owner=${owner.address}` : ""}`, new URLSearchParams({ html: areas.html.value, js: areas.js.value, css: areas.css.value }));
      if (mine !== previewAsked) return;
      frame.src = url(reply.path);
      previewNote.textContent = "Updates as you type. Saving and payments work once the space is made.";
    } catch (error) {
      if (mine === previewAsked) previewNote.textContent = error.message;
    }
  }

  const cost = h("p", { class: "quote", "aria-live": "polite" });
  const problem = h("p", { class: "error small", role: "alert" });
  const go = h("button", { class: "btn primary", type: "submit" }, editing ? "Save changes" : "Make the space");
  const form = h("form", { class: "space-editor", autocomplete: "off" },
    template ? h("div", { class: "field" }, h("label", { for: "space-template" }, "Start from"), template) : null,
    h("div", { class: "form" },
      h("div", { class: "field" }, h("label", { for: "space-name" }, "Name"), name),
      h("div", { class: "field" }, h("label", { for: "space-from" }, editing ? "Owner" : "Pay and own it as"), from)),
    ...fileFields, cost, problem, h("div", { class: "actions" },
      h("a", { class: "btn", href: editing ? `#/spaces/${view.id}` : "#/spaces" }, "Cancel"), go));

  let timer = null;
  let asked = 0;
  function body() {
    return new URLSearchParams({ name: name.value, html: areas.html.value, js: areas.js.value, css: areas.css.value });
  }
  const payer = () => signerAt(ctx.state(), from.value);
  function query() {
    const who = payer();
    const params = { from: who ? fromParam(who) : "" };
    if (editing) params.id = String(view.id);
    return new URLSearchParams(params).toString();
  }
  function changed() {
    clearTimeout(timer);
    clearTimeout(previewTimer);
    previewTimer = setTimeout(refreshPreview, PREVIEW_DELAY_MS);
    const total = bytes(areas.html.value) + bytes(areas.js.value) + bytes(areas.css.value);
    cost.textContent = `${size(total)} of ${limits.max_bytes / 1024} KB. Working out the cost…`;
    timer = setTimeout(quote, QUOTE_DELAY_MS);
  }
  async function quote() {
    const mine = ++asked;
    try {
      const reply = await post(`space/quote?${query()}`, body());
      if (mine !== asked) return;
      problem.textContent = "";
      go.disabled = false;
      cost.textContent = `${size(reply.bytes)} of ${limits.max_bytes / 1024} KB. Costs ${group(reply.gas)} gas, a fee of ${fee(state, reply.fee)}.`;
    } catch (error) {
      if (mine !== asked) return;
      go.disabled = true;
      cost.textContent = "";
      problem.textContent = error.message;
    }
  }
  form.addEventListener("input", (event) => {
    if (event.target !== template) pristine = false;
    changed();
  });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    go.disabled = true;
    try {
      const who = payer();
      if (!who) throw new Error("Pick who pays for it.");
      if (who.browser) {
        // Signed by Qwill Wallet: the call is built here from what was typed,
        // and the node's quote only supplies the gas (and a cross-check).
        const quote = await post(`space/quote?${query()}`, body());
        const next = editing ? view.id : (await ctx.api("spaces", { limit: 1 }, "GET")).count + 1;
        const input = editing
          ? wallet.core.spaceUpdateInput(BigInt(view.id), name.value.trim(), areas.html.value, areas.js.value, areas.css.value)
          : wallet.core.spaceCreateInput(name.value.trim(), areas.html.value, areas.js.value, areas.css.value);
        await wallet.call({
          from: who.address,
          contract: quote.contract,
          gasLimit: quote.gas_limit,
          input,
          expected: quote.input,
          feeCap: quote.fee_cap,
          what: editing ? `Change space ${view.id} to “${name.value.trim()}” (${size(quote.bytes)})` : `Make the space “${name.value.trim()}” (${size(quote.bytes)})`,
        });
        ctx.toast(editing ? "Signed. The change lands in the next block." : "Signed. Your space goes live in the next block.");
        location.hash = `#/spaces/${next}`;
        return;
      }
      const reply = await post(`space/${editing ? "update" : "create"}?${query()}`, body());
      ctx.toast(reply.message);
      location.hash = `#/spaces/${editing ? view.id : reply.expected_id}`;
    } catch (error) {
      problem.textContent = error.message;
      go.disabled = false;
    }
  });
  changed();

  const heading = editing ? `Change “${files.name}”` : "Make a space";
  const note = editing
    ? "You pay only for the parts that change. Saving replaces the live page in the next block."
    : "Write the page here or load your files. Everything in a space is public, so never put a secret in it.";
  // The owner's browser account can give the space a backend contract.
  const backend = editing && ownerAccount && ownerAccount.browser
    ? backendPanel({ id: view.id, name: files.name }, ownerAccount, state, ctx)
    : null;
  const help = h("details", { class: "card-form sdk-help" },
    h("summary", {}, "What a space can do (window.qwill)"),
    h("dl", {}, SDK_HELP.map(([call, what]) => [h("dt", {}, h("code", {}, call)), h("dd", {}, what)])));
  return h("section", { class: "sec" },
    h("header", {}, h("h2", {}, heading), h("p", {}, note)),
    h("div", { class: "editor-grid" },
      h("div", { class: "editor-code" }, form, help, backend),
      h("div", { class: "editor-preview" },
        h("div", { class: "code-head" }, h("span", {}, "Preview"), previewNote),
        frame)));
}

async function post(path, body) {
  let response;
  try {
    response = await fetch(url(`/api/${path}`), { method: "POST", body });
  } catch {
    throw new Error("The node is not answering. Is `qwill devnet --serve` still running?");
  }
  const reply = await response.json().catch(() => ({ ok: false, error: `The node answered ${response.status}` }));
  if (!response.ok || reply.ok === false) throw new Error(reply.error || "Something went wrong");
  return reply;
}

// ── Opening a space ────────────────────────────────────────────────────
function drawWaiting(id, why) {
  frame = null;
  return h("section", { class: "sec" },
    h("header", {}, h("h2", {}, `Space ${id}`), h("p", {}, "not here yet")),
    h("p", {}, `${why}. If you just made it, it appears when the next block lands.`),
    h("p", {}, h("a", { href: "#/spaces" }, "All spaces")));
}

function drawSpace(space, state) {
  const mine = localOwner(space, state);
  visitPicker = h("select", { id: "visit-as", "aria-describedby": "visit-note" });
  visitPicker.addEventListener("change", () => {
    visitor = visitPicker.value;
    reloadFrame();
  });
  refreshVisitors(state);

  frame = h("iframe", {
    class: "space-frame",
    src: url(space.path),
    title: `Space ${space.id}: ${space.name}`,
    sandbox: "allow-scripts allow-forms allow-modals",
    referrerpolicy: "no-referrer",
  });

  return h("div", {},
    h("section", { class: "sec space-bar" },
      h("header", {}, h("h2", {}, space.name), h("p", {}, `space ${space.id}`)),
      h("p", { class: "muted small" }, "Made by ", owner(space.owner), `. ${size(space.bytes)}: HTML ${size(space.html)}, JavaScript ${size(space.js)}, CSS ${size(space.css)}. Made at slot ${group(space.created)}, changed at ${group(space.updated)}.`),
      h("div", { class: "space-tools" },
        h("div", { class: "field" }, h("label", { for: "visit-as" }, "Visit as"), visitPicker),
        h("button", { class: "btn small", type: "button", on: { click: reloadFrame } }, "Reload"),
        mine ? h("a", { class: "btn small", href: `#/spaces/${space.id}/edit` }, "Change it") : null,
        h("a", { class: "btn small", href: url(space.path), target: "_blank", rel: "noopener" }, "Open on its own"),
        h("a", { class: "btn small", href: "#/spaces" }, "All spaces")),
      h("p", { id: "visit-note", class: "muted small" }, "The page can read the chain. It sees an account only if you pick one here, and it can save something only if you approve it.")),
    frame);
}

function refreshVisitors(state) {
  if (!visitPicker) return;
  const choices = [{ address: NOBODY, label: "Nobody (read only)" }, ...signers(state)];
  const have = [...visitPicker.options].map((o) => o.value);
  if (have.join() === choices.map((c) => c.address).join()) return;
  fill(visitPicker, choices.map((c) => h("option", { value: c.address }, c.label)));
  visitPicker.value = choices.some((c) => c.address === visitor) ? visitor : NOBODY;
  visitor = visitPicker.value;
}

function reloadFrame() {
  if (frame) frame.src = frame.src;
}

// ── The bridge: messages from the space ────────────────────────────────
function reply(id, ok, extra = {}) {
  if (frame && frame.contentWindow) frame.contentWindow.postMessage({ qwill: "reply", id, ok, ...extra }, "*");
}

function visitingAccount() {
  const state = ctxRef && ctxRef.state();
  if (!state || !visitor) return null;
  return signerAt(state, visitor) || null;
}

function onMessage(event) {
  // Only the frame this page made, and only while a space is open.
  if (!frame || event.source !== frame.contentWindow || !openSpace) return;
  const data = event.data;
  if (!data || typeof data !== "object" || typeof data.id !== "number") return;
  if (data.qwill === "hello") {
    const who = visitingAccount();
    reply(data.id, true, { account: who ? { name: who.name || null, address: who.address } : null });
  } else if (data.qwill === "kv_set") {
    askToSave(data);
  } else if (data.qwill === "pay") {
    askToPay(data);
  } else if (data.qwill === "contract_call") {
    askToRun(data);
  } else {
    reply(data.id, false, { error: "Unknown request." });
  }
}

async function askToSave(request) {
  const who = visitingAccount();
  if (!who) return reply(request.id, false, { error: "Pick an account in “Visit as” first." });
  if (pending) return reply(request.id, false, { error: "Another request is waiting for an answer." });
  const key = String(request.key ?? "");
  const value = String(request.value ?? "");
  const space = openSpace;
  const params = { from: fromParam(who), id: String(space.id), key, value };
  let quoted;
  try {
    quoted = await ctxRef.api("space/set", { ...params, quote: "1" });
  } catch (error) {
    return reply(request.id, false, { error: error.message });
  }
  if (who.browser) {
    // The wallet's own dialog is the approval: it says what and how much.
    pending = { request };
    try {
      await wallet.call({
        from: who.address,
        contract: quoted.contract,
        gasLimit: quoted.gas_limit,
        input: wallet.core.spaceSetInput(BigInt(space.id), key, value),
        expected: quoted.input,
        feeCap: quoted.fee_cap,
        what: `Let “${space.name}” (space ${space.id}) save “${key}” = “${value}” on your shelf`,
      });
      reply(request.id, true);
    } catch (error) {
      reply(request.id, false, { error: error.message });
    } finally {
      pending = null;
    }
    return;
  }
  pending = { request, params };
  parts.dialog.show({ space, who, key, value, fee: fee(ctxRef.state(), quoted.fee) });
}

async function answer(yes) {
  const job = pending;
  pending = null;
  parts.dialog.close();
  if (!job) return;
  if (!yes) return reply(job.request.id, false, { error: "The visitor said no." });
  try {
    const done = await ctxRef.api("space/set", job.params);
    ctxRef.toast(done.message);
    reply(job.request.id, true);
  } catch (error) {
    ctxRef.toast(error.message, true);
    reply(job.request.id, false, { error: error.message });
  }
}

/** The visitor's browser account, or a reply that says why there is none. */
function browserVisitor(request) {
  const who = visitingAccount();
  if (!who) {
    reply(request.id, false, { error: "Pick an account in “Visit as” first." });
    return null;
  }
  if (!who.browser) {
    reply(request.id, false, { error: "Payments and contract calls need Qwill Wallet, connected on the Accounts page." });
    return null;
  }
  return who;
}

/** `qwill.pay`: the wallet's own dialog asks the visitor. */
async function askToPay(request) {
  const who = browserVisitor(request);
  if (!who) return;
  const space = openSpace;
  const memo = String(request.memo || "").slice(0, 120);
  try {
    const sent = await wallet.send({
      from: who.address,
      to: String(request.to || "").trim().toLowerCase(),
      amount: String(request.amount || ""),
      note: `asked by “${space.name}”, space ${space.id}${memo ? `: ${memo}` : ""}`,
    });
    reply(request.id, true, { tx: sent.id });
  } catch (error) {
    reply(request.id, false, { error: error.message });
  }
}

/** `qwill.contract.call`: runs the space's own contract as the visitor. */
async function askToRun(request) {
  const who = browserVisitor(request);
  if (!who) return;
  const space = openSpace;
  const input = String(request.input || "");
  if (!/^([0-9a-f]{2})*$/.test(input)) return reply(request.id, false, { error: "The input is not hex." });
  try {
    const state = ctxRef.state();
    const info = await (await fetch(url(`/spaces/${space.id}/api/info`))).json();
    const contract = info.space && info.space.contract;
    if (!contract) throw new Error("This space has no contract linked.");
    // A dry run as the visitor gives the gas; ask a little more, as quotes do.
    const trial = await (await fetch(url(`/spaces/${space.id}/api/contract?input=${input}&as=${who.address}`))).json();
    if (trial.ok === false) throw new Error(trial.error);
    if (!trial.success) throw new Error(`The contract refuses this call: ${trial.error}`);
    const asked = Number(request.gas) || 0;
    const gasLimit = Math.min(1_000_000, Math.max(asked, Math.ceil(trial.gas * 1.2) + 2000));
    const feeCap = BigInt(state.params.fee_base) + BigInt(state.params.fee_per_gas) * BigInt(gasLimit);
    const sent = await wallet.call({
      from: who.address,
      contract,
      gasLimit,
      input: wallet.core.hexToBytes(input),
      feeCap,
      what: `Run the contract of “${space.name}” (space ${space.id}) with ${input.length / 2} bytes of input`,
      warning: "Qwill cannot read what this call does: it is this space's own code. Approve only if you trust this space.",
    });
    reply(request.id, true, { tx: sent.id });
  } catch (error) {
    reply(request.id, false, { error: error.message });
  }
}

function approvalDialog() {
  const what = h("p", {});
  const details = h("dl", { class: "facts" });
  const no = h("button", { class: "btn", type: "button", on: { click: () => answer(false) } }, "Don't save");
  const yes = h("button", { class: "btn primary", type: "button", on: { click: () => answer(true) } }, "Save it");
  const el = h("dialog", { "aria-labelledby": "save-title", class: "approve" },
    h("form", { method: "dialog" },
      h("h2", { id: "save-title" }, "Save from a space?"), what, details,
      h("p", { class: "muted small" }, "Saved values are public and stay on the chain until you change them."),
      h("div", { class: "actions" }, no, yes)));
  el.addEventListener("cancel", (event) => {
    event.preventDefault();
    answer(false);
  });
  return {
    el,
    show({ space, who, key, value, fee: cost }) {
      what.textContent = `“${space.name}” (space ${space.id}) asks to save a value on your shelf.`;
      const row = (name, text) => h("div", {}, h("dt", {}, name), h("dd", {}, text));
      fill(details,
        row("Account", who.label),
        row("Key", key),
        row("Value", value === "" ? "(empty: deletes the key)" : value),
        row("Fee", cost));
      el.showModal();
      no.focus();
    },
    close() {
      if (el.open) el.close();
    },
  };
}
