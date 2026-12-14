//! `qwill genesis check FILE`: read a genesis file and say whether it is a
//! valid start for a chain, without starting one.
//!
//!     qwill genesis check mainnet.genesis
//!
//! File format (one item per line, `#` starts a comment):
//!
//! ```text
//! network mainnet
//! founder <hex announcement from `qwill validator new`>
//! alloc 0x<address> 45000000 community
//! alloc 0x<address> 25000000 treasury
//! alloc 0x<address> 1000.5   anything after the amount is a label
//! ```
//!
//! Dev notes:
//! - This runs exactly the checks a node would run to start the chain
//!   (`Chain::from_genesis`), so a file that passes here starts there. On
//!   mainnet that means exactly 100,000,000 QWL allocated, 4 to 100 founders,
//!   each founder's announcement correctly signed and its bond covered by its
//!   own allocation.
//! - The genesis id printed is what the first block builds on. Everyone who
//!   starts the chain must have the same one: compare it before launch.
//! - A passing file does not mean the numbers are wise. Allocations are
//!   liquid at genesis (vesting is not built), so check the addresses
//!   twice: nothing can be taken back.

use crate::log::show_coins;
use crate::{hex, Result};
use qwill_chain::{Chain, Coin, Genesis, Network};
use std::fs;
use std::process::ExitCode;

pub const USAGE: &str = "usage: qwill genesis check FILE\n";

pub fn run(args: &[String]) -> Result<ExitCode> {
    match args {
        [command, file] if command == "check" => check(file),
        [flag] if flag == "--help" || flag == "-h" => {
            print!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(format!("genesis needs `check FILE`\n\n{USAGE}").into()),
    }
}

fn check(file: &str) -> Result<ExitCode> {
    let text = fs::read_to_string(file).map_err(|e| format!("cannot read {file}: {e}"))?;
    let genesis = Genesis::parse(&text)?;
    let chain = Chain::from_genesis(&genesis)?;

    println!("genesis: {}", genesis.network.name());
    println!("id:      {}", hex::encode(&genesis.id()));
    let founders = genesis.founder_accounts()?;
    println!("founders: {}", founders.len());
    for founder in &founders {
        println!("  {founder}");
    }
    let params = chain.params();
    let source = if genesis.network == Network::Mainnet {
        "locked from its allocation"
    } else {
        "created at genesis"
    };
    println!(
        "each founder's seat bond: {} {} ({source})",
        show_coins(params.seat_bond),
        Coin::Native.symbol()
    );
    let total = genesis.allocated(Coin::Native);
    println!("allocated: {} {}", show_coins(total), Coin::Native.symbol());
    for a in &genesis.allocations {
        println!("  {:>16}  {}  {}", show_coins(a.amount), a.who, a.label);
    }
    println!("ok: this genesis is valid");
    Ok(ExitCode::SUCCESS)
}
