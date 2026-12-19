//! Encrypted frames: ChaCha20-Poly1305, one key per direction, a counter
//! for a nonce.
//!
//! ```text
//!   frame = length (4 bytes, big-endian, in the clear) ‖ ciphertext ‖ tag
//!   nonce = 0u32 ‖ counter (u64, big-endian), counting frames in this direction
//!   aad   = the length bytes
//! ```
//!
//! Dev notes:
//! - The counter is never sent: a frame dropped, repeated or moved fails its
//!   tag, and the link closes. TCP already keeps order, so that only happens
//!   under attack.
//! - The length is authenticated (it is the AAD), so cutting a frame short
//!   is caught too. A frame may be at most `MAX_FRAME` bytes.

use crate::{Error, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use std::io::{Read, Write};

/// Largest frame (a block with its votes fits easily).
pub const MAX_FRAME: usize = 8 * 1024 * 1024;
const TAG: usize = 16;

fn nonce(counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    *Nonce::from_slice(&n)
}

/// The receiving half of a link.
pub struct SecureReader<R> {
    inner: R,
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl<R: Read> SecureReader<R> {
    pub(crate) fn new(inner: R, mut key: [u8; 32]) -> Self {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
        zeroize::Zeroize::zeroize(&mut key);
        Self {
            inner,
            cipher,
            counter: 0,
        }
    }

    /// The stream underneath.
    pub fn inner(&self) -> &R {
        &self.inner
    }

    /// The next frame's plaintext.
    pub fn read_frame(&mut self) -> Result<Vec<u8>> {
        let mut len = [0u8; 4];
        self.inner.read_exact(&mut len)?;
        let size = u32::from_be_bytes(len) as usize;
        if !(TAG..=MAX_FRAME + TAG).contains(&size) {
            return Err(Error::TooBig(size));
        }
        let mut sealed = vec![0u8; size];
        self.inner.read_exact(&mut sealed)?;
        let plain = self
            .cipher
            .decrypt(
                &nonce(self.counter),
                Payload {
                    msg: &sealed,
                    aad: &len,
                },
            )
            .map_err(|_| Error::BadFrame)?;
        self.counter += 1;
        Ok(plain)
    }
}

/// The sending half of a link.
pub struct SecureWriter<W> {
    inner: W,
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl<W: Write> SecureWriter<W> {
    pub(crate) fn new(inner: W, mut key: [u8; 32]) -> Self {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
        zeroize::Zeroize::zeroize(&mut key);
        Self {
            inner,
            cipher,
            counter: 0,
        }
    }

    /// The stream underneath.
    pub fn inner(&self) -> &W {
        &self.inner
    }

    /// Sends one frame.
    pub fn write_frame(&mut self, plain: &[u8]) -> Result<()> {
        if plain.len() > MAX_FRAME {
            return Err(Error::TooBig(plain.len()));
        }
        let len = ((plain.len() + TAG) as u32).to_be_bytes();
        let sealed = self
            .cipher
            .encrypt(
                &nonce(self.counter),
                Payload {
                    msg: plain,
                    aad: &len,
                },
            )
            .map_err(|_| Error::BadFrame)?;
        self.counter += 1;
        self.inner.write_all(&len)?;
        self.inner.write_all(&sealed)?;
        self.inner.flush()?;
        Ok(())
    }
}
