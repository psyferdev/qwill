//! `qwill rotate`: rotate your vote key.
//!
//!     qwill rotate                # new key with 2^10 = 1024 slots
//!     qwill rotate --height 14    # 16384 slots (slower to make)
//!
//! Makes a fresh key, retires the old one, and shreds the old secret. The
//! first run just makes your first key.
//!
//! Order of steps, and what a crash at each point leaves behind:
//!
//! | Step                                   | If we crash right after it             |
//! |----------------------------------------|----------------------------------------|
//! | 1. make the new key in `vote-key.new`  | old key untouched; rerun cleans up     |
//! | 2. move old key into `retired/<time>`  | no live key; rerun makes a fresh one   |
//! | 3. shred the old `secret.bin`          | same as above, old secret already gone |
//! | 4. rename `vote-key.new` to `vote-key` | done                                   |
//!
//! Dev notes:
//! - At no point do two live keys exist, and the old secret is destroyed
//!   before the new key goes live.
//! - Shredding overwrites the file with zeros, flushes, then deletes it. That
//!   is best effort: SSDs, journaling and copy-on-write filesystems may keep
//!   old blocks. It is still worth doing, and the real protection is that the
//!   chain stops accepting the old PUBLIC key once you announce the new one.
//! - The on-chain half exists (`qwill-chain`: `announce.rs`, `votekeys.rs`) and
//!   `qwill devnet` shows validators rotating that way. What is NOT built is
//!   `qwill rotate` sending an announcement itself: this command only manages
//!   the key files, and devnet validators keep their own keys in memory.

use crate::home::{Home, SECRET_FILE};
use crate::{hex, Result};
use qwill_votes::{FileStore, VoteKey, MAX_HEIGHT};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

// ── Settings ────────────────────────────────────────────────────────────
/// A new key gets `2^DEFAULT_HEIGHT` slots. 10 makes a key in well under a
/// second; each +1 doubles both the slots and the time.
const DEFAULT_HEIGHT: u8 = 10;

pub fn run(args: &[String]) -> Result<ExitCode> {
    let height = parse_height(args)?;

    let home = Home::locate()?;
    let _lock = home.lock()?;

    // 1. Make the new key. Clear out any half-finished attempt first.
    let new_dir = home.new_key_dir();
    remove_key_dir(&new_dir)?;
    let (key, public) = VoteKey::generate(height, FileStore::new(&new_dir)?)?;
    drop(key);

    // 2 + 3. Retire the old key and destroy its secret.
    let key_dir = home.key_dir();
    let retired_to = if home.has_key() {
        let target = home.retired_dir().join(unix_time().to_string());
        fs::create_dir_all(home.retired_dir())?;
        fs::rename(&key_dir, &target)?;
        shred(&target.join(SECRET_FILE))?;
        Some(target)
    } else {
        None
    };

    // 4. Put the new key in place.
    fs::rename(&new_dir, &key_dir)?;

    match retired_to {
        Some(path) => println!("retired: {} (secret shredded)", path.display()),
        None => println!("retired: nothing (this is your first key)"),
    }
    println!("slots:   {}", public.capacity());
    println!("key:     {}", hex::encode(&public.to_bytes()));
    Ok(ExitCode::SUCCESS)
}

fn parse_height(args: &[String]) -> Result<u8> {
    let mut height = DEFAULT_HEIGHT;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--height" => {
                height = args.next().ok_or("--height needs a number")?.parse()?;
            }
            other => return Err(format!("rotate: unknown option `{other}`").into()),
        }
    }
    if !(1..=MAX_HEIGHT).contains(&height) {
        return Err(format!("--height must be between 1 and {MAX_HEIGHT}").into());
    }
    Ok(height)
}

/// Deletes a key directory, shredding its secret first. Missing is fine.
fn remove_key_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        let secret = dir.join(SECRET_FILE);
        if secret.exists() {
            shred(&secret)?;
        }
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

/// Overwrites a file with zeros, flushes it to disk, then deletes it.
fn shred(path: &Path) -> Result<()> {
    let length = fs::metadata(path)?.len();
    let mut file = OpenOptions::new().write(true).open(path)?;
    file.write_all(&vec![0u8; usize::try_from(length)?])?;
    file.sync_all()?;
    drop(file);
    fs::remove_file(path)?;
    Ok(())
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
