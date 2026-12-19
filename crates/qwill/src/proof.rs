//! `qwill proof`: what an account (or a contract's storage key) holds, checked
//! here against the chain's state root rather than taken on a node's word.
//!
//! ```text
//!   qwill proof ACCOUNT                      its balance and transaction count
//!   qwill proof CONTRACT --storage 0xKEY     a value in a contract's storage
//!   qwill proof … --root 0x…                 check against a root you trust
//! ```
//!
//! Dev notes:
//! - The node answers with a proof for its current state root. That root is
//!   named by the next block, so without `--root` this waits for that block
//!   to be final and checks the proof against the root the block names.
//!   Both come from the same node, so this catches a node that lies about one
//!   value, not one that lies about the whole chain: for that, take the root
//!   from a node (or several) you trust and pass `--root`.
//! - The check (`verify_state_proof`) runs here, on hashes alone.

use crate::node::DEFAULT_PORT;
use crate::wallet::{ask_ok, field};
use crate::{hex, Result};
use qwill_chain::{verify_state_proof, StateProof};
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub const USAGE: &str = "\
usage: qwill proof ACCOUNT [--storage 0xKEY] [--section NAME] [--root 0x..]

  --node URL       the node (default: http://127.0.0.1:7878)
  --storage KEY    with a contract address: a key in its storage (hex)
  --section NAME   ledger (default), seats, votekeys, utility, contracts, ...
  --root HASH      check against this state root instead of the next block's

Prints what the key holds and whether the proof ties it to the state root.
";

pub fn run(args: &[String]) -> Result<ExitCode> {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let mut node = format!("http://127.0.0.1:{DEFAULT_PORT}");
    let (mut storage, mut section, mut root, mut key) = (None, None, None, None);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = |flag: &str| -> Result<String> {
            rest.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value").into())
        };
        match arg.as_str() {
            "--node" => node = value("--node")?,
            "--storage" => storage = Some(value("--storage")?),
            "--section" => section = Some(value("--section")?),
            "--root" => root = Some(value("--root")?),
            flag if flag.starts_with("--") => return Err(format!("unknown option `{flag}`").into()),
            _ => key = Some(arg.clone()),
        }
    }
    let key = key.ok_or("say which account or contract")?;
    let section = section.unwrap_or_else(|| {
        if storage.is_some() {
            "contracts"
        } else {
            "ledger"
        }
        .to_string()
    });
    let mut path = format!("/api/proof?section={section}&key={key}");
    if let Some(s) = &storage {
        path.push_str(&format!("&storage={s}"));
    }
    let answer = ask_ok(&node, "GET", &path, &[])?;
    let proof_hex = field(&answer, "proof").ok_or("the node sent no proof")?;
    let proof = StateProof::decode(&hex::decode(proof_hex.trim_start_matches("0x"))?)
        .ok_or("the node sent a proof that does not read")?;
    let node_root = field(&answer, "root").ok_or("the node sent no root")?;

    let (root_hex, from) = match root {
        Some(r) => (r, "the root you gave".to_string()),
        None => {
            let slot: u64 = field(&answer, "slot")
                .and_then(|s| s.parse().ok())
                .ok_or("the node sent no slot")?;
            (
                block_root(&node, slot, &node_root)?,
                format!("block {slot}'s state root"),
            )
        }
    };
    let root: [u8; 32] = hex::decode(root_hex.trim_start_matches("0x"))?
        .try_into()
        .map_err(|_| "a state root is 32 bytes")?;

    let ok = verify_state_proof(&root, &proof);
    describe(&proof);
    if ok {
        println!("✓ proven against {from} ({})", short(&root_hex));
        Ok(ExitCode::SUCCESS)
    } else {
        println!("✗ the proof does NOT match {from} ({})", short(&root_hex));
        Ok(ExitCode::FAILURE)
    }
}

/// Waits (up to a minute) for the block at `slot` to be final, and returns
/// the state root it names. A slot can be skipped: then the next block names
/// a newer root, and the proof must be fetched again.
pub(crate) fn block_root(node: &str, slot: u64, expected: &str) -> Result<String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        if let Ok(text) = ask_ok(
            node,
            "GET",
            &format!("/api/explorer/block?slot={slot}"),
            &[],
        ) {
            let named = field(&text, "state_root").ok_or("the block has no state root")?;
            if named != expected {
                return Err(format!(
                    "block {slot} names root {named}, not the {expected} the proof is for; run it again"
                )
                .into());
            }
            return Ok(named);
        }
        // Not final yet, or skipped: see whether the chain moved past it.
        let state = ask_ok(node, "GET", "/api/state", &[])?;
        let now: u64 = field(&state, "slot")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if now > slot + 1 {
            return Err(format!("slot {slot} was skipped; run it again for a fresh proof").into());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!("block {slot} is not final after a minute").into())
}

fn short(h: &str) -> String {
    let h = h.trim_start_matches("0x");
    format!(
        "0x{}…{}",
        &h[..8.min(h.len())],
        &h[h.len().saturating_sub(6)..]
    )
}

fn describe(proof: &StateProof) {
    let key = hex::encode(&proof.key);
    match (&proof.storage, proof.section.as_str(), &proof.value) {
        (Some(s), _, _) => match &s.value {
            Some(v) => println!(
                "contract {key}, storage {}: {}",
                hex::encode(&s.key),
                hex::encode(v)
            ),
            None => println!("contract {key}, storage {}: empty", hex::encode(&s.key)),
        },
        (None, "ledger", Some(v)) if v.len() == 24 => {
            let balance = u128::from_be_bytes(v[..16].try_into().unwrap_or_default());
            let nonce = u64::from_be_bytes(v[16..].try_into().unwrap_or_default());
            println!(
                "{key}: {} {}, {nonce} transactions sent",
                crate::log::show_coins(balance),
                qwill_chain::Coin::Native.symbol()
            );
        }
        (None, section, Some(v)) => println!("{section} {key}: {}", hex::encode(v)),
        (None, section, None) => println!("{section} {key}: nothing (proven absent)"),
    }
}
