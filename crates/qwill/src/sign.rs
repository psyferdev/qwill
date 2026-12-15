//! `qwill sign`: sign a message with your vote key.
//!
//!     qwill sign "vote for block 7"
//!     qwill sign 0a1b2c --hex          # message given as hex bytes
//!     qwill sign "..." --slot 12       # skip ahead; skipped slots are gone
//!
//! Prints three lines, easy to copy or parse:
//!
//! ```text
//! slot: 3 (1020 left)
//! key:  <public key, hex>
//! sig:  <signature, hex>
//! ```
//!
//! Dev notes:
//! - Each signature USES UP a slot, even if you never use the output. That is the
//!   safe direction: a lost signature wastes a slot, a reused slot loses the
//!   key. The key saves its new state to disk before it hands the signature
//!   back (see `qwill-votes` `store.rs`).
//! - We verify our own signature before printing it, so a bug can never hand
//!   you a signature that the network would reject.
//! - Never restore `vote-key/` from a backup or copy it to another machine:
//!   an old state signs used slots again, and two signatures on one slot let
//!   anyone forge votes. The key refuses to load on a machine other than the
//!   one that made it (`qwill rotate` makes a new one), and is excluded from
//!   Time Machine. A restore on the same machine is caught only by moving the
//!   key to the chain's slot first (`VoteKey::advance_to`), which a node must
//!   do at start-up; `--slot` is how a script signs at the chain's slot.
//! - Real validators sign the chain's slot number, not "the next free slot".
//!   `--slot` is how a script does that; the default is for manual use.

use crate::home::Home;
use crate::{hex, Result};
use qwill_votes::{FileStore, VoteKey};
use std::process::ExitCode;

struct Options {
    message: Vec<u8>,
    slot: Option<u32>,
}

pub fn run(args: &[String]) -> Result<ExitCode> {
    let options = parse(args)?;

    let home = Home::locate()?;
    let _lock = home.lock()?;
    if !home.has_key() {
        return Err("no vote key yet; run `qwill rotate` to make one".into());
    }

    let store = FileStore::new(home.key_dir())?;
    let (material, secret) = store.load()?;
    let mut key = VoteKey::resume(material, secret, store)?;

    let slot = options.slot.unwrap_or_else(|| key.next_slot());
    let signature = key.sign(slot, &options.message)?;

    let public = key.public_key();
    public.verify(slot, &options.message, &signature)?;

    println!("slot: {slot} ({} left)", key.remaining());
    println!("key:  {}", hex::encode(&public.to_bytes()));
    println!("sig:  {}", hex::encode(&signature.to_bytes()));
    Ok(ExitCode::SUCCESS)
}

fn parse(args: &[String]) -> Result<Options> {
    let mut message = None;
    let mut as_hex = false;
    let mut slot = None;

    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--hex" => as_hex = true,
            "--slot" => {
                let value = args.next().ok_or("--slot needs a number")?;
                slot = Some(value.parse()?);
            }
            flag if flag.starts_with("--") => {
                return Err(format!("sign: unknown option `{flag}`").into());
            }
            text if message.is_none() => message = Some(text.to_string()),
            extra => return Err(format!("sign: unexpected argument `{extra}`").into()),
        }
    }

    let message = message.ok_or("usage: qwill sign MESSAGE [--hex] [--slot N]")?;
    let message = if as_hex {
        hex::decode(&message)?
    } else {
        message.into_bytes()
    };
    Ok(Options { message, slot })
}
