//! Where Qwill keeps its files, and the lock that protects them.
//!
//! ```text
//! $QWILL_HOME            (default: ~/.qwill, mode 0700 on Unix)
//! ├── .lock              held while a command touches keys
//! ├── wallets/<name>/    a wallet's seed.bin (`qwill wallet`), mode 0600
//! ├── validator/         the validator's identity.seed (`qwill validator`), mode 0600
//! ├── vote-key/          the live vote key: public.bin + secret.bin
//! ├── vote-key.new/      only exists while `qwill rotate` is mid-way
//! └── retired/<unix-time>/public.bin     old keys, secret already shredded
//! ```
//!
//! Dev notes:
//! - Why a lock: a vote key is only safe if one slot is signed ONCE. The
//!   key itself saves its state before releasing a signature, but that only
//!   protects a single process. Two `qwill sign` runs at once could each read
//!   slot 5 and each sign it. The lock makes the second run wait its turn
//!   (it fails fast instead, so you notice).
//! - The lock is an OS file lock, so it vanishes with the process, even on a
//!   crash. There is no stale-lock cleanup to get wrong.

use crate::Result;
use std::fs::{self, File, TryLockError};
use std::path::PathBuf;

// ── Settings ────────────────────────────────────────────────────────────
pub const HOME_ENV: &str = "QWILL_HOME";
const DEFAULT_DIR: &str = ".qwill";
const KEY_DIR: &str = "vote-key";
const NEW_KEY_DIR: &str = "vote-key.new";
const RETIRED_DIR: &str = "retired";
const WALLET_DIR: &str = "wallets";
const LOCK_FILE: &str = ".lock";
/// The file inside a key directory that must never outlive its key.
pub const SECRET_FILE: &str = "secret.bin";

pub struct Home {
    root: PathBuf,
}

/// Held while a command works on keys. Released when dropped.
pub struct Lock {
    _file: File,
}

impl Home {
    /// `$QWILL_HOME` if set, otherwise `~/.qwill`.
    pub fn locate() -> Result<Self> {
        if let Some(dir) = std::env::var_os(HOME_ENV) {
            return Ok(Self {
                root: PathBuf::from(dir),
            });
        }
        let user_home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .ok_or_else(|| format!("cannot find your home folder; set {HOME_ENV}"))?;
        Ok(Self {
            root: PathBuf::from(user_home).join(DEFAULT_DIR),
        })
    }

    pub fn root(&self) -> &PathBuf {
        &self.root
    }

    pub fn key_dir(&self) -> PathBuf {
        self.root.join(KEY_DIR)
    }

    pub fn new_key_dir(&self) -> PathBuf {
        self.root.join(NEW_KEY_DIR)
    }

    pub fn retired_dir(&self) -> PathBuf {
        self.root.join(RETIRED_DIR)
    }

    /// Where the wallet called `name` keeps its seed. The name is checked, so
    /// it can never point outside the wallets folder.
    pub fn wallet_dir(&self, name: &str) -> Result<PathBuf> {
        let ok = (1..=16).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok {
            return Err(format!(
                "`{name}` is not a usable wallet name: 1 to 16 letters, digits, - or _"
            )
            .into());
        }
        Ok(self.root.join(WALLET_DIR).join(name))
    }

    pub fn has_key(&self) -> bool {
        self.key_dir().join(SECRET_FILE).exists()
    }

    /// Creates the home folder if needed and locks it. Fails at once, rather
    /// than waiting, if another `qwill` command holds the lock.
    pub fn lock(&self) -> Result<Lock> {
        create_private_dir(&self.root)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(LOCK_FILE))?;

        match file.try_lock() {
            Ok(()) => Ok(Lock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                Err("another qwill command is using your keys; wait for it to finish".into())
            }
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

/// Creates `path` (and parents) readable only by the owner on Unix.
pub fn create_private_dir(path: &PathBuf) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    Ok(())
}

/// Writes a new secret file (a seed) so that it survives a crash or power
/// loss, and never replaces one that exists: a temporary file only the owner
/// can read, flushed to disk, linked into place (which fails if the name is
/// taken), the directory flushed, then read back and compared. Only after
/// this returns may the caller show an address made from it (QW-24).
pub fn write_secret_durably(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    if path.exists() {
        return Err(format!("{} already exists; it is never overwritten", path.display()).into());
    }
    let temp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&temp);
    {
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
    }
    // A hard link, unlike a rename, refuses to replace an existing file.
    let linked = std::fs::hard_link(&temp, path);
    let _ = std::fs::remove_file(&temp);
    linked?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    if std::fs::read(path)? != bytes {
        return Err(format!("{} did not read back as written", path.display()).into());
    }
    Ok(())
}

/// Reads a 32-byte seed file. The copy is wiped when dropped (QW-36).
pub fn read_seed(path: &std::path::Path, missing: &str) -> Result<zeroize::Zeroizing<[u8; 32]>> {
    let bytes = zeroize::Zeroizing::new(std::fs::read(path).map_err(|_| missing.to_string())?);
    let seed: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| format!("{} is damaged (it must be 32 bytes)", path.display()))?;
    Ok(zeroize::Zeroizing::new(seed))
}
