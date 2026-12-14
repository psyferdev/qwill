// Turning the node's numbers into words people can read.
// Amounts arrive as strings (they can be bigger than JavaScript numbers hold).

/** 1234567 -> "1,234,567" */
export function group(value) {
  return BigInt(value).toLocaleString("en-US");
}

/** Token amounts have decimals: 12500000000 (9 decimals) -> "12.5". */
export function tokens(value, decimals = 9, shown = 4) {
  const unit = 10n ** BigInt(decimals);
  const amount = BigInt(value);
  const whole = amount / unit;
  let fraction = (amount % unit).toString().padStart(decimals, "0").slice(0, shown).replace(/0+$/, "");
  if (amount > 0n && whole === 0n && fraction === "") fraction = "0".repeat(shown - 1) + "1"; // tiny, but not nothing
  return fraction ? `${whole.toLocaleString("en-US")}.${fraction}` : whole.toLocaleString("en-US");
}

/** 0x1234…abcd */
export function short(address) {
  return address.length > 14 ? `${address.slice(0, 6)}…${address.slice(-4)}` : address;
}

export const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** 0.253 -> "25.3%" */
export function percent(part, whole) {
  if (!whole) return "0%";
  return `${((Number(part) / Number(whole)) * 100).toFixed(1)}%`;
}

/** "in 3 slots" / "now" */
export function inSlots(n) {
  return n <= 0 ? "now" : n === 1 ? "next slot" : `in ${n} slots`;
}

/** 259200 -> "3 days", 7680 -> "2 hours"; the biggest unit that fits, rounded. */
export function span(seconds) {
  for (const [name, size] of [["day", 86400], ["hour", 3600], ["minute", 60]]) {
    if (seconds >= size) return plural(Math.round(seconds / size), name);
  }
  return plural(Math.round(seconds), "second");
}

/** An amount of the chain's coin, in smallest units, as people write it:
 * "1,234.5 QWL". `state.coin` (from /api/state) says the symbol and decimals. */
export function money(state, value) {
  const { decimals, symbol } = state.coin;
  return `${tokens(value, decimals, decimals)} ${symbol}`;
}
