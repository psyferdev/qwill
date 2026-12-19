//! What the front end can ask the node to do.
//!
//! Every action is a plain function from a request to either a JSON reply or
//! an error message the page can show as it is. Nothing here touches the
//! network; `mod.rs` does the locking and the writing.
//!
//!     POST /api/send      ?from=&to=&amount=            send coins (amount in whole coins, like 2.5)
//!     POST /api/rotate    ?validator=                   start a vote-key rotation now
//!     POST /api/join      ?name=                        apply for a seat (locks the bond)
//!     POST /api/leave     ?name=                        give a seat up at the start of the next epoch
//!     POST /api/double-vote ?validator=                 demo: the validator double votes with a copied key, and is slashed
//!                                                       (evidence from anyone goes through /api/submit)
//!     POST /api/wallet    ?name=                        make a wallet
//!     POST /api/faucet    ?to=                          a few coins to start with (testnet only)
//!     POST /api/control   ?action=pause|resume|step&pace=
//!     POST /api/submit    (body: a signed transaction as hex)   queue a transaction signed elsewhere
//!     GET  /api/account   ?address=0x…                  balances, next transaction number, network
//!     …    /api/space*    pages made of HTML, JS and CSS; see `spaces.rs`
//!
//! Dev notes:
//! - Accounts are named (`alice`, a wallet's name) or given as `0x` + 40 hex
//!   digits. Senders must be names: those are the accounts whose keys the
//!   devnet holds (see `wallet.rs` in the chain crate).
//! - **Amounts have 6 decimals.** `parse_coins` reads `12.5` without ever
//!   using floating point.
//! - Sending costs a fee (`fees.rs` in the chain crate), so a sender with
//!   nothing to pay it with is told so before anything is queued.
//! - **Real wallets use `/api/submit`.** The wallet (the `qwill wallet`
//!   command, or the MetaMask Snap) signs on its own device; the node only
//!   checks and queues (`Devnet::submit_raw`). `/api/account` tells it the
//!   network to sign for and the number to sign with.
//! - Actions only *queue* a transaction. It lands in the next block; the page
//!   sees it in the next snapshot, with its real result.

use super::http::Request;
use super::json::Obj;
use super::spaces;
use super::state::Node;
use qwill_chain::{fee_cap, Body, Coin, Tx, COIN_DECIMALS, COIN_UNIT, FEE_BASE, FEE_PER_GAS};
use qwill_contracts::Address;

// ── Settings ────────────────────────────────────────────────────────────
/// Fastest and slowest pace the page may ask for (milliseconds per slot).
pub const MIN_PACE_MS: u64 = 40;
pub const MAX_PACE_MS: u64 = 5_000;

pub type Reply = Result<String, String>;

/// Runs the action for this request, or `None` if the route is unknown.
pub fn handle(node: &mut Node, request: &Request) -> Option<Reply> {
    if let Some(reply) = super::explorer::handle(node, request) {
        return Some(reply);
    }
    let post = request.method == "POST";
    if super::http::access().public && signs_for_someone(request) {
        return Some(Err(
            "this is a public node: it signs for nobody. Use a wallet that keeps its own key (Qwill Wallet, the browser extension, or MetaMask)".to_string(),
        ));
    }
    let reply = match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/api/send") => send(node, request),
        ("POST", "/api/rotate") => rotate(node, request),
        ("POST", "/api/join") => join(node, request),
        ("POST", "/api/leave") => leave(node, request),
        ("POST", "/api/double-vote") => double_vote(node, request),
        ("POST", "/api/wallet") => wallet(node, request),
        ("POST", "/api/faucet") => faucet(node, request),
        ("POST", "/api/control") => control(node, request),
        ("POST", "/api/submit") => submit(node, request),
        ("GET", "/api/account") => account_info(node, request),
        ("GET", "/api/runtime") => runtime_info(node),
        ("GET", "/api/snapshot/info") => node.snapshot_info(),
        ("GET", "/api/spaces") => spaces::list(node, request),
        ("GET", "/api/space") => spaces::one(node, request),
        ("GET", "/api/space/files") => spaces::files(node, request),
        ("POST", "/api/space/quote") => spaces::quote(node, request),
        ("POST", "/api/space/preview") => spaces::preview(node, request),
        ("POST", "/api/deploy/quote") => deploy_quote(node, request),
        ("POST", "/api/space/create") => spaces::create(node, request),
        ("POST", "/api/space/update") => spaces::update(node, request),
        ("POST", "/api/space/set") => spaces::set_value(node, request),
        _ => match super::media::handle(node, request) {
            Some(reply) => reply,
            None => match super::contract_api::handle(node, request) {
                Some(reply) => reply,
                None => super::streams::handle(node, request)?,
            },
        },
    };
    if post && reply.is_ok() {
        node.touch();
    }
    Some(reply)
}

fn done(message: &str) -> Reply {
    Ok(Obj::new().flag("ok", true).str("message", message).finish())
}

// ── Actions ─────────────────────────────────────────────────────────────
fn send(node: &mut Node, request: &Request) -> Reply {
    let from = sender(node, request)?;
    let to = account(node, need(request, "to")?)?;
    let coin = Coin::Native;
    let amount = parse_coins(need(request, "amount")?)?;
    node.net
        .submit_as(&from, Body::Transfer { coin, to, amount })
        .map_err(|e| e.to_string())?;
    done(&format!(
        "{from} is sending {} {} to {}",
        need(request, "amount")?.trim(),
        coin.symbol(),
        request.param("to").unwrap_or("?")
    ))
}

fn rotate(node: &mut Node, request: &Request) -> Reply {
    let name = need(request, "validator")?.to_ascii_lowercase();
    if node.net.rotate(&name).map_err(|e| e.to_string())? {
        done(&format!("{name} is announcing a new vote key"))
    } else {
        Err(format!("{name} already has a new vote key on its way"))
    }
}

fn join(node: &mut Node, request: &Request) -> Reply {
    let name = need(request, "name")?.to_ascii_lowercase();
    let first = node.net.join(&name).map_err(|e| e.to_string())?;
    done(&format!(
        "{name} applied for a seat: {} {} is locked once it lands, and it votes from slot {first} (an epoch start)",
        node.net.chain().params().seat_bond,
        qwill_chain::COIN_SYMBOL
    ))
}

fn leave(node: &mut Node, request: &Request) -> Reply {
    let name = need(request, "name")?.to_ascii_lowercase();
    node.net.leave(&name).map_err(|e| e.to_string())?;
    done(&format!(
        "{name} asked to leave: it stops voting at the start of the next epoch, and the bond comes back then"
    ))
}

/// Demo of slashing: the validator votes twice in the last slot with a copy
/// of its vote key, and the evidence is queued. Its seat loses part of its
/// bond in the next block and stops voting at the next epoch start.
fn double_vote(node: &mut Node, request: &Request) -> Reply {
    let name = need(request, "validator")?.to_ascii_lowercase();
    let evidence = node.net.double_vote(&name).map_err(|e| e.to_string())?;
    Ok(Obj::new()
        .flag("ok", true)
        .str(
            "message",
            &format!(
                "{name} voted twice in slot {}: the evidence is queued, and its seat is slashed in the next block",
                evidence.slot()
            ),
        )
        .str("evidence", &crate::hex::encode(&Tx::Evidence(evidence).encode()))
        .finish())
}

fn wallet(node: &mut Node, request: &Request) -> Reply {
    let name = need(request, "name")?;
    let address = node.net.create_wallet(name).map_err(|e| e.to_string())?;
    let name = name.to_ascii_lowercase();
    node.name(address, &name);
    done(&format!(
        "wallet {name} is ready; ask the faucet to fund it"
    ))
}

/// Calls where the node would sign with a key it holds, or change how it
/// runs. A public node answers none of them (see `http::Access`).
fn signs_for_someone(request: &Request) -> bool {
    let quote = request.param("quote") == Some("1");
    matches!(
        request.path.as_str(),
        "/api/send"
            | "/api/rotate"
            | "/api/join"
            | "/api/leave"
            | "/api/double-vote"
            | "/api/wallet"
            | "/api/control"
            | "/api/space/create"
            | "/api/space/update"
            | "/api/streams/send"
            | "/api/media/send"
            | "/api/contract/send"
    ) || (request.path == "/api/space/set" && !quote)
}

fn faucet(node: &mut Node, request: &Request) -> Reply {
    let to = account(node, need(request, "to")?)?;
    // On a public node, one tap per visitor per `FAUCET_IP_MINUTES`, as well
    // as the chain's own cooldown per address: addresses are free to make.
    let visitor = if super::http::access().public {
        Some(node.faucet_gate(request.client)?)
    } else {
        None
    };
    node.net.faucet(to).map_err(|e| e.to_string())?;
    if let Some(who) = visitor {
        node.faucet_used(who);
    }
    done("the faucet is sending coins")
}

/// A transaction signed elsewhere, as hex in the body. Nothing is trusted
/// until the chain has checked it (`Devnet::submit_raw`).
fn submit(node: &mut Node, request: &Request) -> Reply {
    let text = std::str::from_utf8(&request.body)
        .map_err(|_| "the body must be the transaction as hex text".to_string())?;
    let bytes = unhex(text.trim().trim_start_matches("0x"))?;
    if bytes.is_empty() {
        return Err("the body is empty: send the signed transaction as hex".to_string());
    }
    let tx = Tx::decode(&bytes).map_err(|e| e.to_string())?;
    let sender = node.net.submit_raw(tx).map_err(|e| e.to_string())?;
    Ok(Obj::new()
        .flag("ok", true)
        .str("message", "queued: it lands in the next block")
        .str("sender", &sender.to_string())
        .num("next_nonce", node.net.next_nonce_of(sender))
        .finish())
}

/// Gas for a deployed contract's setup call, unless the page asks for more.
const DEPLOY_GAS: u64 = 200_000;

/// `POST /api/deploy/quote?from=0x…&salt=N` with the contract (an RV64IM ELF) as hex in the body:
/// what deploying it would cost at most, and the address it would get. The
/// wallet extension signs the deploy itself (`wallet.deploy`).
fn deploy_quote(node: &Node, request: &Request) -> Reply {
    let from = account(node, need(request, "from")?)?;
    let salt: u64 = need(request, "salt")?
        .parse()
        .map_err(|_| "salt is a whole number".to_string())?;
    let text = std::str::from_utf8(&request.body)
        .map_err(|_| "the body must be the contract as hex".to_string())?;
    let elf = unhex(text.trim().trim_start_matches("0x"))?;
    if let Err(why) = qwill_vm::Vm::new().load(&elf) {
        return Err(format!("the chain would refuse this contract: {why}"));
    }
    let gas_limit = request
        .param("gas")
        .and_then(|g| g.parse().ok())
        .unwrap_or(DEPLOY_GAS)
        .min(qwill_chain::MAX_TX_GAS);
    let body = Body::Deploy {
        salt,
        gas_limit,
        code: elf.clone(),
        init: Vec::new(),
    };
    let contract = qwill_chain::contract_address(from, salt, &qwill_chain::program_code_hash(&elf));
    Ok(Obj::new()
        .flag("ok", true)
        .num("bytes", elf.len() as u64)
        .num("gas_limit", gas_limit)
        // The runtime in force sets the price (QW-41).
        .big(
            "fee_cap",
            node.net
                .chain()
                .fee_cap(&body)
                .unwrap_or_else(|_| fee_cap(&body)),
        )
        .str("contract", &contract.to_string())
        .flag("exists", node.net.chain().contracts.contains(contract))
        .finish())
}

/// What a wallet needs before it signs: the network, its balances, the number
/// the next transaction must carry (counting the ones still waiting), and what
/// a transfer would cost at most.
fn account_info(node: &Node, request: &Request) -> Reply {
    let address = account(node, need(request, "address")?)?;
    let chain = node.net.chain();
    let ledger = &chain.ledger;
    let transfer = Body::Transfer {
        coin: Coin::Native,
        to: address,
        amount: 0,
    };
    // The runtime in force sets the prices; the genesis list is the fallback
    // if it cannot answer.
    let slot = chain.next_slot();
    let (fee_base, fee_per_gas) = match chain.runtime_params(slot, 0) {
        Ok(p) => (p.fee_base, p.fee_per_gas),
        Err(_) => (FEE_BASE, FEE_PER_GAS),
    };
    let transfer_fee_cap = chain
        .fee_cap(&transfer)
        .unwrap_or_else(|_| fee_cap(&transfer));
    Ok(Obj::new()
        .flag("ok", true)
        .str("network", node.net.network().name())
        .num("network_id", u64::from(node.net.network().id()))
        // What a wallet signs for, with the network (QW-11): the genesis id.
        .str(
            "chain",
            &crate::hex::encode(&node.net.chain().chain_id().genesis),
        )
        .num("slot", node.net.chain().next_slot())
        .str("address", &address.to_string())
        .big("balance", ledger.balance(address))
        .num("nonce", node.net.next_nonce_of(address))
        .big("fee_base", fee_base)
        .big("fee_per_gas", fee_per_gas)
        .big("transfer_fee_cap", transfer_fee_cap)
        // The next block's base fee per gas (`fees.rs`): sign with at least
        // this as the max fee, or the transaction waits for it to come down.
        .big("base_fee", chain.base_fee())
        .finish())
}

/// `GET /api/runtime`: the runtime in force, the open upgrade proposal, and
/// past upgrades.
fn runtime_info(node: &Node) -> Reply {
    let chain = node.net.chain();
    let runtime = chain.runtime();
    let slot = chain.next_slot();
    let open = match chain.upgrades().open() {
        None => "null".to_string(),
        Some(p) => {
            let approvals: Vec<String> =
                p.approvals.iter().map(|who| format!("\"{who}\"")).collect();
            let voting = chain.validators(slot).len();
            let obj = Obj::new()
                .str("hash", &crate::hex::encode(&p.runtime.hash()))
                .num("version", u64::from(p.runtime.version()))
                .num("bytes", p.runtime.code().len() as u64)
                .str("proposer", &p.proposer.to_string())
                .num("proposed_at", p.proposed_at)
                .raw("approvals", &format!("[{}]", approvals.join(",")))
                .num("needed", (voting * 2 / 3 + 1) as u64);
            match p.activates_at {
                Some(at) => obj.num("activates_at", at),
                None => obj.raw("activates_at", "null"),
            }
            .finish()
        }
    };
    let history: Vec<String> = chain
        .upgrades()
        .history()
        .iter()
        .map(|a| {
            Obj::new()
                .num("slot", a.slot)
                .str("hash", &crate::hex::encode(&a.hash))
                .num("version", u64::from(a.version))
                .finish()
        })
        .collect();
    Ok(Obj::new()
        .flag("ok", true)
        .num("version", u64::from(runtime.version()))
        .str("hash", &crate::hex::encode(&runtime.hash()))
        .num("bytes", runtime.code().len() as u64)
        .num("slot", slot)
        .raw("open", &open)
        .raw("history", &format!("[{}]", history.join(",")))
        .finish())
}

fn unhex(text: &str) -> Result<Vec<u8>, String> {
    let bad = || "the body is not valid hex".to_string();
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return Err(bad());
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| bad()))
        .collect()
}

fn control(node: &mut Node, request: &Request) -> Reply {
    if let Some(pace) = request.param("pace") {
        let pace: u64 = pace
            .parse()
            .map_err(|_| "pace must be a number".to_string())?;
        node.pace_ms = pace.clamp(MIN_PACE_MS, MAX_PACE_MS);
    }
    match request.param("action") {
        Some("pause") => node.paused = true,
        Some("resume") => node.paused = false,
        Some("step") => {
            node.step();
            return Ok(Obj::new()
                .flag("ok", true)
                .str("message", "played one slot")
                .finish());
        }
        Some(other) => return Err(format!("unknown action `{other}`")),
        None => {}
    }
    done("ok")
}

// ── Reading inputs ──────────────────────────────────────────────────────
pub(super) fn need<'a>(request: &'a Request, key: &str) -> Result<&'a str, String> {
    request.param(key).ok_or_else(|| format!("missing `{key}`"))
}

/// The sending account: a name, lowercased, that the devnet holds a key for.
pub(super) fn sender(node: &Node, request: &Request) -> Result<String, String> {
    let name = need(request, "from")?.to_ascii_lowercase();
    match node.net.address_of(&name) {
        Some(_) => Ok(name),
        None => Err(format!("`{name}` is not an account on this devnet")),
    }
}

/// An account by name or by `0x` address.
pub(super) fn account(node: &Node, text: &str) -> Result<Address, String> {
    if let Some(hex) = text.strip_prefix("0x") {
        return parse_address(hex);
    }
    node.net
        .address_of(&text.to_ascii_lowercase())
        .ok_or_else(|| format!("no account called `{text}`; use a name or a 0x address"))
}

pub fn parse_address(hex: &str) -> Result<Address, String> {
    let bad = || "an address is 0x followed by 40 hex digits".to_string();
    if hex.len() != qwill_contracts::ADDRESS_LEN * 2 || !hex.is_ascii() {
        return Err(bad());
    }
    let bytes: Result<Vec<u8>, _> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect();
    Address::from_slice(&bytes.map_err(|_| bad())?).ok_or_else(bad)
}

/// Amounts like `12`, `0.5` or `0.000001`: whole coins with up to
/// `COIN_DECIMALS` decimals, more than zero. Returns smallest units.
pub fn parse_coins(text: &str) -> Result<u128, String> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    let symbol = qwill_chain::COIN_SYMBOL;
    if whole.is_empty() && fraction.is_empty() || !digits(whole) || !digits(fraction) {
        return Err(format!("`{text}` is not an amount of {symbol}"));
    }
    if fraction.len() > COIN_DECIMALS as usize {
        return Err(format!(
            "{symbol} has at most {COIN_DECIMALS} decimal places"
        ));
    }
    let padded = format!("{fraction:0<width$}", width = COIN_DECIMALS as usize);
    let too_big = || "that amount is too large".to_string();
    let whole: u128 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| too_big())?
    };
    let fraction: u128 = padded.parse().map_err(|_| too_big())?;
    let amount = whole
        .checked_mul(COIN_UNIT)
        .and_then(|w| w.checked_add(fraction))
        .ok_or_else(too_big)?;
    if amount == 0 {
        return Err("the amount must be more than zero".to_string());
    }
    Ok(amount)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_take_up_to_six_decimals() {
        assert_eq!(parse_coins("12"), Ok(12 * COIN_UNIT));
        assert_eq!(parse_coins("0.001"), Ok(1_000));
        assert_eq!(parse_coins(".5"), Ok(500_000));
        assert_eq!(parse_coins("0.000001"), Ok(1));
        assert!(parse_coins("0.0000001").is_err());
        assert!(parse_coins("0").is_err());
        assert!(parse_coins("1e3").is_err());
        assert!(parse_coins("").is_err());
        assert!(parse_coins("-1").is_err());
        assert!(parse_coins("99999999999999999999999999999999999999999").is_err());
    }
}
