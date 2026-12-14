//! Where a vote key keeps its state between signatures.
//!
//! The one rule: `save_secret` must not return until the new state would
//! survive a crash or power loss. The key releases a signature only after it
//! returns, so a restart can never roll the key back to a slot it already used.

use crate::error::Result;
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
}

impl FileStore {
    /// Uses `dir`, creating it if needed.
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// Reads back a saved key, ready for `VoteKey::resume`.
    pub fn load(&self) -> Result<(PublicMaterial, SecretState)> {
        let material = PublicMaterial::from_bytes(&fs::read(self.public_path())?)?;
        let secret = SecretState::from_bytes(&fs::read(self.secret_path())?)?;
        Ok((material, secret))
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
        write_durably(&self.public_path(), &material.to_bytes())
    }

    fn save_secret(&mut self, secret: &SecretState) -> io::Result<()> {
        write_durably(&self.secret_path(), &secret.to_bytes())
    }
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
