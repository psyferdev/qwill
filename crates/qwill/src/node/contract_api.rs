//! Any contract, through the node: what it is, reading it, calling it, and
//! finding its logs. What `qwill contract`, the explorer's contract page and
//! wallets use.
//!
//! ```text
//!   GET  /api/contract        ?address=          its code, kind, ABI manifest, coins, storage size
//!   POST /api/contract/read   ?address=&from=    body: call data as hex; runs it, keeps nothing
//!   POST /api/contract/quote  ?address=&from=    body: input=<hex>&value=N
//!                                             the gas, the most it costs, the exact bytes to sign
//!   POST /api/contract/send   ?address=&from=NAME  the same, signed by the node (devnet only)
//!   GET  /api/logs         ?contract=&topic=&before=&limit=  logs, newest first
//! ```
//!
//! Dev notes:
//! - `value` is the coins sent with the call, in smallest units (the coin has
//!   6 decimals). The CLI and the app convert for people. `native:N` (or the
//!   coin's symbol, `qwl:N`) means the same and leaves room for other assets.
//! - The ABI manifest is passed through as it was deployed (raw JSON). The
//!   node never interprets it; it is a description, not a rule.
//! - A quote runs the call first (with its coins, against real balances), so
//!   a call that would fail is refused before anyone signs it.

use super::actions::{account, need, Reply};
use super::http::Request;
use super::json::{array, Obj};
use super::spaces::{friendly, GAS_MARGIN_FLAT, GAS_MARGIN_PERCENT};
use super::state::Node;
use crate::hex;
use qwill_chain::{fee_cap, Body, Coin, MAX_TX_GAS};
use qwill_contracts::{Address, Amount, Asset, MAX_VALUE_ITEMS};

/// Gas for a read-only call (`/api/contract/read`): enough for any view,
/// far less than a transaction may use.
const READ_GAS: u64 = qwill_contracts::gas::VIEW_LIMIT;

pub fn handle(node: &mut Node, request: &Request) -> Option<Reply> {
    Some(match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/contract") => describe(node, request),
        ("POST", "/api/contract/read") => metered(node, request, read),
        ("POST", "/api/contract/quote") => metered(node, request, |node, request| {
            quote(node, request).map(|(json, _)| json)
        }),
        ("POST", "/api/contract/send") => send(node, request),
        ("GET", "/api/logs") => node.explorer_logs(request),
        _ => return None,
    })
}

fn contract_param(node: &Node, request: &Request) -> Result<Address, String> {
    let contract = account(node, need(request, "address")?)?;
    if !node.net.chain().contracts.contains(contract) {
        return Err(format!("there is no contract at {contract}"));
    }
    Ok(contract)
}

fn describe(node: &Node, request: &Request) -> Reply {
    let contract = contract_param(node, request)?;
    let chain = node.net.chain();
    let code = chain.contracts.code_of(contract).expect("checked above");
    let values = chain
        .contracts
        .list()
        .into_iter()
        .find(|(a, _, _)| *a == contract)
        .map_or(0, |(_, _, n)| n);
    Ok(Obj::new()
        .flag("ok", true)
        .raw("contract", &node.party(contract))
        .str("code", &hex::encode(&code))
        .str(
            "kind",
            if chain.contracts.is_program(contract) {
                "riscv"
            } else {
                "native"
            },
        )
        .raw("abi", &manifest_json(chain.contracts.abi_of(contract)))
        .big("balance", chain.ledger.balance(contract))
        .num("values", values as u64)
        .finish())
}

/// Runs a free dry run within the asking visitor's gas budget (QW-08).
fn metered(
    node: &mut Node,
    request: &Request,
    run: impl FnOnce(&Node, &Request) -> Reply,
) -> Reply {
    let who = node.dry_run_gate(request.client)?;
    let before = DRY_RUN_GAS.with(std::cell::Cell::take);
    let reply = run(node, request);
    let used = DRY_RUN_GAS.with(|g| g.replace(before));
    node.dry_run_used(who, used);
    reply
}

thread_local! {
    /// Gas the dry runs of the current request used (see `metered`).
    static DRY_RUN_GAS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn note_dry_run(gas: u64) {
    DRY_RUN_GAS.with(|g| g.set(g.get().saturating_add(gas)));
}

/// A contract's ABI manifest as one JSON object, or `null`.
///
/// The manifest is bytes the contract's author wrote. Putting them into the
/// response as they are would let trailing text add or override keys such as
/// `contract` (QW-06), so it is parsed and written out again, and anything
/// that is not a single JSON object becomes `null`.
fn manifest_json(abi: Option<&str>) -> String {
    abi.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .filter(serde_json::Value::is_object)
        .map_or_else(|| "null".to_owned(), |value| value.to_string())
}

fn input_from(text: &str) -> Result<Vec<u8>, String> {
    let text = text.trim().trim_start_matches("0x");
    hex::decode(text).map_err(|_| "the call data must be hex".to_string())
}

/// `1500000` or `native:1500000` (smallest units), in coin order, one per
/// coin.
pub fn parse_value(text: &str) -> Result<Vec<(Coin, Amount)>, String> {
    let mut value: Vec<(Coin, Amount)> = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (coin, amount) = part.split_once(':').unwrap_or(("native", part));
        let name = coin.trim().to_ascii_lowercase();
        let coin = if name == "native" || name == Coin::Native.symbol().to_ascii_lowercase() {
            Coin::Native
        } else {
            return Err(format!("`{name}` is not a coin here (use native:AMOUNT)"));
        };
        let amount: Amount = amount
            .trim()
            .parse()
            .map_err(|_| format!("`{amount}`: amounts are whole numbers of the smallest unit"))?;
        if amount == 0 {
            continue;
        }
        if value.iter().any(|(c, _)| *c == coin) {
            return Err(format!("{} is named twice", coin.symbol()));
        }
        value.push((coin, amount));
    }
    value.sort_by_key(|(coin, _)| coin.id());
    if value.len() > MAX_VALUE_ITEMS {
        return Err("too many coins".to_string());
    }
    Ok(value)
}

fn assets(value: &[(Coin, Amount)]) -> Vec<(Asset, Amount)> {
    value.iter().map(|(c, a)| (c.asset(), *a)).collect()
}

fn read(node: &Node, request: &Request) -> Reply {
    let contract = contract_param(node, request)?;
    let from = match request.param("from") {
        Some(who) if !who.is_empty() => account(node, who)?,
        _ => Address::ZERO,
    };
    let text = std::str::from_utf8(&request.body).map_err(|_| "the body must be hex")?;
    let input = input_from(text)?;
    let chain = node.net.chain();
    let outcome = chain
        .contracts
        .dry_run_with(
            Some(&chain.ledger),
            contract,
            from,
            &[],
            chain.next_slot(),
            READ_GAS,
            &input,
        )
        .map_err(|e| e.to_string())?;
    note_dry_run(outcome.gas_used);
    let mut obj = Obj::new()
        .num("gas", outcome.gas_used)
        .num("events", outcome.events.len() as u64);
    obj = match outcome.result {
        Ok(output) => obj.flag("ok", true).str("output", &hex::encode(&output)),
        Err(error) => obj
            .flag("ok", false)
            .str("error", &friendly(&error.to_string()))
            .num("code", u64::from(error.code())),
    };
    Ok(obj.finish())
}

/// Runs the call as `from` would send it, and says what to sign.
fn quote(node: &Node, request: &Request) -> Result<(String, Body), String> {
    let contract = contract_param(node, request)?;
    let from = account(node, need(request, "from")?)?;
    let input = input_from(&request.field("input").unwrap_or_default())?;
    let value = parse_value(&request.field("value").unwrap_or_default())?;
    let chain = node.net.chain();
    let outcome = chain
        .contracts
        .dry_run_with(
            Some(&chain.ledger),
            contract,
            from,
            &assets(&value),
            chain.next_slot(),
            MAX_TX_GAS,
            &input,
        )
        .map_err(|e| e.to_string())?;
    note_dry_run(outcome.gas_used);
    if let Err(error) = outcome.result {
        return Err(format!(
            "the call would fail: {}",
            friendly(&error.to_string())
        ));
    }
    let gas_used = outcome.gas_used;
    let gas_limit =
        (gas_used + gas_used * GAS_MARGIN_PERCENT / 100 + GAS_MARGIN_FLAT).min(MAX_TX_GAS);
    let body = if value.is_empty() {
        Body::Call {
            contract,
            gas_limit,
            input: input.clone(),
        }
    } else {
        Body::CallWith {
            contract,
            gas_limit,
            value: value.clone(),
            input: input.clone(),
        }
    };
    let coins: Vec<String> = value
        .iter()
        .map(|(coin, amount)| {
            Obj::new()
                .str("coin", coin.symbol())
                .big("amount", *amount)
                .finish()
        })
        .collect();
    let json = Obj::new()
        .flag("ok", true)
        .raw("contract", &node.party(contract))
        .num("gas_used", gas_used)
        .num("gas_limit", gas_limit)
        .big("fee_cap", fee_cap(&body))
        .str("input", &hex::encode(&input))
        .raw("value", &array(coins))
        .str("body", &hex::encode(&body.encode()))
        .finish();
    Ok((json, body))
}

fn send(node: &mut Node, request: &Request) -> Reply {
    let from = need(request, "from")?.to_string();
    let (json, body) = quote(node, request)?;
    node.net.submit_as(&from, body).map_err(|e| e.to_string())?;
    Ok(json)
}

#[cfg(test)]
mod manifest_tests {
    use super::manifest_json;

    #[test]
    fn qw06_a_manifest_cannot_add_or_override_response_keys() {
        let honest = r#"{"qwill_abi":1,"name":"Tip jar","methods":[]}"#;
        let out = manifest_json(Some(honest));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&out).unwrap()["name"],
            "Tip jar"
        );
        let spoof = format!(
            r#"{honest},"contract":{{"address":"0x{}","name":"Bank"}}"#,
            "ab".repeat(20)
        );
        assert_eq!(manifest_json(Some(&spoof)), "null");
        assert_eq!(manifest_json(Some("[1,2]")), "null");
        assert_eq!(manifest_json(Some("not json")), "null");
        assert_eq!(manifest_json(None), "null");
        // What is served is always exactly one JSON value.
        let wrapped = format!("{{\"abi\":{}}}", manifest_json(Some(honest)));
        assert!(serde_json::from_str::<serde_json::Value>(&wrapped).is_ok());
    }
}
