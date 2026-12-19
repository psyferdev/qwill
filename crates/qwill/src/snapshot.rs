//! `qwill snapshot`: the whole chain state at one slot, downloaded and
//! checked here before anything trusts it.
//!
//! ```text
//!   qwill snapshot fetch [--out FILE]      download the node's newest snapshot
//!   qwill snapshot verify FILE             rebuild a snapshot and check it
//!   qwill snapshot info FILE               what a snapshot says it is (unchecked)
//! ```
//!
//! Dev notes:
//! - Checking has two halves. The file must rebuild into a chain whose state
//!   root is the one it names (`Chain::from_snapshot`, done here). And that
//!   root must be the real chain's: the block at the snapshot's slot names
//!   it, so `fetch` and `verify --node` wait for that block and compare. A
//!   node that lies about the whole chain fools that second half, so give
//!   `--root` from a source you trust when it matters.
//! - The node serves a new snapshot every `EVERY` slots (`node/snapshots.rs`).

use crate::node::DEFAULT_PORT;
use crate::proof::block_root;
use crate::wallet::fetch_bytes;
use crate::{hex, Result};
use qwill_chain::{Chain, SnapshotInfo};
use std::process::ExitCode;

pub const USAGE: &str = "\
usage: qwill snapshot fetch [--node URL] [--out FILE] [--root HASH]
       qwill snapshot verify FILE [--node URL | --root HASH]
       qwill snapshot info FILE

  fetch    download the node's newest snapshot, rebuild it, check its state
           root against the block that names it, and save it
  verify   rebuild a saved snapshot and check it the same way
  info     print what a snapshot says about itself, without checking it

  --node URL   the node (default: http://127.0.0.1:7878)
  --root HASH  the state root you trust, instead of asking the node
  --out FILE   where to save it (default: qwill-SLOT.snapshot)
";

/// Largest snapshot `fetch` downloads.
const MAX_SNAPSHOT: u64 = 1 << 30;

pub fn run(args: &[String]) -> Result<ExitCode> {
    let Some((command, rest)) = args.split_first() else {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    };
    if rest.iter().any(|a| a == "--help" || a == "-h") || command == "--help" {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let mut node = format!("http://127.0.0.1:{DEFAULT_PORT}");
    let (mut node_given, mut root, mut out, mut file) = (false, None, None, None);
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| -> Result<String> {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value").into())
        };
        match arg.as_str() {
            "--node" => {
                node = value("--node")?;
                node_given = true;
            }
            "--root" => root = Some(value("--root")?),
            "--out" => out = Some(value("--out")?),
            flag if flag.starts_with("--") => return Err(format!("unknown option `{flag}`").into()),
            _ => file = Some(arg.clone()),
        }
    }
    match command.as_str() {
        "fetch" => {
            let bytes = fetch_bytes(&node, "/api/snapshot", MAX_SNAPSHOT)?;
            let info = check(&bytes, root.as_deref(), Some(&node))?;
            let path = out.unwrap_or_else(|| format!("qwill-{}.snapshot", info.next_slot));
            std::fs::write(&path, &bytes).map_err(|e| format!("could not write {path}: {e}"))?;
            println!("saved {path} ({} bytes)", bytes.len());
            Ok(ExitCode::SUCCESS)
        }
        "verify" => {
            let path = file.ok_or("say which snapshot file")?;
            let bytes = std::fs::read(&path).map_err(|e| format!("could not read {path}: {e}"))?;
            let ask = (root.is_none() || node_given).then_some(node.as_str());
            check(&bytes, root.as_deref(), ask)?;
            Ok(ExitCode::SUCCESS)
        }
        "info" => {
            let path = file.ok_or("say which snapshot file")?;
            let bytes = std::fs::read(&path).map_err(|e| format!("could not read {path}: {e}"))?;
            describe(&SnapshotInfo::peek(&bytes)?, bytes.len());
            println!("(not checked: `qwill snapshot verify {path}` rebuilds it)");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown snapshot command `{other}`\n{USAGE}").into()),
    }
}

/// Rebuilds the chain from `bytes`, then checks its root against `root`, or
/// against the block that names it on `node`.
fn check(bytes: &[u8], root: Option<&str>, node: Option<&str>) -> Result<SnapshotInfo> {
    let info = SnapshotInfo::peek(bytes)?;
    describe(&info, bytes.len());
    let chain = Chain::from_snapshot(bytes)?;
    println!(
        "✓ rebuilt: {} accounts, {} seats, {} contracts add up to its state root",
        chain.ledger.len(),
        chain.seats.len(),
        chain.contracts.len()
    );
    let named = hex::encode(&info.state_root);
    match (root, node) {
        (Some(trusted), _) => {
            let trusted = trusted.trim_start_matches("0x").to_ascii_lowercase();
            if trusted != named {
                return Err(
                    format!("✗ its state root is 0x{named}, not the 0x{trusted} you gave").into(),
                );
            }
            println!("✓ its state root is the one you gave");
        }
        (None, Some(node)) => {
            block_root(node, info.next_slot, &format!("0x{named}")).map_err(|e| {
                format!("✗ could not tie its root to block {}: {e}", info.next_slot)
            })?;
            println!(
                "✓ block {} on {node} names the same state root",
                info.next_slot
            );
        }
        (None, None) => println!("(its root was not compared with the chain)"),
    }
    Ok(info)
}

fn describe(info: &SnapshotInfo, size: usize) {
    println!(
        "{} snapshot, {size} bytes: the state before slot {}, root 0x{}",
        info.network.name(),
        info.next_slot,
        hex::encode(&info.state_root)
    );
}
