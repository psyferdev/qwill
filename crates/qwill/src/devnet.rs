//! `qwill devnet`: start a devnet and watch it run.
//!
//!     qwill devnet                      # 4 validators, 40 slots
//!     qwill devnet --slots 0            # run until you press Ctrl-C
//!     qwill devnet --validators 7 --quiet
//!     qwill devnet --steady --pace 0    # nobody flaky, as fast as possible
//!
//! Everything runs in this one process: the validators, their one-time vote
//! keys, the chain, the demo token. No setup, no files. See `log.rs` for what
//! the output means.
//!
//! Dev notes:
//! - This file only reads the command line, drives the loop, and prints. The
//!   chain logic is in `qwill-chain` (`devnet.rs`), the formatting in
//!   `log.rs`.
//! - `--pace` is a sleep between slots so you can watch. Tests use
//!   `--pace 0`.
//! - Output goes through `emit`, which stops quietly if the reader goes away
//!   (`qwill devnet | head` should not print a panic).

use crate::log::{Log, Row, Style};
use crate::node;
use crate::Result;
use qwill_chain::{
    Config, Devnet, Network, SlotResult, MAX_KEY_HEIGHT, MIN_KEY_HEIGHT, UNBOND_EPOCHS,
};
use std::io::Write;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

// ── Settings ────────────────────────────────────────────────────────────
const DEFAULT_SLOTS: u64 = 40;
const DEFAULT_VALIDATORS: usize = 4;
/// Fewer than four validators cannot lose one and still finalize.
const MIN_VALIDATORS: usize = 4;
const MAX_VALIDATORS: usize = 10;
const DEFAULT_PACE_MS: u64 = 300;

pub const USAGE: &str = "\
qwill devnet [options]       start a devnet and watch it

  --slots N          how many slots to play (default 40; 0 = until Ctrl-C)
  --validators N     4 to 10 (default 4)
  --pace MS          wait this long between slots (default 300; 0 = fast)
  --key-height H     each vote key lasts 2^H slots, 5 to 10 (default 5)
  --steady           nobody is flaky (by default the last validator is)
  --unbond-epochs N   epochs a leaving seat's bond stays locked (default is 3 days;
                     try 0 or 1 to watch a leave finish)
  --network NAME     testnet (default) or mainnet. The testnet has a faucet and play
                     money. `mainnet` is a REHEARSAL of the real rules (exactly
                     100,000,000 QWL at genesis, no faucet) on this one machine, with public
                     keys: it shows how mainnet will work, it is not mainnet.
  --quiet            only slot lines, key changes and skips
  --serve            also open a web front end on this computer (see --port)
  --port N           port for --serve (default 7878; 0 picks a free one)
  --data DIR         with --serve: keep the chain in DIR (DIR/journal.log) and pick
                     up where it left off next time. The journal's settings win
                     over the ones given here.
  --snapshot-every N with --serve: save the whole state every N slots (default 1,000),
                     so a restart replays only the journal after it; also what
                     GET /api/snapshot serves (`qwill snapshot fetch`)

Public node (see docs/deploy.md):
  --public           serve a chain other people use: the node signs for nobody
                     (no devnet wallets, no sending as validators, no pausing),
                     only takes transactions signed by the sender's own wallet,
                     and makes its validators' keys from DIR/secret.key. Needs
                     --data. Slots default to the real 4 seconds.
  --host NAME        also answer to this name (the domain your HTTPS proxy uses);
                     repeat for more
  --allow-origin URL let this website use the node from a browser (CORS), e.g.
                     https://qwill.vercel.app; repeat for more
  --public-url URL   how the world reaches the node, e.g. https://node.example.org
  --listen ADDR      listen on this address (default 127.0.0.1; keep it behind a
                     proxy and leave it, or 0.0.0.0 to answer directly)
  --trust-proxy      take the visitor's address from X-Forwarded-For (only with
                     your own proxy in front: it limits the faucet per visitor).
                     The proxy must send one X-Forwarded-For line with the
                     visitor's address last, and limit connections per client

Media (pictures and video; see docs/devs/07-media-and-ipfs.md):
  --ipfs URL         an IPFS node's RPC address (http://127.0.0.1:5001): files up
                     to 1 MiB are pinned there too, and the node keeps no copy
  --ipfs-keep        with --ipfs: keep our own copy of those files as well
  --ipfs-gateway URL a public IPFS gateway pages may fall back to, e.g.
                     https://ipfs.io
";

struct Options {
    slots: u64,
    validators: usize,
    pace: Duration,
    key_height: u8,
    unbond_epochs: u64,
    network: Network,
    steady: bool,
    quiet: bool,
    /// Run the web front end too (`--serve`), on `port`.
    serve: bool,
    port: u16,
    /// Whether `--slots` was given (serving defaults to "keep going").
    slots_given: bool,
    /// Keep the chain here between runs (`--data`, needs `--serve`).
    data: Option<std::path::PathBuf>,
    /// Run as a public node (`--public`): see `node::http::Access`.
    public: bool,
    hosts: Vec<String>,
    origins: Vec<String>,
    public_url: Option<String>,
    listen: std::net::IpAddr,
    trust_proxy: bool,
    ipfs: Option<String>,
    ipfs_keep: bool,
    ipfs_gateway: Option<String>,
    /// Whether `--pace` was given (a public node defaults to the real slot time).
    pace_given: bool,
    /// Whether `--key-height` was given (a public node defaults to the longest).
    key_height_given: bool,
    /// Slots between snapshots (`--snapshot-every`).
    snapshot_every: Option<u64>,
}

pub fn run(args: &[String]) -> Result<ExitCode> {
    let Some(options) = parse(args)? else {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    };

    let config = Config {
        validators: options.validators,
        key_height: options.key_height,
        flaky: !options.steady && !options.public,
        // Demo transfers between the validators are for watching a devnet
        // locally; a public chain only carries what people send.
        traffic: !options.public,
        unbond_epochs: options.unbond_epochs,
        network: options.network,
        ..Config::default()
    };
    if options.serve {
        return node::serve(
            &config,
            node::Options {
                port: options.port,
                pace_ms: u64::try_from(options.pace.as_millis()).unwrap_or(u64::MAX),
                limit: (options.slots_given && options.slots > 0).then_some(options.slots),
                quiet: options.quiet,
                data: options.data.clone(),
                snapshot_every: options.snapshot_every,
                listen: options.listen,
                access: node::Access {
                    public: options.public,
                    hosts: options.hosts.clone(),
                    origins: options.origins.clone(),
                    public_url: options.public_url.clone(),
                    trust_proxy: options.trust_proxy,
                    ipfs_gateway: options.ipfs_gateway.clone(),
                },
                media: node::MediaSettings {
                    ipfs: options.ipfs.clone(),
                    keep_local: options.ipfs_keep,
                },
            },
        );
    }
    let mut net = Devnet::new(&config)?;
    let accounts = net.accounts();

    let mut log = Log::new(Style::detect(), options.quiet).for_network(options.network);
    for (name, address) in &accounts {
        log.name(*address, name);
    }

    if !emit(&log.banner(&config, &accounts)) {
        return Ok(ExitCode::SUCCESS);
    }

    let (mut played, mut finalized) = (0u64, 0u64);
    // Coins the slots created, counted as they are paid (the founders' bonds
    // and the testnet faucet's stock are made at genesis, not by slots).
    let mut created = 0u128;
    while options.slots == 0 || played < options.slots {
        let report = net.step();
        played += 1;
        if let SlotResult::Finalized(done) = &report.result {
            finalized += 1;
            created += done.rewards.iter().map(|r| r.amount).sum::<u128>();
        }
        if !emit(&log.slot(&report)) {
            return Ok(ExitCode::SUCCESS);
        }
        if options.slots == 0 || played < options.slots {
            sleep(options.pace);
        }
    }

    let bonded = net.chain().seats.bonded();
    let rows: Vec<Row> = accounts
        .iter()
        .map(|(name, address)| {
            let utility = net
                .chain()
                .utility()
                .get(address)
                .cloned()
                .unwrap_or_default();
            Row {
                name: name.clone(),
                votes: utility.votes,
                proposals: utility.proposals,
                missed: utility.missed_votes + utility.missed_turns,
                points: utility.points,
                earned: utility.earned,
                fees: utility.earned_fees,
            }
        })
        .collect();
    emit(&log.summary(played, finalized, created, bonded, &rows));
    Ok(ExitCode::SUCCESS)
}

/// Prints a block of text. `false` means stdout is gone (a closed pipe).
pub(crate) fn emit(text: &str) -> bool {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}").and_then(|()| out.flush()).is_ok()
}

/// `None` means "show the usage text".
fn parse(args: &[String]) -> Result<Option<Options>> {
    let mut options = Options {
        slots: DEFAULT_SLOTS,
        validators: DEFAULT_VALIDATORS,
        pace: Duration::from_millis(DEFAULT_PACE_MS),
        key_height: 5,
        unbond_epochs: UNBOND_EPOCHS,
        network: Network::Testnet,
        steady: false,
        quiet: false,
        serve: false,
        port: node::DEFAULT_PORT,
        slots_given: false,
        data: None,
        public: false,
        hosts: Vec::new(),
        origins: Vec::new(),
        public_url: None,
        listen: std::net::IpAddr::from([127, 0, 0, 1]),
        trust_proxy: false,
        ipfs: None,
        ipfs_keep: false,
        ipfs_gateway: None,
        pace_given: false,
        key_height_given: false,
        snapshot_every: None,
    };

    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = |what: &str| -> Result<String> {
            Ok(args
                .next()
                .ok_or_else(|| format!("{arg} needs a number ({what})"))?
                .clone())
        };
        match arg.as_str() {
            "--slots" => {
                options.slots = value("slots to play")?.parse()?;
                options.slots_given = true;
            }
            "--serve" => options.serve = true,
            "--port" => options.port = value("0 picks a free port")?.parse()?,
            "--validators" => options.validators = value("4 to 10")?.parse()?,
            "--pace" => {
                options.pace = Duration::from_millis(value("milliseconds")?.parse()?);
                options.pace_given = true;
            }
            "--key-height" => {
                options.key_height = value("5 to 10")?.parse()?;
                options.key_height_given = true;
            }
            "--unbond-epochs" => options.unbond_epochs = value("epochs, 0 for instant")?.parse()?,
            "--snapshot-every" => {
                let every: u64 = value("slots")?.parse()?;
                if every == 0 {
                    return Err("--snapshot-every needs at least 1 slot".into());
                }
                options.snapshot_every = Some(every);
            }
            "--network" => {
                let name = args.next().ok_or("--network needs testnet or mainnet")?;
                options.network = Network::parse(name)
                    .ok_or_else(|| format!("--network must be testnet or mainnet, not `{name}`"))?;
            }
            "--steady" => options.steady = true,
            "--data" => options.data = Some(value("a directory")?.into()),
            "--public" => options.public = true,
            "--host" => options
                .hosts
                .push(value("a host name, such as node.example.org")?.to_ascii_lowercase()),
            "--allow-origin" => {
                let origin = value("a site, such as https://qwill.example.org")?
                    .trim_end_matches('/')
                    .to_string();
                let bare = origin.split_once("://").is_some_and(|(scheme, rest)| {
                    (scheme == "https" || scheme == "http")
                        && !rest.is_empty()
                        && !rest.contains('/')
                });
                if !bare {
                    return Err(format!("--allow-origin takes a site like https://qwill.example.org, not `{origin}`").into());
                }
                options.origins.push(origin);
            }
            "--public-url" => {
                let url = value("https://node.example.org")?
                    .trim_end_matches('/')
                    .to_string();
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    return Err(format!(
                        "--public-url takes https://node.example.org, not `{url}`"
                    )
                    .into());
                }
                options.public_url = Some(url);
            }
            "--listen" => {
                options.listen = value("an address, such as 0.0.0.0")?
                    .parse()
                    .map_err(|_| "--listen takes an IP address, such as 127.0.0.1 or 0.0.0.0")?;
            }
            "--trust-proxy" => options.trust_proxy = true,
            "--ipfs" => {
                let url = value("an IPFS RPC address, such as http://127.0.0.1:5001")?;
                if !url.starts_with("http://") {
                    return Err(format!("--ipfs takes http://HOST:PORT (the IPFS node's RPC, which is local), not `{url}`").into());
                }
                options.ipfs = Some(url.trim_end_matches('/').to_string());
            }
            "--ipfs-keep" => options.ipfs_keep = true,
            "--ipfs-gateway" => {
                let url = value("a gateway, such as https://ipfs.io")?
                    .trim_end_matches('/')
                    .to_string();
                if !(url.starts_with("https://") || url.starts_with("http://"))
                    || url.contains(['\'', ';', ' '])
                {
                    return Err(format!(
                        "--ipfs-gateway takes a site like https://ipfs.io, not `{url}`"
                    )
                    .into());
                }
                options.ipfs_gateway = Some(url);
            }
            "--quiet" => options.quiet = true,
            "--help" | "-h" => return Ok(None),
            other => return Err(format!("devnet: unknown option `{other}`\n\n{USAGE}").into()),
        }
    }

    if !(MIN_VALIDATORS..=MAX_VALIDATORS).contains(&options.validators) {
        return Err(
            format!("--validators must be between {MIN_VALIDATORS} and {MAX_VALIDATORS}").into(),
        );
    }
    if !(MIN_KEY_HEIGHT..=MAX_KEY_HEIGHT).contains(&options.key_height) {
        return Err(
            format!("--key-height must be between {MIN_KEY_HEIGHT} and {MAX_KEY_HEIGHT}").into(),
        );
    }
    if options.public {
        options.serve = true;
        if options.data.is_none() {
            return Err("--public needs --data DIR: a public chain must survive a restart".into());
        }
        if !options.pace_given {
            options.pace = Duration::from_secs(qwill_chain::SLOT_SECONDS);
        }
        // Vote keys that last 1,024 slots (about 68 minutes at 4 s) rather
        // than the devnet's 32, which exist to show rotation quickly.
        if !options.key_height_given {
            options.key_height = MAX_KEY_HEIGHT;
        }
    } else if !options.hosts.is_empty() || !options.origins.is_empty() || options.trust_proxy {
        return Err(
            "--host, --allow-origin and --trust-proxy are for a public node; add --public".into(),
        );
    }
    if !options.listen.is_loopback() && !options.public {
        return Err("only a --public node listens beyond this computer: it is the only kind that signs for nobody".into());
    }
    if options.data.is_some() && !options.serve {
        return Err("--data keeps a served chain; add --serve".into());
    }
    Ok(Some(options))
}
