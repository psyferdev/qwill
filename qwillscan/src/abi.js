// Reading and writing contract call data with a contract's ABI manifest (the JSON
// `#[contract]` writes and the node serves at /api/contract). Same encoding as
// crates/contracts/src/abi.rs and wallet-extension/src/abi.ts: the method id byte,
// then each argument big-endian, with bytes and strings as a u32 length then
// the bytes.

// `amount` is QWL in smallest units; `units` is any other 16-byte count
// (a token's amounts, in that token's own smallest units).
const SIZES = { u8: 1, bool: 1, u64: 8, amount: 16, units: 16 };

export const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");

export function unhex(text) {
  const clean = String(text || "").trim().replace(/^0x/, "");
  if (clean.length % 2 || /[^0-9a-f]/i.test(clean)) throw new Error("not hex");
  const out = new Uint8Array(clean.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
  return out;
}

class Reader {
  constructor(bytes) {
    this.bytes = bytes;
    this.at = 0;
  }
  take(n) {
    if (this.at + n > this.bytes.length) throw new Error("the data ends early");
    const out = this.bytes.subarray(this.at, this.at + n);
    this.at += n;
    return out;
  }
  big(n) {
    return this.take(n).reduce((acc, b) => (acc << 8n) | BigInt(b), 0n);
  }
  get done() {
    return this.at === this.bytes.length;
  }
}

/** One value: `{ type, text, raw }`, where `text` is how a person reads it. */
function readOne(r, type) {
  switch (type) {
    case "u8":
    case "u64": {
      const v = r.big(SIZES[type]);
      return { type, value: v, text: v.toString() };
    }
    case "bool": {
      const v = r.big(1) !== 0n;
      return { type, value: v, text: String(v) };
    }
    case "amount":
    case "units": {
      const v = r.big(16);
      return { type, value: v, text: v.toString() };
    }
    case "address":
      return { type, value: `0x${hex(r.take(20))}`, text: null };
    case "hash":
      return { type, value: `0x${hex(r.take(32))}`, text: null };
    case "string": {
      const len = Number(r.big(4));
      const text = new TextDecoder().decode(r.take(len));
      return { type, value: text, text };
    }
    default: {
      const len = Number(r.big(4));
      return { type, value: `0x${hex(r.take(len))}`, text: null };
    }
  }
}

/** Decodes values of `types` from all of `bytes`; throws if they don't fit exactly. */
export function decodeValues(types, bytes) {
  const r = new Reader(bytes);
  const out = types.map((t) => readOne(r, t));
  if (!r.done) throw new Error("extra bytes after the values");
  return out;
}

/**
 * A call's input as `{ method, args: [{name, type, value, text}] }`, or `null`
 * when the ABI doesn't explain it.
 */
export function decodeCall(abi, input) {
  if (!abi || abi.qwill_abi !== 1 || !input?.length) return null;
  const method = abi.methods.find((m) => m.id === input[0]);
  if (!method) return null;
  try {
    const values = decodeValues(
      method.args.map((a) => a.type),
      input.subarray(1),
    );
    return { method, args: method.args.map((a, i) => ({ ...a, ...values[i] })) };
  } catch {
    return null;
  }
}

/** An event log as `{ event, fields }`, or `null` if the ABI doesn't know it. */
export function decodeLog(abi, topics, data) {
  if (!abi?.events?.length || !topics?.length) return null;
  const topic = String(topics[0]).replace(/^0x/, "").toLowerCase();
  const event = abi.events.find((e) => String(e.topic).replace(/^0x/, "").toLowerCase() === topic);
  if (!event) return null;
  try {
    const values = decodeValues(
      event.fields.map((f) => f.type),
      unhex(data),
    );
    return { event, fields: event.fields.map((f, i) => ({ ...f, ...values[i] })) };
  } catch {
    return null;
  }
}

// ── Writing ──────────────────────────────────────────────────────────────

function bigOf(text, what) {
  const clean = String(text).trim().replace(/[_,\s]/g, "");
  if (!/^\d+$/.test(clean)) throw new Error(`${what}: write a whole number`);
  return BigInt(clean);
}

function putBig(out, value, size, what) {
  if (value >= 1n << BigInt(size * 8)) throw new Error(`${what}: too big for ${size * 8} bits`);
  for (let i = size - 1; i >= 0; i--) out.push(Number((value >> BigInt(i * 8)) & 0xffn));
}

function putLen(out, bytes) {
  putBig(out, BigInt(bytes.length), 4, "length");
  out.push(...bytes);
}

/** Encodes one argument typed into a form. */
function writeOne(out, type, text, name) {
  switch (type) {
    case "u8":
    case "u64":
    case "amount":
    case "units":
      return putBig(out, bigOf(text, name), SIZES[type], name);
    case "bool": {
      const t = String(text).trim().toLowerCase();
      if (!["true", "false", "1", "0", "yes", "no"].includes(t)) throw new Error(`${name}: write true or false`);
      out.push(["true", "1", "yes"].includes(t) ? 1 : 0);
      return;
    }
    case "address": {
      const bytes = unhexNamed(text, name);
      if (bytes.length !== 20) throw new Error(`${name}: an address is 0x and 40 hex digits`);
      out.push(...bytes);
      return;
    }
    case "hash": {
      const bytes = unhexNamed(text, name);
      if (bytes.length !== 32) throw new Error(`${name}: a hash is 0x and 64 hex digits`);
      out.push(...bytes);
      return;
    }
    case "string":
      return putLen(out, new TextEncoder().encode(String(text)));
    default:
      return putLen(out, unhexNamed(text, name));
  }
}

function unhexNamed(text, name) {
  try {
    return unhex(text);
  } catch {
    throw new Error(`${name}: write hex, like 0x1234`);
  }
}

/** The call data for `method` with the form's `values` (one text per argument). */
export function encodeCall(method, values) {
  const out = [method.id];
  method.args.forEach((arg, i) => writeOne(out, arg.type, values[i] ?? "", arg.name));
  return new Uint8Array(out);
}
