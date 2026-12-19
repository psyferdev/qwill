//! `qwill contract`: write, build, deploy and use contracts from the terminal.
//!
//! ```text
//!   qwill contract new NAME            a contract crate to start from (the tip jar)
//!   qwill contract build [DIR]         compile it for the VM (RV64IM), check it, show its ABI
//!   qwill contract abi FILE            the ABI manifest inside a built contract
//!   qwill contract deploy FILE [ARGS..]   put it on the chain (ARGS: its #[init])
//!   qwill contract info CONTRACT          what a contract is: code, coins, methods
//!   qwill contract read CONTRACT METHOD [ARGS..]  run a method, keep nothing (free)
//!   qwill contract call CONTRACT METHOD [ARGS..] [--pay AMOUNT]
//!   qwill contract logs CONTRACT [EVENT]  its events, decoded with its ABI
//!   qwill contract publish CONTRACT [DIR] put its source on the chain (after
//!                                         checking it rebuilds to the code)
//!   qwill contract verify CONTRACT [--attest]  rebuild a published source here
//! ```
//!
//! Arguments are encoded from the contract's ABI manifest (the `#[contract]` macro
//! writes it; see `docs/devs/03-write-a-contract.md`): `METHOD` is a name or an
//! id, and each argument is written as text for its type (an address can be
//! a name the node knows; an amount can be `2.5qwl`; bytes can be `0x..`).
//!
//! Dev notes:
//! - Signing happens here, with a wallet from `qwill wallet`; the node only
//!   checks and runs. `call` asks the node for a quote first (which runs the
//!   call, so a call that would fail is never signed) and signs the same
//!   body itself, never bytes the node sent.
//! - This is the one place in the CLI that parses arbitrary JSON (ABI
//!   manifests), so it uses `serde_json`.

use crate::log::show_coins;
use crate::node::{parse_address, parse_coins, DEFAULT_PORT};
use crate::wallet::{account_at, ask_ok, field, load_wallet};
use crate::{hex, Result};
use qwill_chain::{contract_address, program_code_hash, Body, Coin, Network, Tx};
use qwill_contracts::{Address, Reader, Writer};
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

pub const USAGE: &str = "\
usage: qwill contract new NAME [--dir DIR]
       qwill contract build [DIR]
       qwill contract abi FILE
       qwill contract deploy FILE [ARGS..] [--salt N] [--gas N]
       qwill contract info CONTRACT
       qwill contract read CONTRACT METHOD [ARGS..]
       qwill contract call CONTRACT METHOD [ARGS..] [--pay AMOUNT]
       qwill contract logs CONTRACT [EVENT]
       qwill contract publish CONTRACT [DIR]
       qwill contract verify CONTRACT [--source N] [--attest] [--dir DIR]

  --name NAME      the wallet that signs (default: default)
  --node URL       the node (default: http://127.0.0.1:7878)
  --network NAME   testnet (default) or mainnet
  --no-wait        do not wait for the transaction to land
  --attest         verify: sign your result onto the chain (Sources contract)
  --source N       verify: which published source (default: the newest)
  --dir DIR        verify: where to unpack and build (default: a temp folder)

publish checks that DIR builds to the deployed code, then stores its source on
the chain. verify rebuilds it on this computer with the pinned toolchain and
compares; building runs the crate's own build scripts, so use a container for
source you don't trust.

CONTRACT is a 0x address. METHOD is a name or an id from the contract's ABI.
Arguments follow the method's types: u8, u64, bool (true/false), amount
(smallest units, or 2.5qwl), address (0x.. or a name), string, bytes (0x..
or text), hash (0x + 64 hex digits).
";

pub const RUNTIME_USAGE: &str = "\
usage: qwill runtime info
       qwill runtime propose FILE
       qwill runtime approve HASH

  --name NAME      the wallet that signs (default: default)
  --node URL       the node (default: http://127.0.0.1:7878)
  --network NAME   testnet (default) or mainnet
  --no-wait        do not wait for the transaction to land

The runtime is the chain's rules for fees, transfers and rewards: an RV64IM
program in chain state. A validator with a live vote key proposes a new one
(build it with runtime/build.sh); it must pass a smoke test. Once more than
two thirds of the validators with live vote keys approve, it
takes over at the start of an epoch at least one epoch later. HASH is the
proposal's 0x hash, as `qwill runtime info` shows it.
";

/// How long `deploy` and `call` wait for the block.
const WAIT: Duration = Duration::from_secs(40);
/// Gas for a deploy's setup call when nobody says.
const DEPLOY_GAS: u64 = 1_000_000;

struct Options {
    command: String,
    positional: Vec<String>,
    name: String,
    node: String,
    network: Network,
    salt: u64,
    gas: Option<u64>,
    /// Coins to send with a call (smallest units).
    pay: u128,
    dir: Option<PathBuf>,
    wait: bool,
    /// `verify`: which published source (default: the newest).
    source: Option<u64>,
    /// `verify`: put the result on the chain.
    attest: bool,
}

pub fn run(args: &[String]) -> Result<ExitCode> {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = parse(args)?;
    match options.command.as_str() {
        "new" => new(&options)?,
        "build" => build(&options)?,
        "abi" => show_abi(&options)?,
        "deploy" => deploy(&options)?,
        "info" => info(&options)?,
        "read" => read(&options)?,
        "call" => call(&options)?,
        "logs" => logs(&options)?,
        "publish" => publish(&options)?,
        "verify" => verify(&options)?,
        other => return Err(format!("unknown contract command `{other}`\n\n{USAGE}").into()),
    }
    Ok(ExitCode::SUCCESS)
}

/// `qwill runtime ...`: look at and vote on the chain's runtime.
pub fn run_runtime(args: &[String]) -> Result<ExitCode> {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{RUNTIME_USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = parse(args)?;
    match options.command.as_str() {
        "info" => runtime_info(&options)?,
        "propose" => {
            let file = options.positional.first().ok_or("propose needs FILE")?;
            let code = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let runtime = qwill_chain::Runtime::load(&code)
                .map_err(|why| format!("the chain would refuse this runtime: {why}"))?;
            println!(
                "proposing runtime version {} ({} bytes), hash 0x{}",
                runtime.version(),
                code.len(),
                hex::encode(&runtime.hash())
            );
            send_runtime_tx(&options, Body::ProposeRuntime { code })?;
        }
        "approve" => {
            let text = options.positional.first().ok_or("approve needs HASH")?;
            let bytes = hex::decode(text.trim_start_matches("0x"))
                .ok()
                .filter(|b| b.len() == 32)
                .ok_or("HASH is 0x followed by 64 hex digits")?;
            let hash: [u8; 32] = bytes.try_into().expect("32 bytes");
            send_runtime_tx(&options, Body::ApproveRuntime { hash })?;
        }
        other => {
            return Err(format!("unknown runtime command `{other}`\n\n{RUNTIME_USAGE}").into())
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn runtime_info(options: &Options) -> Result<()> {
    let text = ask_ok(&options.node, "GET", "/api/runtime", &[])?;
    let info: Json = serde_json::from_str(&text).map_err(|e| format!("bad reply: {e}"))?;
    println!(
        "runtime version {} ({} bytes)\n  hash 0x{}",
        info["version"],
        info["bytes"],
        info["hash"].as_str().unwrap_or("?")
    );
    match &info["open"] {
        Json::Null => println!("no upgrade proposal is open"),
        open => {
            let approvals = open["approvals"].as_array().map_or(0, Vec::len);
            println!(
                "proposal: version {} by {}, hash 0x{}\n  {} of {} approvals needed",
                open["version"],
                open["proposer"].as_str().unwrap_or("?"),
                open["hash"].as_str().unwrap_or("?"),
                approvals,
                open["needed"]
            );
            if let Some(at) = open["activates_at"].as_u64() {
                println!("  approved: takes over at slot {at}");
            }
        }
    }
    for past in info["history"].as_array().into_iter().flatten() {
        println!(
            "upgraded to version {} at slot {}",
            past["version"], past["slot"]
        );
    }
    Ok(())
}

fn send_runtime_tx(options: &Options, body: Body) -> Result<()> {
    let mut wallet = load_wallet(&options.name)?;
    let me = account_at(&options.node, &wallet.address.to_string())?;
    same_network(options, &me.network)?;
    let fee = qwill_chain::fee_cap(&body);
    let signed = wallet.sign_tx(me.chain(options.network), me.nonce, body)?;
    let tx = Tx::Signed(signed);
    ask_ok(
        &options.node,
        "POST",
        "/api/submit",
        hex::encode(&tx.encode()).as_bytes(),
    )?;
    println!(
        "sent (at most {} {} in fees)",
        show_coins(fee),
        Coin::Native.symbol()
    );
    if options.wait {
        wait_for(options, &tx)?;
    }
    Ok(())
}

fn parse(args: &[String]) -> Result<Options> {
    let mut options = Options {
        command: args[0].clone(),
        positional: Vec::new(),
        name: "default".to_string(),
        node: format!("http://127.0.0.1:{DEFAULT_PORT}"),
        network: Network::Testnet,
        salt: 0,
        gas: None,
        pay: 0,
        dir: None,
        wait: true,
        source: None,
        attest: false,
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
            "--salt" => {
                options.salt = value("--salt")?
                    .parse()
                    .map_err(|_| "--salt is a whole number")?
            }
            "--gas" => {
                options.gas = Some(
                    value("--gas")?
                        .parse()
                        .map_err(|_| "--gas is a whole number")?,
                )
            }
            "--pay" => options.pay = parse_coins(&value("--pay")?)?,
            "--dir" => options.dir = Some(PathBuf::from(value("--dir")?)),
            "--no-wait" => options.wait = false,
            "--attest" => options.attest = true,
            "--source" => {
                options.source = Some(
                    value("--source")?
                        .parse()
                        .map_err(|_| "--source is a whole number")?,
                )
            }
            flag if flag.starts_with("--") => return Err(format!("unknown option `{flag}`").into()),
            _ => options.positional.push(arg.clone()),
        }
    }
    Ok(options)
}

// ── new and build ───────────────────────────────────────────────────────

/// The tip jar is the template: a complete, small, working contract.
const TEMPLATE_LIB: &str = include_str!("../../../guests/tip-jar/src/lib.rs");
const TEMPLATE_MAIN: &str = include_str!("../../../guests/tip-jar/src/main.rs");
const TEMPLATE_CARGO_CONFIG: &str = include_str!("../../../guests/tip-jar/.cargo/config.toml");
const TEMPLATE_TOOLCHAIN: &str = include_str!("../../../guests/tip-jar/rust-toolchain.toml");

/// The VM's target, and where cargo puts a release build for it.
const TARGET: &str = "riscv64im-unknown-none-elf";

fn new(options: &Options) -> Result<()> {
    let [name] = options.positional.as_slice() else {
        return Err(format!("new needs a NAME\n\n{USAGE}").into());
    };
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        || name.starts_with('-')
    {
        return Err(
            "a contract's name is lowercase letters, digits and -, like `fruit-market`".into(),
        );
    }
    let dir = options.dir.clone().unwrap_or_else(|| PathBuf::from(name));
    if dir.exists() {
        return Err(format!("{} already exists; nothing was written", dir.display()).into());
    }
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sdk");
    let sdk = sdk.canonicalize().unwrap_or(sdk);
    std::fs::create_dir_all(dir.join("src"))?;
    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [dependencies]\nqwill-sdk = {{ path = \"{}\" }}\n\n\
             # Its own workspace: it builds for the VM (see .cargo/config.toml),\n\
             # not for this computer.\n[workspace]\n\n\
             [profile.release]\nopt-level = \"z\"\nlto = true\ncodegen-units = 1\npanic = \"abort\"\n\
             strip = true # the ABI manifest is in a loaded section, so stripping keeps it\n",
            sdk.display()
        ),
    )?;
    std::fs::create_dir_all(dir.join(".cargo"))?;
    std::fs::write(dir.join(".cargo/config.toml"), TEMPLATE_CARGO_CONFIG)?;
    std::fs::write(dir.join("rust-toolchain.toml"), TEMPLATE_TOOLCHAIN)?;
    std::fs::write(dir.join("src/lib.rs"), TEMPLATE_LIB)?;
    let crate_ident = name.replace('-', "_");
    std::fs::write(
        dir.join("src/main.rs"),
        TEMPLATE_MAIN.replace("tip_jar", &crate_ident),
    )?;
    std::fs::write(dir.join(".gitignore"), "/target\n")?;
    println!("made {} (a tip jar to start from)", dir.display());
    println!("next: cd {} && qwill contract build", dir.display());
    Ok(())
}

fn build(options: &Options) -> Result<()> {
    let dir = options
        .positional
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let (elf_path, elf) = build_crate(&dir)?;
    check_and_describe(&elf_path, &elf)
}

/// Builds the contract crate in `dir` for the VM, with its pinned toolchain.
/// Returns where the program is and its bytes.
fn build_crate(dir: &Path) -> Result<(PathBuf, Vec<u8>)> {
    let manifest = dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).map_err(|_| {
        format!(
            "no Cargo.toml in {}; run this in a contract's folder",
            dir.display()
        )
    })?;
    let crate_name = text
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("name = \"")?
                .strip_suffix('"')
                .map(str::to_string)
        })
        .ok_or("Cargo.toml has no package name")?;
    if !dir.join(".cargo/config.toml").exists() {
        return Err(format!(
            "{} has no .cargo/config.toml, so cargo would build for this computer, not the VM; \
             start from `qwill contract new` or copy guests/tip-jar",
            dir.display()
        )
        .into());
    }
    // The contract's rust-toolchain.toml picks the pinned toolchain and its
    // config picks the target; keep anything from an outer cargo out of it.
    let status = Command::new("cargo")
        .args(["build", "--release"])
        .current_dir(dir)
        .env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .status()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !status.success() {
        return Err(format!(
            "the build failed (if the toolchain is missing: rustup toolchain install \
             {TOOLCHAIN} --component rust-src)"
        )
        .into());
    }
    let elf_path = dir
        .join("target")
        .join(TARGET)
        .join("release")
        .join(&crate_name);
    let elf = std::fs::read(&elf_path)
        .map_err(|_| format!("cargo said yes, but {} is missing", elf_path.display()))?;
    Ok((elf_path, elf))
}

/// The toolchain contracts are built with (from the template's
/// rust-toolchain.toml), for error messages.
const TOOLCHAIN: &str = "nightly-2026-12-01";

fn check_and_describe(path: &Path, elf: &[u8]) -> Result<()> {
    qwill_vm::Vm::new()
        .load(elf)
        .map_err(|why| format!("the chain would refuse this contract: {why}"))?;
    println!("{}", path.display());
    println!(
        "  {} bytes, code {}",
        elf.len(),
        hex::encode(&program_code_hash(elf))
    );
    println!(
        "  deploying it costs about {} {} in fees, plus its setup gas",
        show_coins(qwill_chain::FEE_BASE + elf.len() as u128 * qwill_chain::FEE_PER_DEPLOY_BYTE),
        Coin::Native.symbol()
    );
    match qwill_vm::abi_of(elf) {
        Some(abi) => print_abi(&parse_abi(&abi)?),
        None => println!("  no ABI manifest inside (write it with #[contract] to get call forms)"),
    }
    Ok(())
}

fn show_abi(options: &Options) -> Result<()> {
    let [file] = options.positional.as_slice() else {
        return Err(format!("abi needs FILE\n\n{USAGE}").into());
    };
    let elf = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    check_and_describe(Path::new(file), &elf)
}

// ── The ABI ─────────────────────────────────────────────────────────────

fn parse_abi(text: &str) -> Result<Json> {
    let abi: Json = serde_json::from_str(text)
        .map_err(|e| format!("the ABI manifest is not valid JSON: {e}"))?;
    if abi.get("qwill_abi").and_then(Json::as_u64) != Some(1) {
        return Err("not a qwill_abi 1 manifest".into());
    }
    Ok(abi)
}

fn print_abi(abi: &Json) {
    println!("  contract {}", abi["name"].as_str().unwrap_or("?"));
    for m in abi["methods"].as_array().into_iter().flatten() {
        let args: Vec<String> = m["args"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                format!(
                    "{}: {}",
                    a["name"].as_str().unwrap_or("?"),
                    a["type"].as_str().unwrap_or("?")
                )
            })
            .collect();
        let returns: Vec<&str> = m["returns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .collect();
        let mut tags = vec![m["kind"].as_str().unwrap_or("call")];
        if m["payable"].as_bool() == Some(true) {
            tags.push("payable");
        }
        println!(
            "    {:>3}  {}({}){}  [{}]",
            m["id"],
            m["name"].as_str().unwrap_or("?"),
            args.join(", "),
            if returns.is_empty() {
                String::new()
            } else {
                format!(" -> {}", returns.join(", "))
            },
            tags.join(", ")
        );
    }
    for e in abi["events"].as_array().into_iter().flatten() {
        println!(
            "    event {}  topic {}",
            e["signature"].as_str().unwrap_or("?"),
            e["topic"].as_str().unwrap_or("?")
        );
    }
}

fn method<'a>(abi: &'a Json, wanted: &str) -> Result<&'a Json> {
    abi["methods"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| {
            m["name"].as_str() == Some(wanted) || wanted.parse::<u64>().ok() == m["id"].as_u64()
        })
        .ok_or_else(|| {
            format!("the contract has no method `{wanted}` (qwill contract info shows them)").into()
        })
}

/// Encodes `texts` as the arguments `m` takes, after its id.
fn encode_call(options: &Options, m: &Json, texts: &[String]) -> Result<Vec<u8>> {
    let args = m["args"].as_array().cloned().unwrap_or_default();
    if args.len() != texts.len() {
        let names: Vec<String> = args
            .iter()
            .map(|a| {
                format!(
                    "{}: {}",
                    a["name"].as_str().unwrap_or("?"),
                    a["type"].as_str().unwrap_or("?")
                )
            })
            .collect();
        return Err(format!(
            "{} takes {} argument(s): {}",
            m["name"].as_str().unwrap_or("?"),
            args.len(),
            names.join(", ")
        )
        .into());
    }
    let id = u8::try_from(m["id"].as_u64().ok_or("a method has no id")?)?;
    let mut out = Writer::new().byte(id);
    for (arg, text) in args.iter().zip(texts) {
        out = encode_one(options, out, arg["type"].as_str().unwrap_or(""), text)
            .map_err(|e| format!("{}: {e}", arg["name"].as_str().unwrap_or("argument")))?;
    }
    Ok(out.finish())
}

fn encode_one(options: &Options, out: Writer, kind: &str, text: &str) -> Result<Writer> {
    Ok(match kind {
        "u8" => out.byte(text.parse().map_err(|_| "a number from 0 to 255")?),
        "u64" => out.number(text.parse().map_err(|_| "a whole number")?),
        "bool" => out.byte(match text {
            "true" | "1" | "yes" => 1,
            "false" | "0" | "no" => 0,
            _ => return Err("true or false".into()),
        }),
        "amount" => out.amount(amount(text)?),
        // A count that is not QWL (a token's amounts): smallest units only.
        "units" => out.amount(
            text.parse()
                .map_err(|_| "a whole number of the token's smallest units")?,
        ),
        "address" => out.address(address(options, text)?),
        "string" => out.bytes(text.as_bytes()),
        "bytes" => out.bytes(&bytes_arg(text)?),
        "hash" => {
            let b = bytes_arg(text)?;
            if b.len() != 32 {
                return Err("a hash is 0x and 64 hex digits".into());
            }
            out.bytes(&b)
        }
        other => return Err(format!("unknown type `{other}` in the ABI").into()),
    })
}

/// `1500000` (smallest units) or `1.5qwl` (whole coins, with the symbol).
fn amount(text: &str) -> Result<u128> {
    let lower = text.to_ascii_lowercase();
    let symbol = Coin::Native.symbol().to_ascii_lowercase();
    if let Some(n) = lower.strip_suffix(symbol.as_str()) {
        return Ok(parse_coins(n.trim())?);
    }
    text.parse()
        .map_err(|_| format!("an amount: smallest units, or whole coins like 2.5{symbol}").into())
}

fn address(options: &Options, text: &str) -> Result<Address> {
    match text.strip_prefix("0x") {
        Some(digits) => Ok(parse_address(digits)?),
        None => {
            let found = account_at(&options.node, text)?;
            Ok(parse_address(found.address.trim_start_matches("0x"))?)
        }
    }
}

fn bytes_arg(text: &str) -> Result<Vec<u8>> {
    match text.strip_prefix("0x") {
        Some(digits) => Ok(hex::decode(digits).map_err(|_| "bad hex")?),
        None => Ok(text.as_bytes().to_vec()),
    }
}

/// Values of `kinds` read from `bytes`, as text a person reads.
fn decode_values(kinds: &[&str], bytes: &[u8]) -> Result<Vec<String>> {
    let mut r = Reader::new(bytes);
    let mut out = Vec::new();
    for kind in kinds {
        let bad = |_| format!("the answer does not match the ABI ({kind})");
        out.push(match *kind {
            "u8" => r.byte().map_err(bad)?.to_string(),
            "u64" => r.number().map_err(bad)?.to_string(),
            "bool" => (r.byte().map_err(bad)? != 0).to_string(),
            "amount" => {
                let a = r.amount().map_err(bad)?;
                format!("{a} ({} {})", show_coins(a), Coin::Native.symbol())
            }
            "units" => r.amount().map_err(bad)?.to_string(),
            "address" => r.address().map_err(bad)?.to_string(),
            "string" => format!("{:?}", String::from_utf8_lossy(r.bytes().map_err(bad)?)),
            _ => format!("0x{}", hex::encode(r.bytes().map_err(bad)?)),
        });
    }
    Ok(out)
}

fn kinds(list: &Json) -> Vec<&str> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|v| v.as_str().or_else(|| v["type"].as_str()).unwrap_or(""))
        .collect()
}

// ── Using the node ──────────────────────────────────────────────────────

fn contract_param(options: &Options) -> Result<Address> {
    let text = options
        .positional
        .first()
        .ok_or("say which contract: a 0x address")?;
    address(options, text)
}

/// The contract's description from the node, and its ABI if it has one.
fn describe(options: &Options, contract: Address) -> Result<(Json, Option<Json>)> {
    let text = ask_ok(
        &options.node,
        "GET",
        &format!("/api/contract?address={contract}"),
        &[],
    )?;
    let info: Json = serde_json::from_str(&text).map_err(|e| format!("the node's answer: {e}"))?;
    let abi = match &info["abi"] {
        Json::Null => None,
        abi => Some(abi.clone()),
    };
    Ok((info, abi))
}

fn need_abi(abi: Option<Json>) -> Result<Json> {
    abi.ok_or_else(|| {
        "this contract has no ABI manifest; send raw call data with qwill wallet tools instead"
            .into()
    })
}

fn info(options: &Options) -> Result<()> {
    let contract = contract_param(options)?;
    let (info, abi) = describe(options, contract)?;
    println!(
        "contract {contract}  ({} code {})",
        info["kind"].as_str().unwrap_or("?"),
        info["code"].as_str().unwrap_or("?")
    );
    let balance = info["balance"]
        .as_str()
        .and_then(|s| s.parse::<u128>().ok())
        .unwrap_or(0);
    println!(
        "  holds {} {}; {} stored values",
        show_coins(balance),
        Coin::Native.symbol(),
        info["values"]
    );
    match abi {
        Some(abi) => print_abi(&abi),
        None => println!("  no ABI manifest"),
    }
    Ok(())
}

fn read(options: &Options) -> Result<()> {
    let contract = contract_param(options)?;
    let wanted = options.positional.get(1).ok_or("say which method")?;
    let abi = need_abi(describe(options, contract)?.1)?;
    let m = method(&abi, wanted)?;
    let input = encode_call(options, m, &options.positional[2..])?;
    let from = load_wallet(&options.name)
        .map(|w| w.address.to_string())
        .unwrap_or_default();
    let text = ask_ok(
        &options.node,
        "POST",
        &format!("/api/contract/read?address={contract}&from={from}"),
        hex::encode(&input).as_bytes(),
    )?;
    let reply: Json = serde_json::from_str(&text)?;
    if reply["ok"].as_bool() != Some(true) {
        return Err(format!("it fails: {}", reply["error"].as_str().unwrap_or("?")).into());
    }
    let output = hex::decode(reply["output"].as_str().unwrap_or(""))?;
    for value in decode_values(&kinds(&m["returns"]), &output)? {
        println!("{value}");
    }
    eprintln!("({} gas, nothing kept)", reply["gas"]);
    Ok(())
}

fn call(options: &Options) -> Result<()> {
    let contract = contract_param(options)?;
    let wanted = options.positional.get(1).ok_or("say which method")?;
    let abi = need_abi(describe(options, contract)?.1)?;
    let m = method(&abi, wanted)?;
    if m["kind"].as_str() == Some("view") {
        eprintln!("(that is a view: `qwill contract read` runs it for free)");
    }
    let input = encode_call(options, m, &options.positional[2..])?;
    let mut value = Vec::new();
    if options.pay > 0 {
        value.push((Coin::Native, options.pay));
    }
    let what = format!(
        "{}.{}",
        abi["name"].as_str().unwrap_or("contract"),
        m["name"].as_str().unwrap_or("?")
    );
    send_call(options, contract, input, value, &what)
}

/// Quotes a call with the node (which runs it, so a call that would fail is
/// never signed), signs the same body with the wallet, sends it, and waits
/// for its block unless `--no-wait`.
fn send_call(
    options: &Options,
    contract: Address,
    input: Vec<u8>,
    value: Vec<(Coin, u128)>,
    what: &str,
) -> Result<()> {
    let mut wallet = load_wallet(&options.name)?;
    let me = account_at(&options.node, &wallet.address.to_string())?;
    same_network(options, &me.network)?;
    let value_field: Vec<String> = value.iter().map(|(_, a)| format!("native:{a}")).collect();
    let quote = ask_ok(
        &options.node,
        "POST",
        &format!(
            "/api/contract/quote?address={contract}&from={}",
            wallet.address
        ),
        format!(
            "input={}&value={}",
            hex::encode(&input),
            value_field.join(",")
        )
        .as_bytes(),
    )?;
    let gas_limit: u64 = field(&quote, "gas_limit")
        .and_then(|g| g.parse().ok())
        .ok_or("the node's quote had no gas limit")?;
    let gas_limit = options.gas.unwrap_or(gas_limit);
    let body = if value.is_empty() {
        Body::Call {
            contract,
            gas_limit,
            input,
        }
    } else {
        Body::CallWith {
            contract,
            gas_limit,
            value,
            input,
        }
    };
    let fee = qwill_chain::fee_cap(&body);
    let signed = wallet.sign_tx(me.chain(options.network), me.nonce, body)?;
    let tx = Tx::Signed(signed);
    ask_ok(
        &options.node,
        "POST",
        "/api/submit",
        hex::encode(&tx.encode()).as_bytes(),
    )?;
    println!(
        "called {what} (at most {} {} in fees)",
        show_coins(fee),
        Coin::Native.symbol()
    );
    if options.wait {
        wait_for(options, &tx)?;
    }
    Ok(())
}

fn deploy(options: &Options) -> Result<()> {
    let file = options.positional.first().ok_or("deploy needs FILE")?;
    let elf = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    qwill_vm::Vm::new()
        .load(&elf)
        .map_err(|why| format!("the chain would refuse this contract: {why}"))?;
    let init = match qwill_vm::abi_of(&elf) {
        Some(text) => {
            let abi = parse_abi(&text)?;
            match abi["methods"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["kind"] == "init")
            {
                Some(m) => encode_call(options, m, &options.positional[1..])?,
                None => Vec::new(),
            }
        }
        None if options.positional.len() > 1 => {
            return Err(
                "this contract has no ABI manifest, so its setup arguments cannot be encoded"
                    .into(),
            )
        }
        None => Vec::new(),
    };
    let mut wallet = load_wallet(&options.name)?;
    let me = account_at(&options.node, &wallet.address.to_string())?;
    same_network(options, &me.network)?;
    let address = contract_address(wallet.address, options.salt, &program_code_hash(&elf));
    let body = Body::Deploy {
        salt: options.salt,
        gas_limit: options.gas.unwrap_or(DEPLOY_GAS),
        code: elf,
        init,
    };
    let fee = qwill_chain::fee_cap(&body);
    let signed = wallet.sign_tx(me.chain(options.network), me.nonce, body)?;
    let tx = Tx::Signed(signed);
    ask_ok(
        &options.node,
        "POST",
        "/api/submit",
        hex::encode(&tx.encode()).as_bytes(),
    )?;
    println!(
        "deploying to {address} (at most {} {} in fees)",
        show_coins(fee),
        Coin::Native.symbol()
    );
    if options.wait {
        wait_for(options, &tx)?;
    }
    Ok(())
}

// ── publish and verify ──────────────────────────────────────────────────

/// The files of a contract crate that a rebuild needs: everything in `dir`
/// except `target/` and hidden files (but `.cargo/config.toml`, which picks
/// the VM target). Paths are `/`-separated and relative to `dir`.
fn crate_files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    fn walk(root: &Path, here: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(here)
            .map_err(|e| format!("could not read {}: {e}", here.display()))?
            .collect::<std::io::Result<_>>()
            .map_err(|e| format!("could not read {}: {e}", here.display()))?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let relative = path
                .strip_prefix(root)
                .map_err(|_| "a file outside the crate")?
                .to_string_lossy()
                .replace('\\', "/");
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_symlink() {
                return Err(format!("{relative} is a link; publish real files only").into());
            }
            if kind.is_dir() {
                if name == "target" || (name.starts_with('.') && name != ".cargo") {
                    continue;
                }
                walk(root, &path, out)?;
                continue;
            }
            // Hidden files stay out (an .env, say), and so does everything in
            // .cargo but its config: that folder can hold credentials.
            let in_cargo = relative.starts_with(".cargo/");
            if (in_cargo && relative != ".cargo/config.toml")
                || (!in_cargo && name.starts_with('.'))
            {
                continue;
            }
            let bytes = std::fs::read(&path).map_err(|e| format!("{relative}: {e}"))?;
            if std::str::from_utf8(&bytes).is_err() {
                return Err(format!(
                    "{relative} is not text; a source bundle holds text files only"
                )
                .into());
            }
            out.push((relative, bytes));
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    for needed in [
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        ".cargo/config.toml",
    ] {
        if !out.iter().any(|(path, _)| path == needed) {
            return Err(format!(
                "{} has no {needed}; a rebuild needs it to give the same bytes",
                dir.display()
            )
            .into());
        }
    }
    Ok(out)
}

/// Refuses a crate whose Cargo.toml points at a path outside it (like the
/// SDK in a checkout): nobody rebuilding the bundle elsewhere would have it.
fn outside_paths(dir: &Path, files: &[(String, Vec<u8>)]) -> Result<()> {
    let root = dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, text) in files.iter().filter(|(n, _)| n.ends_with("Cargo.toml")) {
        let text = String::from_utf8_lossy(text);
        let base = root
            .join(name)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(root.clone());
        for line in text.lines() {
            let Some(at) = line.find("path") else {
                continue;
            };
            let rest = line[at + 4..].trim_start();
            let Some(rest) = rest.strip_prefix('=') else {
                continue;
            };
            let Some(value) = rest
                .trim_start()
                .strip_prefix('"')
                .and_then(|r| r.split('"').next())
            else {
                continue;
            };
            let target = base.join(value);
            let inside = target
                .canonicalize()
                .map(|t| t.starts_with(&root))
                .unwrap_or(false);
            if !inside {
                return Err(format!(
                    "{name} uses a dependency by path ({value}), outside the crate: a rebuild \
                     elsewhere would not find it. Depend on it by git and commit instead, e.g.\n  \
                     qwill-sdk = {{ git = \"https://github.com/psyferdev/qwill\", rev = \"<commit>\" }}\n\
                     then run `cargo update`, `qwill contract build`, deploy that build, and publish."
                )
                .into());
            }
        }
    }
    Ok(())
}

/// `qwill contract publish CONTRACT [DIR]`: puts DIR's source on the chain
/// for CONTRACT, after checking that it builds to the very code deployed.
fn publish(options: &Options) -> Result<()> {
    let contract = contract_param(options)?;
    let dir = options
        .positional
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let (info, _) = describe(options, contract)?;
    let deployed = info["code"].as_str().unwrap_or_default().to_string();
    let files = crate_files(&dir)?;
    outside_paths(&dir, &files)?;
    let bundle = qwill_contracts::encode_bundle(&files).map_err(|e| {
        format!(
            "these files can't be a bundle ({e}): at most {} KiB of text, {} files, plain relative paths",
            qwill_contracts::MAX_SOURCE_BUNDLE / 1024,
            qwill_contracts::MAX_SOURCE_FILES
        )
    })?;
    println!("building {} to check it first…", dir.display());
    let (_, elf) = build_crate(&dir)?;
    let built = hex::encode(&program_code_hash(&elf));
    if built.trim_start_matches("0x") != deployed.trim_start_matches("0x") {
        return Err(format!(
            "this source builds to code {built}, but the contract runs {deployed}: not \
             publishing it, since nobody could reproduce the contract from it"
        )
        .into());
    }
    println!(
        "it builds to the deployed code; publishing these {} files ({} bytes), for anyone to read:",
        files.len(),
        bundle.len()
    );
    for (path, contents) in &files {
        println!("  {path} ({} bytes)", contents.len());
    }
    let input = Writer::new()
        .byte(qwill_contracts::sources_method::PUBLISH)
        .address(contract)
        .bytes(&bundle)
        .finish();
    send_call(
        options,
        qwill_chain::sources_address(),
        input,
        Vec::new(),
        "Sources.publish",
    )?;
    println!("anyone can check it now: qwill contract verify {contract}");
    Ok(())
}

/// `qwill contract verify CONTRACT [--source N] [--attest] [--dir DIR]`:
/// rebuilds a published source here and compares it with the code it was
/// published for; with `--attest`, says so on the chain.
fn verify(options: &Options) -> Result<()> {
    let contract = contract_param(options)?;
    let path = match options.source {
        Some(n) => format!("/api/explorer/source?address={contract}&n={n}"),
        None => format!("/api/explorer/source?address={contract}"),
    };
    let text = ask_ok(&options.node, "GET", &path, &[])?;
    let answer: Json =
        serde_json::from_str(&text).map_err(|e| format!("the node's answer: {e}"))?;
    let Some(shown) = answer["shown"].as_u64() else {
        return Err(format!(
            "nobody has published a source for {contract}; its author can, with \
             `qwill contract publish {contract} DIR`"
        )
        .into());
    };
    let source = answer["sources"]
        .as_array()
        .and_then(|list| list.iter().find(|s| s["n"].as_u64() == Some(shown)))
        .ok_or("the node's answer lists no such source")?;
    let id = source["id"].as_u64().ok_or("the source has no id")?;
    let published_for = source["code"].as_str().unwrap_or_default().to_string();
    let bundle = hex::decode(
        answer["bundle"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches("0x"),
    )
    .map_err(|_| "the node sent a bundle that is not hex")?;
    let files = qwill_contracts::decode_bundle(&bundle)
        .map_err(|e| format!("the published bundle does not read back ({e})"))?;

    let dir = options
        .dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join(format!("qwill-verify-{contract}-{id}")));
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| format!("could not clear {}: {e}", dir.display()))?;
    }
    for (name, contents) in &files {
        // `decode_bundle` allows only plain relative paths, so these stay in `dir`.
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not make {}: {e}", parent.display()))?;
        }
        std::fs::write(&path, contents)
            .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    }
    println!(
        "source {shown} for {contract}: {} files, in {}",
        files.len(),
        dir.display()
    );
    println!(
        "note: building runs this crate's build scripts and macros on this computer; \
         if you don't trust the source, run this in a container"
    );
    let (_, elf) = build_crate(&dir)?;
    let built = program_code_hash(&elf);
    let built_hex = hex::encode(&built);
    let matches = built_hex.trim_start_matches("0x") == published_for.trim_start_matches("0x");
    if matches {
        println!("✓ it rebuilds to the code it was published for ({built_hex})");
        if source["current"].as_bool() == Some(false) {
            println!("  (the contract no longer runs that code)");
        }
    } else {
        println!("✗ it builds to {built_hex}, not {published_for}");
    }
    if options.attest {
        let input = Writer::new()
            .byte(qwill_contracts::sources_method::ATTEST)
            .number(id)
            .bytes(&built)
            .finish();
        send_call(
            options,
            qwill_chain::sources_address(),
            input,
            Vec::new(),
            "Sources.attest",
        )?;
    } else {
        println!("add --attest to put your result on the chain");
    }
    if matches {
        Ok(())
    } else {
        Err("the source does not rebuild to the code".into())
    }
}

fn same_network(options: &Options, network: &str) -> Result<()> {
    if network == options.network.name() {
        return Ok(());
    }
    Err(format!(
        "the node is on the {network}, but you asked for the {} (--network). Nothing was signed.",
        options.network.name()
    )
    .into())
}

/// Waits for `tx` to land and says how it went.
fn wait_for(options: &Options, tx: &Tx) -> Result<()> {
    let id = hex::encode(&tx.id());
    let start = Instant::now();
    while start.elapsed() < WAIT {
        std::thread::sleep(Duration::from_millis(500));
        let Ok(text) = ask_ok(
            &options.node,
            "GET",
            &format!("/api/explorer/tx?id={id}"),
            &[],
        ) else {
            continue;
        };
        let status = field(&text, "status").unwrap_or_default();
        let slot = field(&text, "slot").unwrap_or_default();
        match field(&text, "reason") {
            Some(reason) => {
                return Err(format!("it landed in slot {slot} but failed: {reason}").into())
            }
            None => {
                println!("landed in slot {slot}: {status} (tx {id})");
                return Ok(());
            }
        }
    }
    Err(format!(
        "not in a block after {}s; it may still land (tx {id})",
        WAIT.as_secs()
    )
    .into())
}

fn logs(options: &Options) -> Result<()> {
    let contract = contract_param(options)?;
    let (_, abi) = describe(options, contract)?;
    let events: Vec<Json> = abi
        .as_ref()
        .and_then(|a| a["events"].as_array().cloned())
        .unwrap_or_default();
    let topic = match options.positional.get(1) {
        Some(wanted) => Some(
            events
                .iter()
                .find(|e| e["name"].as_str() == Some(wanted.as_str()))
                .and_then(|e| e["topic"].as_str())
                .ok_or_else(|| format!("the contract's ABI has no event `{wanted}`"))?
                .to_string(),
        ),
        None => None,
    };
    let text = ask_ok(
        &options.node,
        "GET",
        &format!(
            "/api/logs?contract={contract}&topic={}",
            topic.unwrap_or_default()
        ),
        &[],
    )?;
    let reply: Json = serde_json::from_str(&text)?;
    let found = reply["logs"].as_array().cloned().unwrap_or_default();
    if found.is_empty() {
        println!("no logs (the node remembers recent blocks only)");
    }
    for log in found {
        let first = log["topics"][0]
            .as_str()
            .unwrap_or("")
            .trim_start_matches("0x");
        let data = hex::decode(log["data"].as_str().unwrap_or(""))?;
        let line = match events.iter().find(|e| e["topic"].as_str() == Some(first)) {
            Some(event) => {
                let fields: Vec<&str> = event["fields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f["name"].as_str())
                    .collect();
                let values = decode_values(&kinds(&event["fields"]), &data).unwrap_or_default();
                let pairs: Vec<String> = fields
                    .iter()
                    .zip(values)
                    .map(|(n, v)| format!("{n}={v}"))
                    .collect();
                format!(
                    "{} {}",
                    event["name"].as_str().unwrap_or("?"),
                    pairs.join(" ")
                )
            }
            None => format!("topic 0x{first} data 0x{}", hex::encode(&data)),
        };
        println!("slot {:>6}  {line}", log["slot"]);
    }
    Ok(())
}
