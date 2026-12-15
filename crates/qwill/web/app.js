// Starts the front end: gets the chain's state, keeps it fresh, shows the
// page you are on, and owns the things every page shares (the clock buttons,
// the Send sheet, little messages).
//
// Dev notes:
// - **One source of truth:** `GET /api/state` returns everything. The node
//   also streams "something changed" pings (`/api/events`); on each ping we
//   fetch again. We never patch state by hand, so the page cannot disagree
//   with the chain.
// - Each page is a module with `mount(root, ctx)` (build the DOM once) and
//   `update(state, ctx)` (refresh what changed). Forms are built once so
//   typing is never interrupted by an update.

import { h, fill, $ } from "./dom.js";
import { group, money, tokens } from "./format.js";
import { url } from "./endpoint.js";
import * as wallet from "./wallet.js";
import { epochBar } from "./epoch.js";

// ── Settings ───────────────────────────────────────────────────────────
const PAGES = [
  { id: "live", label: "Live", icon: "M3 12h4l3-8 4 16 3-8h4", load: () => import("./live.js") },
  { id: "explorer", label: "Explorer", icon: "M11 4a7 7 0 100 14 7 7 0 000-14zm5 12l5 5", load: () => import("./explorer.js") },
  { id: "validators", label: "Validators", icon: "M8 11a3 3 0 100-6 3 3 0 000 6zm8 0a3 3 0 100-6 3 3 0 000 6zM2 20c0-3 3-5 6-5s6 2 6 5M12 15c1-.6 2.4-1 4-1 3 0 6 2 6 5", load: () => import("./validators.js") },
  { id: "accounts", label: "Accounts", icon: "M3 7h15a3 3 0 013 3v8a2 2 0 01-2 2H5a2 2 0 01-2-2V7zm0 0l2-3h11l1 3M16 14h3", load: () => import("./accounts.js") },
  { id: "streams", label: "Streams", icon: "M4 6c4 0 4 4 8 4s4-4 8-4M4 12c4 0 4 4 8 4s4-4 8-4M4 18c4 0 4 2 8 2s4-2 8-2", load: () => import("./streams.js") },
  { id: "spaces", label: "Spaces", icon: "M4 5h16v14H4zM4 9h16M8 7h.01M11 7h.01", load: () => import("./spaces.js") },
  { id: "contracts", label: "Contracts", icon: "M12 2l2.4 6.6L21 11l-6.6 2.4L12 20l-2.4-6.6L3 11l6.6-2.4L12 2z", load: () => import("./contracts.js") },
  { id: "keys", label: "Vote keys", icon: "M14 10a5 5 0 10-4.9 5L9 18h3v3h3v-3l2-2v-3l-3-3zm-4-1a1 1 0 100-2 1 1 0 000 2z", load: () => import("./keys.js") },
];
const DEFAULT_PAGE = "live";
const TOAST_MS = 4500;
const EVENT_RETRY_MS = 1500;

// ── State ──────────────────────────────────────────────────────────────
let state = null;
let current = null; // the page being shown: { def, mod, root }
const pages = new Map();

/** The validator's colour; wallets use the accent. */
function colorOf(name) {
  const index = state ? state.validators.findIndex((v) => v.name === name) : -1;
  if (index < 0) return "var(--accent)";
  return index < 8 ? `var(--v${index + 1})` : "var(--v-other)";
}

export async function api(path, params = {}, method = "POST") {
  const query = new URLSearchParams(params).toString();
  let response;
  try {
    response = await fetch(url(`/api/${path}${query ? `?${query}` : ""}`), { method });
  } catch {
    throw new Error("The node is not answering. Is `qwill devnet --serve` still running?");
  }
  const body = await response.json().catch(() => ({ ok: false, error: `The node answered ${response.status}` }));
  if (!response.ok || body.ok === false) throw new Error(body.error || "Something went wrong");
  return body;
}

export function toast(message, bad = false) {
  const el = h("div", { class: bad ? "toast bad" : "toast" }, message);
  $("#toasts").append(el);
  setTimeout(() => el.remove(), TOAST_MS);
}

/** Runs an action, shows its message (or its error) as a toast. */
export async function act(path, params, method) {
  try {
    const reply = await api(path, params, method);
    if (reply.message) toast(reply.message);
    return reply;
  } catch (error) {
    toast(error.message, true);
    return null;
  }
}

const ctx = { api, act, toast, colorOf, openSend, state: () => state };

// ── Getting the state ──────────────────────────────────────────────────
let fetching = false;
let again = false;
async function refresh() {
  if (fetching) { again = true; return; }
  fetching = true;
  try {
    const response = await fetch(url("/api/state"));
    state = await response.json();
    // A public node signs for nobody: hide what only a local devnet does.
    document.body.classList.toggle("public", Boolean(state.public));
    show();
  } catch {
    setLink(false);
  } finally {
    fetching = false;
    if (again) { again = false; refresh(); }
  }
}

function listen() {
  const events = new EventSource(url("/api/events"));
  events.addEventListener("tick", refresh);
  events.onopen = () => { setLink(true); refresh(); };
  events.onerror = () => {
    setLink(false);
    events.close();
    // A busy node may refuse the stream (503): keep the page current anyway.
    refresh();
    setTimeout(listen, EVENT_RETRY_MS);
  };
}

function setLink(up) {
  $("#link-dot").className = up ? "dot live" : "dot down";
  $("#link-text").textContent = up ? (state ? `Slot ${group(state.slot)}` : "Connected") : "Not connected";
}

// ── Pages ──────────────────────────────────────────────────────────────
function buildNav() {
  const ns = "http://www.w3.org/2000/svg";
  fill($("#nav"), PAGES.map((page) => {
    const icon = document.createElementNS(ns, "svg");
    icon.setAttribute("viewBox", "0 0 24 24");
    icon.setAttribute("fill", "none");
    icon.setAttribute("stroke", "currentColor");
    icon.setAttribute("stroke-width", "1.6");
    icon.setAttribute("stroke-linecap", "round");
    icon.setAttribute("stroke-linejoin", "round");
    icon.setAttribute("aria-hidden", "true");
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", page.icon);
    icon.append(path);
    return h("li", {}, h("a", { href: `#/${page.id}`, "data-page": page.id }, icon, h("span", {}, page.label)));
  }));
}

async function route() {
  // "#/explorer/block/12" is the page "explorer", asked for ["block", "12"].
  const [id, ...rest] = (location.hash.replace(/^#\//, "") || DEFAULT_PAGE).split("/");
  const def = PAGES.find((page) => page.id === id) || PAGES.find((page) => page.id === DEFAULT_PAGE);
  for (const link of document.querySelectorAll("#nav a")) {
    if (link.dataset.page === def.id) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  }
  if (!pages.has(def.id)) {
    const mod = await def.load();
    const root = h("section", { class: "view", "data-page": def.id, hidden: true });
    $("#main").append(root);
    mod.mount(root, ctx);
    pages.set(def.id, { def, mod, root });
  }
  for (const page of pages.values()) page.root.hidden = page.def.id !== def.id;
  current = pages.get(def.id);
  if (current.mod.navigate) current.mod.navigate(rest.map(decodeURIComponent), ctx);
  document.title = `${current.mod.title} · Qwill`;
  $("#title").textContent = current.mod.title;
  show();
  window.scrollTo(0, 0);
}

function show() {
  if (!state) return;
  updateControls();
  showNetwork();
  fill($("#epoch"), epochBar(state.epoch));
  setLink(true);
  if (current) {
    $("#lede").textContent = current.mod.lede ? current.mod.lede(state) : "";
    current.mod.update(state, ctx);
  }
  if ($("#send").open) fillSendChoices();
}

/** Which chain this is, so play money is never mistaken for the real thing. */
function showNetwork() {
  const el = $("#network");
  const rehearsal = state.network === "mainnet";
  el.className = `network ${rehearsal ? "rehearsal" : "testnet"}`;
  el.textContent = rehearsal
    ? "Mainnet rehearsal: the real rules on one machine, with public keys. Not a live chain."
    : "Testnet: play money. The faucet is open.";
}

// ── The clock buttons ──────────────────────────────────────────────────
function updateControls() {
  $("#play").textContent = state.paused ? "Resume" : "Pause";
  const pace = $("#pace");
  if (document.activeElement !== pace) {
    const options = [...pace.options].map((o) => Number(o.value));
    pace.value = String(options.reduce((best, o) => (Math.abs(o - state.pace_ms) < Math.abs(best - state.pace_ms) ? o : best)));
  }
}

function wireControls() {
  $("#play").addEventListener("click", () => act("control", { action: state.paused ? "resume" : "pause" }));
  $("#step").addEventListener("click", () => act("control", { action: "step" }));
  $("#pace").addEventListener("change", (e) => act("control", { pace: e.target.value }));
}

// ── The Send sheet ─────────────────────────────────────────────────────
const sendDialog = () => $("#send");

function accountNames() {
  return [...state.validators, ...state.wallets].map((a) => a.name);
}

/** Accounts you can send from: this browser's (by address), then the node's (by name). */
function senders() {
  const mine = wallet.isLocked() ? [] : wallet.accounts().map((a) => ({ value: a.address, text: `${a.label} (Qwill Wallet)` }));
  const node = state.public ? [] : [...state.validators, ...state.wallets].filter((a) => a.kind !== "chain").map((a) => ({ value: a.name, text: a.name }));
  return [...mine, ...node];
}

/** A name of an account the node knows, or an address, as an address. */
function addressFor(text) {
  const clean = text.trim().toLowerCase();
  if (clean.startsWith("0x")) return clean;
  const found = [...state.validators, ...state.wallets].find((a) => a.name === clean);
  if (!found) throw new Error(`No account called “${text.trim()}”. Use 0x and 40 hex digits.`);
  return found.address;
}

function fillSendChoices() {
  const from = $("#send-from");
  const wanted = from.value;
  const choices = senders();
  fill(from, choices.map((c) => h("option", { value: c.value }, c.text)));
  if (choices.some((c) => c.value === wanted)) from.value = wanted;
  fill($("#send-names"), accountNames().map((name) => h("option", { value: name })));
  describeSend();
}

function describeSend() {
  const spender = state.validators.concat(state.wallets).find((a) => a.name === $("#send-from").value);
  const mine = spender && money(state, spender.coins);
  const rule = `In ${state.coin.symbol}, up to ${state.coin.decimals} decimal places.`;
  const fee = `Every transfer also pays a small fee (at least ${money(state, state.params.fee_base)}).`;
  $("#send-note").textContent = `${mine ? `${$("#send-from").value} has ${mine}. ` : ""}${rule} ${fee} It arrives in the next block.`;
}

export function openSend(prefill = {}) {
  if (!state) return;
  fillSendChoices();
  if (prefill.from) $("#send-from").value = prefill.from;
  $("#send-to").value = prefill.to || "";
  $("#send-amount").value = "";
  $("#send-error").hidden = true;
  describeSend();
  sendDialog().showModal();
  $(prefill.to ? "#send-amount" : "#send-to").focus();
}

function wireSend() {
  $("#open-send").addEventListener("click", () => openSend());
  $("#send-cancel").addEventListener("click", () => sendDialog().close());
  $("#send-form").addEventListener("change", describeSend);
  $("#send-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const params = { from: $("#send-from").value, to: $("#send-to").value.trim(), amount: $("#send-amount").value.trim() };
    try {
      if (params.from.startsWith("0x")) {
        // A browser wallet account: signed here, after its own confirmation.
        const sent = await wallet.send({ from: params.from, to: addressFor(params.to), amount: params.amount });
        toast(`Signed and sent. It lands in the next block. Transaction ${sent.id.slice(0, 12)}…`);
        sendDialog().close();
        return;
      }
      const reply = await api("send", params);
      toast(reply.message);
      sendDialog().close();
    } catch (error) {
      $("#send-error").textContent = error.message;
      $("#send-error").hidden = false;
    }
  });
}

// ── Go ─────────────────────────────────────────────────────────────────
buildNav();
wireControls();
wireSend();
window.addEventListener("hashchange", route);
listen();
refresh().then(route);
