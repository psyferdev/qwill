// Qwillscan: the shell (header, search, footer) and the router.
//
// Pages live at real paths (/tx/0x…, /address/@name) so links can be shared;
// vercel.json sends every path to index.html, and this file picks the page.
// Each page is an async function that returns an element; a newer navigation
// cancels an older one's render.

import { h, fill } from "./dom.js";
import * as nodeApi from "./node.js";
import * as wallet from "./wallet.js";
import * as pages from "./pages.js";
import * as chain from "./chain.js";
import * as stats from "./stats.js";
import * as nfts from "./nfts.js";
import { setCoin, short } from "./format.js";

nodeApi.adoptFromLocation();

const ROUTES = [
  [/^\/$/, () => pages.home()],
  [/^\/blocks$/, (_, q) => pages.blocks(q)],
  [/^\/block\/(\d+)$/, ([slot]) => pages.block({ slot })],
  [/^\/block\/(0x[0-9a-fA-F]{64})$/, ([hash]) => pages.block({ hash })],
  [/^\/txs$/, (_, q) => pages.txs(q)],
  [/^\/tx\/(0x[0-9a-fA-F]{64})$/, ([id]) => pages.tx(id)],
  [/^\/address\/([^/]+)$/, ([who], q) => pages.address(decodeURIComponent(who), q)],
  [/^\/contracts$/, () => pages.contracts()],
  [/^\/holders$/, (_, q) => pages.holders(q)],
  [/^\/tokens$/, (_, q) => chain.tokens(q)],
  [/^\/tokens\/new$/, () => chain.createToken()],
  [/^\/token\/(0x[0-9a-fA-F]{40})$/, ([address], q) => chain.token(address.toLowerCase(), q)],
  [/^\/nfts$/, (_, q) => nfts.collections(q)],
  [/^\/nfts\/new$/, () => nfts.createCollection()],
  [/^\/collection\/(0x[0-9a-fA-F]{40})$/, ([address], q) => nfts.collection(address.toLowerCase(), q)],
  [/^\/nft\/(0x[0-9a-fA-F]{40})\/(\d+)$/, ([address, id]) => nfts.item(address.toLowerCase(), id)],
  [/^\/validators$/, () => chain.validators()],
  [/^\/validator\/([^/]+)$/, ([who]) => chain.validator(decodeURIComponent(who))],
  [/^\/epochs$/, (_, q) => chain.epochs(q)],
  [/^\/skipped$/, (_, q) => chain.skipped(q)],
  [/^\/slashes$/, (_, q) => chain.slashes(q)],
  [/^\/charts$/, (_, q) => stats.charts(q)],
  [/^\/fees$/, () => stats.fees()],
  [/^\/pending$/, () => stats.pending()],
  [/^\/settings$/, () => pages.settings()],
  [/^\/search$/, (_, q) => pages.search(q.get("q") || "")],
];

const main = h("main", { id: "page", tabindex: "-1" });
let generation = 0;
let stopPage = null;

export function go(path, { replace = false } = {}) {
  if (replace) history.replaceState(null, "", path);
  else history.pushState(null, "", path);
  render();
}

async function render() {
  const mine = ++generation;
  if (stopPage) stopPage();
  stopPage = null;
  const url = new URL(location.href);
  const path = url.pathname.replace(/\/+$/, "") || "/";
  const match = ROUTES.map(([re, page]) => [path.match(re), page]).find(([m]) => m);
  main.setAttribute("aria-busy", "true");
  let view;
  try {
    view = match ? await match[1](match[0].slice(1), url.searchParams) : pages.notFound(path);
  } catch (error) {
    view = pages.problem(error);
  }
  if (mine !== generation) {
    view?.stop?.();
    return;
  }
  const el = view?.el ?? view;
  stopPage = view?.stop ?? null;
  document.title = view?.title ? `${view.title} · Qwillscan` : "Qwillscan · the Qwill explorer";
  fill(main, el);
  main.removeAttribute("aria-busy");
  markNav(path);
  if (!history.state?.keepScroll) window.scrollTo(0, 0);
}

// ── Header ───────────────────────────────────────────────────────────────

const NAV = [
  ["/blocks", "Blocks"],
  ["/txs", "Transactions"],
  ["/tokens", "Tokens"],
  ["/nfts", "NFTs"],
  ["/validators", "Validators"],
  ["/charts", "Charts"],
  ["/contracts", "Contracts"],
];

const navLinks = NAV.map(([href, text]) => h("a", { href, "data-nav": href }, text));

function markNav(path) {
  for (const a of navLinks) {
    const here = path === a.dataset.nav || path.startsWith(`${a.dataset.nav.replace(/s$/, "")}/`);
    if (here) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
}

export function searchForm(big = false) {
  const input = h("input", {
    type: "search",
    name: "q",
    placeholder: big ? "An address, @name, token symbol, transaction, block hash or slot" : "Search",
    "aria-label": "Search Qwill",
    autocomplete: "off",
    spellcheck: "false",
  });
  return h(
    "form",
    {
      class: big ? "search search-big" : "search",
      role: "search",
      on: {
        submit(event) {
          event.preventDefault();
          const q = input.value.trim();
          if (q) go(`/search?q=${encodeURIComponent(q)}`);
        },
      },
    },
    input,
    h("button", { type: "submit" }, "Search"),
  );
}

const walletButton = h("button", { class: "wallet-btn", type: "button" });
function drawWallet() {
  const mine = wallet.account();
  if (mine) {
    fill(walletButton, h("span", { class: "dot", "aria-hidden": "true" }), short(mine));
    walletButton.title = "Your Qwill Wallet account";
  } else if (wallet.installed()) {
    fill(walletButton, "Connect wallet");
    walletButton.title = "Connect Qwill Wallet";
  } else {
    fill(walletButton, "Get Qwill Wallet");
    walletButton.title = "Qwillscan signs through the Qwill Wallet extension";
  }
}
walletButton.addEventListener("click", async () => {
  const mine = wallet.account();
  if (mine) return go(`/address/${mine}`);
  if (!wallet.installed()) return go("/settings");
  try {
    await wallet.connect();
  } catch (error) {
    walletButton.title = error.message;
  }
});
wallet.onChange(drawWallet);
drawWallet();

const networkBadge = h("span", { class: "network", title: "" });
export function setNetwork(name) {
  networkBadge.textContent = name === "mainnet" ? "mainnet rehearsal" : name || "";
  networkBadge.hidden = !name;
}
setNetwork("");

const header = h(
  "header",
  { class: "top" },
  h(
    "div",
    { class: "top-inner" },
    h("a", { class: "brand", href: "/" }, h("img", { class: "brand-mark", src: "/favicon.svg", alt: "", width: "22", height: "22" }), "Qwillscan", networkBadge),
    h("nav", { "aria-label": "Explore" }, navLinks),
    h("div", { class: "top-tools" }, searchForm(false), walletButton),
  ),
);

// A node other than the default is always visible, not just in the footer:
// what every page shows comes from that node (QW-28).
const otherNode = h("div", { class: "other-node", role: "status" });
function drawOtherNode() {
  otherNode.hidden = nodeApi.isDefault() || !nodeApi.defaultNode();
  fill(
    otherNode,
    "This page reads ",
    h("code", {}, nodeApi.node() || "no node"),
    ", not Qwillscan's own node. Everything shown comes from it. ",
    h("a", { href: "/settings" }, "Change node"),
  );
}
drawOtherNode();

const footerNode = h("code");
function drawFooter() {
  footerNode.textContent = nodeApi.node() || "no node set";
  drawOtherNode();
}
drawFooter();
const footer = h(
  "footer",
  { class: "foot" },
  h(
    "div",
    { class: "foot-inner" },
    h("p", {}, "Reading ", footerNode, ". ", h("a", { href: "/settings" }, "Change node")),
    h("p", {}, "Qwillscan keeps no keys. Sending goes through Qwill Wallet, which shows you exactly what you sign."),
  ),
);
export const refreshFooter = drawFooter;

// ── Links ────────────────────────────────────────────────────────────────

document.addEventListener("click", (event) => {
  const a = event.target.closest("a[href]");
  if (!a || event.defaultPrevented || event.button !== 0) return;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const href = a.getAttribute("href");
  if (!href.startsWith("/") || href.startsWith("//") || a.target) return;
  event.preventDefault();
  go(href);
});
window.addEventListener("popstate", render);

nodeApi
  .get("/api/state")
  .then((state) => {
    setNetwork(state.network);
    setCoin(state.coin);
    render(); // again, now with the node's own coin symbol
  })
  .catch(() => {});

document.body.append(h("a", { class: "skip", href: "#page" }, "Skip to content"), otherNode, header, main, footer);
render();
