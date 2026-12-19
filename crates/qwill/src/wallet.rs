//! `qwill wallet`: a wallet whose key never leaves your machine.
//!
//!     qwill wallet new [--name NAME]               make a wallet
//!     qwill wallet address [--name NAME]           show its address
//!     qwill wallet balance [--name NAME]           ask the node what it holds
//!     qwill wallet faucet [--name NAME]            ask the testnet faucet for some coins
//!     qwill wallet send TO AMOUNT [--name NAME]    AMOUNT in whole coins, like 2.5
//!     qwill wallet list                            the wallets in $QWILL_HOME
//!
//! `balance`, `faucet` and `send` talk to a running node (`qwill devnet
//! --serve`): `--node http://127.0.0.1:7878` is the default.
//!
//! Dev notes:
//! - **This is the difference from the front end's wallets.** Those are
//!   devnet accounts whose key comes from their name, so the node signs for
//!   you. Here the 32-byte seed is random, lives in
//!   `$QWILL_HOME/wallets/NAME/seed.bin` (mode 0600), and the transaction is
//!   signed in this process. The node only receives the signed bytes
//!   (`POST /api/submit`) and checks them.
//! - **The network is always named by you**, `--network testnet` by default,
//!   and the node must say the same. A node cannot talk you into signing for
//!   the other network: a mainnet signature is valid on mainnet, so signing
//!   for it because a testnet node said so would be a way to lose coins.
//! - The seed file is NOT encrypted and there is no recovery phrase yet. Keep
//!   it to testnet money. Encryption and a phrase are the next steps for a
//!   wallet that holds anything real.
//! - The seed is made by the operating system's random source and written
//!   with `create_new`, so `new` can never overwrite an existing wallet.
//! - One request per connection, plain HTTP, `Connection: close`, with a
//!   timeout and a cap on the answer, to match the node (`node/http.rs`).

use crate::home::{create_private_dir, Home};
use crate::log::show_coins;
use crate::node::{self, parse_address, parse_coins};
use crate::{hex, Result};
use qwill_chain::{fee_cap, Body, ChainId, Coin, Network, Tx, Wallet};
use rand_core::{OsRng, RngCore};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::ExitCode;
use std::time::Duration;

// ── Settings ────────────────────────────────────────────────────────────
const DEFAULT_WALLET: &str = "default";
const SEED_FILE: &str = "seed.bin";
const SEED_LEN: usize = 32;
/// How long to wait on the node, and the most we read back.
const NODE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ANSWER: u64 = 4 * 1024 * 1024;

pub const USAGE: &str = "\
usage: qwill wallet new|address|balance|faucet|list [--name NAME]
       qwill wallet send TO AMOUNT [--name NAME]

  --name NAME      which wallet (default: default)
  --node URL       the node to talk to (default: http://127.0.0.1:7878)
  --network NAME   testnet (default) or mainnet; the node must be on it too

TO is a 0x address, or a name the node knows (alice, a front-end wallet).
The seed is stored unencrypted in $QWILL_HOME/wallets: testnet money only.
";

struct Options {
    command: String,
    positional: Vec<String>,
    name: String,
    node: String,
    network: Network,
}

pub fn run(args: &[String]) -> Result<ExitCode> {
    if args.iter().any(|a| a == "--help" || a == "-h") || args.is_empty() {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = parse(args)?;
    match options.command.as_str() {
        "new" => new(&options)?,
        "address" => println!("{}", load(&options)?.address),
        "list" => list()?,
        "balance" => balance(&options)?,
        "faucet" => faucet(&options)?,
        "send" => send(&options)?,
        other => return Err(format!("unknown wallet command `{other}`\n\n{USAGE}").into()),
    }
    Ok(ExitCode::SUCCESS)
}

fn parse(args: &[String]) -> Result<Options> {
    let mut options = Options {
        command: args[0].clone(),
        positional: Vec::new(),
        name: DEFAULT_WALLET.to_string(),
        node: format!("http://127.0.0.1:{}", node::DEFAULT_PORT),
        network: Network::Testnet,
    };
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        let mut value = |flag: &str| -> Result<String> {
            rest.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value").into())
        };
        match arg.as_str() {
            "--name" => options.name = value("--name")?,
            "--node" => options.node = value("--node")?,
            "--network" => {
                let text = value("--network")?;
                options.network = Network::parse(&text)
                    .ok_or_else(|| format!("--network must be testnet or mainnet, not `{text}`"))?;
            }
            flag if flag.starts_with("--") => return Err(format!("unknown option `{flag}`").into()),
            _ => options.positional.push(arg.clone()),
        }
    }
    Ok(options)
}

// ── The wallet on disk ──────────────────────────────────────────────────
fn new(options: &Options) -> Result<()> {
    let home = Home::locate()?;
    let _lock = home.lock()?;
    let dir = home.wallet_dir(&options.name)?;
    let file = dir.join(SEED_FILE);
    if file.exists() {
        return Err(format!(
            "wallet `{}` already exists; pick another --name (a wallet is never overwritten)",
            options.name
        )
        .into());
    }
    create_private_dir(&dir)?;
    let mut seed = [0u8; SEED_LEN];
    OsRng
        .try_fill_bytes(&mut seed)
        .map_err(|_| "the system could not give random bytes")?;
    crate::home::write_secret_durably(&file, &seed)?;
    let wallet = Wallet::new(&options.name, &seed)?;
    println!("wallet `{}` made", options.name);
    println!("address: {}", wallet.address);
    println!(
        "seed:    {} (not encrypted; testnet money only)",
        file.display()
    );
    Ok(())
}

fn load(options: &Options) -> Result<Wallet> {
    load_wallet(&options.name)
}

/// The wallet called `name` from `$QWILL_HOME/wallets` (`qwill contract` too).
pub(crate) fn load_wallet(name: &str) -> Result<Wallet> {
    let home = Home::locate()?;
    let file = home.wallet_dir(name)?.join(SEED_FILE);
    let seed = crate::home::read_seed(
        &file,
        &format!("no wallet called `{name}`; make one with `qwill wallet new --name {name}`"),
    )?;
    Ok(Wallet::new(name, &seed)?)
}

fn list() -> Result<()> {
    let home = Home::locate()?;
    let dir = home.wallet_dir(DEFAULT_WALLET)?;
    let root = dir.parent().ok_or("no wallets folder")?;
    let mut names: Vec<String> = fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().join(SEED_FILE).is_file())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    if names.is_empty() {
        println!("no wallets yet; make one with `qwill wallet new`");
    }
    for name in names {
        let options = Options {
            command: String::new(),
            positional: Vec::new(),
            name: name.clone(),
            node: String::new(),
            network: Network::Testnet,
        };
        println!("{name:<16} {}", load(&options)?.address);
    }
    Ok(())
}

// ── Talking to the node ─────────────────────────────────────────────────
/// `http://127.0.0.1:7878` becomes `127.0.0.1:7878`.
fn node_address(url: &str) -> Result<String> {
    let rest = url.strip_prefix("http://").ok_or(
        "--node must look like http://127.0.0.1:7878 (the node speaks plain HTTP, on this machine)",
    )?;
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains('/') || !rest.contains(':') {
        return Err("--node must be http://HOST:PORT".into());
    }
    Ok(rest.to_string())
}

/// One request, one answer: `(status, body)`.
fn ask(node: &str, method: &str, target: &str, body: &[u8]) -> Result<(u16, String)> {
    let address = node_address(node)?;
    let mut stream = TcpStream::connect(&address).map_err(|_| {
        format!("no node answering at {node}; start one with `qwill devnet --serve`")
    })?;
    stream.set_read_timeout(Some(NODE_TIMEOUT))?;
    stream.set_write_timeout(Some(NODE_TIMEOUT))?;
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: {address}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    let mut raw = Vec::new();
    stream.take(MAX_ANSWER).read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("the node's answer was cut short")?;
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or("the node's answer had no status")?;
    Ok((status, body.to_string()))
}

/// A GET whose answer is bytes (a snapshot), up to `limit` of them.
pub(crate) fn fetch_bytes(node: &str, target: &str, limit: u64) -> Result<Vec<u8>> {
    let address = node_address(node)?;
    let mut stream = TcpStream::connect(&address).map_err(|_| {
        format!("no node answering at {node}; start one with `qwill devnet --serve`")
    })?;
    stream.set_read_timeout(Some(NODE_TIMEOUT * 6))?;
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = Vec::new();
    stream.take(limit).read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the node's answer was cut short")?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or("the node's answer had no status")?;
    let body = raw[split + 4..].to_vec();
    if status != 200 {
        return Err(format!(
            "the node answered {status}: {}",
            String::from_utf8_lossy(&body)
        )
        .into());
    }
    let length = head
        .lines()
        .find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .ok_or("the node's answer has no length")?;
    if body.len() != length {
        return Err("the download was cut short".into());
    }
    Ok(body)
}

/// Asks, and turns a refusal into its own explanation.
pub(crate) fn ask_ok(node: &str, method: &str, target: &str, body: &[u8]) -> Result<String> {
    let (status, text) = ask(node, method, target, body)?;
    if status == 200 {
        return Ok(text);
    }
    Err(field(&text, "error")
        .unwrap_or_else(|| format!("the node answered {status}: {text}"))
        .into())
}

/// The value of `"key":` in the node's flat JSON, as text. Enough for the
/// few answers a wallet needs; nothing here parses arbitrary JSON.
pub(crate) fn field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":");
    let rest = &json[json.find(&needle)? + needle.len()..];
    if let Some(quoted) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = quoted.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => out.push(chars.next()?),
                c => out.push(c),
            }
        }
        None
    } else {
        Some(rest.split([',', '}']).next()?.trim().to_string())
    }
}

/// What the node says about an address (or a name it knows).
pub(crate) struct Account {
    pub(crate) network: String,
    /// The node's genesis id: with the network, the chain we sign for.
    pub(crate) genesis: [u8; 32],
    pub(crate) address: String,
    pub(crate) balance: u128,
    pub(crate) nonce: u64,
}

impl Account {
    /// The chain to sign for: `network` (already checked against the node's)
    /// and the node's genesis.
    pub(crate) fn chain(&self, network: Network) -> ChainId {
        ChainId::new(network, self.genesis)
    }
}

fn account(options: &Options, who: &str) -> Result<Account> {
    account_at(&options.node, who)
}

/// What the node at `node` says about an address or a name.
pub(crate) fn account_at(node: &str, who: &str) -> Result<Account> {
    let safe = who
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !safe {
        return Err(format!("`{who}` is not an address or a name").into());
    }
    let text = ask_ok(node, "GET", &format!("/api/account?address={who}"), &[])?;
    let number = |key: &str| -> Result<u128> {
        field(&text, key)
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| format!("the node's answer had no `{key}`").into())
    };
    Ok(Account {
        network: field(&text, "network").ok_or("the node did not say which network it is on")?,
        genesis: field(&text, "chain")
            .and_then(|hex| crate::hex::decode(&hex).ok())
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or("the node did not say which chain it is (an older node?)")?,
        address: field(&text, "address").ok_or("the node's answer had no address")?,
        balance: number("balance")?,
        nonce: u64::try_from(number("nonce")?)?,
    })
}

/// Refuses to go on if the node is not on the network you asked for.
fn same_network(options: &Options, account: &Account) -> Result<()> {
    if account.network == options.network.name() {
        return Ok(());
    }
    Err(format!(
        "the node is on the {}, but you asked for the {} (--network). Nothing was signed.",
        account.network,
        options.network.name()
    )
    .into())
}

// ── Commands that use the node ──────────────────────────────────────────
fn balance(options: &Options) -> Result<()> {
    let wallet = load(options)?;
    let me = account(options, &wallet.address.to_string())?;
    same_network(options, &me)?;
    println!("wallet `{}` on the {}", options.name, me.network);
    println!("address: {}", me.address);
    println!("{} {}", show_coins(me.balance), Coin::Native.symbol());
    println!("{} transactions sent", me.nonce);
    Ok(())
}

fn faucet(options: &Options) -> Result<()> {
    let wallet = load(options)?;
    let me = account(options, &wallet.address.to_string())?;
    same_network(options, &me)?;
    let reply = ask_ok(
        &options.node,
        "POST",
        &format!("/api/faucet?to={}", wallet.address),
        &[],
    )?;
    println!(
        "{}",
        field(&reply, "message").unwrap_or_else(|| "the faucet is paying".into())
    );
    println!("it arrives in the next block: check with `qwill wallet balance`");
    Ok(())
}

fn send(options: &Options) -> Result<()> {
    let [to, amount] = options.positional.as_slice() else {
        return Err(format!("send needs TO and AMOUNT\n\n{USAGE}").into());
    };
    let amount = parse_coins(amount)?;
    let mut wallet = load(options)?;
    let me = account(options, &wallet.address.to_string())?;
    same_network(options, &me)?;

    // A 0x address is used as it is; a name is looked up by the node.
    let to = match to.strip_prefix("0x") {
        Some(digits) => parse_address(digits)?,
        None => parse_address(
            account(options, to)?
                .address
                .strip_prefix("0x")
                .ok_or("the node gave an address without 0x")?,
        )?,
    };
    let body = Body::Transfer {
        coin: Coin::Native,
        to,
        amount,
    };
    let (need, have) = (fee_cap(&body).saturating_add(amount), me.balance);
    if have < need {
        let symbol = Coin::Native.symbol();
        return Err(format!(
            "this wallet holds {} {symbol} and this transfer needs up to {} {symbol} \
             (the amount plus the most the fee can be); get some from the faucet first",
            show_coins(have),
            show_coins(need)
        )
        .into());
    }

    let signed = wallet.sign_tx(me.chain(options.network), me.nonce, body)?;
    let bytes = Tx::Signed(signed).encode();
    let reply = ask_ok(
        &options.node,
        "POST",
        "/api/submit",
        hex::encode(&bytes).as_bytes(),
    )?;
    let shown = format!("{} {}", show_coins(amount), Coin::Native.symbol());
    println!("sent {shown} to {to}");
    println!("{}", field(&reply, "message").unwrap_or_default());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_node_address_is_taken_from_the_url() {
        assert_eq!(
            node_address("http://127.0.0.1:7878").unwrap(),
            "127.0.0.1:7878"
        );
        assert_eq!(node_address("http://localhost:9/").unwrap(), "localhost:9");
        for bad in [
            "127.0.0.1:7878",
            "https://127.0.0.1:7878",
            "http://",
            "http://host",
            "http://h:1/x",
        ] {
            assert!(node_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fields_are_read_from_flat_json() {
        let json =
            r#"{"ok":true,"network":"testnet","nonce":7,"error":"say \"no\"","balance":"1000"}"#;
        assert_eq!(field(json, "network").as_deref(), Some("testnet"));
        assert_eq!(field(json, "nonce").as_deref(), Some("7"));
        assert_eq!(field(json, "balance").as_deref(), Some("1000"));
        assert_eq!(field(json, "error").as_deref(), Some("say \"no\""));
        assert_eq!(field(json, "missing"), None);
    }

    #[test]
    fn wallet_names_cannot_climb_out_of_the_folder() {
        let home = Home::locate().expect("home");
        for bad in ["", "..", "a/b", "a b", "x.y", "this-name-is-way-too-long"] {
            assert!(home.wallet_dir(bad).is_err(), "`{bad}`");
        }
        assert!(home.wallet_dir("mina_2-b").is_ok());
    }
}
