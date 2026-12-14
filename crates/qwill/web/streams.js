// Streams: names, profiles and posts that live on the chain.
//
//   #/streams                 the newest posts, and a box to post
//   #/streams/post/<id>       a post with the one it answers and its replies
//   #/streams/@name or /0x…   a profile and its posts
//
// Dev notes:
// - Reads come from /api/streams/* (node/streams.rs), which reads the
//   Streams contract. Writes are contract calls: Qwill Wallet signs its own
//   (`wallet.call`: the extension quotes, decodes and asks the person);
//   on a local devnet the node can sign for its own accounts instead.
// - Names are for good and posts cannot be deleted. The page says so where
//   people take a name or post, not in fine print.
// - A post lands in the next block, so after a write the page reloads on
//   the next slot rather than pretending it is already there.
// - Links in profiles are shown only if they are http(s), and open with
//   rel="noopener nofollow ugc".

import { h, fill } from "./dom.js";
import { group, short, tokens } from "./format.js";
import * as wallet from "./wallet.js";
import * as media from "./media.js";
import { url } from "./endpoint.js";

export const title = "Streams";

export function lede() {
  return "Posts, names and profiles, kept on the chain. A name is yours for good; a post stays for good.";
}

// ── Settings ───────────────────────────────────────────────────────────
const MAX_POST = 500;
const MAX_BIO = 280;
const MAX_DISPLAY = 48;
const MAX_LINK = 120;
/** A post's media field holds up to 256 bytes: four CIDs and spaces. */
const MAX_ATTACHMENTS = 4;
const REFRESH_MS = 1500;

let parts = null;
let ctxRef = null;
let view = { kind: "feed", arg: "" };
let dirty = true;
let ticket = 0;
let loadedSlot = -1;
let loadedAt = 0;
let typing = false; // a box has text in it: do not redraw under the person

// ── Page lifecycle ─────────────────────────────────────────────────────
export function mount(root, ctx) {
  ctxRef = ctx;
  parts = { body: h("div", { class: "streams" }) };
  root.append(parts.body);
  wallet.onChange(() => {
    dirty = true;
  });
}

export function navigate(path) {
  const [first = "", second = ""] = path;
  let next = { kind: "feed", arg: "" };
  if (first === "post" && /^\d+$/.test(second)) next = { kind: "post", arg: second };
  else if (first.startsWith("@") || first.startsWith("0x")) next = { kind: "profile", arg: first };
  if (next.kind !== view.kind || next.arg !== view.arg) {
    view = next;
    dirty = true;
    typing = false;
  }
}

export function update(state, ctx) {
  ctxRef = ctx;
  media.setGateway(state.ipfs_gateway);
  const due = state.slot !== loadedSlot && Date.now() - loadedAt > REFRESH_MS && !typing;
  if (dirty || due) load(state);
}

async function load(state) {
  const mine = ++ticket;
  dirty = false;
  loadedSlot = state.slot;
  loadedAt = Date.now();
  try {
    let content;
    if (view.kind === "feed") {
      const data = await ctxRef.api("streams/feed", { limit: 30 }, "GET");
      content = drawFeed(data, state);
    } else if (view.kind === "post") {
      const data = await ctxRef.api("streams/post", { id: view.arg }, "GET");
      content = drawThread(data, state);
    } else {
      const data = await ctxRef.api("streams/profile", { who: view.arg, limit: 30 }, "GET");
      content = await drawProfile(data, state);
    }
    if (mine === ticket && !typing) fill(parts.body, content);
  } catch (error) {
    if (mine === ticket) fill(parts.body, h("p", { class: "error" }, error.message), h("p", {}, h("a", { href: "#/streams" }, "Back to Streams")));
  }
}

// ── Who can act ────────────────────────────────────────────────────────
/** `{ address, label, name?, browser }`: this browser's accounts, then (not on a public node) the node's. */
function signers(state) {
  const mine = wallet.isLocked() ? [] : wallet.accounts().map((a) => ({ address: a.address, label: a.label, browser: true }));
  const node = state.public
    ? []
    : [...state.wallets.filter((w) => w.kind !== "chain"), ...state.validators].map((a) => ({ address: a.address, label: a.name, name: a.name, browser: false }));
  return [...mine, ...node];
}

/** Does one action: quote it, then sign it here (browser) or have the node sign (devnet). */
async function act(signer, fields) {
  const body = new URLSearchParams(fields);
  if (!signer.browser) {
    const done = await post(`/api/streams/send?from=${encodeURIComponent(signer.name)}`, body);
    return done.message;
  }
  const quote = await post(`/api/streams/quote?from=${signer.address}`, body);
  const core = wallet.core;
  const input = {
    name: () => core.streamNameInput(fields.name),
    profile: () => core.streamProfileInput(fields.display, fields.bio, fields.link, fields.avatar || ""),
    post: () => core.streamPostInput(fields.text, BigInt(fields.reply_to || 0), fields.media || ""),
    like: () => core.streamLikeInput(BigInt(fields.id), true),
    unlike: () => core.streamLikeInput(BigInt(fields.id), false),
  }[fields.action]();
  await wallet.call({
    from: signer.address,
    contract: quote.contract,
    gasLimit: quote.gas_limit,
    input,
    expected: quote.input,
    feeCap: quote.fee_cap,
    what: describe(fields),
  });
  return "Signed. It lands in the next block.";
}

function describe(fields) {
  switch (fields.action) {
    case "name": return `Take the name @${fields.name}, for good`;
    case "profile": return "Update your profile";
    case "post": return Number(fields.reply_to) ? `Reply to post ${fields.reply_to}: “${clip(fields.text, 80)}”` : `Post: “${clip(fields.text, 80)}”`;
    case "like": return `Like post ${fields.id}`;
    default: return `Take back your like on post ${fields.id}`;
  }
}

const clip = (text, n) => (text.length > n ? `${text.slice(0, n - 1)}…` : text);
const bytes = (text) => new TextEncoder().encode(text).length;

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

async function run(button, step) {
  const was = button.textContent;
  button.disabled = true;
  try {
    const message = await step();
    if (message) ctxRef.toast(message);
    typing = false;
    dirty = true;
  } catch (error) {
    ctxRef.toast(error.message, true);
  } finally {
    button.disabled = false;
    button.textContent = was;
  }
}

// ── Small pieces ───────────────────────────────────────────────────────
/** The profile picture if there is one; otherwise a coloured circle with the first letter. */
function avatarOf(account, display, big = false, avatar = "") {
  if (media.cidsIn(avatar).length) {
    return media.element(avatar.trim(), { className: big ? "avatar big photo" : "avatar photo" });
  }
  const seed = parseInt(account.address.slice(2, 8), 16);
  const hue = seed % 360;
  const letter = (display || account.handle || account.name || "?").trim().charAt(0).toUpperCase() || "?";
  return h("span", { class: big ? "avatar big" : "avatar", vars: { "--h": String(hue) }, "aria-hidden": "true" }, letter);
}

function who(post) {
  const handle = post.handle || post.author.handle;
  const target = handle ? `@${handle}` : post.author.address;
  const shown = post.display || handle || post.author.name || short(post.author.address);
  return h("a", { class: "who-line", href: `#/streams/${target}` },
    h("b", {}, shown),
    h("span", { class: "muted" }, handle ? `@${handle}` : short(post.author.address)));
}

function ago(slot, state) {
  const slots = Math.max(0, state.slot - slot);
  const seconds = slots * (state.stats?.slot_seconds || 4);
  if (seconds < 60) return "just now";
  if (seconds < 3600) return `${Math.floor(seconds / 60)} min`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)} h`;
  return `${Math.floor(seconds / 86400)} d`;
}

function postCard(p, state, { focus = false } = {}) {
  const signerList = signers(state);
  const like = h("button", { class: "act", type: "button", "aria-label": `Like post ${p.id}` }, "♡ ", group(p.likes));
  like.addEventListener("click", () => {
    const signer = signerList[0];
    if (!signer) return ctxRef.toast("Make or unlock a browser wallet account first (Accounts page).", true);
    run(like, () => act(signer, { action: "like", id: String(p.id) }));
  });
  const files = media.cidsIn(p.media);
  return h("article", { class: focus ? "post focus" : "post" },
    avatarOf(p.author, p.display, false, p.avatar),
    h("div", { class: "post-main" },
      h("header", {}, who(p), h("a", { class: "muted small when", href: `#/streams/post/${p.id}`, title: `slot ${p.slot}` }, ago(p.slot, state))),
      p.reply_to ? h("p", { class: "muted small" }, "replying to ", h("a", { href: `#/streams/post/${p.reply_to}` }, `post ${p.reply_to}`)) : null,
      p.text ? h("p", { class: focus ? "text big" : "text" }, p.text) : null,
      files.length ? h("div", { class: `post-media n${files.length}` }, files.map((cid) => media.element(cid, { alt: `Attached to post ${p.id}` }))) : null,
      h("footer", {},
        h("a", { class: "act", href: `#/streams/post/${p.id}` }, "↩ ", group(p.replies)),
        like,
        h("a", { class: "act muted", href: `#/explorer/address/${p.author.address}` }, "on chain"))));
}

/** The box to write a post (or a reply). */
function composer(state, { replyTo = 0, placeholder = "What's on your mind?" } = {}) {
  const accounts = signers(state);
  if (!accounts.length) {
    return h("div", { class: "composer empty" },
      h("p", {}, "To post, make an account in your browser wallet (it takes a minute), then come back."),
      h("a", { class: "btn primary", href: "#/accounts" }, "Make an account"));
  }
  const pick = h("select", { "aria-label": "Post as" }, accounts.map((a) => h("option", { value: a.address }, a.browser ? a.label : `${a.label} (devnet)`)));
  const text = h("textarea", { rows: replyTo ? "2" : "3", maxlength: String(MAX_POST * 2), placeholder, "aria-label": replyTo ? "Your reply" : "Your post" });
  const count = h("span", { class: "count muted small" }, `0 / ${MAX_POST}`);
  const go = h("button", { class: "btn primary", type: "submit" }, replyTo ? "Reply" : "Post");
  // Pictures and video: shrunk as soon as they are picked, paid for on Post.
  const attached = [];
  const tray = h("div", { class: "attachments" });
  const picker = h("input", { type: "file", accept: media.ACCEPT, multiple: true, hidden: true, "aria-label": "Add pictures or video" });
  const attach = h("button", { class: "btn ghost attach", type: "button", title: "Add pictures or video" }, "＋ Media");
  attach.addEventListener("click", () => picker.click());
  const check = () => {
    const n = bytes(text.value);
    count.textContent = `${n} / ${MAX_POST}`;
    count.classList.toggle("over", n > MAX_POST);
    const busy = attached.some((a) => !a.ready);
    go.disabled = busy || n > MAX_POST || (n === 0 && attached.length === 0);
    attach.disabled = attached.length >= MAX_ATTACHMENTS;
    typing = n > 0 || attached.length > 0;
  };
  picker.addEventListener("change", async () => {
    const files = [...picker.files].slice(0, MAX_ATTACHMENTS - attached.length);
    picker.value = "";
    for (const file of files) {
      const item = { ready: false };
      const label = h("span", { class: "small" }, `${file.name}: shrinking…`);
      const remove = h("button", { class: "x", type: "button", "aria-label": `Remove ${file.name}` }, "✕");
      const chip = h("div", { class: "attachment" }, label, remove);
      remove.addEventListener("click", () => {
        attached.splice(attached.indexOf(item), 1);
        chip.remove();
        if (item.preview) URL.revokeObjectURL(item.preview);
        check();
      });
      attached.push(item);
      tray.append(chip);
      check();
      try {
        const done = await media.shrink(file, (p) => { label.textContent = `${file.name}: shrinking… ${Math.round(p * 100)}%`; });
        Object.assign(item, done, { ready: true, preview: URL.createObjectURL(done.blob) });
        const thumb = done.type.startsWith("image/")
          ? h("img", { src: item.preview, alt: "" })
          : done.type.startsWith("video/") ? h("video", { src: `${item.preview}#t=0.1`, muted: true, playsinline: true, preload: "metadata" }) : h("span", { class: "thumb-note" }, "♪");
        chip.prepend(thumb);
        label.textContent = `${media.size(file.size)} → ${media.size(done.blob.size)} · ${done.note}`;
      } catch (error) {
        label.textContent = `${file.name}: ${error.message}`;
        chip.classList.add("bad");
        attached.splice(attached.indexOf(item), 1);
      }
      check();
    }
  });
  text.addEventListener("input", check);
  go.disabled = true;
  const form = h("form", { class: "composer", on: { submit: (event) => {
    event.preventDefault();
    const signer = accounts.find((a) => a.address === pick.value);
    run(go, async () => {
      const cids = [];
      for (const [i, item] of attached.entries()) {
        cids.push(await media.keep(item.blob, item.type, signer, (step) => {
          go.textContent = attached.length > 1 ? `${i + 1}/${attached.length}: ${step}` : step;
        }));
      }
      go.textContent = "Posting…";
      const message = await act(signer, { action: "post", text: text.value.trim(), reply_to: String(replyTo), media: cids.join(" ") });
      text.value = "";
      attached.length = 0;
      tray.replaceChildren();
      return message;
    });
  } } },
  text,
  tray,
  picker,
  h("div", { class: "composer-bar" }, attach, pick, count, go),
  h("p", { class: "muted small" }, "Posts are public and stay on the chain for good. Pictures and video are shrunk here first, and cost a little per KB."));
  return form;
}

// ── The views ──────────────────────────────────────────────────────────
function drawFeed(data, state) {
  return h("div", { class: "stream-col" },
    composer(state),
    h("div", { class: "you-bar" }, yourLinks(state)),
    data.posts.length
      ? h("div", { class: "posts" }, data.posts.map((p) => postCard(p, state)))
      : h("p", { class: "empty muted" }, "No posts yet. Be the first to say something."),
    h("p", { class: "muted small" }, `${group(data.count)} posts on the chain.`));
}

/** Links to your own profiles, where names and profiles are edited. */
function yourLinks(state) {
  const accounts = signers(state);
  if (!accounts.length) return null;
  return [h("span", { class: "muted small" }, "Your profiles: "), accounts.slice(0, 6).map((a) =>
    h("a", { class: "chip", href: `#/streams/${a.address}` }, a.label))];
}

function drawThread(data, state) {
  return h("div", { class: "stream-col" },
    h("p", { class: "crumbs" }, h("a", { href: "#/streams" }, "Streams"), " / ", `post ${data.post.id}`),
    data.parent ? h("div", { class: "parent" }, postCard(data.parent, state)) : null,
    postCard(data.post, state, { focus: true }),
    composer(state, { replyTo: data.post.id, placeholder: "Write a reply" }),
    h("h2", { class: "replies-title" }, data.reply_count === 1 ? "1 reply" : `${group(data.reply_count)} replies`),
    h("div", { class: "posts" }, data.replies.map((p) => postCard(p, state))));
}

async function drawProfile(data, state) {
  const p = data.profile;
  const account = p.account;
  const mine = signers(state).find((a) => a.address === account.address);
  const link = /^https?:\/\//i.test(p.link) ? h("a", { href: p.link, rel: "noopener nofollow ugc", target: "_blank" }, p.link.replace(/^https?:\/\//i, "")) : null;
  const head = h("section", { class: "profile-head" },
    avatarOf(account, p.display, true, p.avatar),
    h("div", {},
      h("h2", {}, p.display || p.handle || account.name || short(account.address)),
      h("p", { class: "muted" }, p.handle ? `@${p.handle}` : "no name yet", " · ", h("span", { class: "addr" }, short(account.address))),
      p.bio ? h("p", { class: "bio" }, p.bio) : null,
      link ? h("p", {}, link) : null,
      h("p", { class: "muted small" }, `${group(data.post_count)} ${data.post_count === 1 ? "post" : "posts"} · `, h("a", { href: `#/explorer/address/${account.address}` }, "on chain"))));
  const tools = mine ? h("div", { class: "profile-tools" },
    p.handle ? null : await nameForm(mine, state),
    profileForm(mine, p)) : null;
  return h("div", { class: "stream-col" },
    h("p", { class: "crumbs" }, h("a", { href: "#/streams" }, "Streams"), " / ", p.handle ? `@${p.handle}` : short(account.address)),
    head,
    tools,
    data.posts.length ? h("div", { class: "posts" }, data.posts.map((post) => postCard(post, state))) : h("p", { class: "empty muted" }, "Nothing posted yet."));
}

async function nameForm(signer, state) {
  const input = h("input", { id: "claim-name", maxlength: "20", spellcheck: "false", autocomplete: "off", placeholder: "for example, pixel" });
  const price = h("p", { class: "muted small", "aria-live": "polite" }, "3 to 20 of a-z, 0-9 and _, starting with a letter. Shorter names cost more.");
  const go = h("button", { class: "btn primary", type: "submit", disabled: true }, "Take this name");
  let asked = 0;
  input.addEventListener("input", async () => {
    typing = input.value.length > 0;
    const name = input.value.trim().toLowerCase();
    input.value = name;
    const mine = ++asked;
    go.disabled = true;
    if (!/^[a-z][a-z0-9_]{2,19}$/.test(name)) {
      price.textContent = "3 to 20 of a-z, 0-9 and _, starting with a letter. Shorter names cost more.";
      return;
    }
    try {
      const reply = await ctxRef.api("streams/name", { name }, "GET");
      if (mine !== asked) return;
      if (reply.taken) {
        price.textContent = `@${name} is taken.`;
      } else {
        price.textContent = `@${name} is free. Taking it costs about ${tokens(reply.name_fee, state.coin.decimals, state.coin.decimals)} ${state.coin.symbol}, and it is yours for good: it cannot be changed or given back.`;
        go.disabled = false;
      }
    } catch (error) {
      price.textContent = error.message;
    }
  });
  return h("form", { class: "card-form", on: { submit: (event) => {
    event.preventDefault();
    run(go, () => act(signer, { action: "name", name: input.value.trim() }));
  } } },
  h("h3", {}, "Take a name"),
  h("div", { class: "name-row" }, h("span", { class: "at" }, "@"), input, go),
  price);
}

function profileForm(signer, p) {
  const display = h("input", { id: "pf-display", maxlength: String(MAX_DISPLAY), value: p.display, autocomplete: "off" });
  const bio = h("textarea", { id: "pf-bio", rows: "3", maxlength: String(MAX_BIO) });
  bio.value = p.bio;
  const link = h("input", { id: "pf-link", maxlength: String(MAX_LINK), value: p.link, placeholder: "https://", autocomplete: "off", inputmode: "url" });
  const go = h("button", { class: "btn", type: "submit" }, "Save profile");
  let picture = null;
  const pictureNote = h("span", { class: "muted small" }, p.avatar ? "You have a picture. Pick another to change it." : "Square, shrunk to a small WebP.");
  const pictureInput = h("input", { id: "pf-picture", type: "file", accept: "image/*" });
  pictureInput.addEventListener("change", async () => {
    const file = pictureInput.files[0];
    if (!file) return;
    try {
      picture = await media.avatar(file);
      pictureNote.textContent = `${media.size(file.size)} → ${media.size(picture.blob.size)}, ready to save.`;
    } catch (error) {
      picture = null;
      pictureNote.textContent = error.message;
    }
  });
  const form = h("details", { class: "card-form" },
    h("summary", {}, "Edit profile"),
    h("form", { on: { input: () => { typing = true; }, submit: (event) => {
      event.preventDefault();
      if (bytes(bio.value) > MAX_BIO) return ctxRef.toast(`A bio is at most ${MAX_BIO} bytes.`, true);
      run(go, async () => {
        const avatar = picture ? await media.keep(picture.blob, picture.type, signer, (step) => { go.textContent = step; }) : p.avatar || "";
        return act(signer, { action: "profile", display: display.value.trim(), bio: bio.value.trim(), link: link.value.trim(), avatar });
      });
    } } },
    h("div", { class: "field" }, h("label", { for: "pf-display" }, "Display name"), display),
    h("div", { class: "field" }, h("label", { for: "pf-bio" }, "Bio"), bio),
    h("div", { class: "field" }, h("label", { for: "pf-link" }, "Link"), link),
    h("div", { class: "field" }, h("label", { for: "pf-picture" }, "Picture"), pictureInput, pictureNote),
    h("div", { class: "actions" }, go)));
  return form;
}
