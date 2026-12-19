// Turning the node's numbers into text. Amounts arrive as strings: they can be
// bigger than a JavaScript number holds.

/** The chain's coin. These are QWL's defaults; `setCoin` replaces them with
 * what the node says (`/api/state`), so a fork that renames its coin shows
 * the right symbol without editing this file. */
export const COIN = { symbol: "QWL", decimals: 6 };

export function setCoin(coin) {
  if (coin?.symbol) COIN.symbol = coin.symbol;
  if (Number.isInteger(coin?.decimals)) COIN.decimals = coin.decimals;
}

export function group(value) {
  return BigInt(value ?? 0).toLocaleString("en-US");
}

/** Smallest units → "1,234.5". */
export function coins(value, decimals = COIN.decimals, shown = decimals) {
  const amount = BigInt(value ?? 0);
  if (!decimals) return amount.toLocaleString("en-US");
  const unit = 10n ** BigInt(decimals);
  const whole = amount / unit;
  let fraction = (amount % unit).toString().padStart(decimals, "0").slice(0, shown).replace(/0+$/, "");
  if (amount > 0n && whole === 0n && !fraction) fraction = `${"0".repeat(shown - 1)}1`;
  return fraction ? `${whole.toLocaleString("en-US")}.${fraction}` : whole.toLocaleString("en-US");
}

/** Smallest units → "1,234.5 QWL". */
export const money = (v) => `${coins(v)} ${COIN.symbol}`;

export function short(text, head = 6, tail = 4) {
  const s = String(text ?? "");
  return s.length > head + tail + 2 ? `${s.slice(0, head)}…${s.slice(-tail)}` : s;
}

export function ago(ms) {
  if (!ms) return "";
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (s < 5) return "just now";
  if (s < 60) return `${s}s ago`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 48) return `${h} h ago`;
  return `${Math.round(h / 24)} days ago`;
}

export const when = (ms) => (ms ? new Date(ms).toLocaleString() : "");

export function percent(permille) {
  const v = Number(permille) / 10;
  return `${v % 1 ? v.toFixed(1) : v}%`;
}

export const plural = (n, one, many = `${one}s`) => `${group(n)} ${BigInt(n) === 1n ? one : many}`;

/** "transfer" → "Transfer"; the node's kinds are plain words. */
export const KINDS = {
  transfer: "Transfer",
  call: "Contract call",
  deploy: "Deploy",
  announcement: "Vote key",
  leave: "Leave seat",
  evidence: "Slashing evidence",
};
