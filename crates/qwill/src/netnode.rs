//! `qwill node`: a validator (or a follower) on its own machine, talking to
//! the others over the post-quantum network (`qwill-net`).
//!
//! ```text
//!   qwill node init --home DIR --name NAME     make keys; print the node id
//!                                              and the founder line
//!   qwill node run --home DIR --genesis FILE   join the chain
//!       [--listen 0.0.0.0:7880] [--advertise HOST:PORT]
//!       [--peer [ID@]HOST:PORT]... [--slot-ms N] [--follower]
//! ```
//!
//! The genesis file is `qwill genesis`'s, plus one line every node must
//! share: `start <milliseconds since 1970>`, when slot 0 begins.
//!
//! Dev notes:
//! - **What the home holds:** `node.seed` (the node's identity on the
//!   network), `validator.seed` and `validator.name` (its validator account;
//!   its vote keys are made from the seed), `validator.state` (where its vote
//!   keys stand, rewritten as they move), `blocks.log` (every final block
//!   with its votes, one per line, checked again at start).
//! - **A restart never votes twice:** the saved validator moves its vote
//!   key past the current slot before doing anything (`Validator::from_saved`).
//! - Vote keys come from `validator.seed`, so whoever has the seed can sign
//!   votes in this validator's name, old slots included, and get it slashed.
//!   Keep the home private (the files are written owner-only).
//! - Not here yet: the HTTP API and explorer (`qwill devnet --serve` has
//!   them), and snapshots for a fast start.

use crate::home::{read_seed, write_secret_durably};
use crate::{hex, Result};
use qwill_chain::{Behavior, Chain, Genesis, Validator, SLOT_SECONDS};
use qwill_net::engine::Engine;
use qwill_net::message::Certified;
use qwill_net::node::{run as run_node, Config, Handle, PeerAddr};
use qwill_net::{Message, NodeKey};
use rand_core::{OsRng, RngCore};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const USAGE: &str = "\
usage: qwill node init --home DIR --name NAME [--network testnet] [--key-height N]
       qwill node run --home DIR --genesis FILE [options]

  init     make this machine's keys in DIR: prints its node id, and the
           `founder` line for the genesis file
  run      join the chain the genesis file describes

run options:
  --listen ADDR       take connections here (default 0.0.0.0:7880)
  --advertise H:P     the address others should dial (default: none)
  --peer [ID@]H:P     a node to start from (repeat); with ID, it must prove
                      it is that node
  --slot-ms N         slot length; every node must use the same (default 4000)
  --follower          follow the chain without voting
  --max-peers N       connections to keep (default 8)

The genesis file needs one more line than `qwill genesis check` asks for:
  start MILLISECONDS   when slot 0 began, in milliseconds since 1970 (UTC)
";

/// Default vote-key height: 2^10 = 1,024 slots per key, rotated on its own.
const KEY_HEIGHT: u8 = 10;

pub fn run(args: &[String]) -> Result<ExitCode> {
    let Some((command, rest)) = args.split_first() else {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    };
    if command == "--help" || command == "-h" || rest.iter().any(|a| a == "--help") {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = Options::parse(rest)?;
    match command.as_str() {
        "init" => init(&options),
        "run" => start(&options),
        other => Err(format!("unknown node command `{other}`\n\n{USAGE}").into()),
    }
}

#[derive(Default)]
struct Options {
    home: Option<PathBuf>,
    name: Option<String>,
    key_height: Option<u8>,
    genesis: Option<PathBuf>,
    listen: Option<String>,
    advertise: String,
    peers: Vec<PeerAddr>,
    slot_ms: Option<u64>,
    follower: bool,
    max_peers: Option<usize>,
    network: Option<String>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut o = Self::default();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let mut value = |what: &str| -> Result<String> {
                it.next()
                    .cloned()
                    .ok_or_else(|| format!("{arg} needs {what}").into())
            };
            match arg.as_str() {
                "--home" => o.home = Some(value("a directory")?.into()),
                "--name" => o.name = Some(value("a name")?),
                "--key-height" => o.key_height = Some(value("a number")?.parse()?),
                "--genesis" => o.genesis = Some(value("a file")?.into()),
                "--listen" => o.listen = Some(value("an address")?),
                "--advertise" => o.advertise = value("HOST:PORT")?,
                "--peer" => {
                    let text = value("[ID@]HOST:PORT")?;
                    o.peers.push(
                        PeerAddr::parse(&text)
                            .ok_or_else(|| format!("`{text}` is not [ID@]HOST:PORT"))?,
                    );
                }
                "--slot-ms" => o.slot_ms = Some(value("milliseconds")?.parse()?),
                "--max-peers" => o.max_peers = Some(value("a number")?.parse()?),
                "--follower" => o.follower = true,
                "--network" => o.network = Some(value("testnet or mainnet")?),
                other => return Err(format!("unknown option `{other}`\n\n{USAGE}").into()),
            }
        }
        Ok(o)
    }

    fn home(&self) -> Result<&Path> {
        Ok(self.home.as_deref().ok_or("say where: --home DIR")?)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn new_seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    OsRng.fill_bytes(&mut seed);
    seed
}

fn init(o: &Options) -> Result<ExitCode> {
    let home = o.home()?;
    let name = o
        .name
        .as_deref()
        .ok_or("give the validator a name: --name NAME")?;
    let height = o.key_height.unwrap_or(KEY_HEIGHT);
    crate::home::create_private_dir(&home.to_path_buf())?;
    let mut node_seed = new_seed();
    write_secret_durably(&home.join("node.seed"), &node_seed)?;
    let node = NodeKey::from_seed(&node_seed)?;
    zeroize::Zeroize::zeroize(&mut node_seed);
    let mut seed = new_seed();
    write_secret_durably(&home.join("validator.seed"), &seed)?;
    std::fs::write(home.join("validator.name"), format!("{name}\n{height}\n"))?;
    let (validator, announcement) = Validator::new(
        name,
        &seed,
        height,
        Behavior::Steady,
        match o.network.as_deref() {
            None => qwill_chain::Network::Testnet,
            Some(text) => {
                qwill_chain::Network::parse(text).ok_or("--network is testnet or mainnet")?
            }
        },
    )?;
    zeroize::Zeroize::zeroize(&mut seed);
    println!("node id:    {}", node.id());
    println!("validator:  {} ({name})", validator.address);
    println!();
    println!("For the genesis file (every founder's line goes in it):");
    println!("founder {}", hex::encode(&announcement));
    println!();
    println!(
        "Others reach this node as {}@HOST:7880. Keep {} private: its seeds sign for this validator.",
        node.id(),
        home.display()
    );
    Ok(ExitCode::SUCCESS)
}

/// The genesis file, and its `start` line taken out.
fn read_genesis(path: &Path) -> Result<(Genesis, u64)> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut start = None;
    let mut rest = String::new();
    for line in text.lines() {
        let words: Vec<&str> = line
            .split('#')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        if words.first() == Some(&"start") {
            let ms: u64 = words
                .get(1)
                .and_then(|w| w.parse().ok())
                .ok_or("`start` needs milliseconds since 1970")?;
            start = Some(ms);
        } else {
            rest.push_str(line);
            rest.push('\n');
        }
    }
    let start = start.ok_or("the genesis file needs a `start MILLISECONDS` line")?;
    Ok((Genesis::parse(&rest)?, start))
}

fn start(o: &Options) -> Result<ExitCode> {
    let home = o.home()?.to_path_buf();
    let (genesis, start_ms) = read_genesis(o.genesis.as_deref().ok_or("--genesis FILE")?)?;
    let chain = Chain::from_genesis(&genesis)?;
    let slot_ms = o.slot_ms.unwrap_or(SLOT_SECONDS * 1_000);
    let key = NodeKey::from_seed(&*read_seed(
        &home.join("node.seed"),
        "no node.seed here: run `qwill node init` first",
    )?)?;
    let wall = now_ms().saturating_sub(start_ms) / slot_ms.max(1);

    // The validator: where its keys stood, or fresh from its seed.
    let state_path = home.join("validator.state");
    let validator = if o.follower {
        None
    } else if let Ok(bytes) = std::fs::read(&state_path) {
        Some(Validator::from_saved(&bytes, wall + 1)?)
    } else if home.join("validator.seed").exists() {
        let seed = read_seed(&home.join("validator.seed"), "validator.seed")?;
        let about = std::fs::read_to_string(home.join("validator.name")).unwrap_or_default();
        let mut lines = about.lines();
        let name = lines.next().unwrap_or("validator").to_string();
        let height = lines
            .next()
            .and_then(|h| h.parse().ok())
            .unwrap_or(KEY_HEIGHT);
        Some(Validator::new(&name, &seed, height, Behavior::Steady, genesis.network)?.0)
    } else {
        None
    };

    let listen = o.listen.clone().unwrap_or_else(|| "0.0.0.0:7880".into());
    let mut engine = Engine::new(chain, validator, start_ms, slot_ms, o.advertise.clone());

    // Blocks already final here, checked again.
    let log_path = home.join("blocks.log");
    let mut restored = 0;
    if let Ok(text) = std::fs::read_to_string(&log_path) {
        for line in text.lines().filter(|l| !l.is_empty()) {
            let Ok(Message::Blocks(list)) = Message::decode(&hex::decode(line)?) else {
                return Err(format!("{} has a line that does not read", log_path.display()).into());
            };
            for c in list {
                engine.restore(c).map_err(|e| {
                    format!("{}: a stored block does not check: {e}", log_path.display())
                })?;
                restored += 1;
            }
        }
    }
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;

    println!("qwill node {}", key.id());
    match engine.validator() {
        Some(v) => println!("  validator {} ({})", v.address, v.name),
        None => println!("  following (not voting)"),
    }
    println!(
        "  chain {} · slot {} ms · {restored} blocks from disk · now slot {wall}",
        hex::encode(&engine.chain.chain_id().genesis),
        slot_ms
    );
    println!("  listening on {listen}");

    let handle = Handle {
        stop: Arc::new(AtomicBool::new(false)),
        peers: Arc::new(AtomicU64::new(0)),
    };
    let peers = handle.peers.clone();
    let config = Config {
        key,
        listen: Some(
            listen
                .parse()
                .map_err(|_| format!("`{listen}` is not an address"))?,
        ),
        advertise: o.advertise.clone(),
        peers: o.peers.clone(),
        max_peers: o.max_peers.unwrap_or(8),
    };
    let mut saved = Vec::new();
    run_node(
        engine,
        config,
        &handle,
        now_ms,
        |certified: &Certified, done| {
            let line = hex::encode(&Message::Blocks(vec![certified.clone()]).encode());
            let _ = writeln!(log, "{line}");
            let _ = log.flush();
            println!(
                "slot {:>6} final  {} tx  {}/{} votes  peers {}  {}",
                certified.block.slot,
                certified.block.txs.len(),
                done.voters.len(),
                done.voters.len() + done.absent.len(),
                peers.load(Ordering::Relaxed),
                &hex::encode(&done.block)[..12]
            );
        },
        |engine| {
            if let Some(v) = engine.validator() {
                let bytes = v.to_saved();
                if bytes != saved && write_private(&state_path, &bytes).is_ok() {
                    saved = bytes;
                }
            }
        },
    )?;
    Ok(ExitCode::SUCCESS)
}

/// Replaces a private file: a temporary one only the owner can read, then
/// renamed over the old.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&temp);
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open.open(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&temp, path)
}
