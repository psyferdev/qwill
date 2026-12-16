// Which Qwill node Qwillscan reads, and how it asks.
//
// The node is set at build time (QWILL_NODE_URL → config.js). A visitor can
// point the site at another node with `?node=https://…`; that choice is kept in
// this browser until they reset it in Settings.

import { DEFAULT_NODE } from "./config.js";

const KEY = "qwillscan.node";

function stored() {
  try {
    return localStorage.getItem(KEY) || "";
  } catch {
    return "";
  }
}

function clean(url) {
  return String(url || "").trim().replace(/\/+$/, "");
}

let current = clean(stored() || DEFAULT_NODE);

/**
 * Whether `url` may be read: https, or http on this machine (a local node).
 * Anything else (plain http elsewhere, javascript:, data:) is refused.
 */
export function acceptable(url) {
  try {
    const parsed = new URL(url);
    if (parsed.protocol === "https:") return true;
    return parsed.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(parsed.hostname);
  } catch {
    return false;
  }
}

/**
 * Takes `?node=` from the address bar for this visit only. It is never saved
 * (only Settings saves a node), and the page shows a banner while it is in
 * use: a shared link cannot quietly point this browser at another node for
 * good (QW-28).
 */
export function adoptFromLocation() {
  const asked = new URLSearchParams(location.search).get("node");
  if (!asked) return;
  if (acceptable(asked)) current = clean(asked);
  const url = new URL(location.href);
  url.searchParams.delete("node");
  history.replaceState(null, "", url);
}

export const node = () => current;
export const isDefault = () => current === clean(DEFAULT_NODE);
export const defaultNode = () => clean(DEFAULT_NODE);

export function setNode(url) {
  if (clean(url) && !acceptable(clean(url))) {
    throw new Error("A node address must start with https:// (or http://localhost for your own node).");
  }
  current = clean(url) || clean(DEFAULT_NODE);
  try {
    if (current === clean(DEFAULT_NODE)) localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, current);
  } catch {
    // Private windows may refuse storage; the choice lasts this visit.
  }
}

/** The node's answer, or an Error whose message a person can read. */
export async function get(path) {
  if (!current) throw new NodeError("No node is set. Choose one in Settings.", "unset");
  let response;
  try {
    response = await fetch(current + path, { cache: "no-store" });
  } catch {
    throw await unreachable();
  }
  return answer(response);
}

/**
 * Why a request failed outright. A browser hides the reason, so ask again in
 * `no-cors` mode: if that gets through, the node is up but hasn't allowed this
 * site (its operator needs `--allow-origin`, or ALLOW_ORIGIN on Railway).
 */
async function unreachable() {
  try {
    await fetch(`${current}/api/state`, { mode: "no-cors", cache: "no-store" });
    return new NodeError(
      `The node at ${current} is up but hasn't allowed this site. Its operator needs to allow ${location.origin} (--allow-origin ${location.origin}, or the ALLOW_ORIGIN variable on Railway) and restart it.`,
      "refused",
    );
  } catch {
    return new NodeError(`The node at ${current} isn't answering.`, "down");
  }
}

/** A POST with a hex body (the node's contract read API takes call data as text). */
export async function post(path, body) {
  let response;
  try {
    response = await fetch(current + path, {
      method: "POST",
      headers: { "content-type": "text/plain" },
      body,
    });
  } catch {
    throw await unreachable();
  }
  return answer(response);
}

async function answer(response) {
  let data = null;
  try {
    data = await response.json();
  } catch {
    // An error page from a proxy, not the node.
  }
  if (response.status === 403) {
    throw new NodeError(
      "The node refused this site. Its operator needs to start it with --allow-origin " + location.origin + ".",
      "refused",
    );
  }
  if (!response.ok || !data || data.ok === false) {
    throw new NodeError(data?.error || `The node answered ${response.status}.`, "error");
  }
  return data;
}

export class NodeError extends Error {
  constructor(message, kind) {
    super(message);
    this.kind = kind;
  }
}
