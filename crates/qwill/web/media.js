// Media: pictures, video and sound for Streams and Spaces.
//
//   pick a file ─► shrink it here ─► hash it (its CID) ─► pay for the CID on
//   the chain (Media ADD) ─► upload the bytes ─► show it from /media/<cid>
//
// Dev notes:
// - Shrinking happens in this browser, before anything is paid for:
//   pictures become WebP (at most MAX_IMAGE_SIDE on the long side), video
//   becomes AV1 (or VP9) with Opus sound in WebM, at most MAX_VIDEO_SIDE,
//   through WebCodecs (vendor/mediabunny.js, loaded only for video). If the
//   shrunk file is not smaller, the original is kept. GIF and SVG are kept
//   as they are (they would lose their animation or their sharpness).
// - The CID is CIDv1, raw, sha2-256 (see crates/contracts/src/media.rs), so a
//   file of up to 1 MiB is also an IPFS block with the same name. If the
//   node cannot serve one, `element` falls back to the IPFS gateway the node
//   or the site names (state.ipfs_gateway / window.QWILL_IPFS_GATEWAY).
// - Paying comes first and the upload second: the node keeps only files the
//   chain has paid for. A file someone already paid for is not paid again.

import { url } from "./endpoint.js";
import * as wallet from "./wallet.js";

// ── Settings ───────────────────────────────────────────────────────────
export const MAX_FILE = 32 * 1024 * 1024;
export const IPFS_BLOCK = 1024 * 1024;
const MAX_IMAGE_SIDE = 2048;
const MAX_VIDEO_SIDE = 1280;
const WEBP_QUALITY = 0.9;
/** What the file picker offers. */
export const ACCEPT = "image/*,video/*,audio/*";
/** How long to keep trying an upload while the payment lands. */
const UPLOAD_TRIES = 60;

let gateway = (typeof window !== "undefined" && typeof window.QWILL_IPFS_GATEWAY === "string" ? window.QWILL_IPFS_GATEWAY : "").replace(/\/+$/, "");

/** The node's gateway wins only when the site did not name one. */
export function setGateway(fromNode) {
  if (!gateway && fromNode) gateway = fromNode.replace(/\/+$/, "");
}

// ── Shrinking ──────────────────────────────────────────────────────────
/**
 * Makes `file` as small as it can be without visible loss.
 * Returns `{ blob, type, note }`; `note` says what happened, for the page.
 */
export async function shrink(file, onProgress = () => {}) {
  const kind = file.type || "application/octet-stream";
  let result = { blob: file, type: kind, note: "kept as it is" };
  if (kind.startsWith("image/") && !["image/gif", "image/svg+xml"].includes(kind)) {
    result = await shrinkImage(file);
  } else if (kind.startsWith("video/") || kind.startsWith("audio/")) {
    result = await shrinkMedia(file, kind.startsWith("video/"), onProgress);
  }
  if (result.blob !== file && result.blob.size >= file.size) {
    result = { blob: file, type: kind, note: "kept as it is: the original was already smaller" };
  }
  if (result.blob.size > MAX_FILE) throw new Error(`Even shrunk, this is ${size(result.blob.size)}; the chain takes files up to ${size(MAX_FILE)}.`);
  if (!/^(image|video|audio|font)\/[a-z0-9.+-]+$|^application\/pdf$/.test(result.type)) {
    throw new Error(`A ${result.type || "file of unknown type"} cannot be stored: pictures, video, sound, fonts and PDFs only.`);
  }
  return result;
}

async function shrinkImage(file) {
  const bitmap = await createImageBitmap(file, { imageOrientation: "from-image" });
  const scale = Math.min(1, MAX_IMAGE_SIDE / Math.max(bitmap.width, bitmap.height));
  const width = Math.max(1, Math.round(bitmap.width * scale));
  const height = Math.max(1, Math.round(bitmap.height * scale));
  const canvas = new OffscreenCanvas(width, height);
  const ctx = canvas.getContext("2d");
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(bitmap, 0, 0, width, height);
  bitmap.close();
  const blob = await canvas.convertToBlob({ type: "image/webp", quality: WEBP_QUALITY });
  return { blob, type: "image/webp", note: `WebP, ${width}×${height}` };
}

async function shrinkMedia(file, isVideo, onProgress) {
  if (typeof VideoEncoder === "undefined" && isVideo) {
    return { blob: file, type: file.type, note: "kept as it is (this browser cannot re-encode video)" };
  }
  const mb = await import("./vendor/mediabunny.js");
  const input = new mb.Input({ source: new mb.BlobSource(file), formats: mb.ALL_FORMATS });
  const output = new mb.Output({ format: new mb.WebMOutputFormat(), target: new mb.BufferTarget() });
  const audioCodec = await mb.getFirstEncodableAudioCodec(["opus", "vorbis"]);
  let video = { discard: true };
  let note = "";
  if (isVideo) {
    const track = await input.getPrimaryVideoTrack();
    const codec = await mb.getFirstEncodableVideoCodec(["av1", "vp9"]);
    if (!track || !codec) return { blob: file, type: file.type, note: "kept as it is (no video encoder here)" };
    const long = Math.max(track.displayWidth, track.displayHeight);
    const scale = Math.min(1, MAX_VIDEO_SIDE / long);
    // Even sizes: encoders want them.
    const even = (n) => Math.max(2, Math.round(n * scale / 2) * 2);
    video = { codec, bitrate: mb.QUALITY_HIGH, width: even(track.displayWidth), height: even(track.displayHeight), fit: "contain" };
    note = `${codec.toUpperCase()}, ${video.width}×${video.height}`;
  } else {
    note = "Opus";
  }
  const conversion = await mb.Conversion.init({
    input,
    output,
    video,
    audio: audioCodec ? { codec: audioCodec, bitrate: mb.QUALITY_MEDIUM } : { discard: true },
  });
  if (!conversion.isValid) {
    return { blob: file, type: file.type, note: "kept as it is (it could not be re-encoded)" };
  }
  conversion.onProgress = (p) => onProgress(p);
  await conversion.execute();
  const type = isVideo ? "video/webm" : "audio/webm";
  return { blob: new Blob([output.target.buffer], { type }), type, note: `WebM, ${note}` };
}

/** A profile picture: the middle square, 400 pixels, WebP. */
export async function avatar(file) {
  if (!file.type.startsWith("image/")) throw new Error("Pick a picture.");
  const bitmap = await createImageBitmap(file, { imageOrientation: "from-image" });
  const side = Math.min(bitmap.width, bitmap.height);
  const out = Math.min(400, side);
  const canvas = new OffscreenCanvas(out, out);
  const ctx = canvas.getContext("2d");
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(bitmap, (bitmap.width - side) / 2, (bitmap.height - side) / 2, side, side, 0, 0, out, out);
  bitmap.close();
  const blob = await canvas.convertToBlob({ type: "image/webp", quality: WEBP_QUALITY });
  return { blob, type: "image/webp" };
}

// ── Names ──────────────────────────────────────────────────────────────
const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";

/** The file's CID: its bytes and its text (`bafkrei…`). */
export async function cidOf(blob) {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", await blob.arrayBuffer()));
  const bytes = new Uint8Array(36);
  bytes.set([0x01, 0x55, 0x12, 0x20]);
  bytes.set(digest, 4);
  return { bytes, text: cidText(bytes) };
}

export function cidText(bytes) {
  let out = "b";
  let buffer = 0;
  let bits = 0;
  for (const byte of bytes) {
    buffer = (buffer << 8) | byte;
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      out += BASE32[(buffer >>> bits) & 31];
    }
    buffer &= (1 << bits) - 1;
  }
  if (bits > 0) out += BASE32[(buffer << (5 - bits)) & 31];
  return out;
}

/** CIDs in a post's media field (space-separated). */
export const cidsIn = (text) => (text || "").split(/\s+/).filter((c) => /^bafkrei[a-z2-7]{52}$/.test(c));

/** "a picture", "a video", ... for what a person is asked to sign. */
export function noun(type) {
  if (type.startsWith("image/")) return "a picture";
  if (type.startsWith("video/")) return "a video";
  if (type.startsWith("audio/")) return "a sound";
  if (type.startsWith("font/")) return "a font";
  return "a PDF";
}

export function size(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

// ── Keeping ────────────────────────────────────────────────────────────
/**
 * Pays for `blob` on the chain and uploads it. `signer` is
 * `{ address, browser, name? }` like the Streams senders. Returns the CID
 * text. `step(text)` reports progress for the page.
 */
export async function keep(blob, type, signer, step = () => {}) {
  const cid = await cidOf(blob);
  const fields = new URLSearchParams({ cid: cid.text, size: String(blob.size), type });
  step("Paying for it on the chain…");
  let paid;
  if (signer.browser) {
    const quote = await post(`/api/media/quote?from=${signer.address}`, fields);
    paid = quote.exists;
    if (!quote.exists) {
      await wallet.call({
        from: signer.address,
        contract: quote.contract,
        gasLimit: quote.gas_limit,
        input: wallet.core.mediaAddInput(cid.bytes, BigInt(blob.size), type),
        expected: quote.input,
        feeCap: quote.fee_cap,
        what: `Keep ${noun(type)} (${size(blob.size)}) on the chain`,
      });
    }
  } else {
    paid = (await post(`/api/media/send?from=${encodeURIComponent(signer.name)}`, fields)).exists;
  }
  step(paid ? "Already on the chain; uploading…" : "Waiting for the block, then uploading…");
  // Wait quietly for the payment to land before sending the bytes.
  for (let i = 0; !paid && i < UPLOAD_TRIES; i += 1) {
    const reply = await fetch(url(`/api/media/info?cid=${cid.text}`)).then((r) => r.json()).catch(() => ({}));
    if (reply.known) break;
    await new Promise((r) => setTimeout(r, 1000));
  }
  infoCache.delete(cid.text);
  for (let i = 0; i < UPLOAD_TRIES; i += 1) {
    const response = await fetch(url(`/api/media/upload?cid=${cid.text}`), { method: "POST", body: blob });
    const reply = await response.json().catch(() => ({ ok: false, error: `the node answered ${response.status}` }));
    if (response.ok) return cid.text;
    if (response.status !== 409) throw new Error(reply.error || "The upload failed.");
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error("The payment has not landed after a minute; try uploading again later.");
}

async function post(path, body) {
  let response;
  try {
    response = await fetch(url(path), { method: "POST", body });
  } catch {
    throw new Error("The node is not answering.");
  }
  const reply = await response.json().catch(() => ({ ok: false, error: `The node answered ${response.status}` }));
  if (!response.ok || reply.ok === false) throw new Error(reply.error || "Something went wrong");
  return reply;
}

// ── Showing ────────────────────────────────────────────────────────────
const infoCache = new Map();

/** What the chain says about a CID (cached: it never changes). */
export function info(cid) {
  if (!infoCache.has(cid)) {
    infoCache.set(cid, fetch(url(`/api/media/info?cid=${cid}`)).then((r) => r.json()).catch(() => ({ known: false })));
  }
  return infoCache.get(cid);
}

/**
 * An element that shows the file: a picture, a player, or a link. It starts
 * as an empty frame and fills in once the chain says what the file is.
 */
export function element(cid, { alt = "", className = "media" } = {}) {
  const frame = document.createElement("div");
  frame.className = className;
  info(cid).then((meta) => {
    if (!meta.known) {
      frame.textContent = "This file is not on the chain.";
      frame.classList.add("missing");
      return;
    }
    const src = url(`/media/${cid}`);
    let el;
    if (meta.type.startsWith("image/")) {
      el = document.createElement("img");
      el.alt = alt;
      el.loading = "lazy";
      el.decoding = "async";
    } else if (meta.type.startsWith("video/")) {
      el = document.createElement("video");
      el.controls = true;
      el.preload = "metadata";
      el.playsInline = true;
    } else if (meta.type.startsWith("audio/")) {
      el = document.createElement("audio");
      el.controls = true;
      el.preload = "metadata";
    } else {
      el = document.createElement("a");
      el.href = src;
      el.target = "_blank";
      el.rel = "noopener";
      el.textContent = `Open the ${meta.type} file (${size(meta.size)})`;
      frame.append(el);
      return;
    }
    // Small files are IPFS blocks too: if the node cannot serve one, ask IPFS.
    if (gateway && meta.size <= IPFS_BLOCK) {
      el.addEventListener("error", () => {
        if (!el.dataset.fallback) {
          el.dataset.fallback = "ipfs";
          el.src = `${gateway}/ipfs/${cid}`;
        }
      });
    }
    el.src = src;
    frame.append(el);
  });
  return frame;
}
