// A contract's published source, and who rebuilt it to the deployed code
// (the built-in Sources contract). Builds run on people's own machines,
// never here: this page shows what they reported, and how to check yourself.

import { h, fill } from "./dom.js";
import * as api from "./node.js";
import { group, short } from "./format.js";
import { party, section, table, copyable } from "./pages.js";

function status(s) {
  if (!s) return null;
  if (s.matches && !s.mismatches) {
    return h("span", { class: "badge badge-ok" }, `Verified: ${s.matches === 1 ? "rebuilt by 1 account" : `rebuilt by ${group(s.matches)} accounts`}`);
  }
  if (s.matches && s.mismatches) return h("span", { class: "badge badge-failed" }, `Disputed: ${group(s.matches)} match, ${group(s.mismatches)} don't`);
  if (s.mismatches) return h("span", { class: "badge badge-failed" }, "Doesn't match: nobody's rebuild gave the code");
  return h("span", { class: "badge" }, "Published, not rebuilt yet");
}

/** A short badge for lists: verified or not, or null with no source. */
export function sourceBadge(data) {
  const s = data?.sources?.[0];
  return s ? status(s) : null;
}

function fileViewer(files) {
  const view = h("pre", { class: "source-text", tabindex: "0" });
  // Open on the contract itself when there is a lib.rs.
  const start = Math.max(0, files.findIndex((f) => f.path.endsWith("lib.rs")));
  const buttons = files.map((f, i) =>
    h(
      "button",
      {
        type: "button",
        role: "tab",
        class: "source-file",
        "aria-selected": String(i === start),
        on: {
          click(event) {
            for (const b of buttons) b.setAttribute("aria-selected", String(b === event.currentTarget));
            show(f);
          },
        },
      },
      f.path,
    ),
  );
  const show = (f) => {
    // Text only, never HTML: a source file is whatever its publisher wrote.
    view.textContent = f.text;
  };
  show(files[start]);
  return h("div", { class: "source" }, h("div", { class: "source-files", role: "tablist", "aria-label": "Files" }, buttons), view);
}

/** The Source section of a contract's page. */
export async function sourcePanel(address) {
  let data;
  try {
    data = await api.get(`/api/explorer/source?address=${address}`);
  } catch {
    return null;
  }
  if (!data.program) {
    return section(
      "Source",
      h("p", {}, "Built into every Qwill node: its source is part of Qwill itself, ", h("a", { href: "https://github.com/psyferdev/qwill/tree/main/crates/contracts/src", rel: "noopener" }, "in the repository"), "."),
    );
  }
  const verifyCommand = `qwill contract verify ${address} --attest`;
  if (!data.count) {
    return section(
      "Source",
      h("p", {}, "No source published yet. Its author can put it on the chain, and it's only accepted if it rebuilds to this code:"),
      copyable(`qwill contract publish ${address} DIR`),
    );
  }
  const s = data.sources.find((x) => x.n === data.shown) ?? data.sources[0];
  const others = data.sources.length > 1
    ? h("p", { class: "muted" }, `${group(data.count)} sources published; showing the newest.`)
    : null;
  return section(
    "Source",
    h("p", { class: "stack" }, status(s), s.current ? null : h("span", { class: "badge badge-failed" }, "The contract no longer runs this code")),
    h(
      "p",
      { class: "muted" },
      "Published by ",
      party(s.publisher),
      ` in slot ${group(s.slot)}, for code `,
      h("code", { title: s.code }, short(s.code, 10, 6)),
      ". A verification is someone's own rebuild with the pinned toolchain, reported on the chain: trust it as much as you trust them, or check it yourself.",
    ),
    others,
    s.attestations.length
      ? table(
          ["Rebuilt by", "Their build", "Slot"],
          s.attestations.map((a) => [
            party(a.account),
            a.matches ? h("span", { class: "badge badge-ok" }, "Same code") : h("span", { class: "badge badge-failed", title: a.built }, `Different: ${short(a.built, 10, 6)}`),
            h("span", { class: "num" }, group(a.slot)),
          ]),
        )
      : null,
    h("p", {}, "Check it yourself (it builds on your computer, so use a container for code you don't trust):"),
    copyable(verifyCommand),
    data.files?.length ? fileViewer(data.files) : null,
  );
}
