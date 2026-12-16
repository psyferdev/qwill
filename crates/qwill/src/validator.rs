//! `qwill validator`: set up a validator you run yourself.
//!
//!     qwill validator new [--height N] [--first-slot N]   make the keys, print the announcement
//!     qwill validator show [--first-slot N]               print the address and a fresh announcement
//!
//! A validator has two keys. The identity key is its account (it holds the
//! bond and the rewards and signs transactions). The vote key signs one
//! block vote per slot and is used up as it goes (`qwill rotate` replaces it).
//! The announcement is the identity key saying "this vote key votes for me
//! from slot N", and it is what goes into a genesis file (`founder <hex>`) or
//! a seat application.
//!
//! Dev notes:
//! - `new` makes both keys, in `$QWILL_HOME`: the identity seed in
//!   `validator/identity.seed` (32 random bytes, mode 0600) and the vote key
//!   in `vote-key/` (the same one `qwill sign` and `qwill rotate` use). It
//!   never overwrites either: if one exists it stops and says which.
//! - `--first-slot` is the slot the vote key starts voting. A founder of a
//!   new chain uses 0 (the default). A later seat must start at the start of an epoch
//!   (a multiple of 2,664 slots, `SLOTS_PER_EPOCH`; see `seats.rs`).
//! - The identity seed is not encrypted and has no recovery phrase yet. For
//!   a validator that holds a real bond that has to change before launch.
//! - What is NOT built: running a validator process on its own machine. The
//!   chain has no networking yet (`qwill devnet` plays every validator in
//!   one process), so these keys can start a genesis, but nothing connects
//!   two machines yet.

use crate::home::{create_private_dir, Home};
use crate::{hex, Result};
use qwill_chain::{ChainId, Network, Wallet};
use qwill_votes::{FileStore, VoteKey, MAX_HEIGHT};
use rand_core::{OsRng, RngCore};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

// ── Settings ────────────────────────────────────────────────────────────
const DIR: &str = "validator";
const SEED_FILE: &str = "identity.seed";
const SEED_LEN: usize = 32;
/// 2^10 vote-key slots, the same default as `qwill rotate`.
const DEFAULT_HEIGHT: u8 = 10;
/// The announcement number: an account's first is 1 (the chain expects the
/// next number after the last it saw, starting from 0; `votekeys.rs`).
const FIRST_SEQ: u32 = 1;

pub const USAGE: &str = "\
usage: qwill validator new [--height N] [--first-slot N] [--network NET] [--genesis ID]
       qwill validator show [--first-slot N] [--network NET] [--genesis ID]

  --height N       the vote key lasts 2^N slots (default 10, at most the key limit)
  --first-slot N   the slot the vote key starts voting (default 0: a founder)
  --network NET    testnet (default) or mainnet: the announcement is only valid there
  --genesis ID     the running chain's genesis id, for a seat application
                   (--first-slot above 0); a founder's announcement has none

`new` makes the identity key and the vote key in $QWILL_HOME and prints the
validator's address and its announcement (hex). Put the announcement in a
genesis file as `founder <hex>`; check the file with `qwill genesis check`.
";

struct Options {
    height: u8,
    first_slot: u64,
    network: Network,
    /// The running chain's genesis id, for a seat application.
    genesis: Option<[u8; 32]>,
}

impl Options {
    /// What the announcement is signed for (QW-11). A founder's is written
    /// into a genesis file before the genesis id exists; an application
    /// names the chain it applies to.
    fn chain(&self) -> Result<ChainId> {
        match (self.first_slot, self.genesis) {
            (0, None) => Ok(ChainId::founding(self.network)),
            (0, Some(_)) => Err(
                "a founder (--first-slot 0) belongs in a genesis file, which has no id yet: \
                     leave out --genesis"
                    .into(),
            ),
            (_, Some(genesis)) => Ok(ChainId::new(self.network, genesis)),
            (_, None) => Err(
                "a seat application must name its chain: pass --genesis with the \
                 chain's genesis id (`chain` in the node's /api/account answer)"
                    .into(),
            ),
        }
    }
}

pub fn run(args: &[String]) -> Result<ExitCode> {
    let Some((command, rest)) = args.split_first() else {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    };
    if matches!(command.as_str(), "--help" | "-h") {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = parse(rest)?;
    match command.as_str() {
        "new" => new(&options)?,
        "show" => show(&options)?,
        other => return Err(format!("unknown validator command `{other}`\n\n{USAGE}").into()),
    }
    Ok(ExitCode::SUCCESS)
}

fn parse(args: &[String]) -> Result<Options> {
    let mut options = Options {
        height: DEFAULT_HEIGHT,
        first_slot: 0,
        network: Network::Testnet,
        genesis: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--height" => options.height = args.next().ok_or("--height needs a number")?.parse()?,
            "--first-slot" => {
                options.first_slot = args.next().ok_or("--first-slot needs a number")?.parse()?
            }
            "--network" => {
                let name = args.next().ok_or("--network needs testnet or mainnet")?;
                options.network =
                    Network::parse(name).ok_or("--network must be testnet or mainnet")?;
            }
            "--genesis" => {
                let text = args
                    .next()
                    .ok_or("--genesis needs the genesis id (64 hex digits)")?;
                let bytes = hex::decode(text.trim_start_matches("0x"))?;
                options.genesis = Some(
                    bytes
                        .try_into()
                        .map_err(|_| "--genesis is 32 bytes: 64 hex digits")?,
                );
            }
            other => return Err(format!("unknown option `{other}`").into()),
        }
    }
    if !(1..=MAX_HEIGHT).contains(&options.height) {
        return Err(format!("--height must be between 1 and {MAX_HEIGHT}").into());
    }
    Ok(options)
}

fn identity_dir(home: &Home) -> PathBuf {
    home.root().join(DIR)
}

fn new(options: &Options) -> Result<()> {
    // Check what the announcement will be for before making any file.
    let chain = options.chain()?;
    let home = Home::locate()?;
    let _lock = home.lock()?;
    let dir = identity_dir(&home);
    let file = dir.join(SEED_FILE);
    if file.exists() {
        return Err(format!(
            "this home already has a validator identity ({}); use `qwill validator show`",
            file.display()
        )
        .into());
    }
    if home.has_key() {
        return Err(
            "this home already has a vote key; `qwill validator new` makes a fresh pair, so \
             use another QWILL_HOME, or `qwill rotate` to replace only the vote key"
                .into(),
        );
    }
    // The vote key first: if it fails, no identity file is left behind.
    let (key, public) = VoteKey::generate(options.height, FileStore::new(home.key_dir())?)?;
    drop(key);

    create_private_dir(&dir)?;
    let mut seed = [0u8; SEED_LEN];
    OsRng
        .try_fill_bytes(&mut seed)
        .map_err(|_| "the system could not give random bytes")?;
    write_private(&file, &seed)?;

    let mut identity = Wallet::new("validator", &seed)?;
    let announcement =
        identity.announce(chain, FIRST_SEQ, options.first_slot, &public)?;
    println!("validator made");
    println!("address:      {}", identity.address);
    println!(
        "vote key:     {} slots, from slot {}",
        public.capacity(),
        options.first_slot
    );
    println!("announcement: {}", hex::encode(&announcement));
    println!();
    println!("Genesis line: founder {}", hex::encode(&announcement));
    Ok(())
}

fn show(options: &Options) -> Result<()> {
    let home = Home::locate()?;
    let _lock = home.lock()?;
    let file = identity_dir(&home).join(SEED_FILE);
    let bytes = fs::read(&file)
        .map_err(|_| "no validator here yet; make one with `qwill validator new`")?;
    let seed: [u8; SEED_LEN] = bytes.try_into().map_err(|_| {
        format!(
            "{} is damaged (it must be {SEED_LEN} bytes)",
            file.display()
        )
    })?;
    if !home.has_key() {
        return Err("no vote key here; `qwill rotate` makes one".into());
    }
    let store = FileStore::new(home.key_dir())?;
    let (material, secret) = store.load()?;
    let key = VoteKey::resume(material, secret, store)?;
    let public = key.public_key();

    let mut identity = Wallet::new("validator", &seed)?;
    let announcement =
        identity.announce(options.chain()?, FIRST_SEQ, options.first_slot, &public)?;
    println!("address:      {}", identity.address);
    println!(
        "vote key:     {} slots, {} left",
        public.capacity(),
        key.remaining()
    );
    println!("announcement: {}", hex::encode(&announcement));
    Ok(())
}

/// A new file only the owner can read; fails if it already exists.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    open.open(path)?.write_all(bytes)?;
    Ok(())
}
