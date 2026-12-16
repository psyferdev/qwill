# 0002: The runtime lives on chain, and upgrades without a fork

Status: accepted (December 2026). Builds on 0001 (RV64IM, our own interpreter).

## Decision

The chain's rules for **fees, nonces, transfers and block rewards** are an
RV64IM program (the *runtime*) kept in chain state. Every node runs it on
`qwill-rv`. A new runtime replaces it by an on-chain vote, with no node release
and no fork: a *forkless upgrade*.

| Piece | Where |
|---|---|
| The runtime program | `runtime/src/main.rs` (own workspace, `no_std`, ~18.5 KB) |
| The genesis runtime, committed | `crates/chain/runtime/qwill-runtime.elf` |
| The interface both sides build | `crates/runtime-api` (`qwill-runtime-api`) |
| The node's host, savepoints, vote | `crates/chain/src/runtime.rs` |
| Tests | `crates/chain/tests/runtime.rs`, plus every fee/reward test |

Build with `runtime/build.sh`. The pinned nightly and `-Zbuild-std` make the
build reproducible: the same source gives a byte-identical ELF in any folder.

## What the runtime decides, and what it can't touch

```text
  node (fixed, in Rust)                 runtime (on chain, replaceable)
  ─────────────────────                 ───────────────────────────────
  signatures (ML-DSA), tx decoding      CHECK      can the sender pay?
  blocks, votes, finality, seats        APPLY      nonce, fee reserve, transfer,
  contract VM (calls, deploys)                     ask node to call/deploy/leave/vote,
  the upgrade vote itself                          refund unused fee
  conservation + rollback checks        END_BLOCK  reward pool, halving, points,
                                                   minting, fee shares
                                        FEE_CAP / PARAMS / VERSION
```

The split is drawn so that a bad runtime can change the economics but can
never take over the chain:

- **It cannot forge anything.** Signatures are checked before it runs.
- **It cannot block its own replacement.** Proposals, approvals, the two-thirds
  count and activation are node code. The runtime only charges the fee for a
  vote transaction and passes it through.
- **It cannot create coins from nothing.** Between savepoints, coins added to
  balances minus coins removed must equal its change to total issuance, or the
  node undoes the call. So no balance can outgrow `issued` (and no overflow).
- **It cannot leave a half-done transaction.** Every account write is logged.
  If the runtime traps, runs out of gas (50M instructions), exits non-zero or
  breaks conservation, the node rolls back to the last savepoint. A contract
  call, deploy, leave or vote is a savepoint and stands. A transaction gets at
  most one.
- **It cannot halt the chain.** A failing `APPLY` makes that transaction
  rejected. A failing `END_BLOCK` pays no reward that block (fees wait in the
  pool). Blocks still finalize.

## The upgrade vote

Governance is handled by the node itself (`Chain::apply_governance`), not by
the runtime: a broken runtime must never be able to block its own
replacement. The runtime's old PROPOSE and APPROVE ecalls are retired.

1. A validator with a live vote key sends `ProposeRuntime { code }`, paying
   the fee cap. The node loads the code, calls `VERSION`, and requires the
   name `qwill-runtime` and a version above the current one. It then runs a
   smoke test on throwaway state (a transfer, fee quote, `END_BLOCK`); code
   that fails it is refused. One proposal at a time. The proposer's approval
   counts.
2. Validators with live vote keys send `ApproveRuntime { hash }`.
3. When approvals from validators with live keys exceed two thirds of them
   (`n * 2 / 3 + 1`, counted over `Chain::validators(slot)`), it is scheduled at
   `next_epoch_start(slot) + 1 epoch`. Operators always get at least a full
   epoch (2,664 slots, about three hours) of notice.
4. The first final block at or after that slot swaps the runtime **before**
   its transactions run, so a block never mixes rules. `Finalized::upgraded`
   records it, and `/api/runtime` and `qwill runtime info` show it.
5. A proposal not approved within two epochs lapses, and its proposer waits
   two more epochs before it may propose again.

Limits on the runtime: 2M gas and at most `8 x MAX_SEATS + 64` ledger writes
per call.

Upgrades replay deterministically: a node rebuilding from the block journal
meets the same proposal transactions and swaps at the same block.

## Trade-offs, and what is not done yet

- **Speed.** Each transaction and block runs a fresh interpreter over a 2 MiB
  machine. That is cheap at prototype block sizes. A cached, pre-decoded
  machine is the obvious next step if it shows up in profiles.
- **Client quotes.** Wallets, the Snap and the CLI still price transactions
  with the genesis list in `fees.rs`. The node's `/api/account` now asks the
  live runtime. After an upgrade that raises fees, an old client can
  under-reserve and get a clear `CannotPayFee`. Next: have clients fetch
  `fee_cap` from the node.
- **Two copies of the numbers.** `settings.rs` keeps the genesis numbers for
  display and clients. `tests/runtime.rs` fails if they drift from the runtime.
- **Governance is seats only.** There is no token-holder vote, veto, or
  emergency rollback beyond proposing a newer version. That is deliberate for
  a prototype, and also the part most worth review.
- **No state root yet.** Rules are on chain but state is not committed to a
  Merkle root. That belongs with light clients and the proving work in 0001.
- **Not in the runtime (yet):** seats and bonds, unbonding, genesis
  allocation. They stay native so a bad runtime cannot strand bonded coins.
