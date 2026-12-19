//! Keeping the chain on disk: the journal file under `--data DIR`.
//!
//! ```text
//!   DIR/journal.log     the chain's inputs, one per line (see qwill_chain::journal)
//!   DIR/secret.key      public nodes only: where the node's own keys come from
//! ```
//!
//! Dev notes:
//! - **Start:** if the journal exists, its config wins over the command line
//!   (a chain cannot change its rules halfway) and the node replays it before
//!   it serves anything. If not, a new one is made with the config given.
//! - **While running:** after every slot and every action, whatever the devnet
//!   recorded is appended and flushed. The file is synced to disk once per
//!   slot, so a power cut loses at most the inputs of the slot in progress.
//! - **A write that fails stops the node** (`main` exits with an error). A
//!   node that kept going without its journal would lose everything since on
//!   the next restart; a supervisor restarting it replays to the last good
//!   line instead.
//! - **One node per directory.** Two nodes appending to one journal would
//!   corrupt it. Nothing locks the file yet; the deploy guide runs one.
//! - Back it up by copying the file while the node runs: a copy cut mid-line
//!   is fine, the last partial line is ignored on load.
//! - **`secret.key` is the node's keys.** A public node's validators and
//!   faucet are made from it (`Config::secret`), so anyone holding it can sign
//!   as them. It is made once, readable by its owner only, and never written
//!   into the journal. A journal that says `keys=secret` cannot be replayed
//!   without it: back the two up together, and keep the key's copy private.

use qwill_chain::journal::{config_line, needs_secret, parse, HEADER};
use qwill_chain::{shake, Config, Hash, Input};
use rand_core::{OsRng, RngCore};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

const FILE: &str = "journal.log";
const SECRET: &str = "secret.key";

/// Reads `dir/secret.key`, or with `create` makes it (32 random bytes, as
/// hex, owner-only). `None` if it is missing and not to be made.
pub fn secret(dir: &Path, create: bool) -> Result<Option<[u8; 32]>, String> {
    let path = dir.join(SECRET);
    if path.exists() {
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let text = text.trim();
        let bytes: Option<Vec<u8>> = (text.len() == 64 && text.is_ascii())
            .then(|| {
                (0..64)
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
                    .collect()
            })
            .flatten();
        let key: [u8; 32] = bytes
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| format!("{} is not 64 hex digits", path.display()))?;
        return Ok(Some(key));
    }
    if !create {
        return Ok(None);
    }
    fs::create_dir_all(dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    let mut key = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut key)
        .map_err(|e| format!("no randomness for the secret: {e}"))?;
    let text: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|e| format!("could not make {}: {e}", path.display()))?;
    writeln!(file, "{text}")
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(Some(key))
}

pub struct Store {
    path: PathBuf,
    out: BufWriter<File>,
    /// Inputs in the journal so far, and a hash chained over their lines:
    /// a snapshot names both, so it is only used with the journal it came
    /// from (`snapshots.rs`).
    written: u64,
    prefix: Hash,
}

/// The journal-prefix hash after one more line.
pub fn chain_prefix(prefix: &Hash, line: &str) -> Hash {
    shake::<32>("qwill/node/journal-prefix/v1", &[prefix, line.as_bytes()])
}

/// What was on disk when the node started.
pub struct Opened {
    pub store: Store,
    pub config: Config,
    /// Inputs to replay, oldest first (empty for a new journal).
    pub inputs: Vec<Input>,
    /// `Some(line)` if the journal's config differs from the command line:
    /// the journal's is used, and the node says so.
    pub overridden: Option<String>,
}

impl Store {
    /// Opens `dir/journal.log`, or makes it (and `dir`) for `wanted`.
    pub fn open(dir: &Path, wanted: &Config) -> Result<Opened, String> {
        fs::create_dir_all(dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
        let path = dir.join(FILE);
        let (config, inputs, overridden) = if path.exists() {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("could not read {}: {e}", path.display()))?;
            let (mut config, inputs) =
                parse(&text).map_err(|e| format!("{} is damaged: {e}", path.display()))?;
            let made_with_secret = text.lines().nth(1).is_some_and(needs_secret);
            match (made_with_secret, wanted.secret) {
                (true, _) => {
                    config.secret = Some(secret(dir, false)?.ok_or_else(|| {
                        format!(
                            "{} was made with a secret key, and {} is missing",
                            path.display(),
                            dir.join(SECRET).display()
                        )
                    })?);
                }
                (false, Some(_)) => {
                    return Err(format!(
                        "{} was made with keys anyone can repeat (from names), so it cannot become a public node; use a new --data directory",
                        path.display()
                    ));
                }
                (false, None) => {}
            }
            let theirs = config_line(&config);
            let overridden = (theirs != config_line(wanted)).then_some(theirs);
            // A cut-off last line is dropped on load; cut it off the file too,
            // or the next line would be glued onto it.
            if !text.is_empty() && !text.ends_with('\n') {
                let keep = text.rfind('\n').map_or(0, |at| at + 1);
                let file = OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .map_err(|e| format!("could not repair {}: {e}", path.display()))?;
                file.set_len(keep as u64)
                    .map_err(|e| format!("could not repair {}: {e}", path.display()))?;
            }
            (config, inputs, overridden)
        } else {
            let mut fresh = File::create(&path)
                .map_err(|e| format!("could not make {}: {e}", path.display()))?;
            writeln!(fresh, "{HEADER}\n{}", config_line(wanted))
                .and_then(|()| fresh.sync_all())
                .map_err(|e| format!("could not write {}: {e}", path.display()))?;
            (wanted.clone(), Vec::new(), None)
        };
        let file = OpenOptions::new()
            .append(true)
            .open(&path)
            .map_err(|e| format!("could not open {}: {e}", path.display()))?;
        let prefix = inputs.iter().fold(Hash::default(), |h, input| {
            chain_prefix(&h, &input.to_line())
        });
        Ok(Opened {
            store: Store {
                path,
                out: BufWriter::new(file),
                written: inputs.len() as u64,
                prefix,
            },
            config,
            inputs,
            overridden,
        })
    }

    /// Appends inputs and flushes them to the operating system. With `sync`,
    /// also waits until they are on the disk.
    pub fn append(&mut self, inputs: &[Input], sync: bool) -> Result<(), String> {
        let fail = |e: std::io::Error| format!("could not write {}: {e}", self.path.display());
        for input in inputs {
            let line = input.to_line();
            writeln!(self.out, "{line}").map_err(fail)?;
            self.written += 1;
            self.prefix = chain_prefix(&self.prefix, &line);
        }
        self.out.flush().map_err(fail)?;
        if sync {
            self.out.get_ref().sync_data().map_err(fail)?;
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The directory the journal is in.
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// Inputs written so far, and the hash of all of them (`chain_prefix`).
    pub fn position(&self) -> (u64, Hash) {
        (self.written, self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qwill-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_new_journal_is_made_then_read_back() {
        let dir = temp("new");
        let config = Config::default();
        let mut opened = Store::open(&dir, &config).unwrap();
        assert!(opened.inputs.is_empty());
        let inputs = [
            Input::Wallet("mina".into()),
            Input::Step {
                seen_ms: 9,
                voters: vec![3],
            },
        ];
        opened.store.append(&inputs, true).unwrap();
        drop(opened);
        let again = Store::open(&dir, &config).unwrap();
        assert_eq!(again.inputs, inputs);
        assert!(again.overridden.is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_journal_config_wins_and_says_so() {
        let dir = temp("config");
        Store::open(&dir, &Config::default()).unwrap();
        let other = Config {
            validators: 7,
            ..Config::default()
        };
        let opened = Store::open(&dir, &other).unwrap();
        assert_eq!(opened.config.validators, Config::default().validators);
        assert!(opened.overridden.is_some());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cut_off_line_is_trimmed_so_the_next_write_starts_clean() {
        let dir = temp("cut");
        let config = Config::default();
        Store::open(&dir, &config).unwrap();
        let path = dir.join(FILE);
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("W mina\nS 12");
        fs::write(&path, &text).unwrap();
        let mut opened = Store::open(&dir, &config).unwrap();
        assert_eq!(opened.inputs, vec![Input::Wallet("mina".into())]);
        opened
            .store
            .append(&[Input::Wallet("rue".into())], true)
            .unwrap();
        drop(opened);
        let again = Store::open(&dir, &config).unwrap();
        assert_eq!(
            again.inputs,
            vec![Input::Wallet("mina".into()), Input::Wallet("rue".into())]
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
