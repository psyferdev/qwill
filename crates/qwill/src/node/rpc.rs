//! `POST /rpc`: Ethereum-style JSON-RPC, so the tools people already use
//! (viem, ethers, cast, block explorers' indexers) can read the chain.
//!
//! | method | answer |
//! |---|---|
//! | `eth_chainId`, `net_version` | 7177 (mainnet) or 71770 (testnet) |
//! | `eth_blockNumber` | the newest final slot |
//! | `eth_getBlockByNumber`, `eth_getBlockByHash` | blocks (`true` for full transactions) |
//! | `eth_getBlockTransactionCountByNumber` / `…ByHash` | |
//! | `eth_getTransactionByHash`, `eth_getTransactionReceipt` | with logs |
//! | `eth_getBalance`, `eth_getTransactionCount` | QWL balance, next nonce |
//! | `eth_getCode`, `eth_getStorageAt` | a contract's ELF, one stored value |
//! | `eth_call` | a read-only contract call (`data` is the Qwill call input) |
//! | `eth_getLogs` | `Log` events, filtered like Ethereum's |
//! | `eth_gasPrice`, `eth_maxPriorityFeePerGas`, `eth_feeHistory` | |
//! | `eth_sendRawTransaction` | a signed **Qwill** transaction (not RLP) |
//! | `eth_syncing`, `eth_accounts`, `eth_mining`, `web3_clientVersion`, `net_listening`, `net_peerCount` | |
//! | `qwill_chainInfo` | network and genesis id: what a Qwill signer needs |
//!
//! Dev notes:
//! - **Block numbers are slots.** A skipped slot has no block, so
//!   `eth_getBlockByNumber` answers `null` for it, as Ethereum does for a
//!   number not reached yet. Every block is final: `latest`, `safe` and
//!   `finalized` are the same block.
//! - **Amounts look like wei.** QWL has 6 decimals and wallets assume 18,
//!   so balances, values and gas prices are given ×10¹² (as Hedera's relay
//!   does with tinybars). 1 QWL shows as 1 "ether". Amounts below a
//!   micro-QWL do not exist.
//! - **State is the current state only:** `eth_getBalance` and the rest
//!   answer for `latest` (or a block number at or past it); an older number
//!   is refused. `qwill proof` proves the current values against a block.
//! - **Not Ethereum underneath:** no EVM and no RLP. `eth_getCode` gives a
//!   RISC-V ELF (built-ins answer `0xfe`, so tools see a contract);
//!   `eth_call`'s `data` is a Qwill call input; `eth_sendRawTransaction`
//!   takes a signed Qwill transaction (`Tx::encode`). Signatures are ML-DSA,
//!   so a wallet must use a Qwill signer (the SDK, Qwill Wallet), not
//!   secp256k1. Transactions carry no `v`/`r`/`s`; those fields are `0x0`.
//! - Only `Log` events (topics and data, as Ethereum's) appear in logs and
//!   receipts; built-in contracts' named events are in the explorer API.
//! - **Fees work like EIP-1559** (`qwill_chain::fees`): each block has a
//!   `baseFeePerGas`, `eth_gasPrice` is the next block's base fee, and
//!   `eth_feeHistory` gives real base fees and tips. A transaction's `gas`
//!   and its receipt's `gasUsed` are the *units* it paid for (the fixed part
//!   of its fee counted in gas, plus execution gas, plus stored code), so
//!   `gasUsed × effectiveGasPrice` is exactly the fee, as wallets expect.
//!   A block's `gasUsed` is execution gas only: what fills the block.
//!   The index keeps what was paid, not the signed caps, so a transaction
//!   shows its effective tip as `maxPriorityFeePerGas` and its effective
//!   price as `maxFeePerGas`.

use super::index::Index;
use super::state::Node;
use qwill_chain::{fullness_ppm, Network, Tx, TxKind, TxOutcome, TxReport, BLOCK_GAS_LIMIT};
use qwill_contracts::{Address, Event};
use serde_json::{json, Value};

/// QWL smallest units (6 decimals) to "wei" (18).
const WEI_PER_UNIT: u128 = 1_000_000_000_000;
/// Most log entries one `eth_getLogs` answers.
const MAX_LOGS: usize = 10_000;
/// Gas a read-only `eth_call` may use.
const CALL_GAS: u64 = 5_000_000;
/// `keccak256(rlp([]))`, what Ethereum blocks without uncles carry.
const EMPTY_UNCLES: &str = "0x1dcc4de8dec75d7aab85b567b6ccd41ad312451b948a7413f0a142fd40d49347";

/// Answers one JSON-RPC request body (a call or a batch).
pub fn handle(node: &mut Node, body: &[u8], client: Option<std::net::IpAddr>) -> String {
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return error(Value::Null, -32700, "parse error").to_string(),
    };
    match parsed {
        Value::Array(calls) if !calls.is_empty() && calls.len() <= 100 => {
            Value::Array(calls.into_iter().map(|c| one(node, c, client)).collect()).to_string()
        }
        Value::Array(_) => error(Value::Null, -32600, "a batch holds 1 to 100 calls").to_string(),
        call => one(node, call, client).to_string(),
    }
}

fn one(node: &mut Node, call: Value, client: Option<std::net::IpAddr>) -> Value {
    let id = call.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = call.get("method").and_then(Value::as_str) else {
        return error(id, -32600, "invalid request");
    };
    let params = call.get("params").cloned().unwrap_or(json!([]));
    let params = params.as_array().cloned().unwrap_or_default();
    match dispatch(node, method, &params, client) {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => error(id, code, &message),
    }
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

type Answer = Result<Value, (i64, String)>;

fn invalid(what: &str) -> (i64, String) {
    (-32602, format!("invalid params: {what}"))
}

fn dispatch(
    node: &mut Node,
    method: &str,
    p: &[Value],
    client: Option<std::net::IpAddr>,
) -> Answer {
    match method {
        "qwill_chainInfo" => {
            let id = node.net.chain().chain_id();
            Ok(json!({
                "network": id.network.name(),
                "genesis": data(&id.genesis),
                "chainId": chain_id(node),
                "decimals": 6,
                "weiPerUnit": quantity(WEI_PER_UNIT),
            }))
        }
        "web3_clientVersion" => Ok(json!(format!("qwill/{}", env!("CARGO_PKG_VERSION")))),
        "eth_chainId" => Ok(json!(quantity(chain_id(node).into()))),
        "net_version" => Ok(json!(chain_id(node).to_string())),
        "net_listening" => Ok(json!(true)),
        "net_peerCount" => Ok(json!("0x0")),
        "eth_syncing" | "eth_mining" => Ok(json!(false)),
        "eth_accounts" => Ok(json!([])),
        "eth_blockNumber" => Ok(json!(quantity(
            latest(&node.explorer.index).unwrap_or(0).into()
        ))),
        // The next block's base fee: a legacy-style price that gets in now.
        "eth_gasPrice" => Ok(json!(quantity(node.net.chain().base_fee() * WEI_PER_UNIT))),
        // A tip only matters when blocks are full: suggest what recent blocks
        // were paid (the median tip of the last 20 blocks' transactions).
        "eth_maxPriorityFeePerGas" => Ok(json!(quantity(
            suggested_tip(&node.explorer.index) * WEI_PER_UNIT
        ))),
        "eth_feeHistory" => fee_history(node, p),
        "eth_getBlockByNumber" => {
            let slot = block_slot(&node.explorer.index, p.first())?;
            let full = p.get(1).and_then(Value::as_bool).unwrap_or(false);
            Ok(slot
                .and_then(|s| node.explorer.index.block_at(s))
                .map_or(Value::Null, |b| block_json(node, &b, full)))
        }
        "eth_getBlockByHash" => {
            let hash = hash32(p.first())?;
            let full = p.get(1).and_then(Value::as_bool).unwrap_or(false);
            Ok(node
                .explorer
                .index
                .block_by_hash(&hash)
                .map_or(Value::Null, |b| block_json(node, &b, full)))
        }
        "eth_getBlockTransactionCountByNumber" => {
            let slot = block_slot(&node.explorer.index, p.first())?;
            Ok(slot
                .and_then(|s| node.explorer.index.block_at(s))
                .map_or(Value::Null, |b| json!(quantity(b.tx_count as u128))))
        }
        "eth_getBlockTransactionCountByHash" => {
            let hash = hash32(p.first())?;
            Ok(node
                .explorer
                .index
                .block_by_hash(&hash)
                .map_or(Value::Null, |b| json!(quantity(b.tx_count as u128))))
        }
        "eth_getTransactionByHash" => {
            let id = hash32(p.first())?;
            Ok(node
                .explorer
                .index
                .tx_by_id(&id)
                .map_or(Value::Null, |t| tx_json(node, &t)))
        }
        "eth_getTransactionReceipt" => {
            let id = hash32(p.first())?;
            Ok(node
                .explorer
                .index
                .tx_by_id(&id)
                .map_or(Value::Null, |t| receipt_json(node, &t)))
        }
        "eth_getBalance" => {
            let who = address(p.first())?;
            current_state(node, p.get(1))?;
            Ok(json!(quantity(
                node.net.chain().ledger.balance(who) * WEI_PER_UNIT
            )))
        }
        "eth_getTransactionCount" => {
            let who = address(p.first())?;
            let tag = p.get(1).and_then(Value::as_str).unwrap_or("latest");
            if tag == "pending" {
                return Ok(json!(quantity(node.net.next_nonce_of(who).into())));
            }
            current_state(node, p.get(1))?;
            Ok(json!(quantity(node.net.chain().ledger.nonce(who).into())))
        }
        "eth_getCode" => {
            let who = address(p.first())?;
            current_state(node, p.get(1))?;
            let contracts = &node.net.chain().contracts;
            Ok(json!(match contracts.program_elf(who) {
                Some(elf) => data(elf),
                None if contracts.contains(who) => "0xfe".to_string(),
                None => "0x".to_string(),
            }))
        }
        "eth_getStorageAt" => {
            let who = address(p.first())?;
            let key = bytes(p.get(1)).map_err(|_| invalid("storage key"))?;
            current_state(node, p.get(2))?;
            let value = node.net.chain().contracts.stored(who, &key).unwrap_or(&[]);
            // Ethereum answers 32 bytes; Qwill values are any length, so a
            // short one is padded on the left and a long one given whole.
            let mut out = vec![0u8; 32usize.saturating_sub(value.len())];
            out.extend_from_slice(value);
            Ok(json!(data(&out)))
        }
        "eth_call" | "eth_estimateGas" => {
            // Simulated calls cost the node work: a public node limits each
            // visitor (as `/api/contract/read` does).
            let who = node.dry_run_gate(client).map_err(|e| (-32005, e))?;
            let outcome = run_call(node, p);
            node.dry_run_used(who, outcome.as_ref().map_or(CALL_GAS, |o| o.gas_used));
            let outcome = outcome?;
            if method == "eth_estimateGas" {
                return Ok(json!(quantity(
                    u128::from(outcome.gas_used) * 12 / 10 + 21_000
                )));
            }
            match outcome.result {
                Ok(output) => Ok(json!(data(&output))),
                Err(error) => Err((3, format!("execution reverted: {error}"))),
            }
        }
        "eth_getLogs" => logs(&node.explorer.index, p),
        "eth_sendRawTransaction" => {
            let raw = bytes(p.first()).map_err(|_| invalid("transaction hex"))?;
            let tx =
                Tx::decode(&raw).map_err(|e| (-32000, format!("not a Qwill transaction: {e}")))?;
            let id = tx.id();
            node.net
                .submit_raw(tx)
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!(data(&id)))
        }
        _ => Err((
            -32601,
            format!("the method {method} does not exist or is not available"),
        )),
    }
}

// ── Reading parameters ──────────────────────────────────────────────────

fn chain_id(node: &Node) -> u32 {
    match node.net.chain().chain_id().network {
        Network::Mainnet => 7177,
        Network::Testnet => 71770,
    }
}

/// The newest final slot.
fn latest(index: &Index) -> Option<u64> {
    index.blocks_before(u64::MAX, 1).first().map(|b| b.slot)
}

/// A block number or tag: `None` for a number with no block.
fn block_slot(index: &Index, tag: Option<&Value>) -> Result<Option<u64>, (i64, String)> {
    match tag.and_then(Value::as_str).unwrap_or("latest") {
        "latest" | "safe" | "finalized" | "pending" => Ok(latest(index)),
        "earliest" => Ok(index.oldest()),
        text => Ok(Some(
            parse_quantity(text).ok_or_else(|| invalid("block number"))?,
        )),
    }
}

/// Refuses a block number before the newest: only current state is kept.
fn current_state(node: &Node, tag: Option<&Value>) -> Result<(), (i64, String)> {
    let Some(text) = tag.and_then(Value::as_str) else {
        // A block hash object, or nothing: Ethereum's default is latest.
        return match tag {
            Some(Value::Object(_)) => Err((
                -32000,
                "only the current state is kept: ask for \"latest\"".to_string(),
            )),
            _ => Ok(()),
        };
    };
    match text {
        "latest" | "safe" | "finalized" | "pending" => Ok(()),
        "earliest" => Err((-32000, "only the current state is kept".to_string())),
        number => {
            let slot = parse_quantity(number).ok_or_else(|| invalid("block number"))?;
            if slot >= latest(&node.explorer.index).unwrap_or(0) {
                Ok(())
            } else {
                Err((
                    -32000,
                    format!(
                        "only the current state is kept: block {slot} is past (use \"latest\", or `qwill proof` for a proven value)"
                    ),
                ))
            }
        }
    }
}

fn parse_quantity(text: &str) -> Option<u64> {
    let hex = text.strip_prefix("0x")?;
    if hex.is_empty() || hex.len() > 16 {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

fn bytes(value: Option<&Value>) -> Result<Vec<u8>, ()> {
    let text = value.and_then(Value::as_str).ok_or(())?;
    let hex = text.strip_prefix("0x").unwrap_or(text);
    crate::hex::decode(hex).map_err(|_| ())
}

fn hash32(value: Option<&Value>) -> Result<[u8; 32], (i64, String)> {
    bytes(value)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| invalid("a 32-byte hash"))
}

fn address(value: Option<&Value>) -> Result<Address, (i64, String)> {
    bytes(value)
        .ok()
        .and_then(|b| <[u8; 20]>::try_from(b).ok())
        .map(Address)
        .ok_or_else(|| invalid("a 20-byte address"))
}

// ── Writing answers ─────────────────────────────────────────────────────

fn quantity(n: u128) -> String {
    format!("{n:#x}")
}

fn data(bytes: &[u8]) -> String {
    format!("0x{}", crate::hex::encode(bytes))
}

fn addr(a: Address) -> String {
    data(&a.0)
}

fn block_json(node: &Node, b: &super::index::BlockRec, full: bool) -> Value {
    let txs = node.explorer.index.txs_of(b);
    let transactions: Vec<Value> = if full {
        txs.iter().map(|t| tx_json(node, t)).collect()
    } else {
        txs.iter().map(|t| json!(data(&t.report.id))).collect()
    };
    json!({
        "number": quantity(b.slot.into()),
        "hash": data(&b.hash),
        "parentHash": data(&b.parent),
        "timestamp": quantity((b.time_ms / 1000).into()),
        "miner": addr(b.proposer),
        "stateRoot": data(&b.state_root),
        "transactionsRoot": data(&[0; 32]),
        "receiptsRoot": data(&[0; 32]),
        "logsBloom": data(&[0; 256]),
        "gasUsed": quantity(b.gas.into()),
        "gasLimit": quantity(BLOCK_GAS_LIMIT.into()),
        "baseFeePerGas": quantity(b.base_fee * WEI_PER_UNIT),
        "difficulty": "0x0",
        "totalDifficulty": "0x0",
        "nonce": "0x0000000000000000",
        "mixHash": data(&[0; 32]),
        "sha3Uncles": EMPTY_UNCLES,
        "uncles": [],
        "extraData": "0x",
        "size": quantity((600 + 200 * b.tx_count) as u128),
        "transactions": transactions,
    })
}

/// What Ethereum's `to`, `value` and `input` would be.
fn shape(report: &TxReport) -> (Option<Address>, u128, Vec<u8>) {
    match &report.kind {
        TxKind::Transfer { coin, to, amount } => (
            Some(*to),
            if *coin == qwill_chain::Coin::Native {
                *amount
            } else {
                0
            },
            Vec::new(),
        ),
        TxKind::Call {
            contract,
            value,
            input,
        } => (
            Some(*contract),
            value
                .iter()
                .filter(|(coin, _)| *coin == qwill_chain::Coin::Native)
                .map(|(_, a)| *a)
                .sum(),
            input.clone(),
        ),
        _ => (None, 0, Vec::new()),
    }
}

/// What a transaction paid per unit, and for how many units: its fee is
/// `units × (base_fee + tip)`, of which `units × tip` is the tip (`fees.rs`).
/// Free transactions (`Leave`, evidence) paid for none.
fn paid(report: &TxReport, base_fee: u128) -> (u128, u128, u128) {
    let base_fee = base_fee.max(1);
    let units = report.fee.saturating_sub(report.tip) / base_fee;
    if units == 0 {
        return (0, base_fee, 0);
    }
    let tip = report.tip / units;
    (units, base_fee + tip, tip)
}

fn base_fee_at(index: &Index, slot: u64) -> u128 {
    index
        .block_at(slot)
        .map_or(qwill_chain::BASE_FEE_FLOOR, |b| b.base_fee)
}

/// The tips per gas of a block's transactions, lowest first.
fn tips_of(index: &Index, b: &super::index::BlockRec) -> Vec<u128> {
    let mut tips: Vec<u128> = index
        .txs_of(b)
        .iter()
        .filter_map(|t| match paid(&t.report, b.base_fee) {
            (0, _, _) => None,
            (_, _, tip) => Some(tip),
        })
        .collect();
    tips.sort_unstable();
    tips
}

fn suggested_tip(index: &Index) -> u128 {
    let Some(newest) = latest(index) else {
        return 0;
    };
    let mut tips = Vec::new();
    let mut slot = Some(newest);
    for _ in 0..20 {
        let Some(s) = slot else { break };
        if let Some(b) = index.block_at(s) {
            tips.extend(tips_of(index, &b));
        }
        slot = s.checked_sub(1);
    }
    tips.sort_unstable();
    tips.get(tips.len() / 2).copied().unwrap_or(0)
}

fn tx_json(node: &Node, t: &super::index::TxRec) -> Value {
    let block = node.explorer.index.block_at(t.slot);
    let (to, value, input) = shape(&t.report);
    let (units, price, tip) = paid(&t.report, base_fee_at(&node.explorer.index, t.slot));
    json!({
        "hash": data(&t.report.id),
        "blockHash": block.map(|b| data(&b.hash)),
        "blockNumber": quantity(t.slot.into()),
        "transactionIndex": quantity(t.index as u128),
        "from": addr(t.report.sender.unwrap_or(Address([0; 20]))),
        "to": to.map(addr),
        "value": quantity(value * WEI_PER_UNIT),
        "gas": quantity(units),
        "gasPrice": quantity(price * WEI_PER_UNIT),
        "maxFeePerGas": quantity(price * WEI_PER_UNIT),
        "maxPriorityFeePerGas": quantity(tip * WEI_PER_UNIT),
        "input": data(&input),
        "nonce": "0x0",
        "type": "0x2",
        "accessList": [],
        "chainId": quantity(chain_id(node).into()),
        "v": "0x0",
        "r": "0x0",
        "s": "0x0",
    })
}

/// `(emitter, topics, data)` of every `Log` event a transaction emitted.
fn logs_of(report: &TxReport) -> Vec<(Address, Vec<[u8; 32]>, Vec<u8>)> {
    let (events, emitters) = match &report.outcome {
        TxOutcome::Ok {
            events, emitters, ..
        }
        | TxOutcome::Deployed {
            events, emitters, ..
        } => (events, emitters),
        _ => return Vec::new(),
    };
    events
        .iter()
        .zip(emitters)
        .filter_map(|(event, who)| match event {
            Event::Log { topics, data } => Some((*who, topics.clone(), data.clone())),
            _ => None,
        })
        .collect()
}

/// The block-wide index of the first log of transaction `t`.
fn first_log_index(index: &Index, t: &super::index::TxRec) -> usize {
    let Some(block) = index.block_at(t.slot) else {
        return 0;
    };
    index
        .txs_of(&block)
        .iter()
        .take_while(|other| other.seq < t.seq)
        .map(|other| logs_of(&other.report).len())
        .sum()
}

fn log_json(
    t: &super::index::TxRec,
    block_hash: &[u8; 32],
    index: usize,
    (who, topics, body): &(Address, Vec<[u8; 32]>, Vec<u8>),
) -> Value {
    json!({
        "address": addr(*who),
        "topics": topics.iter().map(|t| data(t)).collect::<Vec<_>>(),
        "data": data(body),
        "blockNumber": quantity(t.slot.into()),
        "blockHash": data(block_hash),
        "transactionHash": data(&t.report.id),
        "transactionIndex": quantity(t.index as u128),
        "logIndex": quantity(index as u128),
        "removed": false,
    })
}

fn receipt_json(node: &Node, t: &super::index::TxRec) -> Value {
    let block_hash = node
        .explorer
        .index
        .block_at(t.slot)
        .map(|b| b.hash)
        .unwrap_or_default();
    let (to, _, _) = shape(&t.report);
    let first = first_log_index(&node.explorer.index, t);
    let logs: Vec<Value> = logs_of(&t.report)
        .iter()
        .enumerate()
        .map(|(i, l)| log_json(t, &block_hash, first + i, l))
        .collect();
    let ok = !matches!(
        t.report.outcome,
        TxOutcome::Failed { .. } | TxOutcome::Rejected { .. }
    );
    let created = match &t.report.outcome {
        TxOutcome::Deployed { contract, .. } => Some(addr(*contract)),
        _ => None,
    };
    let (units, price, _) = paid(&t.report, base_fee_at(&node.explorer.index, t.slot));
    json!({
        "transactionHash": data(&t.report.id),
        "transactionIndex": quantity(t.index as u128),
        "blockHash": data(&block_hash),
        "blockNumber": quantity(t.slot.into()),
        "from": addr(t.report.sender.unwrap_or(Address([0; 20]))),
        "to": to.map(addr),
        "contractAddress": created,
        "cumulativeGasUsed": quantity(units),
        "gasUsed": quantity(units),
        "effectiveGasPrice": quantity(price * WEI_PER_UNIT),
        "status": if ok { "0x1" } else { "0x0" },
        "logs": logs,
        "logsBloom": data(&[0; 256]),
        "type": "0x2",
    })
}

// ── Calls ───────────────────────────────────────────────────────────────

fn run_call(node: &Node, p: &[Value]) -> Result<qwill_contracts::Outcome<Vec<u8>>, (i64, String)> {
    let call = p.first().ok_or_else(|| invalid("a call object"))?;
    let to = address(call.get("to")).map_err(|_| invalid("`to` is needed"))?;
    let from = match call.get("from") {
        Some(v) if !v.is_null() => address(Some(v))?,
        _ => Address([0; 20]),
    };
    let input = match call.get("data").or_else(|| call.get("input")) {
        Some(v) if !v.is_null() => bytes(Some(v)).map_err(|_| invalid("data"))?,
        _ => Vec::new(),
    };
    current_state(node, p.get(1))?;
    let chain = node.net.chain();
    chain
        .contracts
        .dry_run_with(
            Some(&chain.ledger),
            to,
            from,
            &[],
            chain.next_slot(),
            CALL_GAS,
            &input,
        )
        .map_err(|e| (-32000, e.to_string()))
}

fn fee_history(node: &Node, p: &[Value]) -> Answer {
    let count = p
        .first()
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(parse_quantity)))
        .unwrap_or(1)
        .clamp(1, 1024);
    let index = &node.explorer.index;
    let newest = block_slot(index, p.get(1))?.unwrap_or(0);
    let oldest = newest.saturating_sub(count - 1);
    let percentiles: Vec<f64> = p
        .get(2)
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    let mut base_fees = Vec::new();
    let mut used = Vec::new();
    let mut rewards = Vec::new();
    // A skipped slot carries the base fee on unchanged and is empty.
    let mut carried = base_fee_at(index, oldest);
    for slot in oldest..=newest {
        match index.block_at(slot) {
            Some(b) => {
                carried = b.base_fee;
                base_fees.push(b.base_fee);
                used.push(fullness_ppm(b.gas, b.tx_count) as f64 / 1e6);
                let tips = tips_of(index, &b);
                rewards.push(
                    percentiles
                        .iter()
                        .map(|pc| {
                            let at = ((pc.clamp(0.0, 100.0) / 100.0) * tips.len() as f64) as usize;
                            let tip = tips.get(at.min(tips.len().saturating_sub(1))).copied();
                            quantity(tip.unwrap_or(0) * WEI_PER_UNIT)
                        })
                        .collect::<Vec<_>>(),
                );
            }
            None => {
                base_fees.push(carried);
                used.push(0.0);
                rewards.push(vec![quantity(0); percentiles.len()]);
            }
        }
    }
    // One more: the base fee of the block after `newest`.
    let next = match index.block_at(newest + 1) {
        Some(b) => b.base_fee,
        None if newest >= latest(index).unwrap_or(0) => node.net.chain().base_fee(),
        None => carried,
    };
    base_fees.push(next);
    Ok(json!({
        "oldestBlock": quantity(oldest.into()),
        "baseFeePerGas": base_fees
            .iter()
            .map(|f| quantity(f * WEI_PER_UNIT))
            .collect::<Vec<_>>(),
        "gasUsedRatio": used,
        "reward": rewards,
    }))
}

// ── Logs ────────────────────────────────────────────────────────────────

/// One topic position: any, one value, or one of several.
fn topic_filter(v: &Value) -> Result<Option<Vec<[u8; 32]>>, (i64, String)> {
    match v {
        Value::Null => Ok(None),
        Value::Array(list) => list
            .iter()
            .map(|t| hash32(Some(t)))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        one => Ok(Some(vec![hash32(Some(one))?])),
    }
}

fn logs(index: &Index, p: &[Value]) -> Answer {
    let filter = p.first().cloned().unwrap_or(json!({}));
    let (from, to) = if let Some(hash) = filter.get("blockHash") {
        let slot = index
            .block_by_hash(&hash32(Some(hash))?)
            .map(|b| b.slot)
            .ok_or((-32000, "unknown block".to_string()))?;
        (slot, slot)
    } else {
        let newest = latest(index).unwrap_or(0);
        (
            block_slot(index, filter.get("fromBlock"))?.unwrap_or(newest),
            block_slot(index, filter.get("toBlock"))?.unwrap_or(newest),
        )
    };
    let addresses: Option<Vec<Address>> = match filter.get("address") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) => Some(
            list.iter()
                .map(|a| address(Some(a)))
                .collect::<Result<_, _>>()?,
        ),
        Some(one) => Some(vec![address(Some(one))?]),
    };
    let topics: Vec<Option<Vec<[u8; 32]>>> = match filter.get("topics") {
        Some(Value::Array(list)) => list.iter().map(topic_filter).collect::<Result<_, _>>()?,
        _ => Vec::new(),
    };
    // Narrow the index lookup by the first address and first topic when
    // there is exactly one of each; everything else is filtered here.
    let one_address = addresses.as_ref().filter(|a| a.len() == 1).map(|a| a[0]);
    let one_topic = topics
        .first()
        .and_then(|t| t.as_ref())
        .filter(|t| t.len() == 1)
        .map(|t| t[0]);
    let hits = index.logs(u64::MAX, MAX_LOGS * 4, one_address, one_topic);
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for hit in hits {
        if !seen.insert(hit.seq) {
            continue;
        }
        let Some(t) = index.tx(hit.seq) else { continue };
        if t.slot < from || t.slot > to {
            continue;
        }
        let block_hash = index.block_at(t.slot).map(|b| b.hash).unwrap_or_default();
        let first = first_log_index(index, &t);
        for (i, log) in logs_of(&t.report).iter().enumerate() {
            let (who, ts, _) = log;
            if addresses.as_ref().is_some_and(|a| !a.contains(who)) {
                continue;
            }
            let matches = topics.iter().enumerate().all(|(n, want)| match want {
                None => true,
                Some(options) => ts.get(n).is_some_and(|t| options.contains(t)),
            });
            if matches {
                out.push((t.slot, first + i, log_json(&t, &block_hash, first + i, log)));
            }
        }
        if out.len() > MAX_LOGS {
            return Err((
                -32005,
                format!("more than {MAX_LOGS} logs match: ask for fewer blocks"),
            ));
        }
    }
    out.sort_by_key(|(slot, index, _)| (*slot, *index));
    Ok(Value::Array(out.into_iter().map(|(_, _, v)| v).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qwill_chain::{Coin, Finalized};

    fn a(n: u8) -> Address {
        Address([n; 20])
    }

    #[test]
    fn units_times_the_price_is_the_fee() {
        let mut r = report(1, vec![]);
        // 100 units at base fee 12 and tip 3: fee 1,500, of it 300 tip.
        r.fee = 1_500;
        r.tip = 300;
        assert_eq!(paid(&r, 12), (100, 15, 3));
        // No tip: the price is the base fee.
        r.tip = 0;
        r.fee = 1_200;
        assert_eq!(paid(&r, 12), (100, 12, 0));
        // A free transaction paid for nothing.
        r.fee = 0;
        assert_eq!(paid(&r, 12).0, 0);
    }

    fn report(id: u8, events: Vec<(Address, Event)>) -> TxReport {
        let (emitters, events): (Vec<_>, Vec<_>) = events.into_iter().unzip();
        TxReport {
            id: [id; 32],
            sender: Some(a(1)),
            kind: TxKind::Call {
                contract: a(3),
                value: vec![(Coin::Native, 2)],
                input: vec![9],
            },
            outcome: TxOutcome::Ok {
                gas_used: 100,
                events,
                emitters,
            },
            fee: 1_000,
            burned: 0,
            tip: 0,
            calls: Vec::new(),
        }
    }

    fn log(topics: &[[u8; 32]]) -> Event {
        Event::Log {
            topics: topics.to_vec(),
            data: b"hi".to_vec(),
        }
    }

    fn block(slot: u64, txs: Vec<TxReport>) -> Finalized {
        Finalized {
            block: [slot as u8; 32],
            time_ms: 1_000 * slot + 1,
            state_root: [0; 32],
            parent: [0; 32],
            proposer: a(1),
            voters: vec![a(1)],
            absent: vec![],
            bad_votes: 0,
            quorum: 1,
            txs,
            gas_used: 0,
            fees: 0,
            base_fee: 10,
            rewards: vec![],
            paid_slot: None,
            paid_voters: vec![],
            released: vec![],
            upgraded: None,
        }
    }

    /// Two blocks: slot 1 with two transactions (logs from contracts 3
    /// and 4), slot 2 with one.
    fn index() -> Index {
        let mut index = Index::in_memory();
        let t = [7u8; 32];
        let u = [8u8; 32];
        index.add_block(
            1,
            1,
            &block(
                1,
                vec![
                    report(
                        10,
                        vec![(a(3), log(&[t])), (a(3), Event::Paused { account: a(9) })],
                    ),
                    report(11, vec![(a(4), log(&[t, u])), (a(3), log(&[u]))]),
                ],
            ),
            0,
            0,
            |_| Vec::new(),
        );
        index.add_block(
            2,
            1,
            &block(2, vec![report(12, vec![(a(3), log(&[t]))])]),
            2,
            0,
            |_| Vec::new(),
        );
        index
    }

    fn ask(index: &Index, filter: Value) -> Vec<Value> {
        logs(index, &[filter]).unwrap().as_array().unwrap().clone()
    }

    #[test]
    fn logs_filter_like_ethereum_and_number_through_the_block() {
        let index = index();
        let t = data(&[7; 32]);
        let u = data(&[8; 32]);
        let all = ask(&index, json!({"fromBlock": "0x0"}));
        assert_eq!(all.len(), 4, "named events are not logs");
        // In order, numbered through each block.
        let places: Vec<(String, String)> = all
            .iter()
            .map(|l| {
                (
                    l["blockNumber"].as_str().unwrap().to_string(),
                    l["logIndex"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            places,
            [
                ("0x1", "0x0"),
                ("0x1", "0x1"),
                ("0x1", "0x2"),
                ("0x2", "0x0")
            ]
            .map(|(b, i)| (b.to_string(), i.to_string()))
        );
        assert_eq!(ask(&index, json!({"fromBlock": "0x2"})).len(), 1);
        assert_eq!(
            ask(&index, json!({"fromBlock": "0x0", "address": addr(a(4))})).len(),
            1
        );
        assert_eq!(
            ask(
                &index,
                json!({"fromBlock": "0x0", "address": [addr(a(4)), addr(a(3))]})
            )
            .len(),
            4
        );
        assert_eq!(
            ask(&index, json!({"fromBlock": "0x0", "topics": [t]})).len(),
            3
        );
        assert_eq!(
            ask(&index, json!({"fromBlock": "0x0", "topics": [null, u]})).len(),
            1
        );
        assert_eq!(
            ask(&index, json!({"fromBlock": "0x0", "topics": [[t, u]]})).len(),
            4
        );
        let by_hash = ask(&index, json!({"blockHash": data(&[2; 32])}));
        assert_eq!(by_hash.len(), 1);
        assert_eq!(by_hash[0]["transactionHash"], json!(data(&[12; 32])));
    }

    #[test]
    fn tags_and_quantities_read_and_old_state_is_refused() {
        let index = index();
        assert_eq!(block_slot(&index, Some(&json!("latest"))).unwrap(), Some(2));
        assert_eq!(
            block_slot(&index, Some(&json!("earliest"))).unwrap(),
            Some(1)
        );
        assert_eq!(block_slot(&index, Some(&json!("0x1f"))).unwrap(), Some(31));
        assert!(
            block_slot(&index, Some(&json!("31"))).is_err(),
            "quantities are hex"
        );
        assert!(parse_quantity("0x").is_none());
        assert_eq!(quantity(255), "0xff");
        assert_eq!(quantity(0), "0x0");
    }
}
