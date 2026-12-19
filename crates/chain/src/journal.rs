//! The journal: everything that ever happened to a devnet from outside, in
//! order, so a node can stop and start again where it left off.
//!
//! ```text
//! qwill-journal v1
//! config network=testnet validators=4 key_height=10 flaky=0 traffic=0 unbond_epochs=25 faucet_taps=1000
//! W mina                       a wallet was made
//! F 0x8fea…b294                the faucet paid this address
//! T 0a01…                      a signed transaction, exactly as it was sent (hex)
//! J mina                       this account applied for a seat
//! R carol                      this validator rotated its vote key early
//! S 1733580000000 0f           a slot was played: the node's clock (ms), and
//!                              which validators voted (bit i of byte i/8 is
//!                              validator i, in the devnet's order; hex; `-` for none)
//! ```
//!
//! Dev notes:
//! - **Inputs, not state.** The chain is a pure function of its inputs, so
//!   playing the same inputs again builds the same balances, spaces and
//!   transaction ids. Writing inputs is a few bytes per slot; writing the
//!   whole state would be far more, and every type would need saving.
//! - **What does not come back the same.** Vote keys are made from fresh
//!   randomness, so after a restart the validators' key announcements (and
//!   so the ids of the blocks that carry them) differ from the first run.
//!   Nothing a user did depends on them. Transactions sent from outside
//!   (signed by a user, or by a devnet wallet on a user's request) are
//!   written as their exact bytes, so their ids stay. Ones the node makes by
//!   itself (the faucet's payments, the demo traffic) are signed again on a
//!   replay; ML-DSA signing is randomized, so their ids change, while what
//!   they do stays the same.
//! - **Replay trusts this file.** Votes were checked when each slot was first
//!   played, so a replay takes the voters from the `S` line and skips the
//!   signatures (`Chain::finalize_trusted`). That is why replay is fast, and
//!   why the journal must only ever be written by the node itself. Keep it
//!   with the same care as a key file.
//! - **A cut-off last line is ignored**, so a crash in the middle of a write
//!   loses at most that one input.
//! - **Snapshots shorten the replay:** a node starts from its newest save
//!   (`Devnet::save`) and replays only the lines after it. The journal stays
//!   the full record.

use crate::devnet::Config;
use crate::error::{Error, Result};
use crate::network::Network;
use crate::tx::Tx;
use qwill_contracts::Address;

/// The first line of every journal.
pub const HEADER: &str = "qwill-journal v1";

/// One thing that happened from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A slot was played. Bit `i % 8` of `voters[i / 8]` is set if validator
    /// `i` (in the devnet's order) voted.
    Step {
        seen_ms: u64,
        voters: Vec<u8>,
    },
    /// A signed transaction, as its exact bytes.
    Tx(Vec<u8>),
    Wallet(String),
    Faucet(Address),
    Join(String),
    Rotate(String),
    /// A transaction the node signed itself, as its exact bytes, just before
    /// the line that made it. Only journals from before the node's keys
    /// signed deterministically have these; they are read, never written.
    Signed(Vec<u8>),
}

impl Input {
    /// One line, without the newline.
    pub fn to_line(&self) -> String {
        match self {
            Self::Step { seen_ms, voters } if voters.is_empty() => format!("S {seen_ms} -"),
            Self::Step { seen_ms, voters } => format!("S {seen_ms} {}", hex(voters)),
            Self::Tx(bytes) => format!("T {}", hex(bytes)),
            Self::Wallet(name) => format!("W {name}"),
            Self::Faucet(to) => format!("F {to}"),
            Self::Join(name) => format!("J {name}"),
            Self::Rotate(name) => format!("R {name}"),
            Self::Signed(bytes) => format!("X {}", hex(bytes)),
        }
    }

    pub fn from_line(line: &str) -> Result<Self> {
        let bad = || Error::Malformed("journal line");
        let (kind, rest) = line.split_once(' ').ok_or_else(bad)?;
        let name = || {
            let ok = !rest.is_empty()
                && rest.len() <= 32
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            ok.then(|| rest.to_string()).ok_or_else(bad)
        };
        Ok(match kind {
            "S" => {
                let (ms, voters) = rest.split_once(' ').ok_or_else(bad)?;
                Self::Step {
                    seen_ms: ms.parse().map_err(|_| bad())?,
                    voters: if voters == "-" {
                        Vec::new()
                    } else {
                        unhex(voters).ok_or_else(bad)?
                    },
                }
            }
            "T" => {
                let bytes = unhex(rest).ok_or_else(bad)?;
                // Check now, so a damaged line is found while loading.
                Tx::decode(&bytes)?;
                Self::Tx(bytes)
            }
            "W" => Self::Wallet(name()?),
            "F" => {
                let hex = rest.strip_prefix("0x").ok_or_else(bad)?;
                let bytes = unhex(hex).ok_or_else(bad)?;
                Self::Faucet(Address::from_slice(&bytes).ok_or_else(bad)?)
            }
            "J" => Self::Join(name()?),
            "R" => Self::Rotate(name()?),
            "X" => {
                let bytes = unhex(rest).ok_or_else(bad)?;
                Tx::decode(&bytes)?;
                Self::Signed(bytes)
            }
            _ => return Err(bad()),
        })
    }
}

/// The config line.
pub fn config_line(config: &Config) -> String {
    format!(
        "config network={} validators={} key_height={} flaky={} traffic={} unbond_epochs={} faucet_taps={} keys={}",
        config.network.name(),
        config.validators,
        config.key_height,
        u8::from(config.flaky),
        u8::from(config.traffic),
        config.unbond_epochs,
        config.faucet_taps,
        if config.secret.is_some() { "secret" } else { "names" },
    )
}

/// Whether the journal's chain was made with a secret (`keys=secret`).
pub fn needs_secret(line: &str) -> bool {
    line.split_whitespace().any(|pair| pair == "keys=secret")
}

pub fn parse_config(line: &str) -> Result<Config> {
    let bad = || Error::Malformed("journal config line");
    let rest = line.strip_prefix("config ").ok_or_else(bad)?;
    let mut config = Config::default();
    for pair in rest.split_whitespace() {
        let (key, value) = pair.split_once('=').ok_or_else(bad)?;
        let number = || value.parse::<u64>().map_err(|_| bad());
        match key {
            "network" => config.network = Network::parse(value).ok_or_else(bad)?,
            "validators" => config.validators = number()? as usize,
            "key_height" => config.key_height = u8::try_from(number()?).map_err(|_| bad())?,
            "flaky" => config.flaky = number()? == 1,
            "traffic" => config.traffic = number()? == 1,
            "unbond_epochs" => config.unbond_epochs = number()?,
            "faucet_taps" => config.faucet_taps = number()?,
            // The secret is never in the journal; the node supplies it.
            "keys" if value == "names" || value == "secret" => {}
            _ => return Err(bad()),
        }
    }
    Ok(config)
}

/// Reads a whole journal: its config and its inputs. A last line that does
/// not parse (a write cut off by a crash) is dropped; a bad line anywhere
/// else is an error, because something other than the node changed the file.
pub fn parse(text: &str) -> Result<(Config, Vec<Input>)> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err(Error::Malformed(
            "journal (it does not start with `qwill-journal v1`)",
        ));
    }
    let config = parse_config(
        lines
            .next()
            .ok_or(Error::Malformed("journal (no config line)"))?,
    )?;
    let rest: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
    let mut inputs = Vec::with_capacity(rest.len());
    let complete = text.ends_with('\n');
    for (i, line) in rest.iter().enumerate() {
        match Input::from_line(line) {
            Ok(input) => inputs.push(input),
            Err(_) if i + 1 == rest.len() && !complete => break,
            Err(error) => return Err(error),
        }
    }
    Ok((config, inputs))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_line_reads_back() {
        let inputs = [
            Input::Step {
                seen_ms: 1_733_580_000_000,
                voters: vec![0b1011, 0, 1],
            },
            Input::Step {
                seen_ms: 3,
                voters: Vec::new(),
            },
            Input::Wallet("mina".into()),
            Input::Faucet(Address::from_byte(7)),
            Input::Join("mina".into()),
            Input::Rotate("carol".into()),
        ];
        for input in inputs {
            assert_eq!(Input::from_line(&input.to_line()).unwrap(), input);
        }
    }

    #[test]
    fn the_config_reads_back() {
        let config = Config {
            validators: 5,
            key_height: 10,
            flaky: false,
            traffic: false,
            unbond_epochs: 2,
            network: Network::Mainnet,
            faucet_taps: 9,
            secret: Some([7; 32]),
        };
        let line = config_line(&config);
        assert!(needs_secret(&line), "the journal says a secret is needed");
        assert!(!line.contains("0707"), "but never what it is");
        let mut back = parse_config(&line).unwrap();
        assert_eq!(back.secret, None, "the node supplies it, not the journal");
        back.secret = config.secret;
        assert_eq!(config_line(&back), line);
    }

    #[test]
    fn a_cut_off_last_line_is_dropped_but_damage_elsewhere_is_not() {
        let config = config_line(&Config::default());
        let good = format!("{HEADER}\n{config}\nW mina\nS 5 0f\n");
        assert_eq!(parse(&good).unwrap().1.len(), 2);
        let cut = format!("{HEADER}\n{config}\nW mina\nS 5");
        assert_eq!(parse(&cut).unwrap().1, vec![Input::Wallet("mina".into())]);
        let damaged = format!("{HEADER}\n{config}\nX nope\nS 5 0f\n");
        assert!(parse(&damaged).is_err());
        assert!(parse("something else\n").is_err());
    }

    #[test]
    fn names_with_odd_characters_are_refused() {
        for line in ["W ", "W a b", "J ../x", "R café"] {
            assert!(Input::from_line(line).is_err(), "{line}");
        }
    }
}
