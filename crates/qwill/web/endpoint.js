// Where the node is. Empty means "the server this page came from", which is
// how `qwill devnet --serve` works. The public website sets
// `window.QWILL_NODE = "https://node.example"` before loading app.js, and
// every request goes there instead (the node must list the site in
// `--allow-origin`, see node/http.rs).

const configured = typeof window !== "undefined" && typeof window.QWILL_NODE === "string" ? window.QWILL_NODE : "";

export const NODE = configured.replace(/\/+$/, "");

/** `/api/state` -> the full address on the node. */
export const url = (path) => `${NODE}${path}`;
