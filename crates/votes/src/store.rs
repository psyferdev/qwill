//! Where a vote key keeps its state between signatures.
//!
//! The one rule: `save_secret` must not return until the new state would
//! survive a crash or power loss. The key releases a signature only after it
//! returns, so a crash and restart never rolls the key back.
//!
//! What a store can NOT prevent on its own: an older copy of the state coming
//! back from outside, such as a backup restore, a disk or VM snapshot, or the
//! key directory copied to a second machine. That old state is internally
//! valid and would sign used slots again, which lets anyone forge votes. So:
//!
//! * `FileStore` ties the key to the machine that made it and refuses to load
//!   it anywhere else (the remedy is `qwill rotate`, never copying the key);
//! * on macOS it excludes the key directory from Time Machine;
//! * whoever runs the key must call `VoteKey::advance_to` with the chain's
//!   current slot at start-up, which is the only guard that also covers a
//!   restore on the same machine. A failover node must never share a key.

use crate::error::{Error, Result};
use crate::key::SecretState;
use crate::tree::PublicMaterial;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub trait StateStore {
    /// Saves the public material. Called once, when the key is created.
    fn save_public(&mut self, material: &PublicMaterial) -> io::Result<()>;

    /// Durably saves the secret state. Called before every signature is released.
    fn save_secret(&mut self, secret: &SecretState) -> io::Result<()>;
}

// ── In memory ───────────────────────────────────────────────────────────
/// Keeps state in memory only. Fast, but a restart loses the key. For tests
/// and benchmarks.
#[derive(Default)]
pub struct MemoryStore {
    pub public: Option<PublicMaterial>,
    pub secret: Option<SecretState>,
}

impl StateStore for MemoryStore {
    fn save_public(&mut self, material: &PublicMaterial) -> io::Result<()> {
        self.public = Some(material.clone());
        Ok(())
    }

    fn save_secret(&mut self, secret: &SecretState) -> io::Result<()> {
        self.secret = Some(secret.clone());
        Ok(())
    }
}

// ── On disk ─────────────────────────────────────────────────────────────
/// Two files in a directory: `public.bin` (written once) and `secret.bin`
/// (rewritten on every signature).
///
/// Each write goes to a temporary file, is flushed to disk, and is then
/// renamed over the old file, so a crash leaves either the old state or the
/// new one, never a torn mix.
pub struct FileStore {
    dir: PathBuf,
    /// Fingerprint of this machine, or `None` where the OS offers no stable
    /// machine id (then keys are not tied to a machine).
    host: Option<String>,
}

impl FileStore {
    /// Uses `dir`, creating it if needed, on this machine.
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open(dir.into(), machine_id().as_deref())
    }

    /// Like `new`, but with an explicit machine id. For tests, and for
    /// systems whose machine id is kept somewhere this crate does not look.
    pub fn with_machine_id(dir: impl Into<PathBuf>, machine_id: &[u8]) -> io::Result<Self> {
        Self::open(dir.into(), Some(machine_id))
    }

    fn open(dir: PathBuf, machine_id: Option<&[u8]>) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            host: machine_id.map(fingerprint),
        })
    }

    /// Reads back a saved key, ready for `VoteKey::resume`.
    ///
    /// Refuses a key made on another machine (`Error::KeyMoved`). A key saved
    /// before keys were tied to machines is tied to this one on first load.
    pub fn load(&self) -> Result<(PublicMaterial, SecretState)> {
        if let Some(host) = &self.host {
            match fs::read_to_string(self.host_path()) {
                Ok(saved) if saved.trim() == host => {}
                Ok(_) => return Err(Error::KeyMoved),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    write_durably(&self.host_path(), host.as_bytes())?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        let material = PublicMaterial::from_bytes(&fs::read(self.public_path())?)?;
        let secret = SecretState::from_bytes(&fs::read(self.secret_path())?)?;
        Ok((material, secret))
    }

    fn host_path(&self) -> PathBuf {
        self.dir.join("host.id")
    }

    fn public_path(&self) -> PathBuf {
        self.dir.join("public.bin")
    }

    fn secret_path(&self) -> PathBuf {
        self.dir.join("secret.bin")
    }
}

impl StateStore for FileStore {
    fn save_public(&mut self, material: &PublicMaterial) -> io::Result<()> {
        // A new key: tie it to this machine and keep it out of backups.
        if let Some(host) = &self.host {
            write_durably(&self.host_path(), host.as_bytes())?;
        }
        exclude_from_backups(&self.dir);
        write_durably(&self.public_path(), &material.to_bytes())
    }

    fn save_secret(&mut self, secret: &SecretState) -> io::Result<()> {
        write_durably(&self.secret_path(), &secret.to_bytes())
    }
}

// ── This machine ────────────────────────────────────────────────────────
/// A stable id for this machine, where the OS keeps one.
fn machine_id() -> Option<Vec<u8>> {
    #[cfg(target_os = "linux")]
    {
        for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(id) = fs::read_to_string(path) {
                let id = id.trim();
                if !id.is_empty() {
                    return Some(id.as_bytes().to_vec());
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        let line = text.lines().find(|l| l.contains("\"IOPlatformUUID\""))?;
        let uuid = line.rsplit('"').nth(1)?;
        (!uuid.is_empty()).then(|| uuid.as_bytes().to_vec())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Hex of a domain-separated hash of the machine id, so `host.id` does not
/// leak the raw id.
fn fingerprint(machine_id: &[u8]) -> String {
    use sha3::{Digest, Sha3_256};
    let digest = Sha3_256::new()
        .chain_update(b"qwill vote key host\0")
        .chain_update(machine_id)
        .finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Best effort: a restored backup of a vote key is dangerous, so ask Time
/// Machine to skip the directory. Failure is ignored (the machine binding and
/// `advance_to` still apply).
fn exclude_from_backups(dir: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/tmutil")
            .arg("addexclusion")
            .arg(dir)
            .output();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = dir;
}

/// Writes `bytes` to `path` so that it survives a crash: temp file, flush,
/// rename, then flush the directory so the rename itself is durable.
fn write_durably(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    {
        let mut file = create_private(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temp, path)?;

    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Creates a file only the owner can read (on Unix).
fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
