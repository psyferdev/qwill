//! `qwill`: short, memorable names for the long commands.
//!
//! | You type          | It does                                | Under the hood                        |
//! |-------------------|----------------------------------------|---------------------------------------|
//! | `qwill test`      | run every test                         | `cargo test --release --workspace`    |
//! | `qwill bench`      | run the benchmarks                     | `cargo run --release -p qwill-bench`     |
//! | `qwill sign MSG`  | sign MSG with your vote key            | `VoteKey::sign` (see `sign.rs`)       |
//! | `qwill rotate`      | rotate: retire the old vote key, new   | `VoteKey::generate` (see `rotate.rs`)   |
//! | `qwill devnet`    | start a devnet and watch it run        | `qwill-chain` devnet (see `devnet.rs`)|
//!
//! ## Dev notes
//! - One file per command (`cargo.rs` holds the two that wrap cargo). To add a
//!   command: write `src/yours.rs` with `pub fn run(args) -> Result<ExitCode>`,
//!   add `mod yours;`, add one line to the `match` in `main`, one to `HELP`.
//! - No argument-parsing dependency on purpose: four commands, a handful of
//!   flags. If this grows past that, switch to `clap`.
//! - Where keys live is decided in `home.rs` (`$QWILL_HOME`, default `~/.qwill`).

mod cargo;
mod contract;
mod devnet;
mod genesis;
mod hex;
mod home;
mod log;
mod netnode;
mod node;
mod proof;
mod rotate;
mod sign;
mod snapshot;
mod validator;
mod wallet;

use std::process::ExitCode;

/// Every command returns this; the message is printed as `qwill: <message>`.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "\
qwill: short names for the long commands

  qwill test [FILTER]          run every test (FILTER narrows by test name)
  qwill bench [--blake3]       run the benchmarks (--blake3: use BLAKE3 for vote keys)
  qwill sign MESSAGE [--hex] [--slot N]
                               sign MESSAGE with your vote key, using up one slot
  qwill rotate [--height N]    make a new vote key and retire the old one
                               (2^N slots; default 10)
  qwill devnet [--slots N] [--validators N] [--steady] [--serve]
                               start a devnet and watch it (try: qwill devnet)
                               more options: qwill devnet --help
  qwill validator new|show     set up a validator: keys, and the announcement a
                               genesis file needs
  qwill genesis check FILE     check a genesis file without starting a chain
  qwill wallet new|balance|faucet|send
                               a wallet whose key stays on your machine
                               (talks to a running `qwill devnet --serve`;
                               more: qwill wallet --help)
  qwill contract new|build|abi|deploy|info|read|call|logs
                               write, deploy and use contracts (smart contracts);
                               more: qwill contract --help
  qwill runtime info|propose|approve
                               see the chain's runtime and vote on upgrades;
                               more: qwill runtime --help

  qwill proof ACCOUNT            what an account holds, proven against the
                               chain's state root; more: qwill proof --help
  qwill snapshot fetch           the chain's whole state at one slot, checked;
                               more: qwill snapshot --help
  qwill node init | run          a validator on its own machine, on the
                               post-quantum network; more: qwill node --help

Keys live in $QWILL_HOME (default ~/.qwill).
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    };

    let outcome = match command.as_str() {
        "test" => cargo::test(rest),
        "bench" => cargo::bench(rest),
        "sign" => sign::run(rest),
        "rotate" => rotate::run(rest),
        "devnet" => devnet::run(rest),
        "wallet" => wallet::run(rest),
        "contract" => contract::run(rest),
        "runtime" => contract::run_runtime(rest),
        "validator" => validator::run(rest),
        "genesis" => genesis::run(rest),
        "proof" => proof::run(rest),
        "snapshot" => snapshot::run(rest),
        "node" => netnode::run(rest),
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(ExitCode::SUCCESS)
        }
        other => {
            eprintln!("qwill: unknown command `{other}`\n\n{HELP}");
            return ExitCode::from(2);
        }
    };

    outcome.unwrap_or_else(|error| {
        eprintln!("qwill: {error}");
        ExitCode::FAILURE
    })
}
