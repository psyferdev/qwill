//! The handshake: two nodes agree on keys with ML-KEM-768 and prove their
//! identities with ML-DSA, in three messages.
//!
//! ```text
//!   dialer                                        listener
//!   hello  = MAGIC chain ek_D nonce_D pk_D   ──►
//!                                           ◄──   reply = ct nonce_L pk_L sig_L
//!   proof  = sig_D                           ──►
//!
//!   ct, ss     = ML-KEM.Encaps(ek_D)              (listener)
//!   ss         = ML-KEM.Decaps(dk_D, ct)          (dialer)
//!   sig_L      = Sign(L, "qwill/net/listener" ‖ H(hello ‖ ct ‖ nonce_L ‖ pk_L))
//!   sig_D      = Sign(D, "qwill/net/dialer"   ‖ H(hello ‖ reply))
//!   keys       = SHAKE256("qwill/net/keys/v1", ss ‖ H(hello ‖ reply))
//!                → dialer-to-listener key, listener-to-dialer key
//! ```
//!
//! Dev notes:
//! - **Each side signs everything said so far**, including the other side's
//!   fresh key material, so a man in the middle who swaps the KEM key or the
//!   ciphertext breaks a signature, and a recorded signature cannot be used
//!   in another connection (the nonces and the KEM key are new each time).
//! - **Only the dialer can decapsulate** and only the listener chose the
//!   shared secret, so the keys are known to the two signers alone.
//! - **The dialer's key pair is thrown away** after the handshake: recorded
//!   traffic stays closed even if a node key leaks later.
//! - **Both name the chain** (network and genesis): a node of another chain
//!   is turned away before anything else is said.
//! - Handshake messages are plain length-prefixed frames, capped at
//!   `MAX_HELLO`; a peer gets `HANDSHAKE_TIMEOUT` to finish (the caller sets
//!   socket timeouts).

use crate::identity::{verify, NodeId, NodeKey};
use crate::secure::{SecureReader, SecureWriter};
use crate::{Error, Result};
use libcrux_ml_kem::mlkem768;
use qwill_chain::{shake, ChainId};
use rand_core::{OsRng, RngCore};
use std::io::{Read, Write};
use zeroize::Zeroize;

const MAGIC: &[u8; 8] = b"QWNET/1\0";
const MAX_HELLO: usize = 16 * 1024;
const EK_LEN: usize = 1184;
const CT_LEN: usize = 1088;
const NONCE_LEN: usize = 32;
/// How long a peer may take over the handshake.
pub const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A finished handshake: who the peer is, and the two halves of the link.
pub struct Handshake<R, W> {
    pub peer: NodeId,
    pub reader: SecureReader<R>,
    pub writer: SecureWriter<W>,
}

/// Dials: runs the handshake as the side that opened the connection. With
/// `expect`, the peer must prove it is that node.
pub fn connect<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    key: &mut NodeKey,
    chain: ChainId,
    expect: Option<NodeId>,
) -> Result<Handshake<R, W>> {
    let mut seed = [0u8; 64];
    OsRng.fill_bytes(&mut seed);
    let pair = mlkem768::generate_key_pair(seed);
    seed.zeroize();
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);

    let hello = [
        &MAGIC[..],
        &chain.to_bytes(),
        pair.pk(),
        &nonce,
        key.public_key(),
    ]
    .concat();
    write_plain(&mut writer, &hello)?;

    let reply = read_plain(&mut reader)?;
    let (ct, rest) = reply
        .split_at_checked(CT_LEN)
        .ok_or(Error::Handshake("reply too short"))?;
    let (their_nonce, rest) = rest
        .split_at_checked(NONCE_LEN)
        .ok_or(Error::Handshake("reply too short"))?;
    let (their_pk, their_sig) = split_key(rest)?;
    let signed = shake::<32>(
        "qwill/net/listener/v1",
        &[&hello, ct, their_nonce, their_pk],
    );
    verify(their_pk, &signed, their_sig)?;
    let peer = NodeId::of(their_pk);
    if expect.is_some_and(|want| want != peer) {
        return Err(Error::WrongPeer);
    }

    let ciphertext = mlkem768::MlKem768Ciphertext::try_from(ct)
        .map_err(|_| Error::Handshake("bad ciphertext"))?;
    let mut ss = mlkem768::decapsulate(pair.private_key(), &ciphertext);
    let transcript = shake::<32>("qwill/net/transcript/v1", &[&hello, &reply]);
    let proof = key.sign(&shake::<32>("qwill/net/dialer/v1", &[&transcript]))?;
    write_plain(&mut writer, &proof)?;

    let (to_them, from_them) = keys(&ss, &transcript, true);
    ss.zeroize();
    Ok(Handshake {
        peer,
        reader: SecureReader::new(reader, from_them),
        writer: SecureWriter::new(writer, to_them),
    })
}

/// Answers: runs the handshake as the side that accepted the connection.
pub fn accept<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    key: &mut NodeKey,
    chain: ChainId,
) -> Result<Handshake<R, W>> {
    let hello = read_plain(&mut reader)?;
    let rest = hello
        .strip_prefix(&MAGIC[..])
        .ok_or(Error::Handshake("not a Qwill node"))?;
    let (their_chain, rest) = rest
        .split_at_checked(33)
        .ok_or(Error::Handshake("hello too short"))?;
    if their_chain != chain.to_bytes() {
        return Err(Error::WrongChain);
    }
    let (ek, rest) = rest
        .split_at_checked(EK_LEN)
        .ok_or(Error::Handshake("hello too short"))?;
    let (_, their_pk) = rest
        .split_at_checked(NONCE_LEN)
        .ok_or(Error::Handshake("hello too short"))?;
    if their_pk.is_empty() {
        return Err(Error::Handshake("hello without a key"));
    }
    let public =
        mlkem768::MlKem768PublicKey::try_from(ek).map_err(|_| Error::Handshake("bad KEM key"))?;
    if !mlkem768::validate_public_key(&public) {
        return Err(Error::Handshake("bad KEM key"));
    }
    let mut randomness = [0u8; 32];
    OsRng.fill_bytes(&mut randomness);
    let (ct, mut ss) = mlkem768::encapsulate(&public, randomness);
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);

    let signed = shake::<32>(
        "qwill/net/listener/v1",
        &[&hello, ct.as_slice(), &nonce, key.public_key()],
    );
    let sig = key.sign(&signed)?;
    let reply = [
        ct.as_slice(),
        &nonce[..],
        &(key.public_key().len() as u32).to_be_bytes(),
        key.public_key(),
        &sig,
    ]
    .concat();
    write_plain(&mut writer, &reply)?;

    let proof = read_plain(&mut reader)?;
    let transcript = shake::<32>("qwill/net/transcript/v1", &[&hello, &reply]);
    verify(
        their_pk,
        &shake::<32>("qwill/net/dialer/v1", &[&transcript]),
        &proof,
    )?;
    let (to_them, from_them) = keys(&ss, &transcript, false);
    ss.zeroize();
    Ok(Handshake {
        peer: NodeId::of(their_pk),
        reader: SecureReader::new(reader, from_them),
        writer: SecureWriter::new(writer, to_them),
    })
}

/// A length-prefixed public key, then the rest.
fn split_key(bytes: &[u8]) -> Result<(&[u8], &[u8])> {
    let (len, rest) = bytes
        .split_at_checked(4)
        .ok_or(Error::Handshake("reply too short"))?;
    let len = u32::from_be_bytes(len.try_into().expect("4 bytes")) as usize;
    let (pk, sig) = rest
        .split_at_checked(len)
        .ok_or(Error::Handshake("reply too short"))?;
    if pk.is_empty() || sig.is_empty() {
        return Err(Error::Handshake("reply without a key or signature"));
    }
    Ok((pk, sig))
}

/// `(send key, receive key)` for this side.
fn keys(ss: &[u8], transcript: &[u8; 32], dialer: bool) -> ([u8; 32], [u8; 32]) {
    let mut both = shake::<64>("qwill/net/keys/v1", &[ss, transcript]);
    let mut d2l = [0u8; 32];
    let mut l2d = [0u8; 32];
    d2l.copy_from_slice(&both[..32]);
    l2d.copy_from_slice(&both[32..]);
    both.zeroize();
    if dialer {
        (d2l, l2d)
    } else {
        (l2d, d2l)
    }
}

fn write_plain(writer: &mut impl Write, bytes: &[u8]) -> Result<()> {
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()?;
    Ok(())
}

fn read_plain(reader: &mut impl Read) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_HELLO {
        return Err(Error::TooBig(len));
    }
    let mut out = vec![0u8; len];
    reader.read_exact(&mut out)?;
    Ok(out)
}
