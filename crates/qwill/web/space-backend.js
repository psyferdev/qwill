// A space's backend: a contract its owner deploys and links. The space
// reads it with `qwill.contract.read` and visitors run it with
// `qwill.contract.call` (see spaces-sdk.js).
//
// `backendPanel(space, owner, state, ctx)` returns the panel for the owner.
//
// Dev notes:
// - Linking is just a value on the owner's own shelf in the space: key
//   `contract`, value the contract's `0x` address (`CONTRACT_KEY` in node/spaces.rs).
//   No new contract was needed, and only the owner can write their shelf.
// - Deploying signs a `Body::Deploy` in the browser wallet. The node's
//   deploy quote says the fee and the address the contract will get, which
//   depends only on the deployer, a salt and the code, so it can be linked
//   in a second step right after.
// - Any contract built with `qwill contract build` (an RV64IM ELF file; see
//   guests/ and crates/vm) works. The deploy quote already asks the node to
//   load it, so a file the chain would refuse is caught before signing.

import { h, fill } from "./dom.js";
import { tokens } from "./format.js";
import * as wallet from "./wallet.js";
import { url } from "./endpoint.js";

const MAX_PROGRAM = 256 * 1024; // qwill_vm::MAX_PROGRAM_LEN

export function backendPanel(space, owner, state, ctx) {
  const current = h("p", {}, "Looking for a linked contract…");
  const status = h("p", { class: "muted small", "aria-live": "polite" });
  const file = h("input", { type: "file", id: "backend-file" });
  const deployButton = h("button", { class: "btn primary", type: "button" }, "Deploy and link");
  const addr = h("input", { id: "backend-addr", spellcheck: "false", placeholder: "0x and 40 hex digits", autocomplete: "off" });
  const linkButton = h("button", { class: "btn", type: "button" }, "Link this contract");

  const refresh = async () => {
    try {
      const info = await (await fetch(url(`/spaces/${space.id}/api/info`))).json();
      fill(current, info.space.contract
        ? ["Linked contract: ", h("a", { class: "addr", href: `#/explorer/address/${info.space.contract}` }, info.space.contract)]
        : "No contract linked yet. The space can still read the chain and its shelves.");
    } catch {
      current.textContent = "Could not read the space.";
    }
  };

  async function link(address) {
    const main = state.coin;
    const quote = await ctx.api("space/set", { from: owner.address, id: String(space.id), key: "contract", value: address, quote: "1" });
    await wallet.call({
      from: owner.address,
      contract: quote.contract,
      gasLimit: quote.gas_limit,
      input: wallet.core.spaceSetInput(BigInt(space.id), "contract", address),
      expected: quote.input,
      feeCap: quote.fee_cap,
      what: `Link contract ${address} to “${space.name}” (fee at most ${tokens(quote.fee_cap, main.decimals, main.decimals)} ${main.symbol})`,
    });
    status.textContent = "Linked. It takes effect in the next block.";
    setTimeout(refresh, 2500);
  }

  linkButton.addEventListener("click", async () => {
    linkButton.disabled = true;
    try {
      const address = addr.value.trim().toLowerCase();
      if (!/^0x[0-9a-f]{40}$/.test(address)) throw new Error("A contract address is 0x and 40 hex digits.");
      await link(address);
    } catch (error) {
      ctx.toast(error.message, true);
    } finally {
      linkButton.disabled = false;
    }
  });

  deployButton.addEventListener("click", async () => {
    deployButton.disabled = true;
    try {
      const chosen = file.files[0];
      if (!chosen) throw new Error("Choose a contract file first (what `qwill contract build` made).");
      if (chosen.size > MAX_PROGRAM) throw new Error(`A contract is at most ${MAX_PROGRAM / 1024} KB.`);
      const code = new Uint8Array(await chosen.arrayBuffer());
      const salt = BigInt(Date.now());
      status.textContent = "Working out the cost…";
      const response = await fetch(url(`/api/deploy/quote?from=${owner.address}&salt=${salt}`), { method: "POST", body: wallet.core.bytesToHex(code) });
      const quote = await response.json();
      if (!response.ok || quote.ok === false) throw new Error(quote.error || "The node refused the quote.");
      const main = state.coin;
      await wallet.deploy({
        from: owner.address,
        code,
        salt,
        gasLimit: quote.gas_limit,
        feeCap: quote.fee_cap,
        what: `Deploy ${chosen.name} (${(code.length / 1024).toFixed(1)} KB) as contract ${quote.contract}`,
      });
      status.textContent = `Deployed (fee at most ${tokens(quote.fee_cap, main.decimals, main.decimals)} ${main.symbol}). Waiting for it to land, then linking…`;
      // The contract exists once its block lands; then link it.
      for (let i = 0; i < 30; i += 1) {
        await new Promise((done) => setTimeout(done, 1000));
        const again = await (await fetch(url(`/api/explorer/address?address=${quote.contract}`))).json().catch(() => null);
        if (again && again.contract) {
          await link(quote.contract);
          return;
        }
      }
      status.textContent = `The deploy did not show up yet. When it does, link ${quote.contract} below.`;
      addr.value = quote.contract;
    } catch (error) {
      ctx.toast(error.message, true);
      status.textContent = "";
    } finally {
      deployButton.disabled = false;
    }
  });

  refresh();
  return h("details", { class: "card-form backend" },
    h("summary", {}, "Backend: a contract for this space"),
    h("div", { class: "backend-body" },
      current,
      h("p", { class: "muted small" }, "A contract is your space's own program on the chain: game rules, a market's escrow, a leaderboard. Pages read it for free with qwill.contract.read and visitors run it with qwill.contract.call, which asks them first."),
      h("div", { class: "field" }, h("label", { for: "backend-file" }, "Deploy a contract (the file qwill contract build made)"), file),
      h("div", { class: "actions" }, deployButton),
      h("div", { class: "field" }, h("label", { for: "backend-addr" }, "Or link one already on the chain"), addr),
      h("div", { class: "actions" }, linkButton),
      status));
}
